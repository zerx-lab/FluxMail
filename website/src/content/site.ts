export const site = {
  name: "FluxMail",
  url: import.meta.env.VITE_SITE_URL.replace(/\/$/, ""),
} as const;

export const absolute = (path: string) => `${site.url}${path}`;

export const platforms = [
  { id: "macos", name: "macOS" },
  { id: "windows", name: "Windows" },
  { id: "linux", name: "Linux" },
  { id: "android", name: "Android" },
  { id: "ios", name: "iOS" },
] as const;

export const platformLine = platforms.map(({ name }) => name).join(" · ");

export type PlatformId = (typeof platforms)[number]["id"];
