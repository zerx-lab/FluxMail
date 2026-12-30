import type { Copy } from "~/content/copy";

export function FaqList({ items }: { items: Copy["help"]["faq"] }) {
  return (
    <div className="divide-y divide-line border-y border-line">
      {items.map(({ question, answer }, index) => (
        <details key={question} className="faq group">
          <summary className="flex cursor-pointer items-center gap-4 py-5 text-lg font-medium transition-colors hover:text-accent">
            <span className="w-5 font-mono text-[0.6875rem] tracking-[0.1em] text-muted tabular-nums">
              {String(index + 1).padStart(2, "0")}
            </span>
            {question}
          </summary>
          <p className="max-w-3xl pb-6 pr-4 pl-[3.8rem] text-muted">{answer}</p>
        </details>
      ))}
    </div>
  );
}
