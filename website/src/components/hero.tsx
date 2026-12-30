import { platformLine } from "~/content/site";
import { useCopy } from "~/lib/copy";
import { ButtonLink } from "./button-link";
import { MailDemo } from "./mail-demo";
import { MotionToggle, StreamCanvas } from "./particle-canvas";

const sources = ["qq", "netease", "aliyun", "outlook", "gmail", "icloud"] as const;

export function Hero() {
  const { home } = useCopy();
  return (
    <section className="surface-grid relative isolate overflow-hidden border-b border-line">
      <StreamCanvas />
      <div className="shell relative grid items-center gap-14 pt-12 pb-16 md:pt-16 md:pb-20 xl:grid-cols-[minmax(0,4fr)_minmax(0,9fr)] xl:gap-12">
        <div className="relative z-10 min-w-0">
          <p className="hero-rise inline-flex items-center gap-2 rounded-full border border-line bg-card/75 px-3 py-1 font-mono text-[0.6875rem] tracking-[0.14em] text-muted uppercase backdrop-blur">
            <span aria-hidden="true" className="size-1.5 rounded-full bg-accent" />
            {home.badge}
          </p>
          <p className="hero-rise mt-5 flex items-center gap-2.5 font-mono text-xs tracking-[0.18em] text-muted uppercase [animation-delay:40ms]">
            {home.eyebrow}
          </p>
          <h1 className="hero-rise text-hero mt-5 [animation-delay:80ms]">
            {home.headline[0]}
            <br />
            <span className="text-accent">{home.headline[1]}</span>
          </h1>
          <p className="hero-rise mt-6 max-w-lg text-lg leading-8 text-muted [animation-delay:140ms] md:text-xl">
            {home.lead}
          </p>
          <div className="hero-rise mt-8 flex flex-wrap gap-3 [animation-delay:190ms]">
            <ButtonLink to="/download">{home.get}</ButtonLink>
            <ButtonLink to="/features" look="quiet">
              {home.explore}
            </ButtonLink>
          </div>
          <dl className="hero-rise mt-7 grid max-w-md grid-cols-[1.45fr_1fr] gap-px overflow-hidden rounded-2xl border border-line bg-line [animation-delay:230ms]">
            <div className="bg-card/85 px-4 py-3 backdrop-blur-sm">
              <dt className="font-mono text-[0.625rem] tracking-[0.14em] text-muted uppercase">
                {home.facts.desktop}
              </dt>
              <dd className="mt-1 text-[0.8125rem] font-medium whitespace-nowrap">{platformLine}</dd>
            </div>
            <div className="bg-card/85 px-4 py-3 backdrop-blur-sm">
              <dt className="font-mono text-[0.625rem] tracking-[0.14em] text-muted uppercase">
                {home.facts.mobile}
              </dt>
              <dd className="mt-1 text-[0.8125rem] font-medium text-muted">{home.facts.mobileValue}</dd>
            </div>
          </dl>
          <div className="hero-rise mt-7 [animation-delay:270ms]">
            <p className="font-mono text-[0.625rem] tracking-[0.14em] text-muted uppercase">
              {home.mailboxes}
            </p>
            <ul aria-label={home.mailboxes} className="mt-2.5 flex flex-wrap gap-2">
              {sources.map((icon) => (
                <li
                  key={icon}
                  className="grid size-10 place-items-center rounded-xl border border-line bg-card shadow-[inset_0_1px_0_var(--key-top),0_1px_2px_#1018280a]"
                >
                  <img
                    src={`/providers/${icon}.svg`}
                    alt={home.sources[icon]}
                    width={22}
                    height={22}
                    fetchPriority="low"
                    className="size-5.5"
                  />
                </li>
              ))}
            </ul>
          </div>
        </div>

        <div className="relative min-w-0">
          <div className="stage-frame relative rounded-[1.6rem] border border-line bg-card/70 p-1.5 shadow-window backdrop-blur-sm">
            <div data-stream-target className="window-rise">
              <MailDemo />
            </div>
          </div>
          <div className="mt-5 flex flex-wrap items-center justify-between gap-3">
            <p className="flex items-center gap-2 text-sm text-muted">
              <span aria-hidden="true" className="size-1.5 rounded-full bg-accent" />
              {home.demoNote}
            </p>
            <MotionToggle />
          </div>
        </div>
      </div>
    </section>
  );
}
