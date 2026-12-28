import { createFileRoute } from "@tanstack/react-router";
import { ButtonLink } from "~/components/button-link";
import { ChapterStrip } from "~/components/chapter-strip";
import { Closing } from "~/components/closing";
import { Day } from "~/components/day";
import { FaqList } from "~/components/faq-list";
import { Hero } from "~/components/hero";
import { Privacy } from "~/components/privacy";
import { ProviderLinks } from "~/components/provider-links";
import { SectionHead } from "~/components/section-head";
import { absolute, desktopPlatforms, site } from "~/content/site";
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
          operatingSystem: desktopPlatforms.map(({ name }) => name).join(", "),
          inLanguage: ["zh-CN", "en"],
          publisher: { "@id": `${absolute("/")}#organization` },
        },
      ],
    });
  },
  component: Home,
});

function Home() {
  const { home, day, security, help } = useCopy();
  const chapters = [
    { id: "day", index: "01", label: day.title },
    { id: "privacy", index: "02", label: security.title },
    { id: "providers", index: "03", label: home.providers.title },
    { id: "faq", index: "04", label: help.faqTitle },
  ] as const;
  return (
    <>
      <Hero />
      <ChapterStrip chapters={chapters} label={home.chapters} />
      <Day />
      <Privacy />
      <section
        id="providers"
        data-chapter="providers"
        aria-labelledby="providers-title"
        className="border-y border-line bg-sunken/45"
      >
        <div className="shell py-24 md:py-32">
          <SectionHead
            index="03"
            id="providers-title"
            title={home.providers.title}
            lead={home.providers.text}
          />
          <div className="reveal mt-10">
            <ProviderLinks />
          </div>
        </div>
      </section>
      <section
        id="faq"
        data-chapter="faq"
        aria-labelledby="faq-title"
        className="shell grid gap-10 py-20 md:py-24 lg:grid-cols-[1fr_2fr] lg:gap-16"
      >
        <div>
          <SectionHead
            index="04"
            id="faq-title"
            title={help.faqTitle}
            action={
              <ButtonLink to="/help" look="quiet">
                {home.moreHelp}
              </ButtonLink>
            }
          />
        </div>
        <div className="reveal lg:pt-9">
          <FaqList items={help.faq.slice(0, 5)} />
        </div>
      </section>
      <Closing />
    </>
  );
}
