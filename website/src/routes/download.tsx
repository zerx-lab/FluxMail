import { QueryClient, QueryClientProvider, useQuery } from "@tanstack/react-query";
import { createFileRoute } from "@tanstack/react-router";
import { useState } from "react";
import { AppIcon } from "~/components/app-icon";
import { ComingSoon } from "~/components/coming-soon";
import { PageTitle } from "~/components/page-title";
import { PlatformIcon, type PlatformGlyphName } from "~/components/platform-icon";
import { desktopPlatforms, mobilePlatforms, platformLine } from "~/content/site";
import { copyFor, useCopy } from "~/lib/copy";
import { getRelease, getVisitorPlatform } from "~/lib/downloads";
import { pageHead } from "~/lib/head";
import type { Release } from "~/lib/release";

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
      return <PageTitle kicker={download.title} title={download.title} lead={download.unavailable} />;
    case "ready":
      return <Versions release={data.release} current={loaded.platform} />;
  }
}

const glyphOf = { macos: "macos", windows: "windows", linux: "linux" } as const satisfies Record<
  (typeof desktopPlatforms)[number]["id"],
  PlatformGlyphName
>;

function Versions({ release, current }: { release: Release; current: string | null }) {
  const { download, nav } = useCopy();
  const ordered = desktopPlatforms.toSorted((a, b) => Number(b.id === current) - Number(a.id === current));
  const [lead] = download.title.split("FluxMail");
  return (
    <>
      <header className="surface-grid relative overflow-hidden border-b border-line">
        <div className="shell relative grid gap-10 py-14 md:py-20 lg:grid-cols-[minmax(0,1fr)_auto] lg:items-end">
          <div>
            <p className="reveal flex items-center gap-3 font-mono text-xs tracking-[0.18em] text-muted uppercase">
              <span className="text-accent">FluxMail</span>
              <span aria-hidden="true" className="h-px w-8 bg-line" />
              {nav.download}
            </p>
            <h1 className="reveal mt-5 text-display">
              {lead}
              <span className="text-accent">FluxMail</span>
            </h1>
            <p className="reveal mt-5 max-w-xl text-lg text-muted md:text-xl">{download.ready}</p>
          </div>
          <div className="plate reveal flex items-center gap-4 rounded-2xl p-3.5 pr-7 lg:mb-1">
            <img
              src="/icon-512.png"
              alt=""
              width={64}
              height={64}
              className="size-16 rounded-[1.15rem] shadow-window"
            />
            <div>
              <p className="font-mono text-[0.6875rem] tracking-[0.14em] text-muted uppercase">
                {download.versionLabel}
              </p>
              <p className="mt-0.5 text-3xl leading-none font-semibold tabular-nums">
                {release.version}
              </p>
              <p className="mt-2 flex items-center gap-2 text-sm text-muted">
                <span aria-hidden="true" className="size-1.5 rounded-full bg-success" />
                {platformLine}
              </p>
            </div>
          </div>
        </div>
      </header>

      <section aria-label={download.platforms} className="shell py-10 md:py-14">
        <ul className="grid gap-5 lg:grid-cols-2">
          {ordered.map(({ id, name }, index) => {
            const files = release.files[id] ?? [];
            const many = files.length > 3;
            return (
              <li
                key={id}
                className={`plate reveal flex flex-col overflow-hidden rounded-2xl ${
                  many ? "lg:col-span-2" : ""
                } ${id === current ? "ring-1 ring-accent/45" : ""}`}
              >
                <div className="flex items-start justify-between gap-4 border-b border-line px-5 py-5 md:px-6">
                  <div className="flex items-center gap-3.5">
                    <span className="grid size-12 flex-none place-items-center rounded-xl border border-line bg-paper text-ink shadow-[inset_0_1px_0_var(--key-top)]">
                      <PlatformIcon name={glyphOf[id]} size={23} />
                    </span>
                    <div>
                      <p className="font-mono text-[0.6875rem] tracking-[0.16em] text-muted tabular-nums">
                        {String(index + 1).padStart(2, "0")}
                      </p>
                      <h2 className="mt-0.5 text-xl font-semibold md:text-2xl">{name}</h2>
                    </div>
                  </div>
                  {id === current && (
                    <span className="rounded-full bg-wash px-2.5 py-1 text-xs font-medium text-accent">
                      {download.current}
                    </span>
                  )}
                </div>
                <ul
                  className={`flex flex-1 flex-col gap-2 p-3 md:p-4 ${
                    many ? "sm:grid sm:grid-cols-2 sm:content-start xl:grid-cols-3" : ""
                  }`}
                >
                  {files.length ? (
                    files.map((file) => (
                      <li key={file.id} className={many ? "" : "flex-1"}>
                        <a
                          href={file.url}
                          className="press group flex h-full min-h-12 items-center gap-3 rounded-xl border border-line bg-paper px-3.5 text-sm hover:border-accent/50 hover:bg-wash"
                        >
                          <AppIcon
                            name="download"
                            size={14}
                            className="text-muted transition-colors group-hover:text-accent"
                          />
                          <span className="flex-1 font-medium">{download.files[file.id]}</span>
                          <AppIcon
                            name="arrowRight"
                            size={14}
                            className="text-muted opacity-0 transition-all duration-200 group-hover:translate-x-0.5 group-hover:text-accent group-hover:opacity-100"
                          />
                        </a>
                      </li>
                    ))
                  ) : (
                    <li className="text-muted">{download.missing}</li>
                  )}
                </ul>
              </li>
            );
          })}
        </ul>

        <div className="reveal mt-5 flex flex-col gap-4 rounded-2xl border border-dashed border-line bg-card/60 px-5 py-4 sm:flex-row sm:items-center sm:gap-5 md:px-6">
          <span className="grid size-11 flex-none place-items-center rounded-xl border border-line bg-card text-muted">
            <PlatformIcon name="mobile" size={20} />
          </span>
          <div className="min-w-0 flex-1">
            <p className="flex flex-wrap items-center gap-2 font-medium">
              {download.mobileTitle}
              <span className="rounded-full bg-sunken px-2 py-0.5 font-mono text-[0.6875rem] tracking-wide text-muted">
                {download.inDevelopment}
              </span>
            </p>
          </div>
          <div className="flex flex-none gap-2 font-mono text-xs text-muted">
            {mobilePlatforms.map(({ id, name }) => (
              <span key={id} className="rounded-lg border border-line bg-paper px-2.5 py-1">
                {name}
              </span>
            ))}
          </div>
        </div>
      </section>
    </>
  );
}
