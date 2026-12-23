import { absolute, site } from "~/content/site";

interface Page {
  title: string;
  description: string;
  path: string;
  /** schema.org nodes describing this page. */
  graph?: readonly object[];
  /** Trail from the home page, ending with this page. */
  trail?: readonly { name: string; path: string }[];
}

/** Everything a crawler or a link preview needs to know about one page. */
export function pageHead({ title, description, path, graph = [], trail }: Page) {
  const url = absolute(path);
  const image = absolute("/og.png");
  const nodes = trail ? [...graph, breadcrumbs(trail)] : graph;
  return {
    meta: [
      { title },
      { name: "description", content: description },
      { property: "og:type", content: "website" },
      { property: "og:site_name", content: site.name },
      { property: "og:locale", content: "zh_CN" },
      { property: "og:title", content: title },
      { property: "og:description", content: description },
      { property: "og:url", content: url },
      { property: "og:image", content: image },
      { property: "og:image:width", content: "1200" },
      { property: "og:image:height", content: "630" },
      { property: "og:image:alt", content: "FluxMail：所有邮箱，一处处理" },
      { name: "twitter:card", content: "summary_large_image" },
    ],
    links: [{ rel: "canonical", href: url }],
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

function breadcrumbs(trail: readonly { name: string; path: string }[]) {
  return {
    "@type": "BreadcrumbList",
    itemListElement: [{ name: "首页", path: "/" }, ...trail].map((item, index) => ({
      "@type": "ListItem",
      position: index + 1,
      name: item.name,
      item: absolute(item.path),
    })),
  };
}
