import tailwindcss from "@tailwindcss/vite";
import { tanstackStart } from "@tanstack/react-start/plugin/vite";
import react from "@vitejs/plugin-react";
import { nitro } from "nitro/vite";
import { defineConfig } from "vite";

export default defineConfig(({ mode }) => ({
  server: { port: 3000 },
  resolve: {
    tsconfigPaths: true,
    // ESA runs V8 isolates without `node:module`, which React's Node build needs.
    alias:
      mode === "esa" ? [{ find: "react-dom/server", replacement: "react-dom/server.edge" }] : [],
  },
  plugins:
    mode === "test"
      ? []
      : [
          tailwindcss(),
          tanstackStart({
            // The stylesheet travels inside the HTML, so nothing blocks the first paint.
            server: { build: { inlineCss: true } },
          }),
          nitro({
            // `--mode esa` builds a plain fetch handler for Alibaba Cloud ESA (see `esa.jsonc`).
            preset: mode === "esa" ? "standard" : "bun",
            // esa-cli joins the server into one file and breaks the load order of separate chunks.
            inlineDynamicImports: mode === "esa",
            // Every page is static except /download, which reads the visitor's system per request.
            // Addresses without a language are answered per request too, by `src/start.ts`.
            // Nitro renders them, not Start: its pages are compressed and served as files.
            prerender: {
              routes: [
                "/zh",
                "/en",
                "/robots.txt",
                "/sitemap.xml",
                "/llms.txt",
                "/llms-full.txt",
                "/en/llms.txt",
                "/en/llms-full.txt",
              ],
              crawlLinks: true,
              failOnError: true,
              // ESA answers /zh/help from `help.html`, but sends it to /zh/help/ for `help/index.html`.
              autoSubfolderIndex: mode !== "esa",
              ignore: [/\/download$/],
            },
            // ESA compresses at the edge and would publish the extra files as pages of their own.
            compressPublicAssets: mode !== "esa" && { gzip: true, brotli: true },
            routeRules: {
              "/**": {
                headers: {
                  "x-content-type-options": "nosniff",
                  "referrer-policy": "strict-origin-when-cross-origin",
                  "x-frame-options": "DENY",
                },
              },
              "/providers/**": { headers: { "cache-control": "public, max-age=604800" } },
            },
          }),
          react(),
        ],
}));
