import { describe, expect, test } from "vitest";
import { detectPlatform, parseRelease } from "./release";

const file = { url: "https://example.com/FluxMail.dmg", size: 42_000_000 };

describe("parseRelease", () => {
  test("keeps known platforms and drops the rest", () => {
    const release = parseRelease({
      version: "1.2.0",
      date: "2027-01-05",
      files: { macos: file, amiga: file },
    });
    expect(release).toEqual({ version: "1.2.0", date: "2027-01-05", files: { macos: file } });
  });

  test("never offers a download over an insecure or script address", () => {
    const files = {
      macos: { ...file, url: "http://example.com/a.dmg" },
      windows: { ...file, url: "javascript:alert(1)" },
      linux: file,
    };
    expect(parseRelease({ version: "1.0.0", date: "2027-01-05", files })?.files).toEqual({
      linux: file,
    });
  });

  test.each([
    null,
    "1.0.0",
    {},
    { version: "next", date: "2027-01-05", files: { macos: file } },
    { version: "1.0.0", date: "soon", files: { macos: file } },
    { version: "1.0.0", date: "2027-01-05", files: {} },
    { version: "1.0.0", date: "2027-01-05", files: { macos: { ...file, size: "42" } } },
  ])("rejects %j", (value) => {
    expect(parseRelease(value)).toBeUndefined();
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
