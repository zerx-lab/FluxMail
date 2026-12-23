import { QueryClient, QueryClientProvider, useQuery } from "@tanstack/react-query";
import { createFileRoute } from "@tanstack/react-router";
import { useState } from "react";
import { buttonClass } from "~/components/button-link";
import { ComingSoon } from "~/components/coming-soon";
import { PageTitle } from "~/components/page-title";
import { platforms } from "~/content/site";
import { copyFor, useCopy } from "~/lib/copy";
import { getRelease, getVisitorPlatform } from "~/lib/downloads";
import { pageHead } from "~/lib/head";
import { formatSize, type Release } from "~/lib/release";

export const Route = createFileRoute("/download")({
  loader: async () => {
    const [release, platform] = await Promise.all([getRelease(), getVisitorPlatform()]);
    return { release, platform };
  },
  headers: () => ({ "cache-control": "private, no-cache", vary: "user-agent" }),
  head: ({ match: { context } }) => {
    const { download, nav } = copyFor(context.locale);
    return pageHead({
      locale: context.locale,
      meta: download.meta,
      path: "/download",
      trail: [{ name: nav.download, path: "/download" }],
    });
  },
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

function Download() {
  const { download } = useCopy();
  const loaded = Route.useLoaderData();
  const { data } = useQuery({
    queryKey: ["release"],
    queryFn: () => getRelease(),
    initialData: loaded.release,
    staleTime: 5 * 60_000,
  });
  switch (data.state) {
    case "unreleased":
      return <ComingSoon />;
    case "unavailable":
      return <PageTitle title={download.title} lead={download.unavailable} />;
    case "ready":
      return <Versions release={data.release} current={loaded.platform} />;
  }
}

function Versions({ release, current }: { release: Release; current: string | null }) {
  const { download } = useCopy();
  const ordered = platforms.toSorted((a, b) => Number(b.id === current) - Number(a.id === current));
  return (
    <>
      <PageTitle title={download.title} lead={download.ready} />
      <section aria-label={download.platforms} className="shell pb-28 md:pb-40">
        <ul className="divide-y divide-line border-y border-line">
          {ordered.map(({ id, name }) => {
            const file = release.files[id];
            return (
              <li key={id} className="flex flex-wrap items-center gap-x-6 gap-y-3 py-6">
                <h2 className="text-2xl">{name}</h2>
                {id === current && (
                  <span className="rounded-full bg-wash px-3 py-1 text-sm text-accent">
                    {download.current}
                  </span>
                )}
                <div className="ml-auto">
                  {file ? (
                    <a href={file.url} className={buttonClass()}>
                      {download.button(name)}
                      <span className="ml-2 text-sm opacity-80">{formatSize(file.size)}</span>
                    </a>
                  ) : (
                    <p className="text-muted">{download.missing}</p>
                  )}
                </div>
              </li>
            );
          })}
        </ul>
        <p className="mt-6 text-muted">
          {download.version(release.version)} · <time dateTime={release.date}>{release.date}</time>
        </p>
      </section>
    </>
  );
}
