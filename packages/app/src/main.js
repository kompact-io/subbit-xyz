import { createApp } from "vue";
import "./style.css";
import { startIcons } from "./icons.js";
import { vCopy } from "./copy.js";
import { registerSW } from "virtual:pwa-register";

const app = document.querySelector("#app");

// The wasm engine initialises at import time (engine.js), so the page shows
// index.html's splash (logo + loading bar) until it is ready, and a message
// if it cannot start.
try {
  const [{ default: App }, engine] = await Promise.all([
    import("./App.vue"),
    import("./engine.js"),
  ]);
  if (!engine.echoDevnet) {
    const updateSW = registerSW({
      onNeedRefresh() {
        engine.update.apply = () => updateSW(true);
        engine.update.ready = true;
      },
      // Look for a new version hourly while the app stays open.
      onRegisteredSW(_url, reg) {
        if (reg)
          setInterval(() => reg.update().catch(() => {}), 60 * 60 * 1000);
      },
    });
  }
  createApp(App).directive("copy", vCopy).mount(app);
  startIcons(engine.prefs);
  (await import("./router.js")).startRouter();
  if (!engine.host.firstRun && !engine.host.problem) {
    engine.restoreSession();
    engine.startEchoDevnet();
    (await import("./health.js")).startHealth();
  }
} catch (e) {
  app.innerHTML = "";
  const p = document.createElement("p");
  p.className = "boot err";
  p.setAttribute("role", "alert");
  p.textContent = `Could not start the console: ${e?.message ?? e}`;
  app.append(p);
}
