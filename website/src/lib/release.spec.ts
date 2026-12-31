import { describe, expect, test } from "vitest";
import { detectPlatform, MIRROR_BASE, parseMirrorManifest } from "./release";

const tag = "v0.0.2";
const mirror = (name: string) => `${MIRROR_BASE}/${tag}/${name}`;

describe("parseMirrorManifest", () => {
  test("lists every desktop installer of the manifest's version through the mirror", () => {
    expect(parseMirrorManifest({ id: "cn.fluxmail.app", version: "0.0.2" })).toEqual({
      version: "0.0.2",
      files: {
        macos: [
          { id: "macos-arm64", url: mirror("FluxMail-0.0.2-macos-arm64.dmg") },
          { id: "macos-x86_64", url: mirror("FluxMail-0.0.2-macos-x86_64.dmg") },
        ],
        windows: [
          { id: "windows-x64", url: mirror("FluxMail-0.0.2-windows-x64-setup.exe") },
          { id: "windows-arm64", url: mirror("FluxMail-0.0.2-windows-arm64-setup.exe") },
        ],
        linux: [
          { id: "linux-deb-x64", url: mirror("FluxMail-0.0.2-linux-x64.deb") },
          { id: "linux-deb-arm64", url: mirror("FluxMail-0.0.2-linux-arm64.deb") },
          { id: "linux-rpm-x64", url: mirror("FluxMail-0.0.2-linux-x64.rpm") },
          { id: "linux-rpm-arm64", url: mirror("FluxMail-0.0.2-linux-arm64.rpm") },
          { id: "linux-tar-x64", url: mirror("FluxMail-0.0.2-linux-x64.tar.gz") },
          { id: "linux-tar-arm64", url: mirror("FluxMail-0.0.2-linux-arm64.tar.gz") },
        ],
      },
    });
  });

  test("rejects manifests without a usable version", () => {
    expect(parseMirrorManifest(null)).toBeUndefined();
    expect(parseMirrorManifest({})).toBeUndefined();
    expect(parseMirrorManifest({ version: "latest" })).toBeUndefined();
    expect(parseMirrorManifest({ version: "0.0.2/../../evil" })).toBeUndefined();
  });
});

test.each([
  ["Mozilla/5.0 (Windows NT 10.0; Win64; x64) AppleWebKit/537.36", "windows"],
  ["Mozilla/5.0 (Macintosh; Intel Mac OS X 10_15_7) AppleWebKit/605.1.15", "macos"],
  ["Mozilla/5.0 (iPhone; CPU iPhone OS 26_0 like Mac OS X) AppleWebKit/605.1.15", "ios"],
  ["Mozilla/5.0 (Linux; Android 16; Pixel 10) AppleWebKit/537.36", "android"],
  ["Mozilla/5.0 (X11; Linux x86_64) AppleWebKit/537.36", "linux"],
  ["Mozilla/5.0 (X11; CrOS x86_64 14541.0.0) AppleWebKit/537.36", undefined],
  ["", undefined],
])("detectPlatform(%s) is %s", (userAgent, platform) => {
  expect(detectPlatform(userAgent)).toBe(platform);
});
