// The single seam between the UI and the wasm engine (`JsConsole`).
// All logic lives in the engine; this module only owns the handle, the few
// bits of host state (wallet session, last refresh, event log) and `run`,
// which every action goes through: it catches errors into a toast,
// drains the engine's logs, saves the store, and bumps `tick` so every
// `view(...)` re-reads from the engine.

import { computed, reactive, ref, shallowRef, watch } from "vue";
import { toast, clear as clearToasts } from "./toast.js";
import init, {
  JsConsole,
  decodeAddressVkh,
  fmtShort,
} from "../pkg/subbit_console.js";

await init();

export { JsConsole, decodeAddressVkh };
export const short = fmtShort;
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

export const host = reactive({
  walletInfo: null, // what the connected wallet holds (see refreshWalletInfo)
  walletInfoAt: "",
  walletBusy: 0, // wallet operations in flight (see `serial`)
  session: null, // { backend: "cip30" | "embedded", vkh, name } -- this tab's submit wallet
  fetched: false, // has `refresh` run for the current store?
  lastRefresh: null, // { at, txos }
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
  tab: "channels", // channels | queue | log | settings
  section: "floe", // within settings
  dialog: null, // { kind: "open" | "topup", row? }
});

// Set by main.js when a new version of the app is installed and waiting.
export const update = reactive({ ready: false, apply: null });

export const logs = ref([]);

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
try {
  // from before prefs were one object
  if (
    saved.showLogs === undefined &&
    localStorage.getItem("subbit-console.showLogs") === "1"
  )
    saved.showLogs = true;
} catch {}
export const prefs = reactive({
  showLogs: saved.showLogs === true, // the Log tab (off by default)
  iconsOnly: (saved.iconsOnly ?? saved.hideNavText) === true, // icons only, everywhere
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
export function note(msg, bad = false) {
  logs.value.unshift({ at: new Date().toLocaleTimeString(), msg, bad });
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
  for (const entry of J(store.value.logsEntriesJson()))
    note(entry.message, entry.level === "Error");
  store.value.logsClear();
  // Nothing is saved before setup finishes, in a session without storage, or
  // while an unreadable stored store has not been dealt with.
  if (!host.firstRun && !host.sessionOnly && !host.problem)
    try {
      store.value.save();
    } catch (e) {
      note(`could not save: ${e}`, true);
    }
  tick.value++;
  return ok;
}

// Which wallet signs, remembered across reloads: the active backend, and the
// browser extension last used. Never a key. Switching backends keeps the other
// choice, so going back to it is one click; only the embedded key itself lives
// in the store.
const SESSION_KEY = "subbit-console.session";
const readChoice = () => {
  try {
    const c = JSON.parse(localStorage.getItem(SESSION_KEY) ?? "null") ?? {};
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

// Wallet operations run one at a time: the engine's async methods hold the
// store for their whole duration, so a second one starting meanwhile (a double
// click, a reload racing a click) would be refused as a recursive borrow.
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
  if (!host.session) return (host.walletInfo = null);
  try {
    const j = await store.value.walletInfoJson();
    host.walletInfo = j ? J(j) : null;
    host.walletInfoAt = new Date().toLocaleTimeString();
  } catch (e) {
    host.walletInfo = null;
    note(`could not read the wallet: ${e?.message ?? e}`, true);
  }
}

// Connect the CIP-30 extension `key` (an entry of `window.cardano`) as this
// tab's submit wallet, and remember it for next time.
export const connectCip30 = (key) => serial(() => doConnectCip30(key));
async function doConnectCip30(key) {
  const ext = window.cardano?.[key];
  if (!ext?.enable)
    throw new Error(`wallet "${key}" not found in this browser`);
  const api = await ext.enable();
  const cfg = J(store.value.configJson());
  if (!store.value.walletNetworkOk(await api.getNetworkId()))
    throw new Error(`wallet is on the wrong network (Floe: ${cfg.network})`);
  const addr =
    (await api.getUsedAddresses())[0] ?? (await api.getUnusedAddresses())[0];
  if (!addr) throw new Error("wallet has no addresses");
  const vkh = decodeAddressVkh(addr);
  await store.value.connectCip30(api, vkh);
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
  await store.value.connectEmbedded();
  host.session = { backend: "embedded", name: "Embedded wallet" };
  choice.active = "embedded";
  saveChoice();
  note("embedded wallet connected");
  await readWalletInfo();
}

// Drop the connected wallet: nothing signs until one is chosen. The extension
// last used is still remembered.
export const disconnectWallet = () =>
  serial(async () => {
    store.value.disconnectWallet();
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
  prefs.showLogs = false;
  prefs.iconsOnly = false;
  logs.value = [];
  clearToasts();
  secret.value = null;
  nav.tab = "channels";
  nav.section = "floe";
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
  host.lastRefresh = null;
}

export async function refreshChannels() {
  const n = await store.value.refresh();
  host.fetched = true;
  host.lastRefresh = { at: new Date().toLocaleTimeString(), txos: n };
  note(`${n} live txo(s)`);
}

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
// Settings -> Data.
fetch("./dev-store.json", { method: "HEAD" })
  .then((r) => {
    host.devStore =
      r.ok && (r.headers.get("content-type") ?? "").includes("json");
  })
  .catch(() => {});

if (!J(initial.configJson()).floe_url) {
  nav.tab = "settings";
  nav.section = "floe";
}
