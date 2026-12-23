import { QueryClient, QueryClientProvider, useQuery } from "@tanstack/react-query";
import { createFileRoute } from "@tanstack/react-router";
import { useState } from "react";
import { ButtonLink, buttonClass } from "~/components/button-link";
import { PageTitle } from "~/components/page-title";
import { type PlatformId, platforms } from "~/content/site";
import { getRelease, getVisitorPlatform } from "~/lib/downloads";
import { pageHead } from "~/lib/head";
import { formatSize, type ReleaseState } from "~/lib/release";

export const Route = createFileRoute("/download")({
  loader: async () => {
    const [release, platform] = await Promise.all([getRelease(), getVisitorPlatform()]);
    return { release, platform };
  },
  headers: () => ({ "cache-control": "private, no-cache", vary: "user-agent" }),
  head: () =>
    pageHead({
      title: "下载 FluxMail：macOS、Windows、Linux、Android 和 iOS",
      description:
        "查看 FluxMail 在 macOS、Windows、Linux、Android 和 iOS 上的发布状态，并下载适合你的版本。",
      path: "/download",
      trail: [{ name: "下载", path: "/download" }],
    }),
  component: DownloadPage,
});

/** The query client lives here because this is the only page with data that changes while open. */
function DownloadPage() {
  const [client] = useState(() => new QueryClient());
  return (
    <QueryClientProvider client={client}>
      <Download />
    </QueryClientProvider>
  );
}

const leads: Record<ReleaseState["state"], string> = {
  unreleased: "FluxMail 还在开发中，安装包尚未公开。第一个版本发布后，会出现在这个页面。",
  unavailable: "暂时读不到版本信息。请过几分钟再打开这个页面。",
  ready: "选择你的系统。已经替你把当前设备排在最前面。",
};

function Download() {
  const loaded = Route.useLoaderData();
  const { data } = useQuery({
    queryKey: ["release"],
    queryFn: () => getRelease(),
    initialData: loaded.release,
    staleTime: 5 * 60_000,
  });
  const ordered = platforms.toSorted(
    (a, b) => Number(b.id === loaded.platform) - Number(a.id === loaded.platform),
  );

  return (
    <>
      <PageTitle title="下载 FluxMail" lead={leads[data.state]} />
      <section aria-label="各系统版本" className="shell pb-28 md:pb-40">
        <ul className="divide-y divide-line border-y border-line">
          {ordered.map(({ id, name }) => (
            <li key={id} className="flex flex-wrap items-center gap-x-6 gap-y-3 py-6">
              <h2 className="text-2xl">{name}</h2>
              {id === loaded.platform && (
                <span className="rounded-full bg-wash px-3 py-1 text-sm text-accent">当前设备</span>
              )}
              <div className="ml-auto">
                <PlatformStatus id={id} name={name} data={data} />
              </div>
            </li>
          ))}
        </ul>
        {data.state === "ready" ? (
          <p className="mt-6 text-muted">
            版本 {data.release.version}，发布于{" "}
            <time dateTime={data.release.date}>{data.release.date}</time>
          </p>
        ) : (
          <div className="mt-10 flex flex-wrap gap-3">
            <ButtonLink to="/features">先看看功能</ButtonLink>
            <ButtonLink to="/help" look="quiet">
              查看怎么添加邮箱
            </ButtonLink>
          </div>
        )}
      </section>
    </>
  );
}

function PlatformStatus({ id, name, data }: { id: PlatformId; name: string; data: ReleaseState }) {
  const file = data.state === "ready" ? data.release.files[id] : undefined;
  if (!file) {
    return <p className="text-muted">{data.state === "unavailable" ? "暂时未知" : "尚未发布"}</p>;
  }
  return (
    <a href={file.url} className={buttonClass()}>
      下载 {name} 版<span className="ml-2 text-sm opacity-80">{formatSize(file.size)}</span>
    </a>
  );
}
