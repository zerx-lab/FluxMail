import { createFileRoute } from "@tanstack/react-router";
import { checkedOn, providerSlugs } from "~/content/providers";
import { absolute } from "~/content/site";
import { textResponse } from "~/lib/llms";
import { languageTag, locales, localizePath } from "~/lib/locale";

const pages: { path: string; changed?: string }[] = [
  { path: "/" },
  { path: "/features" },
  { path: "/security" },
  { path: "/privacy" },
  { path: "/download" },
  { path: "/help" },
  ...providerSlugs.map((slug) => ({ path: `/help/${slug}`, changed: checkedOn })),
];

const entries = pages.flatMap(({ path, changed }) => {
  const versions = locales
    .map(
      (locale) =>
        `<xhtml:link rel="alternate" hreflang="${languageTag[locale]}" href="${absolute(localizePath(locale, path))}"/>`,
    )
    .join("");
  const date = changed ? `<lastmod>${changed}</lastmod>` : "";
  return locales.map(
    (locale) => `  <url><loc>${absolute(localizePath(locale, path))}</loc>${date}${versions}</url>`,
  );
});

export const Route = createFileRoute("/sitemap.xml")({
  server: {
    handlers: {
      GET: () =>
        textResponse(
          `<?xml version="1.0" encoding="UTF-8"?>\n<urlset xmlns="http://www.sitemaps.org/schemas/sitemap/0.9" xmlns:xhtml="http://www.w3.org/1999/xhtml">\n${entries.join("\n")}\n</urlset>\n`,
          "application/xml",
        ),
    },
  },
});
