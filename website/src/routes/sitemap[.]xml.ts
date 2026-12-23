import { createFileRoute } from "@tanstack/react-router";
import { checkedOn, providers } from "~/content/providers";
import { absolute } from "~/content/site";
import { textResponse } from "~/lib/llms";

const pages: { path: string; changed?: string }[] = [
  { path: "/" },
  { path: "/features" },
  { path: "/security" },
  { path: "/download" },
  { path: "/help" },
  ...providers.map(({ slug }) => ({ path: `/help/${slug}`, changed: checkedOn })),
];

export const Route = createFileRoute("/sitemap.xml")({
  server: {
    handlers: {
      GET: () =>
        textResponse(
          `<?xml version="1.0" encoding="UTF-8"?>\n<urlset xmlns="http://www.sitemaps.org/schemas/sitemap/0.9">\n${pages
            .map(
              ({ path, changed }) =>
                `  <url><loc>${absolute(path)}</loc>${changed ? `<lastmod>${changed}</lastmod>` : ""}</url>`,
            )
            .join("\n")}\n</urlset>\n`,
          "application/xml",
        ),
    },
  },
});
