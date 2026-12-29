import type { ProviderSlug } from "./providers";
import type { DemoAccount, DemoMail, Folder, PlaceId } from "./demo";
import type { InstallerId } from "./site";

export interface TextItem {
  title: string;
  text: string;
}

export interface PageCopy {
  /** Title and description for search results and link previews. */
  meta: { title: string; description: string };
}

export interface GuideCopy {
  slug: ProviderSlug;
  name: string;
  /** Address endings, or who the guide is for when the domain is the company's own. */
  covers: string;
  title: string;
  metaTitle: string;
  /** The whole guide in one paragraph, quotable on its own. */
  answer: string;
  steps: readonly TextItem[];
  notes: readonly string[];
  /** Name of the provider's own help page. */
  source: string;
}

/** Every text of the site. `zh.ts` and `en.ts` each hold one complete copy. */
export interface Copy {
  /** Alt text of the preview image, which shows the same words. */
  slogan: string;
  nav: {
    home: string;
    features: string;
    security: string;
    help: string;
    download: string;
    main: string;
    menu: string;
    openMenu: string;
    skip: string;
    product: string;
    addMailbox: string;
    policy: string;
    trademarks: string;
  };
  motion: { pause: string; play: string };
  theme: { toLight: string; toDark: string };
  home: PageCopy & {
    badge: string;
    eyebrow: string;
    headline: readonly [string, string];
    facts: { desktop: string; mobile: string; mobileValue: string };
    /** Name of the chapter navigation on the home page. */
    chapters: string;
    lead: string;
    get: string;
    explore: string;
    mailboxes: string;
    /** Names of the mailboxes around the headline, by icon. */
    sources: Record<"qq" | "netease" | "aliyun" | "outlook" | "gmail" | "icloud", string>;
    demoNote: string;
    providers: TextItem;
    moreHelp: string;
    closing: TextItem;
  };
  day: {
    title: string;
    merged: TextItem & {
      rows: readonly { icon: string; from: string; subject: string; time: string }[];
    };
    later: TextItem & {
      subject: string;
      from: string;
      choices: readonly [string, string, string];
    };
    letters: TextItem & {
      names: readonly [string, string, string];
      /** What stands before and after the name. */
      greeting: readonly [string, string];
      body: string;
    };
    scheduled: TextItem & {
      subject: string;
      to: string;
      day: string;
      time: string;
      button: string;
    };
  };
  features: PageCopy & {
    title: string;
    lead: string;
    groups: readonly { id: string; title: string; lead: string; items: readonly TextItem[] }[];
  };
  security: PageCopy & {
    title: string;
    lead: string;
    more: string;
    /** Why the app asks for access to Google data. Google wants it told on the home page. */
    google: string;
    /** Told on the home page too, beside the lock, the shield and the envelope. */
    points: readonly [TextItem, TextItem, TextItem];
    details: readonly TextItem[];
    detailsLabel: string;
    data: {
      title: string;
      columns: readonly [string, string, string];
      rows: readonly { what: string; where: string; leaves: string }[];
    };
  };
  /** What the app and its service do with data. Google reviews it: keep it true to the code. */
  policy: PageCopy & {
    title: string;
    lead: string;
    updated: string;
    sections: readonly { id: string; title: string; items: readonly string[] }[];
    google: { title: string; text: string; link: string };
    contact: TextItem;
  };
  download: PageCopy & {
    /** Android and iOS, still being built. */
    mobile: string;
    mobileTitle: string;
    inDevelopment: string;
    versionLabel: string;
    soon: string;
    soonLead: string;
    title: string;
    ready: string;
    unavailable: string;
    platforms: string;
    current: string;
    missing: string;
    files: Record<InstallerId, string>;
    button: (platform: string) => string;
    version: (version: string) => string;
  };
  help: PageCopy & {
    title: string;
    lead: string;
    providers: string;
    faqTitle: string;
    faq: readonly { question: string; answer: string }[];
  };
  guide: {
    breadcrumb: string;
    covers: (covers: string) => string;
    steps: string;
    servers: string;
    serversLead: string;
    imap: string;
    smtp: string;
    notes: string;
    checked: string;
    source: string;
  };
  guides: readonly GuideCopy[];
  notFound: TextItem & { home: string };
  llms: { facts: readonly string[]; pages: string; full: string };
  demo: {
    label: string;
    accounts: readonly DemoAccount[];
    mails: readonly DemoMail[];
    recipient: string;
    groups: { split: string; mailboxes: string };
    places: Record<PlaceId, string>;
    /** The archive among one account's own folders. */
    archive: string;
    moved: Record<Folder, string>;
    filters: { all: string; unread: string; starred: string };
    mail: string;
    commands: string;
    sidebar: string;
    showSidebar: string;
    hideSidebar: string;
    switchAccount: string;
    allAccounts: string;
    accountUnread: (account: string, count: number) => string;
    unreadSuffix: string;
    appearance: string;
    light: string;
    dark: string;
    folders: string;
    updated: string;
    markAllRead: string;
    search: string;
    filter: string;
    thisWeek: string;
    noMatch: string;
    empty: string;
    restart: string;
    back: string;
    delete: string;
    markRead: string;
    markUnread: string;
    star: string;
    unstar: string;
    markJunk: string;
    quickReply: string;
    noSelection: string;
    noSelectionHint: string;
    undo: string;
    dismiss: string;
    to: string;
    attachment: (size: string) => string;
    code: string;
    copyCode: string;
    copied: string;
  };
}
