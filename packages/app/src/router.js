// Hash routing: the address bar follows the app and the app follows the
// address bar, so a refresh keeps your place, the browser Back button walks
// back through tabs, and a place can be linked.
//
//   #/channels   #/queue   #/log   #/settings   #/settings/<section>
//
// Only while the normal app is showing: the first-run wizard and the storage
// problem screens are not places, so they neither read nor write the hash.
import { watch } from "vue";
import { host, nav, prefs } from "./engine.js";

export const SECTIONS = [
  "floe",
  "mode",
  "wallet",
  "providers",
  "assets",
  "keys",
  "validators",
  "data",
];
const TABS = ["channels", "queue", "log", "settings"];

const active = () => !host.firstRun && !host.problem;

export function parse(hash) {
  const [tab, section] = hash.replace(/^#\/?/, "").split("/");
  if (!TABS.includes(tab) || (tab === "log" && !prefs.showLogs)) return null;
  if (tab !== "settings") return { tab };
  return { tab, section: SECTIONS.includes(section) ? section : undefined };
}

export const format = (tab, section) =>
  `#/${tab}${tab === "settings" && section ? `/${section}` : ""}`;

function fromHash() {
  const r = parse(location.hash);
  if (!r) return false;
  nav.tab = r.tab;
  if (r.section) nav.section = r.section;
  return true;
}

export function startRouter() {
  // The address bar wins at startup; an unknown or missing hash is replaced
  // by where the app is.
  if (active() && !fromHash())
    history.replaceState(null, "", format(nav.tab, nav.section));

  // App -> address bar: a new entry per move, so Back works.
  watch(
    () => [nav.tab, nav.section, active()],
    ([tab, section, on]) => {
      if (!on) return;
      const next = format(tab, section);
      if (location.hash !== next) history.pushState(null, "", next);
    },
  );
  // Address bar -> app (Back/Forward, a typed or followed link).
  const sync = () => {
    if (active() && !fromHash())
      history.replaceState(null, "", format(nav.tab, nav.section));
  };
  addEventListener("popstate", sync);
  addEventListener("hashchange", sync);
  // After first-run setup or recovery the hash may still be stale/empty.
  watch(
    active,
    (on) =>
      on &&
      (fromHash() ||
        history.replaceState(null, "", format(nav.tab, nav.section))),
  );
}
