import { type PlatformId, platforms } from "~/content/site";

export interface Release {
  version: string;
  /** ISO date. */
  date: string;
  files: Partial<Record<PlatformId, { url: string; size: number }>>;
}

export type ReleaseState =
  | { state: "unreleased" }
  | { state: "unavailable" }
  | { state: "ready"; release: Release };

const isRecord = (value: unknown): value is Record<string, unknown> =>
  typeof value === "object" && value !== null;

/** Reads a release manifest. Files without a secure address are left out. */
export function parseRelease(value: unknown): Release | undefined {
  if (!isRecord(value) || !isRecord(value.files)) return undefined;
  const { version, date } = value;
  if (typeof version !== "string" || !/^\d+\.\d+\.\d+/.test(version)) return undefined;
  if (typeof date !== "string" || !/^\d{4}-\d{2}-\d{2}$/.test(date)) return undefined;

  const files: Release["files"] = {};
  for (const { id } of platforms) {
    const file = value.files[id];
    if (!isRecord(file) || typeof file.url !== "string" || typeof file.size !== "number") continue;
    if (URL.canParse(file.url) && new URL(file.url).protocol === "https:" && file.size > 0) {
      files[id] = { url: file.url, size: file.size };
    }
  }
  return Object.keys(files).length ? { version, date, files } : undefined;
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

export const formatSize = (bytes: number) => `${(bytes / 1_000_000).toFixed(1)} MB`;
