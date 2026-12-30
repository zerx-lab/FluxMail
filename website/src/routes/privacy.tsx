import { createFileRoute } from "@tanstack/react-router";
import { PageTitle } from "~/components/page-title";
import { copyFor, useCopy } from "~/lib/copy";
import { pageHead } from "~/lib/head";

const contactAddress = "clown166997982@gmail.com";
const googlePolicy = "https://developers.google.com/terms/api-services-user-data-policy";
const linkClass = "underline underline-offset-4 hover:text-ink";

export const Route = createFileRoute("/privacy")({
  head: ({ match: { context } }) => {
    const { policy } = copyFor(context.locale);
    return pageHead({
      locale: context.locale,
      meta: policy.meta,
      path: "/privacy",
      trail: [{ name: policy.title, path: "/privacy" }],
    });
  },
  component: PrivacyPolicy,
});

function PrivacyPolicy() {
  const { policy } = useCopy();
  const { sections, google, contact } = policy;
  return (
    <>
      <PageTitle kicker={policy.updated} title={policy.title} lead={policy.lead} />
      <div className="shell divide-y divide-line border-t border-line">
        {sections.map(({ id, title, items }) => (
          <section
            key={id}
            aria-labelledby={id}
            className="grid gap-4 py-10 md:py-12 lg:grid-cols-[1fr_2fr] lg:gap-16"
          >
            <h2 id={id} className="text-2xl leading-snug">
              {title}
            </h2>
            <ul className="max-w-2xl list-disc space-y-3 pl-5 text-muted">
              {items.map((item) => (
                <li key={item}>{item}</li>
              ))}
            </ul>
          </section>
        ))}
        <section
          aria-labelledby="google"
          className="grid gap-4 py-10 md:py-12 lg:grid-cols-[1fr_2fr] lg:gap-16"
        >
          <h2 id="google" className="text-2xl leading-snug">
            {google.title}
          </h2>
          <div className="max-w-2xl space-y-3 text-muted">
            <p>{google.text}</p>
            <a href={googlePolicy} className={linkClass}>
              {google.link}
            </a>
          </div>
        </section>
        <section
          aria-labelledby="contact"
          className="grid gap-4 py-10 md:py-12 lg:grid-cols-[1fr_2fr] lg:gap-16"
        >
          <h2 id="contact" className="text-2xl leading-snug">
            {contact.title}
          </h2>
          <p className="max-w-2xl text-muted">
            {contact.text}{" "}
            <a href={`mailto:${contactAddress}`} className={linkClass}>
              {contactAddress}
            </a>
          </p>
        </section>
      </div>
    </>
  );
}
