// How each connection is doing, for the status icons in the header:
// "none" (not configured), "off" (configured, but no check runs: startup
// checks are off and nothing has reported yet), "checking", "ok" or "ko".
//
// Cheap by design. Real traffic reports its own outcome (`report`): a sync, a
// terms fetch, a wallet read. Nothing is polled while things work. A failure
// schedules a probe with backoff until it recovers. There is one round of
// probes at startup (if enabled), and an optional timer (off by default) that
// only runs while the tab is visible.
import { reactive, watch } from "vue";
import { prefs, view } from "./engine.js";

const blank = () => ({ state: "none", at: null, msg: "" });
export const health = reactive({
  floe: blank(),
  index: blank(),
  providers: blank(),
  wallet: blank(),
});

// name -> { configured(): bool, probe(): Promise<void> (throws when down) }
const checks = {};
export const defineCheck = (name, check) => (checks[name] = check);

const BACKOFF = [10, 30, 60, 300]; // seconds between retries after a failure
const retries = {}; // name -> { timer, n }

export function report(name, ok, msg = "") {
  const h = health[name];
  if (!h) return;
  h.state = ok ? "ok" : "ko";
  h.at = Date.now();
  h.msg = ok ? "" : String(msg);
  if (ok) clearRetry(name);
  else scheduleRetry(name);
}

function clearRetry(name) {
  clearTimeout(retries[name]?.timer);
  delete retries[name];
}
function scheduleRetry(name) {
  const r = (retries[name] ??= { n: 0 });
  if (r.timer) return; // one pending retry at a time
  const secs = BACKOFF[Math.min(r.n, BACKOFF.length - 1)];
  r.n++;
  r.timer = setTimeout(() => {
    r.timer = null;
    probe(name);
  }, secs * 1000);
}

export async function probe(name) {
  const c = checks[name];
  if (!c) return;
  if (!c.configured()) {
    clearRetry(name);
    Object.assign(health[name], blank());
    return;
  }
  if (health[name].state !== "ko") health[name].state = "checking";
  try {
    await c.probe();
    report(name, true);
  } catch (e) {
    report(name, false, e?.message ?? e);
  }
}

// Without a check to run: unconfigured is "none", configured but unchecked "off".
function settle(name) {
  if (!checks[name].configured()) return probe(name);
  if (health[name].state === "none") health[name].state = "off";
}

export const probeAll = () => Promise.all(Object.keys(checks).map(probe));

let interval = null;
let started = false;
// Startup round and the optional timer, once the app is running.
export function startHealth() {
  if (started) return;
  started = true;
  if (prefs.probeOnStart) probeAll();
  else for (const n of Object.keys(checks)) settle(n);
  // Adding a provider, loading a store: a thing becoming (un)configured.
  for (const n of Object.keys(checks))
    watch(
      view(() => checks[n].configured()),
      () => (prefs.probeOnStart ? probe(n) : settle(n)),
    );
  watch(
    () => prefs.probeEveryMin,
    (min) => {
      clearInterval(interval);
      interval = null;
      if (min > 0)
        interval = setInterval(() => {
          if (document.visibilityState === "visible") probeAll();
        }, min * 60_000);
    },
    { immediate: true },
  );
}

// A reachability probe that needs no CORS: an opaque response still means the
// server answered; only a network failure rejects.
export async function reachable(url) {
  const ctl = new AbortController();
  const t = setTimeout(() => ctl.abort(), 10_000);
  try {
    await fetch(url, {
      mode: "no-cors",
      cache: "no-store",
      signal: ctl.signal,
    });
  } catch (e) {
    throw new Error(
      e?.name === "AbortError" ? "no answer in 10 s" : `unreachable: ${e}`,
    );
  } finally {
    clearTimeout(t);
  }
}
