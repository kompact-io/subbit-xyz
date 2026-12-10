// Hash routing: the address bar follows the app and the app follows the
// address bar, so a refresh keeps your place, the browser Back button walks
// back through tabs, and a place can be linked.
//
//   #/channels[?scope=known|all&q=..&sort=..&rev=1&done=1&n=..]
//   #/channel/<keytag>[?id=<row id>]   one channel (id picks among channels
//                                      sharing a keytag)
//   #/tx   #/tx/<id>                   the Tx tab; one tx by id. Link to a tx with
//                                      nav.tab = "tx"; nav.tx = <id> (null: the tab).
//   #/log   #/settings   #/settings/<section>
//
// The channels list keeps its scope, search, order and page size in the query, so
// leaving it (to a channel, say) and coming back returns to the same view.
// Every change to the list's view is a new history entry, so Back undoes it.
//
// Only while the normal app is showing: the first-run wizard and the storage
// problem screens are not places, so they neither read nor write the hash.
import { watch } from "vue";
import { host, nav, prefs } from "./engine.js";

export const SECTIONS = [
  "connections",
  "mode",
  "display",
  "wallet",
  "providers",
  "assets",
  "keys",
  "validators",
  "data",
];
const TABS = ["channels", "channel", "tx", "log", "settings"];

const active = () => !host.firstRun && !host.problem;

export function parse(hash) {
  const [path, qs = ""] = hash.replace(/^#\/?/, "").split("?");
  const [tab, rest] = path.split("/");
  if (!TABS.includes(tab) || (tab === "log" && !prefs.showLogs)) return null;
  const query = Object.fromEntries(new URLSearchParams(qs));
  if (tab === "settings")
    return { tab, section: SECTIONS.includes(rest) ? rest : undefined };
  if (tab === "channel")
    return rest ? { tab, channel: decodeURIComponent(rest), query } : null;
  if (tab === "channels") return { tab, query };
  if (tab === "tx") return { tab, tx: rest ? decodeURIComponent(rest) : null };
  return { tab };
}

const qs = (query) => {
  const q = new URLSearchParams(
    Object.entries(query ?? {}).filter(([, v]) => v !== "" && v != null),
  ).toString();
  return q ? `?${q}` : "";
};

export const format = (n) => {
  switch (n.tab) {
    case "settings":
      return `#/settings${n.section ? `/${n.section}` : ""}`;
    case "channels":
      return `#/channels${qs(n.list)}`;
    case "channel":
      return `#/channel/${encodeURIComponent(n.channel ?? "")}${qs(n.pick ? { id: n.pick } : {})}`;
    case "tx":
      return n.tx ? `#/tx/${encodeURIComponent(n.tx)}` : "#/tx";
    default:
      return `#/${n.tab}`;
  }
};

function fromHash() {
  const r = parse(location.hash);
  if (!r) return false;
  nav.tab = r.tab;
  if (r.section) nav.section = r.section;
  if (r.tab === "channels") nav.list = r.query;
  if (r.tab === "tx") nav.tx = r.tx;
  if (r.tab === "channel") {
    nav.channel = r.channel;
    nav.pick = r.query.id ?? null;
  }
  return true;
}

export function startRouter() {
  // `?open=` (link.js) is taken off the address and acted on once the app is
  // showing, so after first-run setup if need be.
  const link = new URLSearchParams(location.search).get("open");
  if (link) {
    history.replaceState(null, "", location.pathname + location.hash);
    const stop = watch(
      active,
      (on) => {
        if (!on) return;
        queueMicrotask(() => stop());
        import("./link.js").then((m) => m.openLink(link));
      },
      { immediate: true },
    );
  }

  // The address bar wins at startup; an unknown or missing hash is replaced
  // by where the app is.
  if (active() && !fromHash()) history.replaceState(null, "", format(nav));

  // App -> address bar: a new entry per move, list view changes included, so
  // Back walks back through them.
  watch(
    () => [
      nav.tab,
      nav.section,
      nav.channel,
      nav.pick,
      nav.tx,
      JSON.stringify(nav.list),
      active(),
    ],
    (now, before) => {
      if (!now[6]) return;
      const next = format(nav);
      if (location.hash === next) return;
      history.pushState(null, "", next);
    },
  );
  // Address bar -> app (Back/Forward, a typed or followed link).
  const sync = () => {
    if (active() && !fromHash()) history.replaceState(null, "", format(nav));
  };
  addEventListener("popstate", sync);
  addEventListener("hashchange", sync);
  // After first-run setup or recovery the hash may still be stale/empty.
  watch(
    active,
    (on) => on && (fromHash() || history.replaceState(null, "", format(nav))),
  );
}
