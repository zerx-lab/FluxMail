import { ButtonLink } from "./button-link";
import { MailDemo } from "./mail-demo";
import { MotionToggle, StreamCanvas } from "./particle-canvas";

/** Where each mailbox sits beside the headline on wide screens. */
const sources = [
  { icon: "qq", name: "QQ 邮箱", place: "lg:left-[4%] lg:top-[5.5rem]" },
  { icon: "netease", name: "网易邮箱", place: "lg:left-[13%] lg:top-[13.5rem]" },
  { icon: "aliyun", name: "阿里邮箱", place: "lg:left-[3%] lg:top-[21rem]" },
  { icon: "outlook", name: "Outlook", place: "lg:right-[4%] lg:top-[5.5rem]" },
  { icon: "gmail", name: "Gmail", place: "lg:right-[13%] lg:top-[13.5rem]" },
  { icon: "icloud", name: "iCloud 邮件", place: "lg:right-[3%] lg:top-[21rem]" },
];

export function Hero() {
  return (
    <section className="relative isolate overflow-hidden pb-20 md:pb-28">
      <StreamCanvas />
      <div className="shell relative pt-16 text-center md:pt-24">
        <h1 className="text-display">
          所有邮箱，
          <br />
          一处处理。
        </h1>
        <p className="mx-auto mt-6 max-w-xl text-lg text-muted md:text-xl md:leading-8">
          QQ、163、Outlook 和公司邮箱，放在一个窗口里收发。
          <br className="max-sm:hidden" />
          不用来回切换，也不会漏掉要紧的信。
        </p>
        <div className="mt-9 flex flex-wrap justify-center gap-3">
          <ButtonLink to="/download">获取 FluxMail</ButtonLink>
          <ButtonLink to="/features" look="quiet">
            看看能做什么
          </ButtonLink>
        </div>
        <p className="mt-5 text-sm text-muted">macOS、Windows、Linux、Android 和 iOS</p>

        <ul
          aria-label="支持的邮箱"
          className="mt-12 flex justify-center gap-3 sm:gap-5 lg:mt-0 lg:block"
        >
          {sources.map(({ icon, name, place }) => (
            <li
              key={icon}
              data-stream-source=""
              className={`grid size-11 place-items-center rounded-xl border border-line bg-card shadow-sm sm:size-13 lg:absolute lg:size-15 lg:rounded-2xl ${place}`}
            >
              <img
                src={`/providers/${icon}.svg`}
                alt={name}
                width={28}
                height={28}
                fetchPriority="low"
                className="size-6 lg:size-7"
              />
            </li>
          ))}
        </ul>
      </div>
      <div className="shell relative mt-20 lg:mt-24">
        <div data-stream-target="" className="window-rise mx-auto max-w-5xl">
          <MailDemo />
        </div>
        <div className="mx-auto mt-5 flex max-w-5xl flex-wrap items-center justify-between gap-3">
          <p className="text-sm text-muted">这是可以操作的演示，邮件内容是虚构的。</p>
          <MotionToggle />
        </div>
      </div>
    </section>
  );
}
