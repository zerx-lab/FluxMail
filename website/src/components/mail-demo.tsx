import { type Ref, useRef, useState } from "react";
import { flushSync } from "react-dom";
import {
  accountPlaces,
  type DemoMail,
  type Folder,
  type PlaceId,
  unifiedPlaces,
} from "~/content/demo";
import { useCopy } from "~/lib/copy";
import { AppIcon, type AppIconName } from "./app-icon";

const filters = ["all", "unread", "starred"] as const;

type Filter = (typeof filters)[number];

/** Places that count their unread mail. */
const counted: Partial<Record<PlaceId, true>> = {
  inbox: true,
  archive: true,
  junk: true,
  trash: true,
  all: true,
};

function toggled(set: ReadonlySet<string>, id: string): ReadonlySet<string> {
  const next = new Set(set);
  if (!next.delete(id)) next.add(id);
  return next;
}

/** The app's rule (`ui::avatar_color`): a name keeps one of six colors everywhere. */
function avatarColor(name: string) {
  let hash = 5381;
  for (const byte of new TextEncoder().encode(name)) hash = (Math.imul(hash, 33) + byte) >>> 0;
  return `var(--avatar-${(hash % 6) + 1})`;
}

/** First characters of the first two words, as the app's avatars show them. */
const initials = (name: string) =>
  name
    .split(" ")
    .slice(0, 2)
    .map((word) => word[0])
    .join("");

/**
 * The app's main window with made-up mail. Sizes, colors and glyphs follow `src/ui` of the app:
 * change them there first. Controls the demo cannot act on are drawn, but are not buttons.
 */
export function MailDemo() {
  const { demo } = useCopy();
  const { accounts, mails } = demo;
  const [mode, setMode] = useState<"light" | "dark">();
  const [sidebar, setSidebar] = useState(false);
  const [account, setAccount] = useState<string>();
  const [place, setPlace] = useState<PlaceId>("inbox");
  const [filter, setFilter] = useState<Filter>("all");
  const [query, setQuery] = useState("");
  const [selected, setSelected] = useState("expense");
  /** The selected message stays listed after it stops matching the filter. */
  const [kept, setKept] = useState(false);
  const [reading, setReading] = useState(false);
  const [unread, setUnread] = useState<ReadonlySet<string>>(
    () => new Set(mails.filter((mail) => mail.unread).map(({ id }) => id)),
  );
  const [starred, setStarred] = useState<ReadonlySet<string>>(
    () => new Set(mails.filter((mail) => mail.starred).map(({ id }) => id)),
  );
  const [folders, setFolders] = useState<Readonly<Record<string, Folder>>>({});
  const [last, setLast] = useState<{ id: string; from: Folder; to: Folder }>();
  const list = useRef<HTMLDivElement>(null);
  const currentRow = useRef<HTMLButtonElement>(null);
  const back = useRef<HTMLButtonElement>(null);

  const folderOf = (mail: DemoMail) => folders[mail.id] ?? "inbox";

  function mailsIn(id: PlaceId) {
    return mails.filter((mail) => {
      if (account && mail.account !== account) return false;
      const folder = folderOf(mail);
      if (id === "starred") return starred.has(mail.id) && folder !== "trash";
      if (id === "all") return folder !== "junk" && folder !== "trash";
      return folder === id || (folder === "inbox" && mail.category === id);
    });
  }
  const unreadIn = (some: readonly DemoMail[]) => some.filter(({ id }) => unread.has(id)).length;

  const here = mailsIn(place);
  const term = query.trim().toLowerCase();
  const visible = here.filter(
    (mail) =>
      (filter === "all" ||
        (kept && mail.id === selected) ||
        (filter === "unread" ? unread : starred).has(mail.id)) &&
      [mail.from, mail.address, mail.subject, ...mail.body].some((text) =>
        text.toLowerCase().includes(term),
      ),
  );
  const current = visible.find((mail) => mail.id === selected) ?? visible[0];
  const groups = account
    ? [
        {
          title: accounts.find(({ id }) => id === account)?.name ?? "",
          places: accountPlaces,
        },
      ]
    : unifiedPlaces.map(({ group, places }) => ({ title: demo.groups[group], places }));
  const nameOf = (id: PlaceId) => (account && id === "archive" ? demo.archive : demo.places[id]);

  function go(nextPlace: PlaceId, nextAccount: string | undefined) {
    setPlace(nextPlace);
    setAccount(nextAccount);
    setFilter("all");
    setKept(false);
    setQuery("");
    setReading(false);
  }

  function select(id: string) {
    setSelected(id);
    setKept(true);
  }

  function open(id: string) {
    flushSync(() => {
      select(id);
      setReading(true);
      if (unread.has(id)) setUnread(toggled(unread, id));
    });
    // Does nothing in the wide layout, where Back is not displayed and the row stays.
    back.current?.focus();
  }

  function showList() {
    const narrow = back.current?.offsetParent;
    flushSync(() => setReading(false));
    // The narrow layout hides the pane that had the focus.
    if (narrow) (currentRow.current ?? list.current)?.focus();
  }

  function move(to: Folder) {
    if (!current) return;
    const index = visible.indexOf(current);
    const next = visible[index + 1] ?? visible[index - 1];
    setLast({ id: current.id, from: folderOf(current), to });
    setFolders({ ...folders, [current.id]: to });
    if (next) select(next.id);
    showList();
  }

  function undo() {
    if (!last) return;
    setFolders({ ...folders, [last.id]: last.from });
    select(last.id);
    setLast(undefined);
  }

  function restart() {
    setFolders({});
    setLast(undefined);
    go("inbox", account);
  }

  return (
    <section
      aria-label={demo.label}
      data-nosnippet=""
      data-mode={mode}
      className="app-window relative flex h-[38rem] flex-col overflow-hidden rounded-xl border border-line bg-paper text-left text-sm text-ink shadow-window lg:h-[42rem]"
    >
      <div className="flex h-9.5 flex-none items-center gap-2 border-b border-line pr-2 pl-3.5">
        <span aria-hidden="true" className="mr-2 flex gap-2">
          {["#ff5f57", "#febc2e", "#28c840"].map((color) => (
            <span key={color} className="size-3 rounded-full" style={{ background: color }} />
          ))}
        </span>
        <button
          type="button"
          onClick={() => setSidebar(!sidebar)}
          aria-expanded={sidebar}
          aria-label={demo.sidebar}
          title={sidebar ? demo.hideSidebar : demo.showSidebar}
          className="press grid size-6.5 place-items-center rounded-[10px] text-glyph hover:bg-sunken max-lg:hidden"
        >
          <AppIcon name="panelLeft" size={14} />
        </button>
        <span
          aria-hidden="true"
          className="flex h-6.5 items-center gap-2 rounded-[10px] bg-ink/6 pr-3 pl-2.5 font-medium"
        >
          <AppIcon name="mail" />
          {demo.mail}
        </span>
        <span
          aria-hidden="true"
          className="ml-auto flex h-6.5 w-50 items-center gap-2 rounded-[10px] border border-line bg-card pr-1 pl-2.5 text-muted max-md:hidden"
        >
          <AppIcon name="search" size={14} />
          {demo.commands}
          <span className="ml-auto rounded-lg bg-ink/5 px-1 py-px text-xs">⌘K</span>
        </span>
        <span
          aria-hidden="true"
          className="grid size-6.5 place-items-center text-glyph max-md:ml-auto"
        >
          <AppIcon name="bell" />
        </span>
      </div>

      <div className="flex min-h-0 flex-1">
        <div className="flex w-14 flex-none flex-col items-center gap-1 overflow-y-auto border-r border-line bg-sidebar py-3 [scrollbar-width:none]">
          <span
            aria-hidden="true"
            className="grid size-8 flex-none place-items-center rounded-[10px] bg-accent text-on-accent"
          >
            <AppIcon name="compose" />
          </span>
          <RailDivider />
          <RailGlyph name="mail" active />
          <RailGlyph name="calendar" />
          <RailGlyph name="contacts" />
          <RailDivider />
          <fieldset aria-label={demo.switchAccount} className="flex flex-col gap-1">
            <RailAccount
              label={demo.allAccounts}
              active={!account}
              unread={mails.filter((m) => folderOf(m) === "inbox" && unread.has(m.id)).length}
              onPress={() => go("inbox", undefined)}
            >
              <AppIcon name="inbox" size={14} className={account ? "text-muted" : "text-accent"} />
            </RailAccount>
            {accounts.map(({ id, name, icon }) => (
              <RailAccount
                key={id}
                label={name}
                active={account === id}
                unread={
                  mails.filter(
                    (m) => m.account === id && folderOf(m) === "inbox" && unread.has(m.id),
                  ).length
                }
                onPress={() => go("inbox", id)}
              >
                <img
                  src={`/providers/${icon}.svg`}
                  alt=""
                  width={16}
                  height={16}
                  fetchPriority="low"
                  className="size-4"
                />
              </RailAccount>
            ))}
          </fieldset>
          <RailGlyph name="plus" />
          <fieldset
            aria-label={demo.appearance}
            className="mt-auto flex flex-none flex-col gap-0.5 rounded-full bg-ink/6 p-0.5"
          >
            {(["light", "dark"] as const).map((value) => (
              <button
                key={value}
                type="button"
                onClick={() => setMode(value)}
                aria-pressed={mode === value}
                aria-label={demo[value]}
                title={demo[value]}
                className={`press grid size-6 place-items-center rounded-full ${mode === value ? "bg-card shadow-xs" : "text-muted hover:bg-card/70"}`}
              >
                <AppIcon name={value === "light" ? "sun" : "moon"} size={14} />
              </button>
            ))}
          </fieldset>
          <RailGlyph name="palette" />
          <RailGlyph name="settings" />
        </div>

        <div
          inert={!sidebar}
          className={`flex-none overflow-hidden bg-sidebar ease-settle motion-safe:transition-[width] motion-safe:duration-300 max-lg:hidden ${sidebar ? "w-50" : "w-0"}`}
        >
          <nav
            aria-label={demo.folders}
            className="h-full w-50 overflow-y-auto border-r border-line px-2 pb-3"
          >
            {groups.map(({ title, places }) => (
              <div key={title}>
                <p className="truncate px-2 pt-4 pb-1.5 text-xs font-medium text-muted">{title}</p>
                <ul className="flex flex-col gap-0.5">
                  {places.map((item) => (
                    <li key={item.id}>
                      <PlaceButton
                        icon={item.icon}
                        name={nameOf(item.id)}
                        active={item.id === place}
                        unread={counted[item.id] ? unreadIn(mailsIn(item.id)) : 0}
                        onPress={() => go(item.id, account)}
                      />
                    </li>
                  ))}
                </ul>
              </div>
            ))}
          </nav>
        </div>

        <div
          className={`flex min-w-0 flex-col max-md:flex-1 md:w-80 md:flex-none ${reading ? "max-md:hidden" : ""}`}
        >
          <div className="flex min-h-14 flex-none items-center gap-2 px-4 py-2">
            <div className="min-w-0 flex-1">
              <p className="truncate text-lg font-semibold">{nameOf(place)}</p>
              <p className="truncate text-xs text-muted">{demo.updated}</p>
            </div>
            <div className="flex items-center gap-0.5 text-glyph">
              <StillGlyph name="checkCircle" />
              <StillGlyph name="rows" className="max-sm:hidden" />
              <StillGlyph name="list" className="max-sm:hidden" />
              <button
                type="button"
                onClick={() => {
                  const listed = new Set(here.map(({ id }) => id));
                  setUnread(new Set([...unread].filter((id) => !listed.has(id))));
                }}
                disabled={unreadIn(here) === 0}
                aria-label={demo.markAllRead}
                title={demo.markAllRead}
                className="press grid size-6.5 place-items-center rounded-[10px] enabled:hover:bg-sunken disabled:opacity-50"
              >
                <AppIcon name="mailCheck" size={14} />
              </button>
              <StillGlyph name="refresh" />
            </div>
          </div>
          <div className="flex flex-none flex-col gap-2 border-b border-line px-4 pb-2">
            <label className="flex h-7 items-center gap-2 rounded-[10px] border border-field bg-card/70 pr-1 pl-2.5 focus-within:bg-card focus-within:outline-2 focus-within:outline-accent">
              <AppIcon name="search" className="text-muted" />
              <input
                type="search"
                value={query}
                onChange={(event) => setQuery(event.target.value)}
                aria-label={demo.search}
                placeholder={demo.search}
                autoComplete="off"
                className="min-w-0 flex-1 outline-none placeholder:text-muted max-md:text-base"
              />
            </label>
            <fieldset aria-label={demo.filter} className="flex gap-1">
              {filters.map((id) => {
                const count =
                  id === "unread"
                    ? unreadIn(here)
                    : id === "starred"
                      ? here.filter((mail) => starred.has(mail.id)).length
                      : 0;
                return (
                  <button
                    key={id}
                    type="button"
                    onClick={() => {
                      setFilter(id);
                      setKept(false);
                    }}
                    aria-pressed={filter === id}
                    className={`press flex h-7 items-center gap-1 rounded-[10px] px-1.5 font-medium ${filter === id ? "bg-ink/6" : "text-muted hover:bg-sunken"}`}
                  >
                    {demo.filters[id]}
                    {count > 0 && (
                      <span className="text-xs font-normal text-muted tabular-nums">{count}</span>
                    )}
                  </button>
                );
              })}
            </fieldset>
          </div>

          <div ref={list} tabIndex={-1} className="min-h-0 flex-1 overflow-y-auto">
            {visible.length > 0 && (
              <p className="px-4 pt-3.5 pb-1 text-xs font-medium text-muted">{demo.thisWeek}</p>
            )}
            <ul>
              {mails.map((mail) => {
                const index = visible.indexOf(mail);
                const next = visible[index + 1];
                return (
                  <li
                    key={mail.id}
                    className="fold"
                    data-gone={index < 0 || undefined}
                    inert={index < 0}
                  >
                    <div>
                      <MailRow
                        ref={mail === current ? currentRow : undefined}
                        mail={mail}
                        active={mail === current}
                        separated={mail !== current && next !== undefined && next !== current}
                        unread={unread.has(mail.id)}
                        starred={starred.has(mail.id)}
                        showAccount={!account}
                        onPress={() => open(mail.id)}
                      />
                    </div>
                  </li>
                );
              })}
            </ul>
            {visible.length === 0 && (
              <div className="swap-in flex flex-col items-center px-6 py-16 text-center">
                <AppIcon name="inbox" size={18} className="text-muted" />
                <p className="mt-3 font-medium">{term ? demo.noMatch : demo.empty}</p>
                {Object.keys(folders).length > 0 && (
                  <button
                    type="button"
                    onClick={restart}
                    className="press mt-3 rounded-[10px] border border-field bg-card px-3 py-1 font-medium text-glyph hover:bg-sunken"
                  >
                    {demo.restart}
                  </button>
                )}
              </div>
            )}
          </div>
        </div>

        <div
          className={`min-w-0 flex-1 flex-col bg-card md:border-l md:border-line ${reading ? "flex" : "hidden md:flex"}`}
        >
          <div
            className={`flex min-h-14 flex-none flex-wrap content-center items-center gap-2 border-b border-line px-4 py-2 text-glyph ${current ? "" : "md:hidden"}`}
          >
            <div className="md:hidden">
              <ToolButton ref={back} icon="back" label={demo.back} onPress={showList} />
            </div>
            {current && (
              <>
                <ToolGroup>
                  <StillTool name="reply" />
                  <StillTool name="forward" />
                </ToolGroup>
                <ToolGroup>
                  <ToolButton
                    icon="archive"
                    label={demo.archive}
                    className="text-success"
                    disabled={folderOf(current) === "archive"}
                    onPress={() => move("archive")}
                  />
                  <StillTool name="moveTo" />
                  <ToolButton
                    icon="trash"
                    label={demo.delete}
                    className="text-danger"
                    disabled={folderOf(current) === "trash"}
                    onPress={() => move("trash")}
                  />
                </ToolGroup>
                <ToolGroup>
                  <ToolButton
                    icon={unread.has(current.id) ? "mailOpen" : "mail"}
                    label={unread.has(current.id) ? demo.markRead : demo.markUnread}
                    onPress={() => {
                      select(current.id);
                      setUnread(toggled(unread, current.id));
                    }}
                  />
                  <ToolButton
                    icon={starred.has(current.id) ? "starFilled" : "star"}
                    label={starred.has(current.id) ? demo.unstar : demo.star}
                    className={starred.has(current.id) ? "text-star" : ""}
                    onPress={() => {
                      select(current.id);
                      setStarred(toggled(starred, current.id));
                    }}
                  />
                </ToolGroup>
                <ToolGroup>
                  <ToolButton
                    icon="junk"
                    label={demo.markJunk}
                    className="text-caution"
                    disabled={folderOf(current) === "junk"}
                    onPress={() => move("junk")}
                  />
                  <StillTool name="code" />
                  <StillTool name="more" />
                </ToolGroup>
              </>
            )}
          </div>
          {current ? (
            <>
              <Message key={current.id} mail={current} />
              <div aria-hidden="true" className="flex-none px-4 pt-2 pb-4">
                <div className="flex items-center gap-2 rounded-[14px] border border-field py-1 pr-1 pl-3 text-muted">
                  <AppIcon name="reply" size={14} />
                  {demo.quickReply}
                  <span className="ml-auto grid size-6 place-items-center rounded-lg bg-accent text-on-accent">
                    <AppIcon name="arrowRight" size={14} />
                  </span>
                </div>
              </div>
            </>
          ) : (
            <div className="m-auto flex flex-col items-center px-6 text-center">
              <AppIcon name="mailOpen" size={18} className="text-muted" />
              <p className="mt-3 font-medium">{demo.noSelection}</p>
              <p className="mt-1 text-xs text-muted">{demo.noSelectionHint}</p>
            </div>
          )}
        </div>
      </div>

      <output className="absolute right-4 bottom-17 left-4 flex justify-end sm:left-auto sm:w-80">
        {last && (
          <span
            key={`${last.id}-${last.to}`}
            className="swap-in flex w-full items-center gap-2 rounded-[10px] border border-line bg-popover p-3 shadow-lg"
          >
            <span className="min-w-0 flex-1">{demo.moved[last.to]}</span>
            <button
              type="button"
              onClick={undo}
              className="press h-6.5 rounded-[10px] border border-field bg-card px-2 text-xs font-medium text-glyph hover:bg-sunken"
            >
              {demo.undo}
            </button>
            <button
              type="button"
              onClick={() => setLast(undefined)}
              aria-label={demo.dismiss}
              className="press grid size-6.5 place-items-center rounded-[10px] text-glyph hover:bg-sunken"
            >
              <AppIcon name="close" size={14} />
            </button>
          </span>
        )}
      </output>
    </section>
  );
}

function MailRow(props: {
  ref: Ref<HTMLButtonElement> | undefined;
  mail: DemoMail;
  active: boolean;
  separated: boolean;
  unread: boolean;
  starred: boolean;
  showAccount: boolean;
  onPress: () => void;
}) {
  const { ref, mail, active, separated, unread, starred, showAccount, onPress } = props;
  const { demo } = useCopy();
  return (
    <div className="px-2 py-0.5">
      <button
        ref={ref}
        type="button"
        onClick={onPress}
        aria-current={active || undefined}
        className={`relative flex min-h-21 w-full items-start gap-3 rounded-[10px] px-2 py-2.5 text-left -outline-offset-2 transition-colors ${active ? "md:bg-accent/10 md:hover:bg-accent/14" : "hover:bg-ink/5"}`}
      >
        <span aria-hidden="true" className="relative flex-none">
          <Avatar name={mail.from} className="size-8 rounded-lg text-xs" />
          {unread && (
            <span className="absolute -top-0.5 -left-0.5 size-2 rounded-full border-[1.5px] border-card bg-accent" />
          )}
        </span>
        <span className="flex min-w-0 flex-1 flex-col gap-0.5">
          <span className="flex items-baseline gap-2">
            <span className={`flex-1 truncate ${unread ? "font-semibold" : "font-medium"}`}>
              {mail.from}
            </span>
            <span className="flex-none text-xs text-muted tabular-nums">{mail.time}</span>
          </span>
          <span className="flex items-center gap-1">
            <span className={`flex-1 truncate ${unread ? "font-medium" : ""}`}>{mail.subject}</span>
            {unread && <AppIcon name="reply" size={14} className="text-glyph" />}
            {mail.attachment && <AppIcon name="paperclip" size={14} className="text-muted" />}
            {starred && <AppIcon name="starFilled" size={14} className="text-star" />}
            {unread && <span className="sr-only">{demo.filters.unread}</span>}
            {starred && <span className="sr-only">{demo.filters.starred}</span>}
          </span>
          <span className="flex items-center gap-2 text-xs text-muted">
            <span className="flex-1 truncate">{mail.body.join(" ")}</span>
            {showAccount && (
              <span className="max-w-24 flex-none truncate font-medium">
                {demo.accounts.find(({ id }) => id === mail.account)?.name}
              </span>
            )}
          </span>
        </span>
        {separated && (
          <span aria-hidden="true" className="absolute right-2 bottom-0 left-13 h-px bg-line" />
        )}
      </button>
    </div>
  );
}

function Message({ mail }: { mail: DemoMail }) {
  const { demo } = useCopy();
  return (
    <article className="swap-in flex min-h-0 flex-1 flex-col gap-4 overflow-y-auto px-4 pt-4 pb-4">
      <div className="flex flex-col gap-3">
        <p className="text-xl font-semibold">{mail.subject}</p>
        <div className="flex items-center gap-3">
          <Avatar name={mail.from} className="size-9 rounded-[9px] text-sm" />
          <div className="flex min-w-0 flex-1 flex-wrap items-center gap-x-2 gap-y-0.5">
            <div className="min-w-0 grow">
              <p className="truncate font-semibold">{mail.from}</p>
              <p className="truncate text-xs text-muted">{mail.address}</p>
            </div>
            <p className="text-xs text-muted tabular-nums">{mail.date}</p>
          </div>
        </div>
        <div className="flex items-center gap-3">
          <span className="min-w-9 text-xs text-muted">{demo.to}</span>
          <span>{demo.recipient}</span>
        </div>
        {mail.code && <VerificationCode code={mail.code} />}
      </div>
      <div className="h-px flex-none bg-line" />
      {mail.attachment && (
        <div className="flex flex-col gap-2">
          <p className="flex items-center gap-1.5 text-xs font-medium text-muted tabular-nums">
            <AppIcon name="paperclip" size={14} />
            {demo.attachment(mail.attachment.size)}
          </p>
          <div className="flex w-62 max-w-full items-center gap-2 rounded-[10px] border border-line px-3 py-2 text-glyph">
            <AppIcon name={mail.attachment.icon} size={18} />
            <div className="min-w-0 flex-1">
              <p className="truncate font-medium text-ink">{mail.attachment.name}</p>
              <p className="text-xs text-muted tabular-nums">{mail.attachment.size}</p>
            </div>
            <AppIcon name="download" />
          </div>
        </div>
      )}
      <div className="max-w-185 space-y-3 leading-[1.6] max-md:text-base">
        {mail.body.map((line) => (
          <p key={line}>{line}</p>
        ))}
      </div>
    </article>
  );
}

function VerificationCode({ code }: { code: string }) {
  const [copied, setCopied] = useState(false);
  const { demo } = useCopy();
  return (
    <div className="flex items-center gap-2 self-end rounded-[10px] bg-tile px-2 py-1">
      <span className="text-xs font-medium text-muted">{demo.code}</span>
      <span className="font-mono text-xl font-semibold">{code}</span>
      <button
        type="button"
        onClick={() => {
          void navigator.clipboard.writeText(code).then(() => setCopied(true));
        }}
        aria-label={demo.copyCode}
        title={demo.copyCode}
        className="press grid size-7 place-items-center rounded-[10px] text-glyph hover:bg-sunken"
      >
        <AppIcon name={copied ? "check" : "copy"} />
      </button>
      <span aria-live="polite" className="sr-only">
        {copied && demo.copied}
      </span>
    </div>
  );
}

function Avatar({ name, className }: { name: string; className: string }) {
  return (
    <span
      aria-hidden="true"
      className={`app-avatar grid flex-none place-items-center font-semibold ${className}`}
      style={{ backgroundColor: avatarColor(name) }}
    >
      {initials(name)}
    </span>
  );
}

function PlaceButton(props: {
  icon: AppIconName;
  name: string;
  active: boolean;
  unread: number;
  onPress: () => void;
}) {
  const { icon, name, active, unread, onPress } = props;
  const { demo } = useCopy();
  return (
    <button
      type="button"
      onClick={onPress}
      aria-current={active || undefined}
      className={`flex h-7 w-full items-center gap-2.5 rounded-[10px] px-2 text-left -outline-offset-2 transition-colors ${active ? "bg-ink/6" : "text-sidebar-ink hover:bg-ink/4"}`}
    >
      <AppIcon name={icon} className={active ? "" : "text-muted"} />
      <span className="flex-1 truncate">{name}</span>
      {unread > 0 && (
        <span className="grid h-4.5 min-w-4.5 place-items-center rounded-full bg-ink/6 px-1.5 text-xs font-medium text-glyph tabular-nums">
          {unread}
          <span className="sr-only"> {demo.unreadSuffix}</span>
        </span>
      )}
    </button>
  );
}

function RailAccount(props: {
  label: string;
  active: boolean;
  unread: number;
  onPress: () => void;
  children: React.ReactNode;
}) {
  const { label, active, unread, onPress, children } = props;
  const { demo } = useCopy();
  return (
    <button
      type="button"
      onClick={onPress}
      aria-label={unread > 0 ? demo.accountUnread(label, unread) : label}
      aria-pressed={active}
      title={label}
      className={`press relative grid size-9 flex-none place-items-center rounded-[10px] -outline-offset-2 ${active ? "bg-accent/12" : "hover:bg-ink/4"}`}
    >
      <span
        className={`grid size-6.5 place-items-center rounded-lg border bg-card shadow-xs ${active ? "border-accent/50" : "border-line"}`}
      >
        {children}
      </span>
      {unread > 0 && (
        <span className="absolute top-px right-0 grid h-3.5 min-w-3.5 place-items-center rounded-full border-[1.5px] border-sidebar bg-accent px-[3px] text-[9px] leading-[11px] font-semibold text-on-accent tabular-nums">
          {unread}
        </span>
      )}
    </button>
  );
}

function RailGlyph({ name, active = false }: { name: AppIconName; active?: boolean }) {
  return (
    <span
      aria-hidden="true"
      className={`grid size-9 flex-none place-items-center rounded-[10px] ${active ? "bg-accent/12 text-accent" : "text-muted"}`}
    >
      <AppIcon name={name} size={18} />
    </span>
  );
}

function RailDivider() {
  return <span aria-hidden="true" className="my-1 h-px w-6 flex-none bg-line" />;
}

function StillGlyph({ name, className = "" }: { name: AppIconName; className?: string }) {
  return (
    <span aria-hidden="true" className={`grid size-6.5 place-items-center ${className}`}>
      <AppIcon name={name} size={14} />
    </span>
  );
}

function StillTool({ name }: { name: AppIconName }) {
  return (
    <span aria-hidden="true" className="grid size-6 place-items-center max-md:size-9">
      <AppIcon name={name} />
    </span>
  );
}

function ToolGroup({ children }: { children: React.ReactNode }) {
  return <div className="flex items-center gap-0.5 p-0.5">{children}</div>;
}

function ToolButton(props: {
  ref?: Ref<HTMLButtonElement>;
  icon: AppIconName;
  label: string;
  className?: string;
  disabled?: boolean;
  onPress: () => void;
}) {
  const { ref, icon, label, className = "", disabled, onPress } = props;
  return (
    <button
      ref={ref}
      type="button"
      onClick={onPress}
      disabled={disabled}
      aria-label={label}
      title={label}
      className={`press grid size-6 place-items-center rounded-lg enabled:hover:bg-sunken disabled:opacity-50 max-md:size-9 ${className}`}
    >
      <AppIcon name={icon} />
    </button>
  );
}
