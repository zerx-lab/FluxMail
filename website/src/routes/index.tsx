import { createFileRoute } from "@tanstack/react-router";
import { ButtonLink } from "~/components/button-link";
import { Closing } from "~/components/closing";
import { Day } from "~/components/day";
import { FaqList } from "~/components/faq-list";
import { Hero } from "~/components/hero";
import { Privacy } from "~/components/privacy";
import { ProviderLinks } from "~/components/provider-links";
import { absolute, platforms, site } from "~/content/site";
import { copyFor, useCopy } from "~/lib/copy";
import { pageHead } from "~/lib/head";
import { languageTag, localizePath } from "~/lib/locale";

export const Route = createFileRoute("/")({
  head: ({ match: { context } }) => {
    const { meta } = copyFor(context.locale).home;
    const url = absolute(localizePath(context.locale, "/"));
    return pageHead({
      locale: context.locale,
      meta,
      path: "/",
      graph: [
        {
          "@type": "Organization",
          "@id": `${absolute("/")}#organization`,
          name: site.name,
          url: absolute("/"),
          logo: absolute("/icon-512.png"),
        },
        {
          "@type": "WebSite",
          name: site.name,
          url,
          inLanguage: languageTag[context.locale],
          publisher: { "@id": `${absolute("/")}#organization` },
        },
        {
          "@type": "SoftwareApplication",
          name: site.name,
          description: meta.description,
          url,
          image: absolute("/icon-512.png"),
          applicationCategory: "CommunicationApplication",
          operatingSystem: platforms.map(({ name }) => name).join(", "),
          inLanguage: ["zh-CN", "en"],
          publisher: { "@id": `${absolute("/")}#organization` },
        },
      ],
    });
  },
  component: Home,
});

function Home() {
  const { home, help } = useCopy();
  return (
    <>
      <Hero />
      <Day />
      <Privacy />
      <section aria-labelledby="providers" className="shell py-24 md:py-36">
        <h2 id="providers" className="text-title">
          {home.providers.title}
        </h2>
        <p className="mt-5 mb-12 max-w-2xl text-lg text-muted">{home.providers.text}</p>
        <ProviderLinks />
      </section>
      <section aria-labelledby="faq" className="shell grid gap-10 pb-12 lg:grid-cols-[1fr_2fr]">
        <div>
          <h2 id="faq" className="text-title">
            {help.faqTitle}
          </h2>
          <div className="mt-6">
            <ButtonLink to="/help" look="quiet">
              {home.moreHelp}
            </ButtonLink>
          </div>
        </div>
        <FaqList items={help.faq.slice(0, 5)} />
      </section>
      <Closing />
    </>
  );
}
