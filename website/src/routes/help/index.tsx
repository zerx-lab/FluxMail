import { createFileRoute } from "@tanstack/react-router";
import { FaqList } from "~/components/faq-list";
import { PageTitle } from "~/components/page-title";
import { ProviderLinks } from "~/components/provider-links";
import { faq } from "~/content/faq";
import { pageHead } from "~/lib/head";

export const Route = createFileRoute("/help/")({
  head: () =>
    pageHead({
      title: "帮助：添加邮箱、获取授权码和常见问题 | FluxMail",
      description:
        "查看 QQ、163、腾讯企业邮箱、阿里企业邮箱、Outlook、Gmail 和 iCloud 怎么添加到 FluxMail，授权码在哪里获取，以及常见问题的答案。",
      path: "/help",
      trail: [{ name: "帮助", path: "/help" }],
      graph: [
        {
          "@type": "FAQPage",
          mainEntity: faq.map(({ question, answer }) => ({
            "@type": "Question",
            name: question,
            acceptedAnswer: { "@type": "Answer", text: answer },
          })),
        },
      ],
    }),
  component: Help,
});

function Help() {
  return (
    <>
      <PageTitle title="需要帮忙吗" lead="先选你的邮箱。授权码在哪里、下一步点什么，都写在里面。" />
      <section aria-label="按邮箱查看添加步骤" className="shell">
        <ProviderLinks />
      </section>
      <section aria-labelledby="faq" className="shell py-24 md:py-32">
        <h2 id="faq" className="mb-10 text-title">
          常见问题
        </h2>
        <FaqList items={faq} />
      </section>
    </>
  );
}
