import {
  createRootRouteWithContext,
  HeadContent,
  Outlet,
  Scripts,
  useRouter,
} from "@tanstack/react-router";
import { type ReactNode, useEffect } from "react";
import { SiteFooter } from "~/components/site-footer";
import { SiteHeader } from "~/components/site-header";
import { themeScript } from "~/components/theme-toggle";
import { useCopy, useLocale } from "~/lib/copy";
import { DEFAULT_LOCALE, languageTag, type Locale } from "~/lib/locale";
import "~/styles.css";

export const Route = createRootRouteWithContext<{ locale: Locale }>()({
  head: ({ match: { context } }) => ({
    meta: [
      { charSet: "utf-8" },
      { name: "viewport", content: "width=device-width, initial-scale=1" },
      { title: "FluxMail" },
      { name: "format-detection", content: "telephone=no" },
    ],
    links: [
      { rel: "icon", href: "/logo.svg", type: "image/svg+xml" },
      { rel: "apple-touch-icon", href: "/apple-touch-icon.png" },
      {
        rel: "alternate",
        type: "text/plain",
        href: context.locale === DEFAULT_LOCALE ? "/llms.txt" : `/${context.locale}/llms.txt`,
        title: "llms.txt",
      },
    ],
  }),
  shellComponent: Document,
  component: Root,
});

function Document({ children }: { children: ReactNode }) {
  return (
    <html lang={languageTag[useLocale()]}>
      <head>
        <HeadContent />
        <script dangerouslySetInnerHTML={{ __html: themeScript }} />
        {/* The router keeps one meta per name, and these two differ only by their media. */}
        <meta name="theme-color" content="#f7f8fa" media="(prefers-color-scheme: light)" />
        <meta name="theme-color" content="#0e0f12" media="(prefers-color-scheme: dark)" />
      </head>
      <body>
        {children}
        <Scripts />
      </body>
    </html>
  );
}

function Root() {
  const router = useRouter();
  const { nav } = useCopy();

  // A client-side navigation leaves focus on a link that is gone: move it to the new page.
  useEffect(
    () =>
      router.subscribe("onRendered", ({ fromLocation, pathChanged, toLocation }) => {
        if (fromLocation && pathChanged && !toLocation.hash) {
          document.querySelector("main")?.focus({ preventScroll: true });
        }
      }),
    [router],
  );

  return (
    <>
      <a
        href="#main"
        className="fixed left-4 top-3 z-50 -translate-y-20 rounded-lg bg-accent px-4 py-2 text-on-accent focus:translate-y-0"
      >
        {nav.skip}
      </a>
      <SiteHeader />
      <main id="main" tabIndex={-1}>
        <Outlet />
      </main>
      <SiteFooter />
    </>
  );
}
