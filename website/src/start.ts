import { createCsrfMiddleware, createMiddleware, createStart } from "@tanstack/react-start";
import { getCookie } from "@tanstack/react-start/server";
import { LOCALE_COOKIE, localeOfPath, localizePath, preferredLocale } from "~/lib/locale";

/** Sends page addresses without a language to the visitor's own. */
const localize = createMiddleware().server(({ next, request, pathname, handlerType }) => {
  const isFile = /\.[a-z]+$/.test(pathname);
  if (handlerType !== "router" || isFile || localeOfPath(pathname)) return next();
  const locale = preferredLocale(getCookie(LOCALE_COOKIE), request.headers.get("accept-language"));
  return new Response(null, {
    status: 302,
    headers: {
      location: localizePath(locale, pathname) + new URL(request.url).search,
      "cache-control": "private, no-cache",
      vary: "accept-language, cookie",
    },
  });
});

export const startInstance = createStart(() => ({
  requestMiddleware: [
    // Start only adds this by itself while there is no start file.
    createCsrfMiddleware({ filter: ({ handlerType }) => handlerType === "serverFn" }),
    localize,
  ],
}));
