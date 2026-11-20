import fs from "node:fs";
import { defineConfig } from "vite";
import vue from "@vitejs/plugin-vue";
import { VitePWA } from "vite-plugin-pwa";

// Dev only: serve ./dev-store.json (made by dev-store.sh; holds keys!) so
// Setup -> Data offers "Load test store". Never part of a production build.
const devStore = () => ({
  name: "dev-store",
  apply: "serve",
  configureServer(server) {
    server.middlewares.use("/dev-store.json", (_req, res) => {
      if (!fs.existsSync("dev-store.json"))
        return ((res.statusCode = 404), res.end());
      res.setHeader("content-type", "application/json");
      res.end(fs.readFileSync("dev-store.json"));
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
        theme_color: "#ffffff",
        background_color: "#ffffff",
        display: "standalone",
        start_url: "./",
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
      },
    }),
  ],
  build: { target: "es2022" },
  server: { fs: { allow: [".."] } },
});
