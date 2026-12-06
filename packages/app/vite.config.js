import fs from "node:fs";
import { defineConfig } from "vite";
import vue from "@vitejs/plugin-vue";
import { VitePWA } from "vite-plugin-pwa";

// Dev only: serve ./dev-store.json (made by dev-store.sh; holds keys!) so
// Setup -> Data offers "Load test store". Never part of a production build.
//
// If the store has an `index_url` (e.g. the canary's `app_store` mirror, whose index
// listens on the dev machine's loopback), it is rewritten to `<page origin>/dev-index`
// and this server forwards those requests to the real index. The browser then only
// talks to the page's own origin, which works even when the page is reached through a
// forwarded port and the index's 127.0.0.1 address means nothing to the browser.
const devStore = () => ({
  name: "dev-store",
  apply: "serve",
  configureServer(server) {
    const read = () => JSON.parse(fs.readFileSync("dev-store.json", "utf8"));
    server.middlewares.use("/dev-store.json", (req, res) => {
      if (!fs.existsSync("dev-store.json"))
        return ((res.statusCode = 404), res.end());
      res.setHeader("content-type", "application/json");
      if (req.method === "HEAD") return res.end();
      const store = read();
      if (store.config?.index_url) {
        const host = req.headers["x-forwarded-host"] ?? req.headers.host;
        store.config.index_url = `http://${host}/dev-index`;
      }
      res.end(JSON.stringify(store));
    });
    server.middlewares.use("/dev-index", async (req, res) => {
      try {
        const target = read().config?.index_url;
        if (!target) return ((res.statusCode = 404), res.end());
        const chunks = [];
        for await (const c of req) chunks.push(c);
        const headers = {};
        for (const h of ["content-type", "accept"])
          if (req.headers[h]) headers[h] = req.headers[h];
        const upstream = await fetch(target.replace(/\/$/, "") + req.url, {
          method: req.method,
          headers,
          body: ["GET", "HEAD"].includes(req.method)
            ? undefined
            : Buffer.concat(chunks),
        });
        res.statusCode = upstream.status;
        const ct = upstream.headers.get("content-type");
        if (ct) res.setHeader("content-type", ct);
        res.end(Buffer.from(await upstream.arrayBuffer()));
      } catch (e) {
        res.statusCode = 502;
        res.end(`dev-index proxy: ${e} ${e.cause ?? ""}`);
      }
    });
  },
});

export default defineConfig({
  base: "./",
  plugins: [
    vue(),
    devStore(),
    VitePWA({
      // "prompt": a new version waits until the user chooses to reload, so an
      // update never swaps code out from under a half-filled form.
      registerType: "prompt",
      manifest: {
        name: "Subbit console",
        short_name: "Subbit",
        description: "Manage subbit channels",
        // A manifest cannot follow the colour scheme: dark, as the app in dark mode (style.css
        // --bg). The page's theme-color metas (index.html) follow it where they can.
        theme_color: "#111111",
        background_color: "#111111",
        display: "standalone",
        start_url: "./",
        // Links (link.js): a followed link lands in the open app window, and in
        // Chromium an installed app also takes `web+subbit:` links.
        launch_handler: { client_mode: "navigate-existing" },
        protocol_handlers: [{ protocol: "web+subbit", url: "./?open=%s" }],
        icons: [
          {
            src: "logo.png",
            sizes: "548x548",
            type: "image/png",
            purpose: "any",
          },
        ],
      },
      // The app shell and the wasm engine are cached; Floe and providers are
      // never intercepted (cross-origin requests bypass the service worker).
      workbox: {
        globPatterns: ["**/*.{js,css,html,wasm,png}"],
        maximumFileSizeToCacheInBytes: 16 * 1024 * 1024, // the wasm engine is ~4 MB
        // The link page (public/open/) is its own page, not a route of the app.
        navigateFallbackDenylist: [/\/open\//],
      },
    }),
  ],
  build: { target: "es2022" },
  // The sync worker (src/sync.worker.js) is a module worker with top-level
  // await and its own copy of the wasm engine.
  worker: { format: "es" },
  server: { fs: { allow: [".."] } },
});
