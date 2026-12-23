import { platformLine } from "~/content/site";
import { useCopy } from "~/lib/copy";
import { ButtonLink } from "./button-link";
import { MailDemo } from "./mail-demo";
import { MotionToggle, StreamCanvas } from "./particle-canvas";

/** Where each mailbox sits beside the headline on wide screens. */
const sources = [
  { icon: "qq", place: "lg:left-[4%] lg:top-[5.5rem]" },
  { icon: "netease", place: "lg:left-[13%] lg:top-[13.5rem]" },
  { icon: "aliyun", place: "lg:left-[3%] lg:top-[21rem]" },
  { icon: "outlook", place: "lg:right-[4%] lg:top-[5.5rem]" },
  { icon: "gmail", place: "lg:right-[13%] lg:top-[13.5rem]" },
  { icon: "icloud", place: "lg:right-[3%] lg:top-[21rem]" },
] as const;

export function Hero() {
  const { home } = useCopy();
  return (
    <section className="relative isolate overflow-hidden pb-20 md:pb-28">
      <StreamCanvas />
      <div className="shell relative pt-16 text-center md:pt-24">
        <h1 className="text-display">
          {home.headline[0]}
          <br />
          {home.headline[1]}
        </h1>
        <p className="mx-auto mt-6 max-w-xl text-lg text-muted md:text-xl md:leading-8">
          {home.lead}
        </p>
        <div className="mt-9 flex flex-wrap justify-center gap-3">
          <ButtonLink to="/download">{home.get}</ButtonLink>
          <ButtonLink to="/features" look="quiet">
            {home.explore}
          </ButtonLink>
        </div>
        <p className="mt-5 text-sm text-muted">{platformLine}</p>

        <ul
          aria-label={home.mailboxes}
          className="mt-12 flex justify-center gap-3 sm:gap-5 lg:mt-0 lg:block"
        >
          {sources.map(({ icon, place }) => (
            <li
              key={icon}
              data-stream-source=""
              className={`grid size-11 place-items-center rounded-xl border border-line bg-card shadow-sm sm:size-13 lg:absolute lg:size-15 lg:rounded-2xl ${place}`}
            >
              <img
                src={`/providers/${icon}.svg`}
                alt={home.sources[icon]}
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
        <div data-stream-target="" className="window-rise">
          <MailDemo />
        </div>
        <div className="mt-5 flex flex-wrap items-center justify-between gap-3">
          <p className="text-sm text-muted">{home.demoNote}</p>
          <MotionToggle />
        </div>
      </div>
    </section>
  );
}
