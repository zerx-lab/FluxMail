// Builds the installer of FluxMail for this machine and writes it to .nsh/out:
//   macOS    FluxMail-<version>-macos-<arch>.dmg  (signed app, drag to Applications)
//   Windows  FluxMail-setup.exe                   (Inno Setup, per user)
//   Linux    .deb, .rpm or .pkg.tar.zst           (what this distribution installs)
//
// Usage: bun scripts/package.ts [--fast] [--format deb|rpm|arch]
//   --fast    without the fat LTO of the build that ships: compiles much faster, for local tries
//   --format  Linux only: another package than this distribution's own
import { existsSync } from "node:fs";
import { mkdtemp, readFile, readdir, rm, symlink, writeFile } from "node:fs/promises";
import { tmpdir } from "node:os";
import { join, resolve } from "node:path";
import { parseArgs } from "node:util";

type LinuxFormat = "deb" | "rpm" | "arch";

const root = resolve(import.meta.dir, "..");
const out = join(root, ".nsh", "out");
const app: { name: string; version: string; build: number } = await Bun.file(join(root, "nsh.json")).json();

class Failure extends Error {}

function fail(message: string): never {
  throw new Failure(message);
}

async function run(command: string[], cwd = root, env: Record<string, string> = {}): Promise<void> {
  const child = Bun.spawn(command, {
    cwd,
    env: { ...process.env, ...env },
    stdio: ["inherit", "inherit", "inherit"],
  });
  const code = await child.exited;
  if (code !== 0) fail(`${command[0]} exited with code ${code}`);
}

function options() {
  try {
    return parseArgs({
      args: Bun.argv.slice(2),
      options: { fast: { type: "boolean", default: false }, format: { type: "string" } },
    }).values;
  } catch (error) {
    return fail(error instanceof Error ? error.message : String(error));
  }
}

let fast = false;
let format: string | undefined;

/** `nsh package` for this machine; with `--fast`, without its fat LTO over one codegen unit. */
async function nshPackage(...args: string[]): Promise<void> {
  const quickProfile = {
    CARGO_PROFILE_RUNNER_LTO: "false",
    CARGO_PROFILE_RUNNER_CODEGEN_UNITS: "16",
    CARGO_PROFILE_RUNNER_INCREMENTAL: "true",
  };
  await run(["nsh", "package", "--out", out, ...args], root, fast ? quickProfile : {});
}

/** Removes the installers of earlier builds, so what is found afterwards is this build's. */
async function removeInstallers(suffix: string): Promise<void> {
  if (!existsSync(out)) return;
  for (const file of await readdir(out)) {
    if (file.endsWith(suffix)) await rm(join(out, file));
  }
}

async function builtInstaller(suffix: string): Promise<string> {
  const file = (await readdir(out)).find((name) => name.endsWith(suffix));
  return file ? join(out, file) : fail(`nsh package wrote no ${suffix} in ${out}`);
}

/** The identity to sign with: releases use Developer ID, and the keychain knows the app by it. */
function macIdentity(): string {
  if (process.env.FLUXMAIL_SIGN) return process.env.FLUXMAIL_SIGN;
  const listed = Bun.spawnSync(["security", "find-identity", "-v", "-p", "codesigning"]).stdout.toString();
  for (const kind of ["Developer ID Application", "Apple Development"]) {
    const hash = listed.match(new RegExp(`([0-9A-F]{40}) "${kind}:`))?.[1];
    if (hash) return hash;
  }
  console.warn("warning: no code signing identity found; signing ad hoc, so the app opens on this Mac only");
  return "-";
}

async function packageMac(): Promise<string> {
  await removeInstallers(".dmg");
  await nshPackage("--target", "macos", "--sign", macIdentity());
  const arch = process.arch === "arm64" ? "arm64" : "x86_64";
  const dmg = join(out, `${app.name}-${app.version}-macos-${arch}.dmg`);
  const stage = await mkdtemp(join(tmpdir(), "fluxmail-dmg-"));
  try {
    await run(["ditto", join(out, `${app.name}.app`), join(stage, `${app.name}.app`)]);
    await symlink("/Applications", join(stage, "Applications"));
    const volume = `${app.name} ${app.version}`;
    await run(["hdiutil", "create", "-quiet", "-volname", volume, "-srcfolder", stage, "-format", "UDZO", dmg]);
  } finally {
    await rm(stage, { recursive: true });
  }
  return `${dmg}\nInstall: open "${dmg}", then drag ${app.name} to Applications`;
}

async function packageWindows(): Promise<string> {
  // nsh only warns when Inno Setup is missing, after the whole build: check first.
  const folders = [
    process.env.LOCALAPPDATA && join(process.env.LOCALAPPDATA, "Programs"),
    process.env["ProgramFiles(x86)"],
    process.env.ProgramFiles,
  ];
  const installed = folders.some((folder) => folder && existsSync(join(folder, "Inno Setup 6", "ISCC.exe")));
  if (!installed && !Bun.which("ISCC")) {
    fail(
      "Inno Setup 6 builds the installer. Install it with `winget install JRSoftware.InnoSetup`, " +
        "or from https://jrsoftware.org/isdl.php",
    );
  }
  await removeInstallers("-setup.exe");
  await nshPackage("--target", "windows");
  const setup = await builtInstaller("-setup.exe");
  return `${setup}\nInstall: run "${setup}"`;
}

async function linuxFormat(): Promise<LinuxFormat> {
  if (format === "deb" || format === "rpm" || format === "arch") return format;
  if (format) fail(`unknown --format ${format}: use deb, rpm or arch`);
  const file = ["/etc/os-release", "/usr/lib/os-release"].find((path) => existsSync(path));
  const system = file ? await readFile(file, "utf8") : "";
  const ids = [...system.matchAll(/^ID(?:_LIKE)?="?([^"\n]*)"?$/gm)].flatMap((match) => match[1]?.split(" ") ?? []);
  if (ids.some((id) => id === "debian" || id === "ubuntu")) return "deb";
  if (ids.some((id) => id === "fedora" || id === "rhel" || id.includes("suse"))) return "rpm";
  if (ids.includes("arch")) return "arch";
  return fail(`no package format known for this distribution (${ids.join(" ")}): pass --format deb, rpm or arch`);
}

/** nsh writes no pacman package: makepkg repacks the tree of its Debian one. */
async function archPackage(): Promise<string> {
  if (!Bun.which("makepkg")) fail("makepkg not found. Install it with: sudo pacman -S --needed base-devel");
  await removeInstallers(".deb");
  await nshPackage("--target", "linux", "--format", "deb");
  const deb = await builtInstaller(".deb");
  const stage = await mkdtemp(join(tmpdir(), "fluxmail-arch-"));
  try {
    const pkgbuild = `pkgname=${app.name.toLowerCase()}
pkgver=${app.version.replaceAll("-", "")}
pkgrel=${app.build}
pkgdesc="Native mail client"
arch=("$CARCH")
url="https://github.com/zerx-lab/FluxMail"
depends=(gtk4 webkitgtk-6.0)
options=(!strip !debug)
package() {
  bsdtar -xOf "$FLUXMAIL_DEB" "data.tar*" | tar -xzf - -C "$pkgdir"
}
`;
    await writeFile(join(stage, "PKGBUILD"), pkgbuild);
    const env = { FLUXMAIL_DEB: deb, PKGDEST: out, PKGEXT: ".pkg.tar.zst" };
    await run(["makepkg", "--force", "--nodeps"], stage, env);
  } finally {
    await rm(stage, { recursive: true });
  }
  await rm(deb);
  return builtInstaller(".pkg.tar.zst");
}

async function packageLinux(): Promise<string> {
  const kind = await linuxFormat();
  if (kind === "arch") {
    await removeInstallers(".pkg.tar.zst");
    const file = await archPackage();
    return `${file}\nInstall: sudo pacman -U "${file}"`;
  }
  await removeInstallers(`.${kind}`);
  await nshPackage("--target", "linux", "--format", kind);
  const file = await builtInstaller(`.${kind}`);
  const install = kind === "deb" ? "apt install --reinstall" : "dnf install";
  return `${file}\nInstall: sudo ${install} "${file}"`;
}

const hosts: Partial<Record<NodeJS.Platform, () => Promise<string>>> = {
  darwin: packageMac,
  win32: packageWindows,
  linux: packageLinux,
};

try {
  ({ fast, format } = options());
  if (!Bun.which("nsh")) fail("the nsh CLI is not on PATH: see https://nsh.dev/docs/installation");
  if (format && process.platform !== "linux") fail("--format is for Linux only");
  const host = hosts[process.platform] ?? fail(`no installer for ${process.platform}`);
  if (!process.env.FLUXMAIL_CLOUD_URL) {
    console.warn("warning: FLUXMAIL_CLOUD_URL is not set: this package has no FluxMail account, settings sync or statistics");
  }
  console.log(`\n${await host()}`);
} catch (error) {
  if (!(error instanceof Failure)) throw error;
  console.error(`error: ${error.message}`);
  process.exitCode = 1;
}
