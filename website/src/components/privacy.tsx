import { useEffect, useRef, useState } from "react";
import { useCopy } from "~/lib/copy";
import { ButtonLink } from "./button-link";
import { MorphCanvas, MotionToggle } from "./particle-canvas";
import { SectionHead } from "./section-head";

/** One for each of the security points, in their order. */
const shapes = ["lock", "shield", "envelope"] as const;

/** Particles that regroup into the point being read. */
export function Privacy() {
  const { security, nav } = useCopy();
  const steps = useRef<HTMLOListElement>(null);
  const [active, setActive] = useState(0);

  useEffect(() => {
    // Only a band across the middle of the screen counts, so one step is active at a time.
    const observer = new IntersectionObserver(
      (entries) => {
        for (const entry of entries) {
          if (entry.isIntersecting) setActive(Number((entry.target as HTMLElement).dataset.step));
        }
      },
      { rootMargin: "-50% 0px -49% 0px" },
    );
    for (const step of steps.current?.children ?? []) observer.observe(step);
    return () => observer.disconnect();
  }, []);

  return (
    <section
      id="privacy"
      data-chapter="privacy"
      aria-labelledby="privacy-title"
      className="night surface-night relative border-t border-line bg-paper text-ink"
    >
      {/* A grid only on wide screens: inside a grid row of its own the canvas could not stick. */}
      <div className="shell lg:grid lg:grid-cols-2 lg:items-start lg:gap-16">
        <div className="relative pb-16 lg:pb-0">
          <div className="pt-20 lg:pt-28">
            <SectionHead index="02" id="privacy-title" title={security.title} />
          </div>
          <ol ref={steps}>
            {security.points.map(({ title, text }, index) => (
              <li
                key={title}
                data-step={index}
                data-active={index === active || undefined}
                className="step flex min-h-[48svh] flex-col justify-center lg:min-h-[70svh]"
              >
                <p className="flex items-center gap-3 font-mono text-xs tracking-[0.16em] uppercase">
                  <span
                    className={`tabular-nums ${index === active ? "text-accent" : "text-muted"}`}
                  >
                    {String(index + 1).padStart(2, "0")}
                  </span>
                  <span aria-hidden="true" className="h-px w-6 bg-line" />
                </p>
                <h3 className="mt-3 text-2xl leading-snug md:text-3xl">{title}</h3>
                <p className="mt-4 max-w-md text-lg text-muted">{text}</p>
              </li>
            ))}
          </ol>
          <div className="pb-8 lg:pb-24">
            <p className="max-w-md text-muted">{security.google}</p>
            <div className="mt-6 flex flex-wrap gap-3">
              <ButtonLink to="/security" look="quiet">
                {security.more}
              </ButtonLink>
              <ButtonLink to="/privacy" look="quiet">
                {nav.policy}
              </ButtonLink>
            </div>
          </div>
        </div>
        <div className="sticky top-16 z-10 h-[36svh] lg:top-28 lg:order-2 lg:h-[calc(100svh-8rem)]">
          <div className="relative h-full overflow-hidden rounded-3xl border border-line bg-card">
            <MorphCanvas shape={shapes[active] ?? shapes[0]} />
            <MotionToggle className="absolute right-4 bottom-4" />
          </div>
        </div>
      </div>
    </section>
  );
}
