import type { Locale } from "~/lib/locale";
import type { GuideCopy } from "./copy";

interface ProviderFacts {
  icon: string;
  servers?: { imap: string; smtp: string };
  /** The provider's own help page, in each language when it has both. */
  source: string | Record<Locale, string>;
}

/** Day the steps were last compared with the providers' own help pages. */
export const checkedOn = "2026-12-23";

const facts = {
  qq: {
    icon: "qq",
    servers: { imap: "imap.qq.com:993 · SSL/TLS", smtp: "smtp.qq.com:465 · SSL/TLS" },
    source: "https://help.mail.qq.com/detail/106/985",
  },
  "163": {
    icon: "netease",
    servers: { imap: "imap.163.com:993 · SSL/TLS", smtp: "smtp.163.com:465 · SSL/TLS" },
    source:
      "https://help.mail.163.com/faqDetail.do?code=d7a5dc8471cd0c0e8b4b8f4f8e49998b374173cfe9171305fa1ce630d7f67ac286624f309a1a7089",
  },
  exmail: {
    icon: "qq",
    servers: { imap: "imap.exmail.qq.com:993 · SSL/TLS", smtp: "smtp.exmail.qq.com:465 · SSL/TLS" },
    source: "https://open.work.weixin.qq.com/help2/pc/19902",
  },
  aliyun: {
    icon: "aliyun",
    servers: {
      imap: "imap.qiye.aliyun.com:993 · SSL/TLS",
      smtp: "smtp.qiye.aliyun.com:465 · SSL/TLS",
    },
    source: "https://help.aliyun.com/zh/document_detail/444269.html",
  },
  "netease-qiye": {
    icon: "netease",
    servers: {
      imap: "imaphz.qiye.163.com:993 · SSL/TLS",
      smtp: "smtphz.qiye.163.com:465 · SSL/TLS",
    },
    source: "https://office.163.com/helpCenter/mail/d/1967865131602903042.html",
  },
  outlook: {
    icon: "outlook",
    source: {
      zh: "https://support.microsoft.com/zh-cn/outlook",
      en: "https://support.microsoft.com/en-us/outlook",
    },
  },
  gmail: { icon: "gmail", source: "https://support.google.com/mail" },
  icloud: {
    icon: "icloud",
    servers: { imap: "imap.mail.me.com:993 · SSL/TLS", smtp: "smtp.mail.me.com:587 · STARTTLS" },
    source: {
      zh: "https://support.apple.com/zh-cn/102654",
      en: "https://support.apple.com/en-us/102654",
    },
  },
} satisfies Record<string, ProviderFacts>;

export type ProviderSlug = keyof typeof facts;

export const providerSlugs = Object.keys(facts);

export function providerFacts({ slug }: GuideCopy, locale: Locale) {
  const { icon, servers, source }: ProviderFacts = facts[slug];
  return { icon, servers, source: typeof source === "string" ? source : source[locale] };
}
