import type { PageCopy } from "~/content/copy";
import { absolute, site } from "~/content/site";
import { copyFor } from "./copy";
import { languageTag, type Locale, locales, localizePath } from "./locale";

interface Page {
  locale: Locale;
  meta: PageCopy["meta"];
  /** Address without the language. */
  path: string;
  /** schema.org nodes describing this page. */
  graph?: readonly object[];
  /** Trail from the home page, ending with this page. */
  trail?: readonly { name: string; path: string }[];
}

const openGraphLocale: Record<Locale, string> = { zh: "zh_CN", en: "en_US" };

/** Everything a crawler or a link preview needs to know about one page. */
export function pageHead({ locale, meta, path, graph = [], trail }: Page) {
  const { title, description } = meta;
  const url = absolute(localizePath(locale, path));
  const nodes = trail ? [...graph, breadcrumbs(locale, trail)] : graph;
  return {
    meta: [
      { title },
      { name: "description", content: description },
      { property: "og:type", content: "website" },
      { property: "og:site_name", content: site.name },
      { property: "og:locale", content: openGraphLocale[locale] },
      { property: "og:title", content: title },
      { property: "og:description", content: description },
      { property: "og:url", content: url },
      { property: "og:image", content: absolute(`/og-${locale}.png`) },
      { property: "og:image:width", content: "1200" },
      { property: "og:image:height", content: "630" },
      { property: "og:image:alt", content: `${site.name}: ${copyFor(locale).slogan}` },
      { name: "twitter:card", content: "summary_large_image" },
    ],
    links: [
      { rel: "canonical", href: url },
      ...locales.map((other) => ({
        rel: "alternate",
        hrefLang: languageTag[other],
        href: absolute(localizePath(other, path)),
      })),
      // Without a language the address follows the visitor's system.
      { rel: "alternate", hrefLang: "x-default", href: absolute(path) },
    ],
    scripts: nodes.length
      ? [
          {
            type: "application/ld+json",
            children: JSON.stringify({
              "@context": "https://schema.org",
              "@graph": nodes,
            }).replaceAll("<", "\\u003c"),
          },
        ]
      : [],
  };
}

function breadcrumbs(locale: Locale, trail: readonly { name: string; path: string }[]) {
  return {
    "@type": "BreadcrumbList",
    itemListElement: [{ name: copyFor(locale).nav.home, path: "/" }, ...trail].map(
      (item, index) => ({
        "@type": "ListItem",
        position: index + 1,
        name: item.name,
        item: absolute(localizePath(locale, item.path)),
      }),
    ),
  };
}
