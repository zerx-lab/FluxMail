import { createFileRoute } from "@tanstack/react-router";
import { llmsIndex, localeOfRequest, textResponse } from "~/lib/llms";

export const Route = createFileRoute("/llms.txt")({
  server: {
    handlers: { GET: ({ request }) => textResponse(llmsIndex(localeOfRequest(request))) },
  },
});
