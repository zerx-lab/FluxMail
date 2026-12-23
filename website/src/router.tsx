import { createRouter } from "@tanstack/react-router";
import { createIsomorphicFn } from "@tanstack/react-start";
import { getRequestUrl } from "@tanstack/react-start/server";
import { NotFound } from "~/components/not-found";
import { DEFAULT_LOCALE, localeOfPath, localizePath } from "~/lib/locale";
import { routeTree } from "./routeTree.gen";

const currentPath = createIsomorphicFn()
  .server(() => getRequestUrl().pathname)
  .client(() => location.pathname);

/**
 * Routes and links are written without a language. One router speaks one language: it takes the
 * prefix off incoming addresses and puts it back on every link. Changing language loads the page.
 */
export function getRouter() {
  const locale = localeOfPath(currentPath()) ?? DEFAULT_LOCALE;
  return createRouter({
    routeTree,
    context: { locale },
    rewrite: {
      input: ({ url }) => {
        if (localeOfPath(url.pathname) === locale) {
          url.pathname = url.pathname.slice(locale.length + 1) || "/";
        }
        return url;
      },
      output: ({ url }) => {
        url.pathname = localizePath(locale, url.pathname);
        return url;
      },
    },
    scrollRestoration: true,
    defaultPreload: "intent",
    defaultViewTransition: true,
    defaultNotFoundComponent: NotFound,
  });
}

declare module "@tanstack/react-router" {
  interface Register {
    router: ReturnType<typeof getRouter>;
  }
}
