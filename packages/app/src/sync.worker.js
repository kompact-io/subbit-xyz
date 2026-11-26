// The lineage sync, off the page's thread: this worker has its own instance of
// the wasm engine and owns only the sync state (`JsSync`: the index follower, or
// the Floe-mode local cache). Every fetch, decode and local ingest happens here.
// What changed goes to the page as CBOR batches, which the page merges into its
// own console (`JsConsole.syncMerge`) without ever waiting on this worker.
//
// Host glue only: messages, IndexedDB, one job at a time. The sync logic is the
// engine's (`Syncer` in packages/console/src/refresh.rs).
//
// Page -> worker: { type: "sync", config, full, refresh }
//   config  - JsConsole.syncConfigJson()
//   full    - the page holds no view: send it the whole one first
//   refresh - then sync (else just show what is kept)
// Worker -> page:
//   { type: "batch", progress, batches }  - progress: Progress JSON (or null)
//   { type: "done", progress }            - a sync finished
//   { type: "idle" }                      - nothing to sync (shown what is kept)
//   { type: "error", message }

import init, { JsSync } from "../pkg/subbit_console.js";

// Not a top-level await: a message that arrives while the module is still
// evaluating finds no `onmessage` and is lost, so the handler is installed at
// once (below) and the jobs wait for the engine instead.
const ready = init();

// The persisted sync state lives in IndexedDB (too big for localStorage), one
// entry per setup key, so switching back and forth keeps both. Best effort:
// without IndexedDB the next sync just starts from scratch.
const idb = (mode, fn) =>
  new Promise((resolve, reject) => {
    const open = indexedDB.open("subbit-console", 1);
    open.onupgradeneeded = () => open.result.createObjectStore("kv");
    open.onerror = () => reject(open.error);
    open.onsuccess = () => {
      const db = open.result;
      const req = fn(db.transaction("kv", mode).objectStore("kv"));
      req.onsuccess = () => (resolve(req.result), db.close());
      req.onerror = () => (reject(req.error), db.close());
    };
  });
const slot = (key) => `sync-state:${key}`;
const load = async (key) => {
  try {
    return (await idb("readonly", (kv) => kv.get(slot(key)))) ?? null;
  } catch {
    return null;
  }
};
const save = async (sync) => {
  try {
    const bytes = sync.exportState();
    if (bytes.length)
      await idb("readwrite", (kv) => kv.put(bytes, slot(sync.key())));
  } catch {}
};

let sync = null;
let restored = null; // the key whose persisted state has been looked for

const post = (msg, batches = []) =>
  postMessage(
    { ...msg, batches },
    batches.map((b) => b.buffer),
  );

async function configure(config) {
  if (!sync) sync = new JsSync(config);
  else sync.configure(config);
  const key = sync.key();
  if (restored !== key) {
    restored = key;
    if (!sync.hasView()) {
      const bytes = await load(key);
      if (bytes) sync.importState(bytes);
    }
  }
}

async function handle({ config, full, refresh }) {
  await configure(config);
  if (full && sync.hasView())
    post({ type: "batch", progress: null }, [...sync.full()]);
  if (!refresh) return post({ type: "idle" });
  let last = null;
  try {
    await sync.run(true, (progress, batches) => {
      last = progress;
      post({ type: "batch", progress: JSON.parse(progress) }, [...batches]);
    });
    post({ type: "done", progress: last && JSON.parse(last) });
  } catch (e) {
    post({ type: "error", message: e?.message ?? String(e) });
  } finally {
    // Whatever was synced stands, failure or not: the next one is a delta.
    await save(sync);
  }
}

// One job at a time; a refresh asked for while one runs is folded into a
// single follow-up (the latest config wins).
let running = false;
let queued = null;
async function pump() {
  if (running) return;
  running = true;
  try {
    await ready;
  } catch (e) {
    queued = null;
    running = false;
    return post({
      type: "error",
      message: `sync engine failed to load: ${e?.message ?? e}`,
    });
  }
  while (queued) {
    const job = queued;
    queued = null;
    try {
      await handle(job);
    } catch (e) {
      post({ type: "error", message: e?.message ?? String(e) });
    }
  }
  running = false;
}

onmessage = ({ data }) => {
  if (data?.type !== "sync") return;
  queued = queued
    ? {
        config: data.config,
        full: queued.full || data.full,
        refresh: queued.refresh || data.refresh,
      }
    : data;
  pump();
};
