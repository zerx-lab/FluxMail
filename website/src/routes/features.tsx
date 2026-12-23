import { createFileRoute } from "@tanstack/react-router";
import { Closing } from "~/components/closing";
import { PageTitle } from "~/components/page-title";
import { featureGroups } from "~/content/features";
import { pageHead } from "~/lib/head";

export const Route = createFileRoute("/features")({
  head: () =>
    pageHead({
      title: "功能：收信、整理、定时发送和邮件合并 | FluxMail",
      description:
        "FluxMail 能把多个邮箱放在一起收信，支持稍后处理、全文搜索、定时发送、邮件模板、邮件合并、通讯录同步，以及 mbox 和 Maildir 导出。",
      path: "/features",
      trail: [{ name: "功能", path: "/features" }],
    }),
  component: Features,
});

function Features() {
  return (
    <>
      <PageTitle title="每天都用得上的功能" lead="收信、整理、发信、保存。按你做事的顺序来看。" />
      {featureGroups.map(({ id, title, lead, items }) => (
        <section key={id} id={id} aria-labelledby={`${id}-title`} className="border-t border-line">
          <div className="shell grid gap-10 py-16 md:py-24 lg:grid-cols-[1fr_2fr]">
            <div className="lg:sticky lg:top-28 lg:self-start">
              <h2 id={`${id}-title`} className="text-title">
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
