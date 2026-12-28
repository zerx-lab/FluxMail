import { createFileRoute } from "@tanstack/react-router";
import { FaqList } from "~/components/faq-list";
import { PageTitle } from "~/components/page-title";
import { ProviderLinks } from "~/components/provider-links";
import { copyFor, useCopy } from "~/lib/copy";
import { pageHead } from "~/lib/head";

export const Route = createFileRoute("/help/")({
  head: ({ match: { context } }) => {
    const { help } = copyFor(context.locale);
    return pageHead({
      locale: context.locale,
      meta: help.meta,
      path: "/help",
      trail: [{ name: help.title, path: "/help" }],
      graph: [
        {
          "@type": "FAQPage",
          mainEntity: help.faq.map(({ question, answer }) => ({
            "@type": "Question",
            name: question,
            acceptedAnswer: { "@type": "Answer", text: answer },
          })),
        },
      ],
    });
  },
  component: Help,
});

function Help() {
  const { help, nav } = useCopy();
  return (
    <>
      <PageTitle kicker={nav.help} title={help.title} lead={help.lead} />
      <section aria-label={help.providers} className="shell">
        <ProviderLinks />
      </section>
      <section aria-labelledby="faq" className="shell py-24 md:py-32">
        <h2 id="faq" className="mb-10 text-title">
          {help.faqTitle}
        </h2>
        <FaqList items={help.faq} />
      </section>
    </>
  );
}
