import { createFileRoute } from "@tanstack/react-router";
import { ButtonLink } from "~/components/button-link";
import { Closing } from "~/components/closing";
import { Day } from "~/components/day";
import { FaqList } from "~/components/faq-list";
import { Hero } from "~/components/hero";
import { Privacy } from "~/components/privacy";
import { ProviderLinks } from "~/components/provider-links";
import { faq } from "~/content/faq";
import { absolute, platforms, site } from "~/content/site";
import { pageHead } from "~/lib/head";

export const Route = createFileRoute("/")({
  head: () =>
    pageHead({
      title: site.title,
      description: site.description,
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
          url: absolute("/"),
          inLanguage: "zh-CN",
          publisher: { "@id": `${absolute("/")}#organization` },
        },
        {
          "@type": "SoftwareApplication",
          name: site.name,
          description: site.description,
          url: absolute("/"),
          image: absolute("/icon-512.png"),
          applicationCategory: "CommunicationApplication",
          operatingSystem: platforms.map(({ name }) => name).join(", "),
          inLanguage: ["zh-CN", "en"],
          publisher: { "@id": `${absolute("/")}#organization` },
        },
      ],
    }),
  component: Home,
});

function Home() {
  return (
    <>
      <Hero />
      <Day />
      <Privacy />
      <section aria-labelledby="providers" className="shell py-24 md:py-36">
        <h2 id="providers" className="text-title">
          你在用的邮箱，都能加进来
        </h2>
        <p className="mt-5 mb-12 max-w-2xl text-lg text-muted">
          选择你的邮箱，查看添加步骤。没有列出的邮箱，只要支持 IMAP、POP3 或 JMAP 也可以使用。
        </p>
        <ProviderLinks />
      </section>
      <section aria-labelledby="faq" className="shell grid gap-10 pb-12 lg:grid-cols-[1fr_2fr]">
        <div>
          <h2 id="faq" className="text-title">
            常见问题
          </h2>
          <div className="mt-6">
            <ButtonLink to="/help" look="quiet">
              打开帮助
            </ButtonLink>
          </div>
        </div>
        <FaqList items={faq.slice(0, 5)} />
      </section>
      <Closing />
    </>
  );
}
