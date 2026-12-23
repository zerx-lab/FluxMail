import type { AppIconName } from "~/components/app-icon";

/** An account of the interactive window on the home page. Everyone in it is made up. */
export interface DemoAccount {
  id: string;
  name: string;
  /** File name in `public/providers`. */
  icon: string;
}

/** Where a message is. */
export type Folder = "inbox" | "archive" | "junk" | "trash";

export interface DemoMail {
  id: string;
  account: string;
  category: "primary" | "updates";
  from: string;
  address: string;
  /** The date as its list row reads it, and in full above the message. */
  time: string;
  date: string;
  subject: string;
  body: readonly string[];
  attachment?: { name: string; size: string; icon: AppIconName };
  code?: string;
  unread?: boolean;
  starred?: boolean;
}

const placeIcons = {
  inbox: "inbox",
  primary: "inbox",
  updates: "bell",
  promotions: "megaphone",
  social: "users",
  forums: "messages",
  pinned: "pin",
  aside: "layers",
  starred: "star",
  important: "bookmark",
  snoozed: "clock",
  reminders: "bell",
  drafts: "drafts",
  sent: "send",
  archive: "checkCircle",
  all: "mail",
  junk: "junk",
  trash: "trash",
} as const satisfies Record<string, AppIconName>;

export type PlaceId = keyof typeof placeIcons;

export interface Place {
  id: PlaceId;
  icon: AppIconName;
}

const places = (...ids: PlaceId[]): readonly Place[] =>
  ids.map((id) => ({ id, icon: placeIcons[id] }));

/** The sidebar while every account's mail shows, in the app's order. */
export const unifiedPlaces = [
  {
    group: "split",
    places: places("inbox", "primary", "updates", "promotions", "social", "forums"),
  },
  {
    group: "mailboxes",
    places: places(
      "pinned",
      "aside",
      "starred",
      "important",
      "snoozed",
      "reminders",
      "drafts",
      "sent",
      "archive",
      "all",
      "junk",
      "trash",
    ),
  },
] as const;

/** The folders of one account. */
export const accountPlaces: readonly Place[] = [
  ...places("inbox", "drafts", "sent"),
  { id: "archive", icon: "archive" },
  ...places("junk", "trash"),
];
