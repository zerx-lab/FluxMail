export function PageTitle({
  kicker,
  title,
  lead,
}: {
  kicker?: string;
  title: string;
  lead: string;
}) {
  return (
    <header className="surface-grid relative overflow-hidden border-b border-line">
      <div className="shell relative pt-14 pb-12 md:pt-24 md:pb-16">
        {kicker && (
          <p className="reveal flex items-center gap-3 font-mono text-xs tracking-[0.18em] text-muted uppercase">
            <span className="text-accent">FluxMail</span>
            <span aria-hidden="true" className="h-px w-8 bg-line" />
            {kicker}
          </p>
        )}
        <h1 className={`reveal max-w-4xl text-display ${kicker ? "mt-5" : ""}`}>{title}</h1>
        <p className="reveal mt-6 max-w-2xl text-lg text-muted md:text-xl md:leading-8">{lead}</p>
      </div>
    </header>
  );
}
