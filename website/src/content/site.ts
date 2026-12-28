export const site = {
  name: "FluxMail",
  url: import.meta.env.VITE_SITE_URL.replace(/\/$/, ""),
} as const;

export const absolute = (path: string) => `${site.url}${path}`;

/** Systems with a published desktop build. */
export const desktopPlatforms = [
  { id: "macos", name: "macOS" },
  { id: "windows", name: "Windows" },
  { id: "linux", name: "Linux" },
] as const;

/** Clients still being built; recognised so the site can tell where a visitor is. */
export const mobilePlatforms = [
  { id: "android", name: "Android" },
  { id: "ios", name: "iOS" },
] as const;

export const platforms = [...desktopPlatforms, ...mobilePlatforms] as const;

/** Installers published with every release; their labels live in the copy. */
export const installerIds = [
  "macos-arm64",
  "macos-x86_64",
  "windows-x64",
  "windows-arm64",
  "linux-deb-x64",
  "linux-deb-arm64",
  "linux-rpm-x64",
  "linux-rpm-arm64",
  "linux-tar-x64",
  "linux-tar-arm64",
] as const;

export const platformLine = desktopPlatforms.map(({ name }) => name).join(" · ");
export const mobileLine = mobilePlatforms.map(({ name }) => name).join(" · ");

export type DesktopPlatformId = (typeof desktopPlatforms)[number]["id"];
export type PlatformId = (typeof platforms)[number]["id"];
export type InstallerId = (typeof installerIds)[number];
