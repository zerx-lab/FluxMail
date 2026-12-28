import { useEffect, useState } from "react";

export interface Chapter {
  id: string;
  index: string;
  label: string;
}

/** Sticky index of the home page chapters, lit by the one in the middle of the screen. */
export function ChapterStrip({ chapters, label }: { chapters: readonly Chapter[]; label: string }) {
  const [active, setActive] = useState(chapters[0]?.id ?? "");

  useEffect(() => {
    const sections = [...document.querySelectorAll<HTMLElement>("[data-chapter]")];
    if (!sections.length) return undefined;
    // Only a band across the middle counts, so one chapter is current at a time.
    const observer = new IntersectionObserver(
      (entries) => {
        for (const entry of entries) {
          if (entry.isIntersecting) setActive((entry.target as HTMLElement).dataset.chapter ?? "");
        }
      },
      { rootMargin: "-35% 0px -60% 0px" },
    );
    for (const section of sections) observer.observe(section);
    return () => observer.disconnect();
  }, []);

  const activeIndex = Math.max(
    1,
    chapters.findIndex(({ id }) => id === active) + 1,
  );

  return (
    <nav
      aria-label={label}
      className="sticky top-16 z-30 border-b border-line bg-paper/85 backdrop-blur-xl"
    >
      <div className="shell flex h-12 items-center gap-1 overflow-x-auto [scrollbar-width:none] [&::-webkit-scrollbar]:hidden">
        {chapters.map(({ id, index, label: name }) => {
          const current = active === id;
          return (
            <a
              key={id}
              href={`#${id}`}
              aria-current={current ? "location" : undefined}
              className={`press relative flex h-12 flex-none items-center gap-2 px-3 text-sm whitespace-nowrap ${
                current ? "text-ink" : "text-muted hover:text-ink"
              }`}
            >
              <span
                className={`font-mono text-[0.6875rem] tracking-[0.08em] tabular-nums ${
                  current ? "text-accent" : ""
                }`}
              >
                {index}
              </span>
              {name}
              {current && (
                <span
                  aria-hidden="true"
                  className="absolute inset-x-3 bottom-0 h-0.5 rounded-full bg-accent"
                />
              )}
            </a>
          );
        })}
        <span
          aria-hidden="true"
          className="ml-auto hidden flex-none pl-4 font-mono text-[0.6875rem] tracking-[0.14em] text-muted tabular-nums sm:block"
        >
          {String(activeIndex).padStart(2, "0")} / {String(chapters.length).padStart(2, "0")}
        </span>
      </div>
    </nav>
  );
}
