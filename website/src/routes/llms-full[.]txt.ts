import { createFileRoute } from "@tanstack/react-router";
import { llmsFull, localeOfRequest, textResponse } from "~/lib/llms";

export const Route = createFileRoute("/llms-full.txt")({
  server: {
    handlers: { GET: ({ request }) => textResponse(llmsFull(localeOfRequest(request))) },
  },
});
