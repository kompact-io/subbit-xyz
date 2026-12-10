// The single seam between the UI and the wasm engine (`JsConsole`).
// Allchannels | channel | tx | logic lives in the engine; this module only owns the handles, the few
// bits of host state (wallet session, sync progress, event log) and `run`,
// which every action goes through: it catches errors into a toast,
// drains the engine's logs, saves the store, and bumps `tick` so every
// `view(...)` re-reads from the engine.
//
// No engine call is ever awaited while it holds the console: `JsConsole` has
// no async methods. The lineage sync runs in a Web Worker (sync.worker.js) and
// its batches are merged here in short synchronous calls; the wallet is a
// separate `JsWallet` whose ops run one at a time (`serial`).

import { computed, reactive, ref, shallowRef, watch } from "vue";
import { toast, clear as clearToasts } from "./toast.js";
import { devStore } from "./dev.js";
import { defineCheck, reachable, report } from "./health.js";
import init, {
  JsConsole,
  JsWallet,
  decodeAddressVkh,
  fetchProviderTerms,
  fmtDatetime,
  fmtDuration,
  fmtShort,
} from "../pkg/subbit_console.js";

await init();

export { JsConsole, decodeAddressVkh };
export const short = fmtShort;
export const duration = (ms) => fmtDuration(BigInt(Math.round(ms))); // u64: a BigInt
// The one time format: local 24 h with date and seconds.
export const stamp = (ms = Date.now()) =>
  fmtDatetime(ms, -new Date(ms).getTimezoneOffset());
export const J = JSON.parse;
// Randomness is the host's job; the engine's constructors take it as bytes.
export const entropy = (n) => crypto.getRandomValues(new Uint8Array(n));

// What can this browser keep? Private windows and some embedded browsers
// refuse localStorage outright; ask before relying on it.
function storageUsable() {
  try {
    localStorage.setItem("subbit-console.probe", "1");
    localStorage.removeItem("subbit-console.probe");
    return true;
  } catch {
    return false;
  }
}
const usable = storageUsable();

// Starting up has three bad outcomes besides "all fine", and none may end in
// quietly writing defaults over something: "blocked" (nothing can be kept)
// and "corrupt" (a store exists but cannot be read). Both get their own
// screen; until the user chooses, nothing is ever saved.
let problem = null;
let loadError = "";
let rawStored = null;
let initial;
if (!usable) {
  problem = "blocked";
  initial = new JsConsole(undefined);
} else {
  try {
    initial = JsConsole.load();
  } catch (e) {
    problem = "corrupt";
    loadError = e?.message ?? String(e);
    rawStored = JsConsole.rawStored() ?? null;
    initial = new JsConsole(undefined);
  }
}
// A first run: no persisted store at all (or none can exist: blocked).
const firstRun = !usable || (!problem && !JsConsole.exists());
export const store = shallowRef(initial);
const tick = ref(0);

// When the last sync finished, kept across reloads so a restored view can say
// how old it is. Cleared with the store or a change of source.
const LAST_KEY = "subbit-console.lastRefresh";
function readLastRefresh() {
  try {
    const v = JSON.parse(localStorage.getItem(LAST_KEY) ?? "null");
    return v?.ms ? v : null;
  } catch {
    return null;
  }
}
export function setLastRefresh(v) {
  host.lastRefresh = v;
  try {
    if (v) localStorage.setItem(LAST_KEY, JSON.stringify(v));
    else localStorage.removeItem(LAST_KEY);
  } catch {}
}
export const host = reactive({
  walletInfo: null, // what the connected wallet holds (see refreshWalletInfo)
  walletInfoAt: "",
  walletBusy: 0, // wallet operations in flight (see `serial`)
  session: null, // { backend: "cip30" | "embedded", vkh, name } -- this tab's submit wallet
  fetched: false, // does the current store have a lineage view to show?
  lastRefresh: readLastRefresh(), // { ms, txos } -- the last sync that finished (kept across reloads)
  devStore: false, // is a dev-store.json served next to the page?
  firstRun, // no store existed at startup: the setup wizard runs, exclusively
  problem, // null | "blocked" (storage unusable) | "corrupt" (stored data unreadable)
  loadError, // why the stored data could not be read
  rawStored, // its raw text, so it can be saved before anything is decided
  sessionOnly: false, // chose to carry on without storage: nothing is saved
  persist: "unknown", // "unknown" | "granted" | "denied" | "unsupported"
  persistWarning: false, // show the "may be cleared" banner (after setup)
});

export const nav = reactive({
  tab: "channels", // channels | channel | queue | log | settings
  section: "connections", // within settings
  list: {}, // the channels list: scope, q, sort, rev, done, n (the route's query)
  channel: null, // the keytag on the channel page
  pick: null, // which channel, when several share that keytag (a row id)
  tx: null, // the tx id on the tx page (tab "tx"); null: the Tx tab
  dialog: null, // { kind: "open" | "topup", row? }
});

// Set by main.js when a new version of the app is installed and waiting.
export const update = reactive({ ready: false, apply: null });

export const logs = ref([]);

// Where the background sync is: { syncing, progress, error }. `progress` is the
// engine's `Progress` (phase, pages, channels, done, total, tip_height, txos).
export const sync = reactive({ syncing: false, progress: null, error: "" });

// App-level preferences ("app meta"): how the app presents itself, not
// engine data. Kept in this browser only, as one JSON object.
const PREFS_KEY = "subbit-console.prefs";
const read = () => {
  try {
    return JSON.parse(localStorage.getItem(PREFS_KEY) ?? "{}");
  } catch {
    return {};
  }
};
const saved = read();
export const prefs = reactive({
  showLogs: saved.showLogs !== false, // the Log tab (on by default)
  iconsOnly: (saved.iconsOnly ?? saved.hideNavText) === true, // icons only, everywhere
  hideStart: saved.hideStart === true, // the "Getting started" card, dismissed
  expandHelp: saved.expandHelp !== false, // help text shown by default (newcomers)
  // Connection checks (Settings → Connections): a round at startup, and an
  // optional timer in minutes (0: only after a failure).
  probeOnStart: saved.probeOnStart !== false,
  probeEveryMin: Number(saved.probeEveryMin) || 0,
});
watch(prefs, (p) => {
  if (host.firstRun) return; // a fresh start keeps no prefs either
  try {
    localStorage.setItem(PREFS_KEY, JSON.stringify({ ...p }));
  } catch {}
  if (!p.showLogs && nav.tab === "log") nav.tab = "channels";
});
// A secret shown once: a fresh or revealed key.
export const secret = ref(null);

// A reactive read of the engine: re-runs after every `run`.
export const view = (fn) =>
  computed(() => {
    tick.value;
    return fn(store.value);
  });

// Something happened: keep it in the log (the Log tab) and say so, briefly, as
// a toast. Errors are toasts of kind "error".
// The Log tab only (progress, say); `note` also toasts.
export function log(msg, bad = false) {
  logs.value.unshift({ at: stamp(), msg, bad });
}
export function note(msg, bad = false) {
  log(msg, bad);
  toast(msg.split("\n")[0], bad ? "error" : "info");
}

// Runs `fn`, then drains logs, saves, and refreshes views. Returns whether
// `fn` succeeded; `onErr` receives the message (or "") for in-dialog display.
export async function run(fn, onErr) {
  let ok = true;
  onErr?.("");
  try {
    await fn();
  } catch (e) {
    ok = false;
    const msg = e?.message ?? String(e);
    onErr?.(msg);
    note(msg, true);
  }
  drainLogs();
  persist();
  tick.value++;
  return ok;
}

function drainLogs() {
  for (const entry of J(store.value.logsEntriesJson()))
    note(entry.message, entry.level === "Error");
  store.value.logsClear();
}

// Nothing is saved before setup finishes, in a session without storage, or
// while an unreadable stored store has not been dealt with.
function persist() {
  if (!host.firstRun && !host.sessionOnly && !host.problem)
    try {
      store.value.save();
    } catch (e) {
      note(`could not save: ${e}`, true);
    }
}

// Views re-read at most this often while batches stream in, so a sync of
// thousands of channels re-renders a few times a second, not per batch.
const TICK_MS = 250;
let tickTimer = null;
function tickSoon() {
  tickTimer ??= setTimeout(() => {
    tickTimer = null;
    tick.value++;
  }, TICK_MS);
}

// Which wallet signs, remembered across reloads: the active backend, and the
// browser extension last used. Never a key. Switching backends keeps the other
// choice, so going back to it is one click; only the embedded key itself lives
// in the store.
const SESSION_KEY = "subbit-console.session";
const readChoice = () => {
  try {
    const saved = localStorage.getItem(SESSION_KEY);
    const c = JSON.parse(saved ?? "null") ?? {};
    // from before the choice held both: { backend: "cip30", key }
    if (c.backend === "cip30") return { active: "cip30", cip30: c.key ?? null };
    return { active: c.active ?? null, cip30: c.cip30 ?? null };
  } catch {
    return { active: null, cip30: null };
  }
};
export const choice = reactive(readChoice());
const saveChoice = () => {
  if (host.firstRun) return;
  try {
    localStorage.setItem(SESSION_KEY, JSON.stringify({ ...choice }));
  } catch {}
};

// This tab's submit wallet (a `JsWallet`), or null. Its operations run one at a
// time: each holds the wallet for its whole duration (a submit waits for its
// txs to land), so a second one starting meanwhile (a double click, a reload
// racing a click) would be refused as a recursive borrow. The console is never
// part of that wait.
let wallet = null;
let walletChain = Promise.resolve();
const serial = (fn) => {
  host.walletBusy++;
  const done = walletChain.then(fn);
  walletChain = done.catch(() => {}).finally(() => host.walletBusy--);
  return done;
};

// What the connected wallet holds: { backend, address, lovelace, utxos, assets }.
export const refreshWalletInfo = () => serial(readWalletInfo);
async function readWalletInfo() {
  if (!host.session || !wallet) return (host.walletInfo = null);
  try {
    host.walletInfo = J(await wallet.infoJson());
    host.walletInfoAt = stamp();
    report("wallet", true);
  } catch (e) {
    host.walletInfo = null;
    report("wallet", false, e?.message ?? e);
    note(`could not read the wallet: ${e?.message ?? e}`, true);
  }
}

// Connect the CIP-30 extension `key` (an entry of `window.cardano`) as this
// tab's submit wallet, and remember it for next time.
export const connectCip30 = (key) => serial(() => doConnectCip30(key));
async function doConnectCip30(key) {
  const cfg = J(store.value.configJson());
  if (cfg.network === "testnet_42")
    throw new Error("use the embedded wallet for the local devnet");
  const ext = window.cardano?.[key];
  if (!ext?.enable)
    throw new Error(`wallet "${key}" not found in this browser`);
  const api = await ext.enable();
  if (!store.value.walletNetworkOk(await api.getNetworkId()))
    throw new Error(`wallet is on the wrong network (Floe: ${cfg.network})`);
  const addr =
    (await api.getUsedAddresses())[0] ?? (await api.getUnusedAddresses())[0];
  if (!addr) throw new Error("wallet has no addresses");
  const vkh = decodeAddressVkh(addr);
  const s = store.value;
  setWallet(await JsWallet.connect(s.connectCip30Begin(api)));
  s.setSigner("cip30", vkh);
  host.session = { backend: "cip30", vkh, name: ext.name ?? key, key };
  choice.active = "cip30";
  choice.cip30 = key;
  saveChoice();
  note(`connected ${ext.name ?? key}`);
  await readWalletInfo();
}

// Connect the stored embedded key as this tab's submit wallet.
export const connectEmbedded = () => serial(doConnectEmbedded);
async function doConnectEmbedded() {
  const s = store.value;
  setWallet(await JsWallet.connect(s.connectEmbeddedBegin()));
  s.setSigner("embedded");
  host.session = { backend: "embedded", name: "Embedded wallet" };
  choice.active = "embedded";
  saveChoice();
  note("embedded wallet connected");
  await readWalletInfo();
}

// Swaps the held wallet, freeing the old one.
function setWallet(w) {
  wallet?.free();
  wallet = w;
}

// Runs `fn(wallet)` as a wallet operation (one at a time).
export const withWallet = (fn) =>
  serial(() => {
    if (!wallet) throw new Error("no wallet connected");
    return fn(wallet);
  });

// Submits the queue: a working copy goes to the wallet, which builds, signs,
// submits and waits until final; the result is folded back. Queue edits are
// refused meanwhile (the engine says so); everything else stays usable.
// `submitting.txs` is the engine's live Tx view while it runs (the Tx tab
// shows it); progress lines go to the log, the outcome is a note.
export const submitting = reactive({ busy: false, txs: null });
export const tzMin = () => -new Date().getTimezoneOffset();
export const submitQueue = () =>
  withWallet(async (w) => {
    const s = store.value;
    submitting.busy = true;
    submitting.txs = null;
    try {
      const job = await w.submit(s.submitBegin(), tzMin(), (line, txs) => {
        if (line) log(line);
        submitting.txs = J(txs);
      });
      const hash = s.submitFinish(job);
      note(`submitted ${hash}: final`);
      return hash;
    } finally {
      submitting.busy = false;
      submitting.txs = null;
      tick.value++;
      // What it landed shows in the channel list.
      refreshChannels();
    }
  });

// Fetches a provider's terms (no engine involved) and saves them.
export async function fetchProvider(label, baseUrl, s = store.value) {
  let body;
  try {
    body = await fetchProviderTerms(baseUrl);
  } catch (e) {
    report("providers", false, `${label}: ${e?.message ?? e}`);
    throw e;
  }
  report("providers", true);
  s.providersIngest(label, baseUrl, body);
}

// Drop the connected wallet: nothing signs until one is chosen. The extension
// last used is still remembered.
export const disconnectWallet = () =>
  serial(async () => {
    setWallet(null);
    store.value.clearSigner();
    host.session = null;
    host.walletInfo = null;
    choice.active = null;
    saveChoice();
  });

// On startup: reconnect the wallet used last time. Extensions inject
// `window.cardano` a moment after load, so wait for it briefly. A failure is
// reported, not fatal: the choice stays, and Settings → Wallet works.
export async function restoreSession() {
  if (host.session || host.firstRun || host.problem) return;
  if (choice.active === "embedded") {
    if (J(store.value.walletViewJson()).has_key)
      await run(() => connectEmbedded());
    return;
  }
  const key = choice.cip30;
  if (choice.active !== "cip30" || !key) return;
  const end = Date.now() + 3000;
  while (!window.cardano?.[key]?.enable && Date.now() < end)
    await new Promise((r) => setTimeout(r, 100));
  if (!window.cardano?.[key]?.enable) {
    note(`${key} wallet not found: connect it again in Settings → Wallet`);
    return;
  }
  await run(() => connectCip30(key));
}

// Forget everything this browser holds -- store and preferences -- and go
// back to the first-run setup, as if the app had never been opened.
export function startOver() {
  try {
    JsConsole.erase();
  } catch {} // nothing to erase if storage is unusable
  try {
    localStorage.removeItem(PREFS_KEY);
  } catch {}
  choice.active = null;
  choice.cip30 = null;
  try {
    localStorage.removeItem(SESSION_KEY);
  } catch {}
  replaceStore(new JsConsole(undefined));
  prefs.showLogs = true;
  prefs.iconsOnly = false;
  logs.value = [];
  clearToasts();
  secret.value = null;
  nav.tab = "channels";
  nav.section = "connections";
  nav.dialog = null;
  host.firstRun = true;
  host.problem = null;
  host.loadError = "";
  host.rawStored = null;
}

// Carry on with no storage at all: everything works, nothing is kept.
export function continueSessionOnly() {
  host.problem = null;
  host.sessionOnly = true;
}

// Replace an unreadable store with a backup the user supplies, and keep it.
export function recoverFrom(text) {
  replaceStore(new JsConsole(text));
  store.value.save();
  host.problem = null;
  host.loadError = "";
  host.rawStored = null;
  note("restored from backup");
}

// Ask the browser not to evict this origin's data under storage pressure or
// after long inactivity. Browsers may refuse (or not support it); say so.
export async function requestPersistence() {
  const s = navigator.storage;
  if (!s?.persist) return (host.persist = "unsupported");
  try {
    host.persist =
      (await s.persisted()) || (await s.persist()) ? "granted" : "denied";
  } catch {
    host.persist = "denied";
  }
  return host.persist;
}

// After setup (new or import): ask, and warn if the answer is no.
export async function ensurePersistence() {
  if (host.sessionOnly) return;
  if ((await requestPersistence()) === "granted") return;
  host.persistWarning = true;
  note(
    host.persist === "unsupported"
      ? "this browser cannot promise to keep your data: export a backup"
      : "this browser did not agree to keep your data: export a backup",
    true,
  );
}
navigator.storage
  ?.persisted?.()
  .then((p) => p && (host.persist = "granted"))
  .catch(() => {});

export function replaceStore(s) {
  store.value = s;
  host.session = null;
  host.walletInfo = null;
  host.fetched = false;
  setLastRefresh(null);
  // The wallet belonged to the old store's session; free it once any
  // operation on it has ended.
  const old = wallet;
  wallet = null;
  serial(() => old?.free());
  warmKeys(s);
  attachSync();
}

// --- Lineage sync -------------------------------------------------------------
//
// The sync is a service of its own (sync.worker.js, with its own engine). This
// side only sends it the console's sync config and merges what comes back.
// Merging is short and synchronous; a sync is never awaited. Saved sync state
// is the worker's (IndexedDB), so a reload shows the kept view at once and the
// next refresh fetches a delta.
let worker = null;
function startWorker() {
  try {
    worker = new Worker(new URL("./sync.worker.js", import.meta.url), {
      type: "module",
    });
  } catch (e) {
    sync.error = `sync worker unavailable: ${e?.message ?? e}`;
    return;
  }
  worker.onmessage = ({ data }) => onSyncMessage(data);
  worker.onerror = (e) => {
    sync.syncing = false;
    sync.error = `sync worker failed: ${e.message ?? e}`;
    note(sync.error, true);
  };
}

function postSync(refresh) {
  if (!worker) startWorker();
  if (!worker) return;
  const s = store.value;
  if (refresh) {
    sync.syncing = true;
    sync.error = "";
  }
  worker.postMessage({
    type: "sync",
    config: s.syncConfigJson(),
    full: !s.syncHasView(),
    refresh,
  });
}

function onSyncMessage(m) {
  const s = store.value;
  for (const bytes of m.batches ?? []) {
    try {
      s.syncMerge(bytes); // ignored when it is for another setup
    } catch (e) {
      note(`sync: ${e?.message ?? e}`, true);
    }
  }
  if (m.batches?.length) {
    host.fetched = s.syncHasView();
    tickSoon();
  }
  if (m.progress) sync.progress = m.progress;
  if (m.type === "done") {
    sync.syncing = false;
    const c = J(s.configJson());
    report("floe", true); // the live set always comes from Floe
    if (c.index_url) report("index", true);
    const txos = m.progress?.txos ?? 0;
    setLastRefresh({ ms: Date.now(), txos });
    note(`${txos} live txo(s)`);
    persist(); // the live set lands in the queue
    tickSoon();
  } else if (m.type === "error") {
    sync.syncing = false;
    sync.error = m.message;
    // Which connection failed: the index if one is set and named, else Floe.
    const c = J(s.configJson());
    const index = c.index_url && /index|search-channels/i.test(m.message);
    report(index ? "index" : "floe", false, m.message);
    note(m.message, true);
    tickSoon();
  }
}

// Shows what the worker kept for this store's setup, without fetching.
export function attachSync() {
  if (host.firstRun || host.problem) return;
  postSync(false);
}

// Starts a sync, or joins the one running (the worker folds them). Returns at
// once: progress and rows arrive as they come.
export function refreshChannels() {
  pollDue = 0; // a manual refresh restarts the countdown
  postSync(true);
}

// --- Polling -----------------------------------------------------------------
//
// One timer, ticking each second, owns the whole schedule (`pollDue`, a
// timestamp; 0 means "schedule at the next tick"). A poll is what Refresh does
// plus the wallet's funds. Never while the page is hidden (on return it is
// simply overdue, so it runs at once), never during a sync or a submit
// (skipped; the next try is a full interval away), never over the first-run
// and problem screens.
export const pollStatus = reactive({ text: "" });
let pollDue = 0;
let pollEvery = 0; // the poll_secs `pollDue` was scheduled with
function pollTick() {
  if (host.firstRun || host.problem) return (pollStatus.text = "");
  if (document.hidden) return;
  const { display, floe_url } = J(store.value.configJson());
  const secs = display.poll_secs;
  if (!secs) {
    pollDue = pollEvery = 0;
    return (pollStatus.text = "polling off");
  }
  const now = Date.now();
  if (pollDue && secs === pollEvery && now >= pollDue) {
    if (floe_url && !sync.syncing && !submitting.busy) {
      refreshChannels();
      if (host.session) refreshWalletInfo();
    }
    pollDue = 0;
  }
  if (!pollDue || secs !== pollEvery) {
    pollEvery = secs;
    pollDue = now + secs * 1000;
  }
  pollStatus.text = `next poll in ${duration(Math.max(1000, pollDue - now))}`;
}
setInterval(pollTick, 1000);
document.addEventListener("visibilitychange", () => {
  if (!document.hidden) pollTick();
});

export const goSettings = (section) => {
  nav.tab = "settings";
  if (section) nav.section = section;
};
export const goUse = (tab) => {
  nav.tab = tab ?? "channels";
};
export const download = (name, text) => {
  const a = document.createElement("a");
  a.href = URL.createObjectURL(new Blob([text], { type: "application/json" }));
  a.download = name;
  a.click();
  URL.revokeObjectURL(a.href);
};

// Dev convenience: a served dev-store.json (see dev-store.sh) is offered in
// Settings -> Data. Dev and e2e builds only (dev.js).
if (devStore)
  fetch("./dev-store.json", { method: "HEAD" })
    .then((r) => {
      host.devStore =
        r.ok && (r.headers.get("content-type") ?? "").includes("json");
    })
    .catch(() => {});

// Replace the store with the served dev-store.json, and connect its embedded
// key when it has one (Settings → Data and the setup wizard).
export async function loadDevStore() {
  if (!devStore) return;
  const r = await fetch("./dev-store.json", { cache: "no-store" });
  if (!r.ok) throw new Error(`dev-store.json: HTTP ${r.status}`);
  replaceStore(new JsConsole(await r.text()));
  note("loaded dev-store.json");
  if (J(store.value.walletViewJson()).has_key) await connectEmbedded();
}

if (!J(initial.configJson()).floe_url) {
  nav.tab = "settings";
  nav.section = "connections";
}

// The keyring's public keys are derived once each (an ed25519 multiplication;
// a canary store holds hundreds): a slice per task, ahead of the first render,
// so no single task pays for them all.
function warmKeys(s = store.value) {
  if (store.value === s && !s.warmKeys(64)) setTimeout(() => warmKeys(s), 0);
}
warmKeys();

// A returning user's kept view shows at once, before any refresh.
attachSync();

// --- connection checks (see health.js) ---------------------------------------
const cfgNow = () => J(store.value.configJson());
defineCheck("floe", {
  configured: () => !!cfgNow().floe_url,
  probe: () => reachable(cfgNow().floe_url),
});
defineCheck("index", {
  configured: () => !!cfgNow().index_url,
  probe: () =>
    reachable(cfgNow().index_url.replace(/\/$/, "") + "/query/search-channels"),
});
defineCheck("providers", {
  configured: () => J(store.value.providersJson()).some(([, e]) => e.terms),
  probe: async () => {
    for (const [label, e] of J(store.value.providersJson()))
      await reachable(e.base_url).catch((err) => {
        throw new Error(`${label}: ${err.message}`);
      });
  },
});
defineCheck("wallet", {
  configured: () => !!host.session,
  probe: async () => {
    if (!wallet) throw new Error("not connected");
    const key = host.session?.key;
    if (host.session.backend === "cip30" && key) {
      const on = await window.cardano?.[key]?.isEnabled?.();
      if (on === false)
        throw new Error("the extension no longer allows this site");
    }
  },
});
