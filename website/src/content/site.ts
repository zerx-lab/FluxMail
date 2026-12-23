export const site = {
  name: "FluxMail",
  url: import.meta.env.VITE_SITE_URL.replace(/\/$/, ""),
  title: "FluxMail：所有邮箱，一处处理",
  description:
    "FluxMail 是一款全平台邮箱客户端，把 QQ、163、Outlook、Gmail 和公司邮箱放在一起收发。密码存进系统钥匙串，默认拦截邮件里的脚本和跟踪像素。",
} as const;

export const absolute = (path: string) => `${site.url}${path === "/" ? "/" : path}`;

export const platforms = [
  { id: "macos", name: "macOS" },
  { id: "windows", name: "Windows" },
  { id: "linux", name: "Linux" },
  { id: "android", name: "Android" },
  { id: "ios", name: "iOS" },
] as const;

export type PlatformId = (typeof platforms)[number]["id"];
