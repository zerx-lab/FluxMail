import { useState } from "react";
import { type AccountId, demoAccounts, type DemoMail, demoMails } from "~/content/demo";

type Outcome = "later" | "archived";
const outcomeText: Record<Outcome, string> = {
  later: "明天上午会再提醒你",
  archived: "已归档",
};

const accountIcon = (id: AccountId) =>
  `/providers/${demoAccounts.find((account) => account.id === id)?.icon}.svg`;

/** A working miniature of the app's main window, filled with made-up mail. */
export function MailDemo() {
  const [account, setAccount] = useState<AccountId>();
  const [selected, setSelected] = useState("expense");
  const [reading, setReading] = useState(false);
  const [read, setRead] = useState<ReadonlySet<string>>(new Set(["expense"]));
  const [handled, setHandled] = useState<Readonly<Record<string, Outcome>>>({});
  const [last, setLast] = useState<{ id: string; outcome: Outcome }>();

  const listed = (mail: DemoMail) => !handled[mail.id] && (!account || mail.account === account);
  const visible = demoMails.filter(listed);
  const current = visible.find((mail) => mail.id === selected) ?? visible[0];

  function open(id: string) {
    setSelected(id);
    setReading(true);
    setRead((before) => new Set(before).add(id));
  }

  function finish(outcome: Outcome) {
    if (!current) return;
    const index = visible.indexOf(current);
    const next = visible[index + 1] ?? visible[index - 1];
    setHandled({ ...handled, [current.id]: outcome });
    setLast({ id: current.id, outcome });
    if (next) setSelected(next.id);
    setReading(false);
  }

  function undo() {
    if (!last) return;
    const { [last.id]: _, ...rest } = handled;
    setHandled(rest);
    setSelected(last.id);
    setLast(undefined);
  }

  return (
    <section
      aria-label="FluxMail 界面演示，内容为示例"
      data-nosnippet=""
      className="relative grid h-[34rem] grid-cols-[3.5rem_1fr] grid-rows-[2.75rem_1fr] overflow-hidden rounded-2xl border border-line bg-card text-left text-sm leading-normal shadow-window md:grid-cols-[3.5rem_20rem_1fr]"
    >
      <div className="col-span-full flex items-center gap-2 border-b border-line bg-paper px-4">
        <span aria-hidden="true" className="flex gap-2">
          {["#ff5f57", "#febc2e", "#28c840"].map((color) => (
            <span key={color} className="size-3 rounded-full" style={{ background: color }} />
          ))}
        </span>
        <p className="mx-auto pr-13 font-medium">
          {account ? demoAccounts.find(({ id }) => id === account)?.name : "全部邮箱"}
        </p>
      </div>

      <fieldset
        aria-label="切换邮箱"
        className="flex flex-col items-center gap-2 border-r border-line bg-paper pt-3"
      >
        <AccountButton label="全部邮箱" active={!account} onPress={() => setAccount(undefined)}>
          <svg width="20" height="20" viewBox="0 0 20 20" fill="none" aria-hidden="true">
            <path
              d="M3 11.5 5 4h10l2 7.5V16H3zM3 11.5h4l1 2h4l1-2h4"
              stroke="currentColor"
              strokeWidth="1.5"
              strokeLinejoin="round"
            />
          </svg>
        </AccountButton>
        {demoAccounts.map(({ id, name }) => (
          <AccountButton
            key={id}
            label={name}
            active={account === id}
            onPress={() => {
              setAccount(id);
              setReading(false);
            }}
          >
            <img
              src={accountIcon(id)}
              alt=""
              width={20}
              height={20}
              fetchPriority="low"
              className="size-5"
            />
          </AccountButton>
        ))}
      </fieldset>

      <div
        className={`min-h-0 overflow-y-auto border-r border-line ${reading ? "max-md:hidden" : ""}`}
      >
        <ul>
          {demoMails.map((mail) => (
            <li
              key={mail.id}
              className="fold"
              data-gone={!listed(mail) || undefined}
              inert={!listed(mail)}
            >
              <div>
                <button
                  type="button"
                  onClick={() => open(mail.id)}
                  aria-current={mail === current || undefined}
                  className={`flex w-full gap-3 border-b border-line px-4 py-3 text-left -outline-offset-2 transition-colors ${mail === current ? "md:bg-wash" : "hover:bg-sunken"}`}
                >
                  <span
                    aria-hidden="true"
                    className="grid size-9 flex-none place-items-center rounded-lg font-medium text-[#2d3046]"
                    style={{ background: mail.tint }}
                  >
                    {mail.from.split(" ").at(-1)?.[0]}
                  </span>
                  <span className="min-w-0 flex-1">
                    <span className="flex items-baseline gap-2">
                      <span className="truncate font-medium">{mail.from}</span>
                      <span className="ml-auto flex-none text-xs text-muted">{mail.time}</span>
                    </span>
                    <span className="mt-0.5 flex items-center gap-2">
                      <span className="truncate">{mail.subject}</span>
                      {mail.unread && !read.has(mail.id) && (
                        <span className="ml-auto size-2 flex-none rounded-full bg-accent">
                          <span className="sr-only">未读</span>
                        </span>
                      )}
                    </span>
                    <span className="mt-0.5 block truncate text-xs text-muted">
                      {mail.body.find((line) => !line.endsWith("："))}
                    </span>
                  </span>
                </button>
              </div>
            </li>
          ))}
        </ul>
        {visible.length === 0 && (
          <div className="swap-in px-6 py-16 text-center">
            <p className="text-base font-medium">都处理完了</p>
            <button
              type="button"
              onClick={() => {
                setHandled({});
                setLast(undefined);
              }}
              className="press mt-3 rounded-lg px-3 py-1.5 text-accent hover:bg-wash"
            >
              再来一遍
            </button>
          </div>
        )}
      </div>

      <div className={`min-h-0 flex-col ${reading ? "flex" : "hidden md:flex"}`}>
        {current && (
          <>
            <div className="flex items-center gap-1 border-b border-line px-3 py-2">
              <button
                type="button"
                onClick={() => setReading(false)}
                className="press mr-auto rounded-lg px-3 py-1.5 text-muted hover:bg-sunken md:hidden"
              >
                返回
              </button>
              <ToolButton onPress={() => finish("later")}>稍后处理</ToolButton>
              <ToolButton onPress={() => finish("archived")}>归档</ToolButton>
            </div>
            <article key={current.id} className="swap-in flex-1 overflow-y-auto px-6 py-5 md:px-8">
              <p className="text-xl font-semibold">{current.subject}</p>
              <p className="mt-2 flex items-center gap-2 text-muted">
                <img
                  src={accountIcon(current.account)}
                  fetchPriority="low"
                  alt=""
                  width={16}
                  height={16}
                  className="size-4"
                />
                {current.from}，{current.time}
              </p>
              {current.code && <CopyCode code={current.code} />}
              <div className="mt-5 space-y-3 text-[0.9375rem] leading-7">
                {current.body.map((line) => (
                  <p key={line}>{line}</p>
                ))}
              </div>
              {current.attachment && (
                <p className="mt-6 inline-flex items-center gap-3 rounded-xl border border-line px-4 py-3">
                  <svg width="18" height="20" viewBox="0 0 18 20" fill="none" aria-hidden="true">
                    <path
                      d="M2 1.5h9l5 5v12H2zM11 1.5v5h5"
                      stroke="currentColor"
                      strokeWidth="1.4"
                      strokeLinejoin="round"
                    />
                  </svg>
                  {current.attachment.name}
                  <span className="text-xs text-muted">{current.attachment.size}</span>
                </p>
              )}
            </article>
          </>
        )}
      </div>

      <output className="absolute inset-x-0 bottom-4 flex justify-center px-4">
        {last && (
          <p
            key={last.id}
            className="swap-in flex items-center gap-3 rounded-xl bg-ink py-2 pr-2 pl-4 text-paper shadow-window"
          >
            {outcomeText[last.outcome]}
            <button
              type="button"
              onClick={undo}
              className="press rounded-lg px-3 py-1.5 font-medium underline underline-offset-4"
            >
              撤销
            </button>
          </p>
        )}
      </output>
    </section>
  );
}

function AccountButton(props: {
  label: string;
  active: boolean;
  onPress: () => void;
  children: React.ReactNode;
}) {
  return (
    <button
      type="button"
      onClick={props.onPress}
      aria-label={props.label}
      aria-pressed={props.active}
      title={props.label}
      className={`press grid size-10 place-items-center rounded-xl ${props.active ? "bg-card text-accent shadow-sm ring-1 ring-line" : "text-muted hover:bg-sunken"}`}
    >
      {props.children}
    </button>
  );
}

function ToolButton({ onPress, children }: { onPress: () => void; children: string }) {
  return (
    <button
      type="button"
      onClick={onPress}
      className="press rounded-lg px-3 py-1.5 text-muted hover:bg-sunken hover:text-ink"
    >
      {children}
    </button>
  );
}

function CopyCode({ code }: { code: string }) {
  const [copied, setCopied] = useState(false);
  return (
    <button
      type="button"
      onClick={() => {
        void navigator.clipboard.writeText(code.replace(" ", "")).then(() => setCopied(true));
      }}
      className="press mt-5 flex items-center gap-4 rounded-xl bg-wash px-5 py-3 text-ink"
    >
      <span className="text-2xl font-semibold tracking-wider tabular-nums">{code}</span>
      <span className="text-accent" aria-live="polite">
        {copied ? "已复制" : "复制验证码"}
      </span>
    </button>
  );
}
