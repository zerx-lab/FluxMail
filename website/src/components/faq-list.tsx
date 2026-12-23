import type { Question } from "~/content/faq";

export function FaqList({ items }: { items: readonly Question[] }) {
  return (
    <div className="divide-y divide-line border-y border-line">
      {items.map(({ question, answer }) => (
        <details key={question} className="faq">
          <summary className="flex cursor-pointer items-center gap-4 py-5 text-lg font-medium">
            {question}
          </summary>
          <p className="max-w-3xl pb-6 pl-6.5 text-muted">{answer}</p>
        </details>
      ))}
    </div>
  );
}
