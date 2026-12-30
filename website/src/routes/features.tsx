import { createFileRoute } from "@tanstack/react-router";
import { Closing } from "~/components/closing";
import { PageTitle } from "~/components/page-title";
import { copyFor, useCopy } from "~/lib/copy";
import { pageHead } from "~/lib/head";

export const Route = createFileRoute("/features")({
  head: ({ match: { context } }) => {
    const { features } = copyFor(context.locale);
    return pageHead({
      locale: context.locale,
      meta: features.meta,
      path: "/features",
      trail: [{ name: features.title, path: "/features" }],
    });
  },
  component: Features,
});

function Features() {
  const { features, nav } = useCopy();
  return (
    <>
      <PageTitle kicker={nav.features} title={features.title} lead={features.lead} />
      {features.groups.map(({ id, title, lead, items }, groupIndex) => (
        <section key={id} id={id} aria-labelledby={`${id}-title`} className="border-t border-line">
          <div className="shell grid gap-10 py-16 md:py-24 lg:grid-cols-[1fr_2fr]">
            <div className="lg:sticky lg:top-28 lg:self-start">
              <p className="reveal flex items-center gap-3 font-mono text-xs tracking-[0.18em] text-muted uppercase">
                <span className="text-accent tabular-nums">
                  {String(groupIndex + 1).padStart(2, "0")}
                </span>
                <span aria-hidden="true" className="h-px w-8 bg-line" />
              </p>
              <h2 id={`${id}-title`} className="mt-5 text-title">
                {title}
              </h2>
              <p className="mt-3 max-w-xs text-lg text-muted">{lead}</p>
            </div>
            <dl className="grid gap-x-12 gap-y-10 sm:grid-cols-2">
              {items.map((item) => (
                <div key={item.title} className="reveal">
                  <dt className="text-xl font-semibold">{item.title}</dt>
                  <dd className="mt-2 text-muted">{item.text}</dd>
                </div>
              ))}
            </dl>
          </div>
        </section>
      ))}
      <Closing />
    </>
  );
}
