import {
  type DesktopPlatformId,
  desktopPlatforms,
  type InstallerId,
  type PlatformId,
} from "~/content/site";

/** Where release assets are downloaded from: the CNB mirror of the GitHub Release. */
export const MIRROR_BASE = "https://cnb.cool/zerx-lab/FluxMail/-/releases/download";
/** The update manifest the mirror serves for the latest release; it names the current version. */
export const LATEST_MANIFEST =
  "https://cnb.cool/zerx-lab/FluxMail/-/releases/latest/download/latest.json";

export interface ReleaseFile {
  id: InstallerId;
  url: string;
}

export interface Release {
  version: string;
  files: Partial<Record<DesktopPlatformId, ReleaseFile[]>>;
}

export type ReleaseState =
  | { state: "unreleased" }
  | { state: "unavailable" }
  | { state: "ready"; release: Release };

/** Installers carried by every release, in the order the download page shows them. */
const installers: readonly {
  platform: DesktopPlatformId;
  id: InstallerId;
  name: (version: string) => string;
}[] = [
  {
    platform: "macos",
    id: "macos-arm64",
    name: (version) => `FluxMail-${version}-macos-arm64.dmg`,
  },
  {
    platform: "macos",
    id: "macos-x86_64",
    name: (version) => `FluxMail-${version}-macos-x86_64.dmg`,
  },
  {
    platform: "windows",
    id: "windows-x64",
    name: (version) => `FluxMail-${version}-windows-x64-setup.exe`,
  },
  {
    platform: "windows",
    id: "windows-arm64",
    name: (version) => `FluxMail-${version}-windows-arm64-setup.exe`,
  },
  {
    platform: "linux",
    id: "linux-deb-x64",
    name: (version) => `FluxMail-${version}-linux-x64.deb`,
  },
  {
    platform: "linux",
    id: "linux-deb-arm64",
    name: (version) => `FluxMail-${version}-linux-arm64.deb`,
  },
  {
    platform: "linux",
    id: "linux-rpm-x64",
    name: (version) => `FluxMail-${version}-linux-x64.rpm`,
  },
  {
    platform: "linux",
    id: "linux-rpm-arm64",
    name: (version) => `FluxMail-${version}-linux-arm64.rpm`,
  },
  {
    platform: "linux",
    id: "linux-tar-x64",
    name: (version) => `FluxMail-${version}-linux-x64.tar.gz`,
  },
  {
    platform: "linux",
    id: "linux-tar-arm64",
    name: (version) => `FluxMail-${version}-linux-arm64.tar.gz`,
  },
];

const versionPattern = /^\d+\.\d+\.\d+(?:-[0-9A-Za-z.-]+)?$/;
const assetNamePattern = /^[A-Za-z0-9._+-]+$/;

/**
 * Reads the mirror's update manifest (its `version` names the release) into the desktop
 * installers of that version. Links go to the CNB mirror, which carries the whole release.
 */
export function parseMirrorManifest(value: unknown): Release | undefined {
  if (typeof value !== "object" || value === null) return undefined;
  const version = "version" in value ? value.version : undefined;
  if (typeof version !== "string" || !versionPattern.test(version)) return undefined;
  const tag = `v${version}`;

  const files: Release["files"] = {};
  for (const platform of desktopPlatforms) files[platform.id] = [];
  for (const { platform, id, name } of installers) {
    const asset = name(version);
    if (!assetNamePattern.test(asset)) continue;
    const url = `${MIRROR_BASE}/${encodeURIComponent(tag)}/${encodeURIComponent(asset)}`;
    if (!URL.canParse(url) || new URL(url).protocol !== "https:") continue;
    files[platform]?.push({ id, url });
  }
  return { version, files };
}

/** The visitor's system. iPadOS calls itself a Mac and cannot be told apart here. */
export function detectPlatform(userAgent: string): PlatformId | undefined {
  if (/iPhone|iPad|iPod/.test(userAgent)) return "ios";
  if (/Android/.test(userAgent)) return "android";
  if (/Windows/.test(userAgent)) return "windows";
  if (/Macintosh|Mac OS X/.test(userAgent)) return "macos";
  if (/Linux|X11/.test(userAgent) && !/CrOS/.test(userAgent)) return "linux";
  return undefined;
}
