import { createFileRoute, Link, notFound } from "@tanstack/react-router";
import { checkedOn, findProvider } from "~/content/providers";
import { pageHead } from "~/lib/head";

export const Route = createFileRoute("/help/$provider")({
  loader: ({ params }) => {
    const provider = findProvider(params.provider);
    if (!provider) throw notFound();
    return provider;
  },
  head: ({ loaderData: provider }) => {
    if (!provider) return {};
    const path = `/help/${provider.slug}`;
    return pageHead({
      title: `${provider.title}${provider.credential ? `？${provider.credential}获取步骤` : "？"} | FluxMail`,
      description: provider.answer,
      path,
      trail: [
        { name: "帮助", path: "/help" },
        { name: provider.name, path },
      ],
      graph: [
        {
          "@type": "HowTo",
          name: provider.title,
          description: provider.answer,
          inLanguage: "zh-CN",
          step: provider.steps.map(({ title, text }, index) => ({
            "@type": "HowToStep",
            position: index + 1,
            name: title,
            text,
          })),
        },
      ],
    });
  },
  component: Guide,
});

function Guide() {
  const provider = Route.useLoaderData();
  return (
    <article className="shell max-w-4xl pt-10 pb-28 md:pt-16">
      <nav aria-label="当前位置" className="text-muted">
        <Link to="/help" className="hover:text-ink">
          帮助
        </Link>
        <span aria-hidden="true" className="mx-2">
          /
        </span>
        {provider.name}
      </nav>
      <img
        src={`/providers/${provider.icon}.svg`}
        alt=""
        width={56}
        height={56}
        className="mt-10 size-14"
      />
      <h1 className="mt-6 text-title">{provider.title}？</h1>
      <p className="mt-6 text-lg leading-8">{provider.answer}</p>
      <p className="mt-3 text-muted">适用于 {provider.covers}</p>

      <h2 className="mt-16 text-2xl">操作步骤</h2>
      <ol className="mt-8">
        {provider.steps.map(({ title, text }, index) => (
          <li key={title} className="group relative flex gap-5 pb-10 last:pb-0">
            <span
              aria-hidden="true"
              className="absolute top-10 bottom-0 left-5 w-px bg-line group-last:hidden"
            />
            <span
              aria-hidden="true"
              className="grid size-10 flex-none place-items-center rounded-full bg-wash font-semibold text-accent tabular-nums"
            >
              {index + 1}
            </span>
            <div className="pt-1">
              <h3 className="text-xl">{title}</h3>
              <p className="mt-2 text-muted">{text}</p>
            </div>
          </li>
        ))}
      </ol>

      {provider.servers && (
        <>
          <h2 className="mt-16 text-2xl">服务器设置</h2>
          <p className="mt-3 text-muted">FluxMail 会自动填好，只有手动设置时才用得到。</p>
          <dl className="mt-6 divide-y divide-line rounded-2xl border border-line bg-card">
            {[
              ["收信（IMAP）", provider.servers.imap],
              ["发信（SMTP）", provider.servers.smtp],
            ].map(([label, value]) => (
              <div key={label} className="flex flex-wrap gap-x-8 gap-y-1 px-6 py-4">
                <dt className="w-32 text-muted">{label}</dt>
                <dd className="font-medium break-all">{value}</dd>
              </div>
            ))}
          </dl>
        </>
      )}

      <h2 className="mt-16 text-2xl">注意</h2>
      <ul className="mt-4 list-disc space-y-2 pl-5 text-muted marker:text-accent">
        {provider.notes.map((note) => (
          <li key={note}>{note}</li>
        ))}
      </ul>

      <p className="mt-16 border-t border-line pt-6 text-sm text-muted">
        步骤核对于 <time dateTime={checkedOn}>{checkedOn}</time>，以邮箱服务商的页面为准。参考：
        <a
          href={provider.source.url}
          rel="noopener"
          className="text-accent underline underline-offset-4"
        >
          {provider.source.label}
        </a>
      </p>
    </article>
  );
}
