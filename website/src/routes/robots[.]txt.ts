import { createFileRoute } from "@tanstack/react-router";
import { absolute } from "~/content/site";
import { textResponse } from "~/lib/llms";

// Search and AI crawlers are all welcome: there is nothing private on this site.
export const Route = createFileRoute("/robots.txt")({
  server: {
    handlers: {
      GET: () =>
        textResponse(
          `User-agent: *\nAllow: /\nDisallow: /_serverFn/\n\nSitemap: ${absolute("/sitemap.xml")}\n`,
        ),
    },
  },
});
