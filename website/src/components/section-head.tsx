import type { ReactNode } from "react";

/** Chapter heading: a numbered sign, the title and an oversized chapter numeral. */
export function SectionHead({
  index,
  id,
  title,
  lead,
  action,
}: {
  index?: string;
  id: string;
  title: string;
  lead?: string;
  action?: ReactNode;
}) {
  return (
    <header className="reveal flex items-end justify-between gap-6 border-b border-line pb-7 md:pb-9">
      <div className="min-w-0">
        {index && (
          <p className="flex items-center gap-3 font-mono text-xs tracking-[0.18em] text-muted uppercase">
            <span className="text-accent tabular-nums">{index}</span>
            <span aria-hidden="true" className="h-px w-8 bg-line" />
          </p>
        )}
        <h2 id={id} className={`max-w-3xl text-title ${index ? "mt-5" : ""}`}>
          {title}
        </h2>
        {lead && <p className="mt-5 max-w-2xl text-lg text-muted">{lead}</p>}
        {action && <div className="mt-6">{action}</div>}
      </div>
      {index && (
        <span
          aria-hidden="true"
          className="hidden flex-none font-mono text-[clamp(3.5rem,7vw,6.5rem)] leading-[0.75] font-semibold tracking-[-0.06em] text-ink/7 select-none sm:block"
        >
          {index}
        </span>
      )}
    </header>
  );
}
