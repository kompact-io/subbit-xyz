// Browser end-to-end test for the console web UI. Zero npm dependencies: it
// drives headless Chromium over the DevTools protocol using Node's built-in
// WebSocket, serves `www/` itself, and runs a mock Floe for deterministic
// ownership flows. With E2E_REAL=1 (default when reachable) it also pipes the
// page through a real Floe, read-only.
//
//   (cd packages/app && npm run wasm && npm run build:e2e)   # wasm engine, then dist/ (e2e mode)
//   cargo build -p subbit-console                         # the CLI, used to make fixtures
//   CHROMIUM=/path/to/chromium node packages/app/test/e2e.mjs
//
// Env: CHROMIUM (browser binary), CLI (subbit-console binary), E2E_REAL=0|1,
//      REAL_FLOE (default https://floe.kompact.io), SHOTS=dir (save screenshots).

import { spawn, spawnSync } from "node:child_process";
import http from "node:http";
import fs from "node:fs";
import os from "node:os";
import path from "node:path";
import { fileURLToPath } from "node:url";

const here = path.dirname(fileURLToPath(import.meta.url));
const app = path.resolve(here, "..");
const www = path.join(app, "dist"); // the built app, served as-is
if (!fs.existsSync(www))
  throw new Error("no dist/: run `npm run build:e2e` first");
// A production build has no dev store (src/dev.js), which this tests.
if (
  !fs
    .readdirSync(path.join(www, "assets"))
    .some((f) =>
      fs
        .readFileSync(path.join(www, "assets", f), "utf8")
        .includes("dev-store.json"),
    )
)
  throw new Error("dist/ is a production build: run `npm run build:e2e`");
const CHROMIUM = process.env.CHROMIUM ?? "chromium";
const CLI =
  process.env.CLI ?? path.resolve(app, "../../target/debug/subbit-console");
const REAL_FLOE = process.env.REAL_FLOE ?? "https://floe.kompact.io";
const SHOTS = process.env.SHOTS;

// --- fixtures ---------------------------------------------------------------

const cli = (store, ...args) => {
  const r = spawnSync(CLI, args, {
    env: { ...process.env, SUBBIT_CONSOLE_PATH: store },
    encoding: "utf8",
  });
  if (r.status !== 0) throw new Error(`cli ${args.join(" ")}: ${r.stderr}`);
  return r.stdout;
};
const tmp = fs.mkdtempSync(path.join(os.tmpdir(), "subbit-e2e-"));
const seed7 = "07".repeat(32); // the key that owns the mock channel (see examples/mock_floe_fixture.rs)
const mockResponse = fs.readFileSync(
  path.join(here, "fixtures/search_utxos.json"),
  "utf8",
);

// A dev-store.json (what `dev-store.sh` writes) and a CIP-30 address, both made by the real CLI.
const devStorePath = path.join(tmp, "dev.json");
cli(devStorePath, "keyring", "generate", "zed", "--consumer", "--iou");
cli(devStorePath, "wallet", "generate");
const devStoreText = cli(devStorePath, "export");
const walletStore = path.join(tmp, "wallet.json");
cli(walletStore, "wallet", "generate");
const cip30Address = JSON.parse(
  cli(walletStore, "wallet", "address", "--json"),
).address;

// A real CIP-30 wallet hands out addresses as hex, not bech32.
const bech32Hex = (a) => {
  const cs = "qpzry9x8gf2tvdw0s3jn54khce6mua7l";
  const d = [...a.slice(a.lastIndexOf("1") + 1, -6)].map((c) => cs.indexOf(c));
  let acc = 0,
    bits = 0,
    out = "";
  for (const v of d) {
    acc = (acc << 5) | v;
    bits += 5;
    while (bits >= 8) {
      bits -= 8;
      out += ((acc >> bits) & 255).toString(16).padStart(2, "0");
    }
  }
  return out;
};
const cip30Hex = bech32Hex(cip30Address);

// --- servers ----------------------------------------------------------------

const MIME = {
  ".html": "text/html",
  ".js": "text/javascript",
  ".css": "text/css",
  ".wasm": "application/wasm",
  ".webmanifest": "application/manifest+json",
  ".png": "image/png",
  ".json": "application/json",
};
let serveDevStore = false;
let mockHits = 0;

const site = http.createServer((req, res) => {
  const url = new URL(req.url, "http://x");
  if (url.pathname === "/dev-store.json") {
    if (!serveDevStore) return res.writeHead(404).end();
    return res
      .writeHead(200, { "content-type": "application/json" })
      .end(devStoreText);
  }
  const file = path.join(
    www,
    url.pathname.endsWith("/") ? `${url.pathname}index.html` : url.pathname,
  );
  if (
    !file.startsWith(www) ||
    !fs.existsSync(file) ||
    fs.statSync(file).isDirectory()
  )
    return res.writeHead(404).end();
  res
    .writeHead(200, {
      "content-type": MIME[path.extname(file)] ?? "application/octet-stream",
    })
    .end(fs.readFileSync(file));
});

const cors = {
  "access-control-allow-origin": "*",
  "access-control-allow-headers": "*",
  "access-control-allow-methods": "*",
};
const mock = http.createServer((req, res) => {
  if (req.method === "OPTIONS") return res.writeHead(204, cors).end();
  if (req.url === "/query/search-utxos") {
    mockHits++;
    req.resume();
    return req.on("end", () =>
      res
        .writeHead(200, { ...cors, "content-type": "application/json" })
        .end(mockResponse),
    );
  }
  // A provider for the link tests: MOCK/prov.
  if (req.url === "/prov/.well-known/subbit")
    return res
      .writeHead(200, { ...cors, "content-type": "application/json" })
      .end(JSON.stringify(provTerms));
  if (req.url === "/prov") return res.writeHead(200, cors).end(); // its health probe
  res.writeHead(404, cors).end();
});
const provTerms = {
  network: "Preprod",
  script: "00".repeat(28),
  asset: "Lovelace",
  provider: "03".repeat(28),
  close_period: 900000,
  confirmation_depth: 3,
  min_iou_amount: 0,
  catalog: { resources: [] },
  reference_script: null,
};

const listen = (s) =>
  new Promise((ok) => s.listen(0, "127.0.0.1", () => ok(s.address().port)));
const sitePort = await listen(site);
const mockPort = await listen(mock);
const SITE = `http://127.0.0.1:${sitePort}/`;
const MOCK = `http://127.0.0.1:${mockPort}`;

// --- DevTools client ----------------------------------------------------------

// A headless Chromium with no system fonts renders no text at all (and `innerText` is empty).
// Point fontconfig at any font directory: FONT_DIR, else whatever `fc-list` knows.
const fontDir =
  process.env.FONT_DIR ??
  (spawnSync("fc-list", [":", "file"], { encoding: "utf8" }).stdout ?? "")
    .split("\n")[0]
    ?.replace(/\/[^/]*:?\s*$/, "");
const fontEnv = {};
if (fontDir) {
  const conf = path.join(tmp, "fonts.conf");
  fs.writeFileSync(
    conf,
    `<?xml version="1.0"?><!DOCTYPE fontconfig SYSTEM "fonts.dtd"><fontconfig><dir>${fontDir}</dir><cachedir>${tmp}/fontcache</cachedir></fontconfig>`,
  );
  fontEnv.FONTCONFIG_FILE = conf;
}
const profile = path.join(tmp, "profile");
const browser = spawn(
  CHROMIUM,
  [
    "--headless=new",
    "--no-sandbox",
    "--disable-gpu",
    "--remote-debugging-port=0",
    `--user-data-dir=${profile}`,
    "--window-size=1200,900",
    "about:blank",
  ],
  { stdio: ["ignore", "ignore", "pipe"], env: { ...process.env, ...fontEnv } },
);
const wsUrl = await new Promise((ok, fail) => {
  let buf = "";
  browser.stderr.on("data", (d) => {
    buf += d;
    const m = buf.match(/DevTools listening on (ws:\/\/\S+)/);
    if (m) ok(m[1]);
  });
  browser.on("exit", (c) =>
    fail(new Error(`chromium exited ${c}: ${buf.slice(-400)}`)),
  );
  setTimeout(() => fail(new Error("chromium did not start")), 30000);
});

const ws = new WebSocket(wsUrl);
await new Promise((ok) => ws.addEventListener("open", ok));
let nextId = 1;
const pending = new Map();
const listeners = [];
ws.addEventListener("message", (m) => {
  const msg = JSON.parse(m.data);
  if (msg.id && pending.has(msg.id)) {
    const { ok, fail } = pending.get(msg.id);
    pending.delete(msg.id);
    msg.error ? fail(new Error(`${msg.error.message}`)) : ok(msg.result);
  } else listeners.forEach((l) => l(msg));
});
const send = (method, params = {}, sessionId) =>
  new Promise((ok, fail) => {
    const id = nextId++;
    pending.set(id, { ok, fail });
    ws.send(JSON.stringify({ id, method, params, sessionId }));
  });

const { targetId } = await send("Target.createTarget", { url: "about:blank" });
const { sessionId } = await send("Target.attachToTarget", {
  targetId,
  flatten: true,
});
const cdp = (method, params) => send(method, params, sessionId);

// Everything the page complains about.
let problems = [];
listeners.push((msg) => {
  if (msg.sessionId !== sessionId) return;
  const p = msg.params;
  if (msg.method === "Runtime.exceptionThrown")
    problems.push(
      `exception: ${p.exceptionDetails.exception?.description ?? p.exceptionDetails.text}`,
    );
  if (
    msg.method === "Runtime.consoleAPICalled" &&
    p.type === "info" &&
    String(p.args[0]?.value).startsWith("perf:")
  )
    console.log("     " + p.args.map((a) => a.value).join(" "));
  if (msg.method === "Runtime.consoleAPICalled" && p.type === "error")
    problems.push(
      `console.error: ${p.args.map((a) => a.value ?? a.description).join(" ")}`,
    );
  if (
    msg.method === "Log.entryAdded" &&
    p.entry.level === "error" &&
    // Health probes (health.js): the browser logs a probe that fails or gets a
    // 404 whatever the page does; the app shows it in the header instead.
    !/favicon|dev-store\.json|127\.0\.0\.1:1\/\.well-known|^http:\/\/127\.0\.0\.1:\d+\/$|p\.example/.test(
      p.entry.url ?? "",
    )
  )
    problems.push(`log: ${p.entry.text} ${p.entry.url ?? ""}`);
});
for (const d of ["Runtime", "Page", "Log"]) await cdp(`${d}.enable`);

// Page-side helpers, installed on every load. `confirm` always says yes.
const HELPERS = `
window.confirm = () => true;
// Headless Chromium decides persistence by its own heuristics; make it a test input
// (sessionStorage survives the reloads a test does).
// The clipboard is stubbed so a test can see exactly what a click copies.
window.__clip = [];
if (navigator.clipboard) navigator.clipboard.writeText = async (t) => { window.__clip.push(t); };
if (navigator.storage) {
  navigator.storage.persist = async () => sessionStorage.getItem('noPersist') !== '1';
  navigator.storage.persisted = async () => false;
}
window.T = {
  // A "section": a card in the main panel, or the open dialog (titled by its h2).
  sec: (title) => [...document.querySelectorAll('main section, dialog[open]')].find((s) => s.querySelector('h2')?.textContent.trim().startsWith(title)),
  dlg: () => document.querySelector('dialog[open]'),
  btn: (scope, text) => [...scope.querySelectorAll('button')].find((b) => b.textContent.trim() === text),
  inp: (scope, ph) => [...scope.querySelectorAll('input')].find((i) => i.placeholder.includes(ph)),
  set(scope, ph, v) { const i = this.inp(scope, ph); if (!i) throw new Error('no input ' + ph); i.value = v; i.dispatchEvent(new Event('input', { bubbles: true })); },
  pick(scope, idx, v) { const s = scope.querySelectorAll('select')[idx]; const o = [...s.options].find((o) => o.value === v || o.textContent === v); if (!o) throw new Error('no option ' + v); s.value = o.value; s.dispatchEvent(new Event('change', { bubbles: true })); },
  check(scope, label, on = true) { const l = [...scope.querySelectorAll('label')].find((l) => l.textContent.includes(label)); l.querySelector('input').checked = on; l.querySelector('input').dispatchEvent(new Event('change', { bubbles: true })); },
  click(scope, text) { const b = this.btn(scope, text); if (!b) throw new Error('no button ' + text); if (b.disabled) throw new Error('button disabled: ' + text); b.click(); },
  // Main tabs (Channels, Tx, Log, Settings) and, inside Settings, a second strip of sections.
  tab(name) { const b = [...document.querySelectorAll('#tabs button')].find((b) => (b.getAttribute('aria-label') || '').toLowerCase() === name); if (!b) throw new Error('no tab ' + name); b.click(); },
  sub(name) { const b = [...document.querySelectorAll('#sections button')].find((b) => b.textContent.trim().toLowerCase() === name); if (!b) throw new Error('no section ' + name); b.click(); },
  mode: () => document.querySelector('.page').dataset.mode,
  text: () => document.querySelector('main').textContent,
  toasts: () => [...document.querySelectorAll('.toast .msg')].map((m) => m.textContent.trim()),
  clearToasts: () => document.querySelectorAll('.toast .close').forEach((b) => b.click()),
};`;
await cdp("Page.addScriptToEvaluateOnNewDocument", { source: HELPERS });

const evaluate = async (expression) => {
  const r = await cdp("Runtime.evaluate", {
    expression,
    awaitPromise: true,
    returnByValue: true,
  });
  if (r.exceptionDetails)
    throw new Error(
      r.exceptionDetails.exception?.description ?? r.exceptionDetails.text,
    );
  return r.result.value;
};
const waitFor = async (expr, what = expr, ms = 20000) => {
  const end = Date.now() + ms;
  let last;
  while (Date.now() < end) {
    try {
      if (await evaluate(`!!(${expr})`)) return;
    } catch (e) {
      last = e;
    }
    await new Promise((r) => setTimeout(r, 50));
  }
  throw new Error(
    `timed out waiting for: ${what}${last ? ` (${last.message})` : ""}\n--- page text ---\n${await evaluate("document.body.innerText").catch(() => "?")}`,
  );
};
// A real load. A URL differing only in its hash navigates within the document,
// which fires no load event (no `loaderId`): reload it instead.
const navigate = async (url) => {
  const loaded = new Promise((ok) =>
    listeners.push(
      (m) =>
        m.method === "Page.loadEventFired" && m.sessionId === sessionId && ok(),
    ),
  );
  const { loaderId } = await cdp("Page.navigate", { url });
  if (!loaderId) await cdp("Page.reload");
  await loaded;
};
const goto = async (url) => {
  await navigate(url);
  await waitFor(`document.querySelector('#tabs button')`, "app shell");
};
const goto0 = async (url) => {
  await navigate(url);
  await waitFor(`document.querySelector('.page')`, "app shell");
};
const shot = async (name) => {
  if (!SHOTS) return;
  fs.mkdirSync(SHOTS, { recursive: true });
  const { data } = await cdp("Page.captureScreenshot", { format: "png" });
  fs.writeFileSync(
    path.join(SHOTS, `${name}.png`),
    Buffer.from(data, "base64"),
  );
};

const sec = (title, body) =>
  evaluate(
    `(() => { const s = T.sec(${JSON.stringify(title)}); if (!s) throw new Error('no section ${title}'); ${body} })()`,
  );
const text = () => evaluate(`T.text()`);

// Settings is a main tab with its own strip of sections; everything else is "use".
const settings = async (section) => {
  if ((await evaluate(`T.mode()`)) !== "settings")
    await evaluate(`T.tab('settings')`);
  await evaluate(`T.sub(${JSON.stringify(section)})`);
};
const use = async (tab) => evaluate(`T.tab(${JSON.stringify(tab)})`);
// Wizard helpers: a page's tile, and the Next/finish buttons.
const tile = (title, kind) =>
  sec(
    title,
    `const t = s.querySelector('[data-kind=${kind}]'); if (!t) throw new Error('no tile ${kind}'); t.click()`,
  );
const press = (title, btn) => sec(title, `T.click(s, ${JSON.stringify(btn)})`);
const setMode = async (role) => {
  await settings("mode");
  await sec("Mode", `T.click(s, 'Edit')`);
  await tile("Edit mode", role);
  await press("Edit mode", "Save");
  await waitFor(`T.sec('Mode')`, "back to the read view");
};
// The open dialog, as a scope for `body` (which sees it as `s`).
const dlg = (body) =>
  evaluate(
    `(() => { const s = T.dlg(); if (!s) throw new Error('no open dialog'); ${body} })()`,
  );
const row1 = `T.sec('Channels').querySelector('tbody[data-lines] tr')`;

// --- the tests ----------------------------------------------------------------

const results = [];
const test = async (name, fn) => {
  problems = [];
  await evaluate(`window.T?.clearToasts?.()`).catch(() => {});
  try {
    await fn();
    if (problems.length)
      throw new Error(`page problems:\n  ${problems.join("\n  ")}`);
    results.push([name, true]);
    console.log(`ok   ${name}`);
  } catch (e) {
    results.push([name, false]);
    console.log(
      `FAIL ${name}\n     ${String(e.message).replaceAll("\n", "\n     ")}`,
    );
  }
};
const expect = (cond, msg) => {
  if (!cond) throw new Error(msg);
};
const errShown = `!!document.querySelector('.toast.error')`;
const toastIs = (t) => `T.toasts().includes(${JSON.stringify(t)})`;
const toastHas = (t) =>
  `T.toasts().some((x) => x.includes(${JSON.stringify(t)}))`;

await test("first load: a logo splash shows while the wasm engine downloads, then the app replaces it", async () => {
  // Hold the wasm request. This origin has no service worker yet, so this is
  // a genuine first load.
  let held = null;
  listeners.push((m) => {
    if (m.method === "Fetch.requestPaused" && m.sessionId === sessionId)
      held = m.params.requestId;
  });
  await cdp("Fetch.enable", { patterns: [{ urlPattern: "*.wasm" }] });
  cdp("Page.navigate", { url: SITE });
  const end = Date.now() + 20000;
  while (held === null && Date.now() < end)
    await new Promise((r) => setTimeout(r, 50));
  expect(held !== null, "the page requested the wasm");
  await waitFor(
    `document.querySelector('.splash') && getComputedStyle(document.querySelector('.splash')).opacity === '1'`,
    "splash visible",
  );
  const s = await evaluate(`({
    logo: !!document.querySelector('.splash img') && document.querySelector('.splash img').naturalWidth > 0,
    text: document.querySelector('.splash').textContent,
    app: !!document.querySelector('#tabs'),
  })`);
  expect(s.logo, "the splash shows the logo image");
  expect(
    s.text.includes("Subbit console") && s.text.includes("Loading"),
    `splash text: ${s.text}`,
  );
  expect(!s.app, "the app is not mounted yet");
  await shot("splash");
  await cdp("Fetch.continueRequest", { requestId: held });
  await cdp("Fetch.disable");
  await waitFor(
    `document.querySelector('.page')`,
    "app mounted after the wasm arrived",
  );
  expect(
    await evaluate(`!document.querySelector('.splash')`),
    "splash replaced by the app",
  );
});

await test("first run (no store): the setup wizard is the whole app; Start new, then Finish with nothing else filled in", async () => {
  expect(
    await evaluate(
      `!document.querySelector('#tabs') && !document.querySelector('nav') && !!T.sec('Welcome to the Subbit console')`,
    ),
    "only the wizard: no navbar, no tabs",
  );
  const w = await evaluate(`T.sec('Welcome').textContent`);
  expect(
    w.includes("Start new") && w.includes("Import existing"),
    `start page offers both: ${w}`,
  );
  expect(
    await sec(
      "Welcome",
      `return !T.btn(s, 'Cancel') && T.btn(s, 'Next').disabled`,
    ),
    "no Cancel (nothing to go back to) and Next waits for a choice",
  );
  expect(
    await evaluate(`Object.keys(localStorage).length === 0`),
    "nothing is stored until setup finishes",
  );
  expect(
    await evaluate(`location.hash === ''`),
    "the wizard is not a place: no hash",
  );
  await tile("Welcome", "new");
  await press("Welcome", "Next");
  await waitFor(
    `T.sec('Welcome').textContent.includes('Step 2 of')`,
    "Floe page",
  );
  await shot("setup-floe");
  await press("Welcome", "Finish"); // incomplete is fine: every field but the Floe is optional
  await waitFor(`document.querySelector('#tabs button')`, "the app opens");
  expect(
    await evaluate(`Object.keys(localStorage).length > 0`),
    "a store now exists",
  );
  await waitFor(
    `location.hash.startsWith('#/channels')`,
    "and the address bar shows where you are",
  );
});

await test("loads cleanly in use mode: three tabs (Log included) and a cog Settings button", async () => {
  await goto(SITE);
  expect(
    await evaluate(`!document.querySelector('.toast')`),
    "no message before anything has happened (no stray 'ready')",
  );
  const tabs = await evaluate(
    `[...document.querySelectorAll('#tabs button')].map((b) => b.textContent.trim())`,
  );
  expect(tabs.join() === "Channels,Tx,Log,Settings", `tabs: ${tabs}`);
  expect((await evaluate(`T.mode()`)) === "use", "starts in use mode");
  const gs = await evaluate(`T.sec('Getting started')?.textContent ?? ''`);
  expect(
    gs.includes("Add provider") && gs.includes("Connect wallet"),
    `first run shows what is missing: ${gs}`,
  );
  const shell = await (await fetch(SITE)).text();
  expect(
    shell.includes("Loading the console"),
    "index.html has a loading placeholder",
  );
  const sw = await (await fetch(SITE + "sw.js")).text();
  expect(
    sw.includes("SKIP_WAITING"),
    "service worker waits for the user before taking over (no silent update)",
  );
  expect(
    await evaluate(
      `(() => { const b = [...document.querySelectorAll('#tabs button')].find((b) => b.getAttribute('aria-label') === 'Settings'); return !!b && !!b.querySelector('svg') && !document.querySelector('header button:not(.conn)'); })()`,
    ),
    "Settings is a cog in the navbar; the header has only status icons",
  );
  expect(
    !(await evaluate(
      `[...document.querySelectorAll('button')].some((b) => b.textContent === 'Load test store')`,
    )),
    "dev-store button shown with no dev store",
  );
});

await test("settings is a navbar tab with its own sections, read-only until you Edit", async () => {
  await evaluate(`T.tab('settings')`);
  await waitFor(`T.mode() === 'settings'`, "settings tab");
  const tabs = await evaluate(
    `[...document.querySelectorAll('#sections button')].map((b) => b.textContent.trim())`,
  );
  expect(
    tabs.join() ===
      "Connections,Mode,Display,Wallet,Providers,Assets,Keys,Validators,Data",
    `sections: ${tabs}`,
  );
  expect(
    !(await evaluate(
      `!!document.querySelector('main input[placeholder*="floe.example.com"]')`,
    )),
    "view mode has no store form fields (live view settings aside)",
  );
  await sec("Connections", `T.click(s, 'Edit')`);
  await waitFor(`T.sec('Edit connections')`, "edit form");
  expect(
    await evaluate(`!T.sec('Edit connections').textContent.includes('Step ')`),
    "no branching, so one page",
  );
  await shot("settings-edit");
  await press("Edit connections", "Cancel");
  await waitFor(
    `T.sec('Connections') && !T.sec('Edit connections')`,
    "back to the read view",
  );
  await shot("settings");
  await use("channels");
  await waitFor(
    `T.mode() === 'use' && !document.querySelector('#sections')`,
    "leaving the Settings tab drops its sections",
  );
});

await test("routing: the hash follows the app and the app follows the hash; Back walks back", async () => {
  const hash = () => evaluate(`location.hash`);
  await use("tx");
  expect((await hash()) === "#/tx", `tx: ${await hash()}`);
  await settings("keys");
  expect(
    (await hash()) === "#/settings/keys",
    `settings section: ${await hash()}`,
  );
  await evaluate(`history.back()`);
  await waitFor(
    `location.hash !== '#/settings/keys' && T.mode() === 'settings'`,
    "Back to the previous settings place",
  );
  await evaluate(`history.back()`);
  await waitFor(
    `location.hash === '#/tx' && T.sec('Queue')`,
    "Back again: the Tx tab",
  );
  await evaluate(`history.forward(); history.forward()`);
  await waitFor(
    `location.hash === '#/settings/keys' && T.sec('Keys')`,
    "Forward restores it",
  );
  // typing/following a link
  await evaluate(`location.hash = '#/settings/providers'`);
  await waitFor(
    `T.sec('Providers') && !T.sec('Keys')`,
    "a changed hash moves the app",
  );
  // a fresh load lands where the link says
  await cdp("Page.navigate", { url: "about:blank" });
  await new Promise((r) => setTimeout(r, 300));
  await goto0(SITE + "#/settings/assets");
  await waitFor(
    `T.sec('Asset classes')`,
    "a link opens the right settings section on load",
  );
  // nonsense falls back to where the app is
  await evaluate(`location.hash = '#/nonsense'`);
  await waitFor(
    `location.hash === '#/settings/assets'`,
    "an unknown hash is replaced by the current place",
  );
  await evaluate(`location.hash = '#/log'`);
  await waitFor(`T.mode() === 'log' || T.sec('Log')`, "#/log opens the Log");
  await use("channels");
});

await test("help (?): expanded by default for newcomers; a setting folds it all; each (?) still toggles", async () => {
  await settings("connections");
  const q = `T.sec('Connections').querySelector('.info-btn')`;
  expect(await evaluate(`!!${q}`), "Floe has a (?)");
  expect(await evaluate(`${q}.title.length > 10`), "tooltip text on hover");
  await waitFor(
    `T.sec('Connections').querySelector('.tip')`,
    "help shown by default",
  );
  await evaluate(`${q}.click()`);
  await waitFor(
    `!T.sec('Connections').querySelector('.tip')`,
    "a click folds it",
  );
  // Advanced users: fold help everywhere.
  await settings("display");
  await sec("Display", `T.check(s, 'expand help by default', false)`);
  expect(
    await evaluate(`!T.sec('Display').querySelector('.help.open')`),
    "Display's explanations folded",
  );
  await settings("connections");
  expect(
    await evaluate(`!T.sec('Connections').querySelector('.tip')`),
    "folded on Floe too",
  );
  await evaluate(`${q}.click()`);
  await waitFor(
    `T.sec('Connections').querySelector('.tip')`,
    "one (?) still opens",
  );
  await settings("display");
  await sec("Display", `T.check(s, 'expand help by default', true)`);
});

await test("show logs: on by default, a toggle in Display hides the Log tab, and it persists", async () => {
  const tabs = () =>
    evaluate(
      `[...document.querySelectorAll('#tabs button')].map((b) => b.textContent.trim())`,
    );
  const setLogs = async (on) => {
    await settings("display");
    await sec("Display", `T.check(s, 'show logs', ${on})`);
  };
  await use("channels");
  expect((await tabs()).includes("Log"), "Log tab shown by default");
  await use("log");
  expect(await evaluate(`!!T.sec("Log")`), "the Log view renders");
  await setLogs(false);
  await use("channels");
  expect(!(await tabs()).includes("Log"), "Log tab hidden");
  await evaluate(`location.hash = '#/log'`);
  await waitFor(
    `location.hash.startsWith('#/channels')`,
    "#/log without the Log tab falls back",
  );
  await goto(SITE);
  expect(!(await tabs()).includes("Log"), "preference survives a reload");
  await setLogs(true);
  await use("channels");
  await waitFor(
    `[...document.querySelectorAll('#tabs button')].some((b) => b.textContent.trim() === 'Log')`,
    "Log tab back",
  );
});

// The Display "Poll channels every" select: its labels and its chosen value.
const pollSelect = `[...T.sec('Display').querySelectorAll('label')].find((l) => l.textContent.includes('Poll channels every')).querySelector('select')`;
const pollSet = async (label) => {
  await settings("display");
  await evaluate(
    `(() => { const s = ${pollSelect}; const o = [...s.options].find((o) => o.textContent.trim() === ${JSON.stringify(label)}); s.value = o.value; s.dispatchEvent(new Event('change', { bubbles: true })); })()`,
  );
  await waitFor(
    `${pollSelect}.selectedOptions[0].textContent.trim() === ${JSON.stringify(label)}`,
    `poll setting ${label}`,
  );
};

await test("display: polling is off/15s/30s/1m/5m, 30s by default", async () => {
  await settings("display");
  expect(
    (await evaluate(
      `[...${pollSelect}.options].map((o) => o.textContent.trim()).join(',')`,
    )) === "off,15s,30s,1m,5m",
    "poll choices",
  );
  expect(
    (await evaluate(`${pollSelect}.selectedOptions[0].textContent.trim()`)) ===
      "30s",
    "30s by default",
  );
  await pollSet("off"); // keeps the rest of the run free of background syncs
});

await test("settings: point Floe at the mock (one page)", async () => {
  await settings("connections");
  await sec("Connections", `T.click(s, 'Edit')`);
  await sec(
    "Edit connections",
    `T.set(s, 'floe.example.com', ${JSON.stringify(MOCK)});`,
  );
  expect(
    await evaluate(`!T.sec('Edit connections').textContent.includes('Step ')`),
    "address and network are one page",
  );
  await press("Edit connections", "Save");
  await waitFor(
    `document.querySelector('#conn button.conn').title.includes('127.0.0.1')`,
    "conn header",
  );
});

await test("keys: add the owner key, derived consumer + iou appear", async () => {
  await settings("keys");
  await sec("Keys", `T.click(s, 'Add key…')`);
  await sec(
    "Add key",
    `T.set(s, 'label', 'alice'); T.check(s, 'consumer'); T.check(s, 'iou key');`,
  );
  await tile("Add key", "import");
  await sec("Add key", `T.set(s, 'hex key', ${JSON.stringify(seed7)});`);
  await press("Add key", "Add");
  await waitFor(`T.sec('Keys')?.textContent.includes('alice')`, "alice listed");
  expect(
    (await text()).includes("alice:"),
    "consumers/iou lists should show derived alice entries",
  );
});

await test("keys: generate shows the secret once", async () => {
  await sec("Keys", `T.click(s, 'Add key…')`);
  await sec("Add key", `T.set(s, 'label', 'gen');`);
  await tile("Add key", "generate");
  await press("Add key", "Add");
  await waitFor(`T.sec('Key: gen')`, "secret card");
  const hex = await sec(
    "Key: gen",
    `return s.querySelector('pre').textContent`,
  );
  expect(/^[0-9a-f]{64}$/.test(hex), `seed: ${hex}`);
  await sec("Key: gen", `T.click(s, 'Done')`);
  await waitFor(`!T.sec('Key: gen')`, "secret dismissed");
  // ...and can be revealed again later.
  await sec(
    "Keys",
    `[...s.querySelectorAll('li')].find((li) => li.querySelector('.t').textContent === 'gen').querySelector('button').click()`,
  );
  await waitFor(`T.sec('Key: gen')`, "revealed card");
  const again = await sec(
    "Key: gen",
    `return s.querySelector('pre').textContent`,
  );
  expect(again === hex, `revealed ${again}, generated ${hex}`);
  await sec("Key: gen", `T.click(s, 'Done')`);
  await waitFor(`!T.sec('Key: gen')`, "secret dismissed");
});

await test("asset classes: branch on kind; override lovelace; example text", async () => {
  await settings("assets");
  await sec("Asset classes", `T.click(s, 'Add asset class…')`);
  await sec(
    "Add asset class",
    `T.set(s, 'symbol', 'usd'); T.set(s, 'decimals', '2');`,
  );
  await tile("Add asset class", "token");
  await press("Add asset class", "Next"); // the token page exists only for a token
  await sec(
    "Add asset class",
    `T.set(s, 'asset hash', ${JSON.stringify("01".repeat(28))}); T.set(s, 'asset name', '5553444d');`,
  );
  await press("Add asset class", "Add");
  await waitFor(
    `T.sec('Asset classes')?.textContent.includes('e.g. 123,456.78 usd')`,
    "usd class",
  );
  // Lovelace has no token page: the form is one page shorter.
  await sec("Asset classes", `T.click(s, 'Add asset class…')`);
  await sec(
    "Add asset class",
    `T.set(s, 'symbol', 'ada'); T.set(s, 'decimals', '6');`,
  );
  await tile("Add asset class", "lovelace");
  await waitFor(
    `!T.sec('Add asset class').textContent.includes('Step ')`,
    "lovelace: one page, no token page",
  );
  await press("Add asset class", "Add");
  await waitFor(
    `T.sec('Asset classes')?.textContent.includes('e.g. 12.345678 ada')`,
    "ada override",
  );
  await sec("Asset classes", `T.click(s, 'Add asset class…')`);
  await sec(
    "Add asset class",
    `T.set(s, 'symbol', 'bad symbol'); T.set(s, 'decimals', '2');`,
  );
  await tile("Add asset class", "lovelace");
  await press("Add asset class", "Add");
  await waitFor(errShown, "validation error surfaced");
  expect(
    await evaluate(`!!T.sec('Add asset class')`),
    "form stays open on error",
  );
  await shot("assets");
  await press("Add asset class", "Cancel");
});

await test("providers: hand-entered terms are saved", async () => {
  await settings("providers");
  await sec("Providers", `T.click(s, 'Add provider…')`);
  await sec(
    "Add provider",
    `T.set(s, 'label', 'demo'); T.set(s, 'provider.example.com', 'https://p.example');`,
  );
  await tile("Add provider", "manual");
  await press("Add provider", "Next");
  await sec(
    "Add provider",
    `T.set(s, 'provider vkh', ${JSON.stringify("02".repeat(28))});`,
  );
  await press("Add provider", "Add");
  await waitFor(
    `T.sec('Providers')?.textContent.includes('demo: https://p.example (terms known)')`,
    "provider listed",
  );
  // Configured means: a provider with terms. Hand-entered ones count.
  const title = `[...document.querySelectorAll('#conn button.conn')].find((b) => b.title.startsWith('Providers')).title`;
  expect(
    !(await evaluate(title)).includes("not configured"),
    `providers status: ${await evaluate(title)}`,
  );
});

await test("status: a check that is off says off, not not configured", async () => {
  const tip = (name) =>
    evaluate(
      `[...document.querySelectorAll('#conn button.conn')].find((b) => b.title.startsWith(${JSON.stringify(name)})).title`,
    );
  await settings("connections");
  await sec("Connections", `T.check(s, 'check on startup', false)`);
  await goto(SITE);
  await waitFor(`document.querySelector('#conn button.conn')`, "header");
  await waitFor(
    `document.querySelector('#conn button.conn.off')`,
    "an off icon",
  );
  expect(
    (await tip("Providers")).includes("Providers: off"),
    await tip("Providers"),
  );
  expect((await tip("Floe")).includes(": off"), await tip("Floe"));
  await settings("connections");
  await sec("Connections", `T.check(s, 'check on startup', true)`);
});

await test("channels: refresh via mock Floe shows my channel with formatted amounts", async () => {
  const before = mockHits;
  await use("channels");
  await evaluate(`T.click(T.sec('Channels'), 'Refresh')`);
  await waitFor(row1, "a channel row");
  // Rows render as the lineage lands; a row's actions come with Floe's live
  // set, which the sync worker fetches alongside.
  await waitFor(`/Add\\s*Close/.test(${row1}.innerText)`, "the row's actions");
  expect(mockHits > before, "mock Floe was queried");
  // The header shows a status icon per connection; a sync that worked turns
  // Floe green; the index (optional, not set here) has none.
  await waitFor(
    `document.querySelector('#conn button.conn')?.classList.contains('ok')`,
    "Floe icon ok",
  );
  expect(
    await evaluate(
      `(() => { const b = [...document.querySelectorAll('#conn button.conn')]; return b.length === 3 && !b.some((x) => x.title.startsWith('Index')) })()`,
    ),
    "three icons: no index while it is unset",
  );
  const row = await evaluate(`${row1}.innerText`);
  expect(row.includes("★") && row.includes("alice"), `mine + labelled: ${row}`);
  expect(
    /Opened/.test(row) && /\b5\s*ada/.test(row) && /0\s*ada/.test(row),
    `state in columns, the unit on funds and subbed (asset class): ${row}`,
  );
  // Finality is implicit: only a not-yet-final row says "pending".
  expect(!row.includes("final"), `no finality text: ${row}`);
  expect(/Add\s*Close/.test(row), `actions: ${row}`);
  await shot("channels");
});

await test("polling: at 15s a sync happens without Refresh; off stops them", async () => {
  await pollSet("15s");
  await use("channels");
  await waitFor(`!T.text().includes('fetching live')`, "no sync running");
  await waitFor(`T.text().includes('next poll in')`, "countdown shown");
  const before = mockHits;
  const end = Date.now() + 40000;
  while (mockHits === before && Date.now() < end)
    await new Promise((r) => setTimeout(r, 500));
  expect(mockHits > before, "mock Floe queried by a poll, no click");
  await pollSet("off");
  await use("channels");
  await waitFor(`T.text().includes('polling off')`, "polling off shown");
  await waitFor(`!T.text().includes('fetching live')`, "poll sync done");
  const quiet = mockHits;
  await new Promise((r) => setTimeout(r, 8000));
  expect(mockHits === quiet, "no polls while off");
});

await test("channels: shows freshness, scope, search, groups, and the wallet prompt", async () => {
  const t = await text();
  expect(t.includes("last updated"), `freshness: ${t}`);
  // Scope defaults to mine; the one mock channel is mine and open.
  const scopes = await sec(
    "Channels",
    `return [...s.querySelectorAll('[aria-label=Scope] button')].map((b) => b.textContent.trim() + ':' + b.getAttribute('aria-pressed')).join()`,
  );
  expect(
    scopes === "mine:true,known:false,all on chain:false",
    `scope control: ${scopes}`,
  );
  expect(
    await sec("Channels", `return !!s.querySelector('input[type=search]')`),
    "one search box",
  );
  const groups = await sec(
    "Channels",
    `return [...s.querySelectorAll('tbody.grp')].map((g) => g.textContent.trim()).join()`,
  );
  expect(groups === "open (1)", `empty groups are not shown: ${groups}`);
  expect(
    !/hidden by|Pending|pending \d/.test(t),
    `no filter chips remain: ${t}`,
  );
  expect(t.includes("Getting started"), `getting-started card shown: ${t}`);
  expect(
    await sec(
      "Getting started",
      `return s.querySelectorAll('li.done').length === 2 && s.querySelectorAll('li:not(.done) button').length === 1 && !T.btn(s, 'Add provider')`,
    ),
    "provider step ticked off; only the wallet step still has a button",
  );
  await sec("Getting started", `T.click(s, 'Connect wallet')`);
  await waitFor(
    `T.mode() === 'settings' && T.sec('Wallet')`,
    "step button jumps to Settings → Wallet",
  );
  await use("channels");
  await waitFor(row1, "the row is still listed");
});

// Type into the search box the way a person does.
const searchFor = (q) =>
  sec(
    "Channels",
    `const i = s.querySelector('input[type=search]'); i.value = ${JSON.stringify(q)}; i.dispatchEvent(new Event('input', { bubbles: true }))`,
  );

await test("channels: scope buttons go in the route and widen the list", async () => {
  await use("channels");
  for (const [label, scope] of [
    ["known", "known"],
    ["all on chain", "all"],
  ]) {
    await sec("Channels", `T.click(s, ${JSON.stringify(label)})`);
    await waitFor(
      `location.hash.includes('scope=${scope}')`,
      `scope=${scope} in the route`,
    );
    await waitFor(
      `T.sec('Channels').querySelector('[aria-pressed=true]').textContent.trim() === ${JSON.stringify(label)}`,
      `${label} is pressed`,
    );
    // mine ⊂ known ⊂ all: my channel stays.
    await waitFor(row1, `my channel under ${label}`);
  }
  await sec("Channels", `T.click(s, 'mine')`);
  await waitFor(`!location.hash.includes('scope=')`, "mine is the default");
});

await test("channels: a search that hides everything says so, and Clear search undoes it", async () => {
  await use("channels");
  await searchFor("zzz-no-such");
  await waitFor(
    `location.hash.includes('q=zzz-no-such')`,
    "the search is in the route",
  );
  await waitFor(
    `T.sec('Channels').textContent.includes('1 hidden by the search')`,
    "the empty list names what hid the channel",
  );
  expect(
    await evaluate(`!T.sec('Channels').querySelector('tbody[data-lines]')`),
    "no rows",
  );
  await sec("Channels", `T.click(s, 'Clear search')`);
  await waitFor(`!location.hash.includes('q=')`, "cleared from the route");
  await waitFor(row1, "the row is back");
  expect(
    await sec(
      "Channels",
      `return s.querySelector('input[type=search]').value === ''`,
    ),
    "the box is empty again",
  );
  // A matching search keeps the row: tag text, hex and provider all count.
  await searchFor("e2e");
  await waitFor(`location.hash.includes('q=e2e')`, "route follows the box");
  await waitFor(row1, "tag text matches");
  await searchFor("");
  await waitFor(
    `!location.hash.includes('q=')`,
    "empty search leaves the route",
  );
});

await test("channels: header clicks sort, reverse, then return to the default", async () => {
  await use("channels");
  const th = (name) =>
    `[...T.sec('Channels').querySelectorAll('th')].find((h) => h.textContent.trim().startsWith(${JSON.stringify(name)}))`;
  const click = (name) =>
    evaluate(`${th(name)}.querySelector('button').click()`);
  const aria = (name) => evaluate(`${th(name)}.getAttribute('aria-sort')`);
  expect((await aria("Tag")) === "none", "no sort by default");
  await click("Tag");
  await waitFor(`location.hash.includes('sort=tag')`, "sort=tag in the route");
  expect(
    (await aria("Tag")) === "ascending",
    `ascending: ${await aria("Tag")}`,
  );
  expect((await aria("State")) === "none", "other headers stay unsorted");
  await click("Tag");
  await waitFor(`location.hash.includes('rev=1')`, "second click reverses");
  expect((await aria("Tag")) === "descending", "descending");
  await click("Tag");
  await waitFor(
    `!location.hash.includes('sort=') && !location.hash.includes('rev=')`,
    "third click returns to the default order",
  );
  expect((await aria("Tag")) === "none", "default again");
  await click("Recent");
  await waitFor(`location.hash.includes('sort=recent')`, "recent sorts too");
  await click("Recent");
  await click("Recent");
  await waitFor(`!location.hash.includes('sort=')`, "and clears");
  const phoneSort = `T.sec('Channels').querySelector('.phone-sort')`;
  expect(
    await evaluate(`getComputedStyle(${phoneSort}).display === 'none'`),
    "no sort select where the header shows",
  );
  // A phone has the same sort: the header is hidden, a select and a toggle stand in.
  await cdp("Emulation.setDeviceMetricsOverride", {
    width: 360,
    height: 740,
    deviceScaleFactor: 2,
    mobile: true,
  });
  await new Promise((r) => setTimeout(r, 300));
  try {
    expect(
      await evaluate(`getComputedStyle(${phoneSort}).display !== 'none'`),
      "sort select shown on a phone",
    );
    await evaluate(`(() => { const s = ${phoneSort}.querySelector('select');
      s.value = 'provider'; s.dispatchEvent(new Event('change', { bubbles: true })); })()`);
    await waitFor(
      `location.hash.includes('sort=provider')`,
      "the select sorts",
    );
    await waitFor(`${phoneSort}.querySelector('button')`, "direction toggle");
    await evaluate(`${phoneSort}.querySelector('button').click()`);
    await waitFor(`location.hash.includes('rev=1')`, "the toggle reverses");
    await evaluate(`(() => { const s = ${phoneSort}.querySelector('select');
      s.value = ''; s.dispatchEvent(new Event('change', { bubbles: true })); })()`);
    await waitFor(
      `!location.hash.includes('sort=') && !location.hash.includes('rev=')`,
      "back to the default",
    );
  } finally {
    await cdp("Emulation.clearDeviceMetricsOverride");
    await new Promise((r) => setTimeout(r, 300));
  }
});

await test("mobile: nothing scrolls sideways at 360px, tables stack as cards", async () => {
  await cdp("Emulation.setDeviceMetricsOverride", {
    width: 360,
    height: 740,
    deviceScaleFactor: 2,
    mobile: true,
  });
  await new Promise((r) => setTimeout(r, 300)); // let media queries settle
  try {
    const fits = async (label) => {
      const [sw, cw] = await evaluate(
        `[document.documentElement.scrollWidth, document.documentElement.clientWidth]`,
      );
      const wide =
        sw <= cw
          ? ""
          : await evaluate(
              `[...document.querySelectorAll('body *')].filter((e) => e.getBoundingClientRect().right > document.documentElement.clientWidth + 1).slice(0, 4).map((e) => e.tagName + '.' + e.className).join(' | ')`,
            );
      expect(
        sw <= cw,
        `${label} overflows: scrollWidth ${sw} > ${cw}: ${wide}`,
      );
      await shot(`mobile-${label}`);
    };
    for (const name of ["channels", "tx"]) {
      await use(name);
      await fits(name);
    }
    for (const name of [
      "connections",
      "mode",
      "display",
      "wallet",
      "providers",
      "assets",
      "keys",
      "validators",
      "data",
    ]) {
      await settings(name);
      await fits(name);
    }
    await use("channels");
    const display = await evaluate(
      `getComputedStyle(document.querySelector('main tbody[data-lines] tr td')).display`,
    );
    expect(display === "flex", `cell display on mobile: ${display}`);
    const nav = await evaluate(
      `(() => { const n = document.querySelector('#tabs'); const r = n.getBoundingClientRect(); return { pos: getComputedStyle(n).position, bottom: r.bottom, h: innerHeight } })()`,
    );
    expect(
      nav.pos === "fixed" && Math.abs(nav.bottom - nav.h) < 2,
      `nav is fixed to the bottom on a phone: ${JSON.stringify(nav)}`,
    );
  } finally {
    await cdp("Emulation.clearDeviceMetricsOverride");
  }
});

// Whether the Display tab's checkbox labelled `label` is ticked.
const checked = (label) =>
  `[...T.sec('Display').querySelectorAll('label')].find((l) => l.textContent.includes(${JSON.stringify(label)})).querySelector('input').checked`;
const tagToggle = `${row1}.querySelector('[data-tag-toggle]')`;
const tagHex = Buffer.from("e2e-tag").toString("hex");
// Flip row1's tag and wait for the flip to land.
const flipTag = async (toText) => {
  await evaluate(`${tagToggle}.click()`);
  await waitFor(
    `${toText ? "" : "!"}${row1}.innerText.includes('e2e-tag')`,
    toText ? "tag shown as text" : "tag shown as hex",
  );
};
const tagOverridden = () => evaluate(`${tagToggle}.classList.contains('set')`);
const setTagsAsText = async (on) => {
  await settings("display");
  await sec("Display", `T.check(s, 'tags as text', ${on})`);
  await waitFor(`${checked("tags as text")} === ${on}`, "the setting took");
  await use("channels");
};

await test("channels: tag toggle is a muted icon before the tag, flips text/hex, is remembered", async () => {
  const t = await evaluate(`${row1}.innerText`);
  expect(t.includes(tagHex), `hex by default: ${t}`);
  const b = await evaluate(`(() => {
    const b = ${tagToggle};
    const cs = getComputedStyle(b);
    const tag = b.closest('td').querySelector('.mono');
    return {
      text: b.textContent.trim(),
      icon: !!b.querySelector('svg'),
      before: !!(b.compareDocumentPosition(tag) & Node.DOCUMENT_POSITION_FOLLOWING),
      border: cs.borderTopWidth,
      opacity: parseFloat(cs.opacity),
      title: b.title,
      name: b.getAttribute('aria-label'),
    };
  })()`);
  expect(b.icon && b.text === "", `icon only: ${JSON.stringify(b)}`);
  expect(b.before, "the toggle comes before the tag");
  expect(b.border === "0px" && b.opacity < 0.7, `muted: ${JSON.stringify(b)}`);
  expect(
    b.title === "Show as text (best effort)" && b.name === b.title,
    `says text is lossy, has a name: ${JSON.stringify(b)}`,
  );
  expect(!(await tagOverridden()), "following the default");
  await flipTag(true);
  expect(await tagOverridden(), "text is an override of the hex default");
  expect(
    (await evaluate(`${tagToggle}.title`)).startsWith("Show as hex"),
    "the title says what a click does",
  );
  await flipTag(false);
  expect(!(await tagOverridden()), "back on the default: no override");
  await flipTag(true);
});

await test("channels: the global tag default (Settings → Mode) moves every tag; a channel's own choice wins", async () => {
  // row1 is overridden to text; flip it back so it follows the default.
  await flipTag(false);
  await setTagsAsText(true);
  await waitFor(
    `${row1}.innerText.includes('e2e-tag')`,
    "the default shows text",
  );
  expect(!(await tagOverridden()), "following the (text) default");
  await flipTag(false);
  expect(await tagOverridden(), "hex is now the override");
  await setTagsAsText(false);
  expect(
    !(await evaluate(`${row1}.innerText`)).includes("e2e-tag") &&
      !(await tagOverridden()),
    "under a hex default, the channel's hex is no longer an exception",
  );
  // Persisted with the store: a reload keeps the default.
  await setTagsAsText(true);
  await goto(SITE);
  await use("channels");
  await waitFor(
    `${row1} && ${row1}.innerText.includes('e2e-tag') === false`,
    "row after reload",
  );
  await settings("display");
  expect(
    await evaluate(checked("tags as text")),
    "the default survived a reload",
  );
  await setTagsAsText(false);
});

await test("channels: a channel has its own page (#/channel/<keytag>); Back returns to the list as it was", async () => {
  await use("channels");
  // A scope and an order: both go into the route's query.
  await sec("Channels", `T.click(s, 'known')`);
  await waitFor(`location.hash.includes('scope=known')`, "scope in the route");
  await waitFor(`${row1}.querySelector('[data-details]')`, "a details button");
  // Labels copy the key behind them.
  expect(
    !(await evaluate(
      `${row1}.querySelector('.mono.copy').title.startsWith('alice')`,
    )),
    "the consumer label copies its key, not the label",
  );
  await evaluate(`${row1}.querySelector('[data-details]').click()`);
  await waitFor(
    `location.hash.startsWith('#/channel/')`,
    "the channel's route",
  );
  const page = `document.querySelector('section.channel-page')`;
  await waitFor(
    `${page}?.querySelector('ol.tl')`,
    "the channel page's timeline",
  );
  const t = await evaluate(`${page}.innerText`);
  for (const want of [
    "alice",
    "e2e-tag",
    "close period",
    "15m",
    "tag",
    "Line 1",
    "+ 5",
    "← Channels",
  ])
    expect(t.includes(want), `page mentions ${want}: ${t}`);
  // The focus is the process: no hashes, heights or table until a step is opened.
  for (const not of ["Keytag", "unspent", " -- ", "confirmations", "height"])
    expect(!t.includes(not), `page omits ${not}: ${t}`);
  expect(
    !(await evaluate(`!!${page}.querySelector('table')`)),
    "no table view",
  );
  // The open step: its symbol and deposit; expanding it shows where it is on chain.
  const open = `${page}.querySelector('details.step.open')`;
  expect(
    (await evaluate(`${open}.querySelector('summary').innerText`)).includes(
      "●",
    ),
    "open is ●",
  );
  await evaluate(`${open}.querySelector('summary').click()`);
  await waitFor(
    `${open}.open && ${open}.innerText.includes('height')`,
    "expanded step shows height",
  );
  expect(/slot/.test(await evaluate(`${open}.innerText`)), "and slot");
  const href = await evaluate(`${open}.querySelector('a.ext')?.href`);
  expect(
    /^https:\/\/(preprod\.|preview\.)?cexplorer\.io\/tx\/[0-9a-f]{64}$/.test(
      href ?? "",
    ),
    `the txo links its tx in the explorer: ${href}`,
  );
  // The (?) opens a legend of the shorthands.
  await evaluate(`${page}.querySelector('[aria-label=Legend]').click()`);
  await waitFor(
    `${page}.querySelector('dl.legend')?.innerText.includes('k/n')`,
    "legend shown",
  );
  // View settings are folded and only for this page.
  expect(
    await evaluate(`!${page}.querySelector('details.view-settings').open`),
    "view settings folded",
  );
  await shot("channel-page");
  await cdp("Emulation.setDeviceMetricsOverride", {
    width: 360,
    height: 740,
    deviceScaleFactor: 2,
    mobile: true,
  });
  await new Promise((r) => setTimeout(r, 300));
  try {
    await shot("mobile-channel-page");
    const [sw, cw] = await evaluate(
      `[document.documentElement.scrollWidth, document.documentElement.clientWidth]`,
    );
    const wide = await evaluate(
      `[...document.querySelectorAll('body *')].filter((e) => e.getBoundingClientRect().right > document.documentElement.clientWidth + 1).slice(-4).map((e) => e.tagName + '.' + e.className + ' "' + e.textContent.slice(0, 30) + '"').join(' | ')`,
    );
    expect(sw <= cw, `the page fits a phone: ${sw} > ${cw}: ${wide}`);
  } finally {
    await cdp("Emulation.clearDeviceMetricsOverride");
  }
  // Back (the link) returns to the list with its filter.
  await evaluate(
    `[...document.querySelectorAll('section.channel-page button')].find((b) => b.textContent.includes('Channels')).click()`,
  );
  await waitFor(
    `location.hash.startsWith('#/channels') && location.hash.includes('scope=known')`,
    "back to the list with its scope",
  );
  expect(
    await sec(
      "Channels",
      `return s.querySelector('[aria-pressed=true]').textContent.trim() === 'known'`,
    ),
    "the scope is restored",
  );
  await sec("Channels", `T.click(s, 'mine')`);
  await waitFor(
    `!location.hash.includes('scope=')`,
    "scope cleared from the route",
  );
  await shot("channels-tags");
  await cdp("Emulation.setDeviceMetricsOverride", {
    width: 360,
    height: 740,
    deviceScaleFactor: 2,
    mobile: true,
  });
  await new Promise((r) => setTimeout(r, 300));
  await shot("mobile-channels-tags");
  await cdp("Emulation.clearDeviceMetricsOverride");
  // A reload stays on the channel (the list's filters are in memory: a reload drops them).
  await evaluate(`${row1}.querySelector('[data-details]').click()`);
  await waitFor(
    `location.hash.startsWith('#/channel/')`,
    "the channel's route",
  );
  await goto(SITE + "#" + (await evaluate(`location.hash.slice(1)`)));
  await waitFor(
    `document.querySelector('section.channel-page ol.tl')`,
    "reload keeps the channel page",
  );
  await use("channels");
});

await test("tx: Tx tab sections; a tx page by id (unknown id: not found); the channel page lists its txs", async () => {
  // The mock cannot make a tx final: history is seeded into the stored store.
  await use("channels");
  await waitFor(`${row1}?.querySelector('[data-details]')`, "a channel row");
  await evaluate(`${row1}.querySelector('[data-details]').click()`);
  await waitFor(`location.hash.startsWith('#/channel/')`, "channel route");
  const keytag = await evaluate(
    `decodeURIComponent(location.hash.slice('#/channel/'.length).split('?')[0])`,
  );
  await waitFor(
    `document.querySelector('section.channel-page')?.textContent.includes('None sent')`,
    "the channel page's Transactions section, empty",
  );
  const done = "ab".repeat(32);
  const refused = "cd".repeat(32);
  await evaluate(`(() => {
    const k = 'subbit-console.store';
    const c = JSON.parse(localStorage.getItem(k));
    c.history = [
      { id: ${JSON.stringify(refused)}, outcome: { Refused: { message: 'node said no' } }, at_ms: 1700000100000,
        steps: [{ keytag: ${JSON.stringify(keytag)}, step: 'close', amount: null, asset: null }] },
      { id: ${JSON.stringify(done)}, outcome: 'Final', at_ms: 1700000000000,
        steps: [{ keytag: ${JSON.stringify(keytag)}, step: 'add', amount: 1500000, asset: null }] },
    ];
    localStorage.setItem(k, JSON.stringify(c));
  })()`);
  // A full load (no fragment), so the stored store is read; a hash-only goto can race the
  // router writing the channel route back.
  await goto(SITE);
  await evaluate(`T.tab('tx')`);
  await waitFor(
    `T.sec('Queue') && T.sec('In flight') && T.sec('History')`,
    "three sections",
  );
  expect(
    await evaluate(
      `T.sec('In flight').textContent.includes('Nothing in flight')`,
    ),
    "empty in flight says so",
  );
  const hist = await sec("History", `return s.innerText`);
  expect(
    hist.includes("node said no") &&
      hist.includes("Refused") &&
      hist.includes("Final") &&
      hist.indexOf("Refused") < hist.indexOf("Final"),
    `history, newest first, with the reason: ${hist}`,
  );
  await shot("tx-tab");
  await sec("History", `s.querySelector('ul.txs button.link').click()`);
  await waitFor(`location.hash === '#/tx/${refused}'`, "the tx page route");
  await waitFor(
    `document.querySelector('section.tx-page')?.textContent.includes('node said no')`,
    "the tx page",
  );
  const page = await evaluate(
    `document.querySelector('section.tx-page').innerText`,
  );
  expect(
    page.includes("Refused") && page.includes("close"),
    `tx page: state and step: ${page}`,
  );
  await shot("tx-page");
  await evaluate(
    `document.querySelector('section.tx-page ul.txs button.link').click()`,
  );
  await waitFor(
    `location.hash.startsWith('#/channel/')`,
    "the step links to its channel",
  );
  await waitFor(
    `document.querySelector('section.channel-page .channel-txs ul.txs')`,
    "the channel page lists its txs",
  );
  const ch = await evaluate(`document.querySelector('.channel-txs').innerText`);
  expect(ch.includes("Final") && ch.includes("Refused"), `channel txs: ${ch}`);
  await evaluate(`history.back()`);
  await waitFor(
    `location.hash === '#/tx/${refused}'`,
    "Back returns to the tx page",
  );
  await evaluate(`location.hash = '#/tx/${"ee".repeat(32)}'`);
  await waitFor(
    `document.querySelector('section.tx-page')?.textContent.includes('not found')`,
    "an unknown id says not found",
  );
  await use("tx");
  await waitFor(
    `location.hash === '#/tx' && T.sec('History')`,
    "the Tx tab again",
  );
});

await test("getting started: its × hides it, recorded in Display, which brings it back", async () => {
  await use("channels");
  if (!(await evaluate(`!!document.querySelector('section.start')`))) return; // all set up already
  await evaluate(`document.querySelector('section.start .dismiss').click()`);
  await waitFor(`!document.querySelector('section.start')`, "hidden");
  await settings("display");
  expect(
    !(await evaluate(checked("show getting started"))),
    "the setting records it",
  );
  await sec("Display", `T.check(s, 'show getting started', true)`);
  await use("channels");
  await waitFor(`document.querySelector('section.start')`, "back");
});

await test("queue: top-up is a dialog; needs an amount, then is queued with it", async () => {
  await evaluate(`T.click(${row1}, 'Add')`);
  await waitFor(`T.dlg()`, "top-up dialog");
  await dlg(`T.click(s, 'Queue top-up')`);
  await waitFor(errShown, "missing-amount error");
  await waitFor(
    `T.dlg()?.textContent.includes('enter a top-up amount')`,
    "error is shown inside the dialog",
  );
  await dlg(`T.set(s, 'top-up', '1500000'); T.click(s, 'Queue top-up')`);
  await waitFor(toastIs("queued Add"), "queued Add");
  await waitFor(`!T.dlg()`, "dialog closed");
  await waitFor(
    `[...document.querySelectorAll('#tabs button')].some((b) => b.textContent.includes('Tx (1)'))`,
    "badge",
  );
  await use("tx");
  const t = await sec("Queue", `return s.innerText`);
  expect(
    t.includes("Add") && t.includes("1.5 ada"),
    `Add row with amount: ${t}`,
  );
  await shot("queue");
});

await test("queue: a second action on the channel replaces the first, and says so", async () => {
  await use("channels");
  await evaluate(`T.click(${row1}, 'Close')`);
  await waitFor(toastIs("queued Close (replaced Add)"), "replacement noted");
  await use("tx");
  const t = await sec("Queue", `return s.innerText`);
  expect(
    t.includes("Close") && !t.includes("1.5 ada"),
    `Close replaced Add: ${t}`,
  );
});

await test("queue: drop an action", async () => {
  await sec("Queue", `T.click(s.querySelector('tbody tr'), 'Drop')`);
  await confirmYes();
  await waitFor(
    `T.sec('Queue').textContent.includes('Nothing queued')`,
    "dropped",
  );
  await waitFor(
    `![...document.querySelectorAll('#tabs button')].some((b) => b.textContent.includes('Tx ('))`,
    "badge cleared",
  );
});

await test("queue: top-up accepts display units, refuses bare decimals", async () => {
  await use("channels");
  await evaluate(`T.click(${row1}, 'Add')`);
  await dlg(`T.set(s, 'top-up', '1.5 ada'); T.click(s, 'Queue top-up')`);
  await waitFor(toastHas("queued Add"), "queued Add");
  await use("tx");
  await waitFor(
    `T.sec('Queue').textContent.includes('1.5 ada')`,
    "1.5 ada queued",
  );
  await sec("Queue", `T.click(s.querySelector('tbody tr'), 'Drop')`);
  await confirmYes();
  await use("channels");
  await evaluate(`T.click(${row1}, 'Add')`);
  await dlg(`T.set(s, 'top-up', '1.5'); T.click(s, 'Queue top-up')`);
  await waitFor(errShown, "bare decimal refused");
  await dlg(`T.click(s, 'Cancel')`);
  await waitFor(`!T.dlg()`, "dialog cancelled");
});

await test("keyboard: dialogs focus the first field, Enter submits, Escape closes", async () => {
  await use("channels");
  await evaluate(`T.click(${row1}, 'Add')`);
  await waitFor(`T.dlg()`, "top-up dialog");
  expect(
    await evaluate(
      `T.dlg().contains(document.activeElement) && document.activeElement.tagName === 'INPUT'`,
    ),
    "focus lands on the amount field",
  );
  await dlg(
    `T.set(s, 'top-up', '1 ada'); s.querySelector('input').dispatchEvent(new KeyboardEvent('keydown', { key: 'Enter', bubbles: true }))`,
  );
  await waitFor(toastHas("queued Add"), "Enter queued the top-up");
  await waitFor(`!T.dlg()`, "dialog closed");
  await use("tx");
  await sec("Queue", `T.click(s.querySelector('tbody tr'), 'Drop')`);
  await confirmYes();
  await use("channels");
  await evaluate(`T.click(${row1}, 'Add')`);
  await waitFor(`T.dlg()`, "dialog again");
  for (const type of ["keyDown", "keyUp"])
    await cdp("Input.dispatchKeyEvent", {
      type,
      key: "Escape",
      code: "Escape",
      windowsVirtualKeyCode: 27,
    });
  await waitFor(`!T.dlg()`, "Escape closed the dialog");
});

await test("keyboard: a wizard focuses each page's first field; Enter goes to the next page", async () => {
  await settings("assets");
  await sec("Asset classes", `T.click(s, 'Add asset class…')`);
  await waitFor(
    `document.activeElement?.tagName === 'INPUT' && T.sec('Add asset class')?.contains(document.activeElement)`,
    "page 1: symbol field focused",
  );
  await sec("Add asset class", `T.set(s, 'symbol', 'kb');`);
  await tile("Add asset class", "token"); // a token adds the second page
  await evaluate(
    `T.sec('Add asset class').querySelector('input').dispatchEvent(new KeyboardEvent('keydown', { key: 'Enter', bubbles: true }))`,
  );
  await waitFor(
    `T.sec('Add asset class').textContent.includes('Step 2 of 2')`,
    "Enter advanced the page",
  );
  await waitFor(
    `document.activeElement?.tagName === 'INPUT' && T.sec('Add asset class').contains(document.activeElement)`,
    "page 2: policy field focused",
  );
  await press("Add asset class", "Cancel");
});

await test("accessibility: notifications are a live region, the active tab is marked, tiles report pressed", async () => {
  await use("channels");
  const r = await evaluate(`({
    live: document.querySelector('.toasts').getAttribute('aria-live'),
    role: document.querySelector('.toasts').getAttribute('role'),
    current: [...document.querySelectorAll('#tabs button')].filter((b) => b.getAttribute('aria-current') === 'page').map((b) => b.textContent.trim()),
    navLabel: document.querySelector('#tabs').getAttribute('aria-label'),
  })`);
  expect(
    r.live === "polite" && r.role === "region",
    `notifications are a polite live region: ${JSON.stringify(r)}`,
  );
  expect(
    r.current.join() === "Channels" && r.navLabel,
    `aria-current / nav label: ${JSON.stringify(r)}`,
  );
  await settings("mode");
  await sec("Mode", `T.click(s, 'Edit')`);
  expect(
    await sec(
      "Edit mode",
      `return [...s.querySelectorAll('[data-kind]')].filter((t) => t.getAttribute('aria-pressed') === 'true').length === 1`,
    ),
    "exactly one tile is pressed",
  );
  await press("Edit mode", "Cancel");
});

await test("toasts: every message is a toast; repeats count instead of stacking; dismiss, expiry, errors as alerts", async () => {
  await use("channels");
  await evaluate(`T.clearToasts()`);
  // the same message three times: one toast, ×3
  for (let i = 1; i <= 3; i++) {
    await evaluate(`T.click(T.sec('Channels'), 'Refresh')`);
    // Wait for *this* message (not just "a toast": an earlier one may linger).
    await waitFor(
      i === 1
        ? toastIs("1 live txo(s)")
        : `document.querySelector('.toast .count')?.textContent.includes('${i}')`,
      `refresh #${i} is reported`,
    );
  }
  expect(
    await evaluate(`document.querySelectorAll('.toast').length === 1`),
    "one toast with a ×3 count, not three toasts",
  );
  expect(
    await evaluate(
      `document.querySelector('.toast').getAttribute('role') === 'status'`,
    ),
    "an info toast is a status",
  );
  // dismiss
  await evaluate(`document.querySelector('.toast .close').click()`);
  await waitFor(`!document.querySelector('.toast')`, "dismissed by its ×");
  // expiry: an info toast goes by itself
  await evaluate(`T.click(T.sec('Channels'), 'Refresh')`);
  await waitFor(`!!document.querySelector('.toast')`, "appears");
  await waitFor(
    `!document.querySelector('.toast')`,
    "expires on its own",
    8000,
  );
  // an error is an alert, and outlasts info toasts
  await evaluate(`T.clearToasts()`);
  await settings("assets");
  await sec("Asset classes", `T.click(s, 'Add asset class…')`);
  await sec(
    "Add asset class",
    `T.set(s, 'symbol', 'bad symbol'); T.set(s, 'decimals', '2');`,
  );
  await tile("Add asset class", "lovelace");
  await press("Add asset class", "Add");
  await waitFor(errShown, "an error toast");
  expect(
    await evaluate(
      `document.querySelector('.toast.error').getAttribute('role') === 'alert'`,
    ),
    "an error toast is an alert",
  );
  await press("Add asset class", "Cancel");
  await shot("toast-error");
});

await test("copy: clicking a hash or key copies the full value, says Copied, and pops", async () => {
  await evaluate(`T.clearToasts(); window.__clip.length = 0`);
  // a shortened hash in the channel table copies in full
  await use("channels");
  await waitFor(row1, "a channel row");
  const full = await evaluate(
    `(() => { const m = ${row1}.querySelector('button.mono.copy'); return m.title.split(' (')[0]; })()`,
  );
  await evaluate(`${row1}.querySelector('button.mono.copy').click()`);
  expect(
    await evaluate(
      `window.__clip.length === 1 && window.__clip[0] === ${JSON.stringify(full)}`,
    ),
    "the clipboard got the full value, not the shortened text",
  );
  await waitFor(
    `${toastIs("Copied")} && !!document.querySelector('.toast.success')`,
    "a Copied toast",
  );
  expect(
    await evaluate(
      `${row1}.querySelector('button.mono.copy').classList.contains('copied')`,
    ),
    "the element pops",
  );
  await waitFor(
    `!${row1}.querySelector('button.mono.copy.copied')`,
    "and settles",
    3000,
  );
  // a key shown once
  await settings("keys");
  await sec("Keys", `T.click(s, 'Add key…')`);
  await sec("Add key", `T.set(s, 'label', 'cp');`);
  await tile("Add key", "generate");
  await press("Add key", "Add");
  await waitFor(`T.sec('Key: cp')`, "secret card");
  await evaluate(`window.__clip.length = 0`);
  await sec("Key: cp", `s.querySelector('pre').click()`);
  expect(
    await evaluate(
      `window.__clip.length === 1 && /^[0-9a-f]{64}$/.test(window.__clip[0])`,
    ),
    "clicking the key copies the whole 64-hex key",
  );
  await sec("Key: cp", `T.click(s, 'Done')`);
  // keyboard: Enter on a copyable element
  await evaluate(`window.__clip.length = 0`);
  await use("channels");
  await evaluate(
    `${row1}.querySelector('button.mono.copy').dispatchEvent(new MouseEvent('click', { bubbles: true }))`,
  );
  expect(await evaluate(`window.__clip.length === 1`), "copies again");
  await shot("copy");
});

await test("open: New channel dialog: terms drive the open, amount preview, text tag", async () => {
  await use("channels");
  await sec("Channels", `T.click(s, 'New channel')`);
  await waitFor(`T.dlg()`, "new-channel dialog");
  // Notifications render inside an open dialog: outside it they would be
  // covered by it and inert.
  expect(
    await evaluate(`!!document.querySelector('dialog[open] .toasts')`),
    "toasts live in the open dialog",
  );
  await dlg(
    `T.pick(s, 0, 'demo'); T.pick(s, 1, 'alice'); T.pick(s, 2, 'alice'); T.set(s, 'amount', '2000000');`,
  );
  await dlg(`T.set(s, 'tag', 'my-service'); T.check(s, 'tag is text');`);
  await waitFor(`T.dlg().textContent.includes('2 ada')`, "amount preview");
  await dlg(`T.set(s, 'amount', '2.5')`);
  await waitFor(
    `T.dlg().textContent.includes('write decimals with the symbol')`,
    "bare decimals refused with a hint",
  );
  await dlg(`T.set(s, 'amount', '2 ada')`);
  await waitFor(
    `T.dlg().textContent.includes('2 ada') && !T.dlg().textContent.includes('write decimals')`,
    "typed display units parse",
  );
  await shot("new-channel");
  await dlg(`T.click(s, 'Queue open')`);
  await waitFor(`!T.dlg()`, "dialog closed");
  await use("tx");
  await waitFor(`T.sec('Queue').querySelector('tbody tr')`, "open row");
  const row = await sec(
    "Queue",
    `return s.querySelector('tbody tr').innerText`,
  );
  expect(
    row.includes("my-service") && row.includes("2 ada") && row.includes("15m"),
    `open row: ${row}`,
  );
});

await test("persistence: reload keeps keys, asset classes, queued open and tag flag", async () => {
  await goto(SITE);
  await use("tx");
  await waitFor(
    `T.sec('Queue').textContent.includes('my-service')`,
    "queued open survived reload",
  );
  await settings("keys");
  expect((await text()).includes("alice"), "keys survived reload");
  await settings("providers");
  expect((await text()).includes("demo"), "providers survived reload");
  await settings("assets");
  expect((await text()).includes("12.345678 ada"), "assets survived reload");
});

async function confirmYes() {
  await waitFor(
    `document.querySelector('dialog[open] [data-confirm]')`,
    "an are-you-sure dialog",
  );
  await evaluate(
    `document.querySelector('dialog[open] [data-confirm]').click()`,
  );
  await waitFor(`!document.querySelector('dialog[open]')`, "dialog closed");
}

await test("queue: drop the open", async () => {
  await use("tx");
  await sec("Queue", `T.click(s.querySelector('tbody tr'), 'Drop')`);
  await confirmYes();
  await waitFor(
    `T.sec('Queue').textContent.includes('Nothing queued')`,
    "open dropped",
  );
  expect(
    await sec(
      "Queue",
      `return !T.btn(s, 'Submit') && ![...s.querySelectorAll('button')].some((b) => /^Clear/.test(b.textContent.trim()))`,
    ),
    "an empty queue offers no Submit and no Clear buttons",
  );
});

await test("removing asks first: Cancel (and Escape) keep it, Remove removes", async () => {
  await use("channels");
  await sec("Channels", `T.click(s, 'New channel')`);
  await dlg(
    `T.pick(s, 0, 'demo'); T.pick(s, 1, 'alice'); T.pick(s, 2, 'alice'); T.set(s, 'amount', '2000000'); T.click(s, 'Queue open')`,
  );
  await waitFor(`!T.dlg()`, "dialog closed");
  await use("tx");
  await waitFor(`T.sec('Queue').querySelector('tbody tr')`, "open row");
  await sec("Queue", `T.click(s.querySelector('tbody tr'), 'Drop')`);
  await waitFor(
    `document.querySelector('dialog[open] [data-confirm]')`,
    "asked first",
  );
  expect(
    await evaluate(`document.activeElement.textContent.trim() === 'Cancel'`),
    "Cancel has focus, so Enter never confirms",
  );
  await evaluate(
    `document.querySelector('dialog[open] button:not([data-confirm])').click()`,
  );
  await waitFor(`!document.querySelector('dialog[open]')`, "cancelled");
  expect(
    await evaluate(`!!T.sec('Queue').querySelector('tbody tr')`),
    "Cancel keeps the open",
  );
  await sec("Queue", `T.click(s, 'Clear opens (1)')`);
  await waitFor(
    `document.querySelector('dialog[open] [data-confirm]')`,
    "Clear asks too",
  );
  await evaluate(`document.querySelector('dialog[open]').close()`); // Escape
  await waitFor(`!document.querySelector('dialog')`, "dialog gone");
  expect(
    await evaluate(`!!T.sec('Queue').querySelector('tbody tr')`),
    "Escape keeps the open",
  );
  await sec("Queue", `T.click(s, 'Clear opens (1)')`);
  await confirmYes();
  await waitFor(
    `T.sec('Queue').textContent.includes('Nothing queued')`,
    "removed once confirmed",
  );
  await settings("keys");
  await sec("Keys", `T.click(s.querySelector('.items li'), 'Remove')`);
  await waitFor(
    `document.querySelector('dialog[open] [data-confirm]')`,
    "removing a key asks",
  );
  expect(
    await evaluate(
      `document.querySelector('dialog[open]').textContent.includes('backup')`,
    ),
    "and says what it costs",
  );
  await evaluate(
    `document.querySelector('dialog[open] button:not([data-confirm])').click()`,
  );
  await waitFor(`!document.querySelector('dialog[open]')`, "cancelled");
});

await test("provider mode toggles the claim form", async () => {
  await setMode("provider");
  await use("tx");
  await waitFor(`T.sec('Provider: claim')`, "claim form shown");
  await setMode("consumer");
  await use("tx");
  await waitFor(`!T.sec('Provider: claim')`, "claim form hidden");
});

await test("provider mode: claim form validates, batch errors name the line", async () => {
  await setMode("provider");
  await use("tx");
  await waitFor(`T.sec('Provider: claim')`, "claim form");
  await sec(
    "Provider: claim",
    `T.pick(s, 0, 'Sub'); T.set(s, 'keytag', 'nope'); T.set(s, 'amount', '1'); T.set(s, 'signature', ${JSON.stringify("00".repeat(64))}); T.click(s, 'Queue')`,
  );
  await waitFor(errShown, "Sub on an unknown channel is refused");
  await sec(
    "Provider: claim",
    `const t = s.querySelector('textarea'); t.value = 'only,three,fields'; t.dispatchEvent(new Event('input', { bubbles: true })); T.click(s, 'Queue all')`,
  );
  await waitFor(toastHas("line 1"), "batch error names the line");
  await setMode("consumer");
});

await test("submit is gated: needs a wallet, then reports a missing reference script", async () => {
  await use("channels");
  await sec("Channels", `T.click(s, 'New channel')`);
  await dlg(
    `T.pick(s, 0, 'demo'); T.pick(s, 1, 'alice'); T.pick(s, 2, 'alice'); T.set(s, 'amount', '2000000'); T.click(s, 'Queue open')`,
  );
  await waitFor(`!T.dlg()`, "dialog closed");
  await use("tx");
  await waitFor(`T.sec('Queue').querySelector('tbody tr')`, "open row");
  expect(
    await sec("Queue", `return T.btn(s, 'Submit').disabled`),
    "Submit enabled without a wallet",
  );
  // The queue points at Settings -> Wallet.
  await sec("Queue", `T.click(s, 'Connect a wallet')`);
  await waitFor(
    `T.mode() === 'settings' && T.sec('Wallet')`,
    "jumped to Settings → Wallet",
  );
  expect(
    await sec(
      "Wallet",
      `return !s.querySelector('input, select') && !!T.btn(s, 'Set up embedded…') && s.textContent.includes('Not connected')`,
    ),
    "view mode: not connected, one button to set up the embedded wallet, no form fields",
  );
  await sec("Wallet", `T.click(s, 'Set up embedded…')`);
  await waitFor(`T.sec('Set up the embedded wallet')`, "setup form");
  await shot("wallet-step1");
  expect(
    await evaluate(
      `!T.sec('Set up the embedded wallet').textContent.includes('Step ')`,
    ),
    "one page: where the key comes from",
  );
  await tile("Set up the embedded wallet", "generate");
  await press("Set up the embedded wallet", "Use it");
  await waitFor(`T.sec('Key: embedded wallet')`, "wallet secret");
  await sec("Key: embedded wallet", `T.click(s, 'Done')`);
  await waitFor(
    `T.sec('Wallet')?.querySelector('#wallet-pick .on')?.textContent.trim() === 'Embedded'`,
    "embedded connected and selected",
  );
  expect(
    await sec(
      "Wallet",
      `return s.querySelector('#wallet-info').textContent.includes('addr_test') && s.querySelector('#wallet-info').textContent.includes('Balance') && !!T.btn(s, 'Send…') && !!T.btn(s, 'Disconnect') && !T.btn(s, 'Set up embedded…')`,
    ),
    "embedded state: name, balance, address, send, disconnect",
  );
  await shot("wallet-embedded");
  await use("tx");
  await sec("Queue", `T.click(s, 'Submit')`);
  await waitFor(
    `${errShown} && ${toastHas("reference script")}`,
    "reference-script error",
  );
  // The failure leaves the queue as it was, Submit usable again, no step list (the Log has the steps).
  expect(
    await sec(
      "Queue",
      `return !!s.querySelector('tbody tr') && !!T.btn(s, 'Submit') && !T.btn(s, 'Submitting…') && !s.querySelector('.progress')`,
    ),
    "after the failure: the open is still queued and Submit is back",
  );
  await use("log");
  expect(
    await evaluate(`T.sec("Log").textContent.includes("syncing with Floe")`),
    "steps are logged",
  );
  await use("tx");
  await shot("submit-error");
});

await test("getting started disappears once a provider and a wallet are set", async () => {
  await use("channels");
  expect(
    await evaluate(`!T.sec('Getting started')`),
    "still showing the checklist",
  );
});

await test("send and sweep: one page, then an are-you-sure; errors from Floe are shown, not swallowed", async () => {
  await settings("wallet");
  await sec("Wallet", `T.click(s, 'Send…')`);
  await sec(
    "Send",
    `T.set(s, 'address', ${JSON.stringify(cip30Address)}); T.set(s, 'amount', '1 ada');`,
  );
  expect(
    await evaluate(`!T.sec('Send').textContent.includes('Step ')`),
    "recipient and amount are one page",
  );
  await press("Send", "Send…");
  await waitFor(
    `document.querySelector('dialog[open] [data-confirm]')`,
    "asked before sending",
  );
  expect(
    await evaluate(
      `document.querySelector('dialog[open]').textContent.includes('1 ada')`,
    ),
    "the question names the amount",
  );
  await evaluate(
    `document.querySelector('dialog[open] button:not([data-confirm])').click()`,
  );
  await waitFor(
    `T.sec('Send')?.querySelector('p.err')?.textContent.includes('nothing was sent')`,
    "Cancel sends nothing",
  );
  await press("Send", "Send…");
  await confirmYes();
  await waitFor(
    `T.sec('Send')?.querySelector('p.err') && !T.sec('Send').querySelector('p.err').textContent.includes('nothing was sent')`,
    "send fails against the mock (no wallet utxos), inside the form",
  );
  await sec("Send", `T.check(s, 'send everything')`);
  await press("Send", "Send…");
  await waitFor(
    `document.querySelector('dialog[open]')?.textContent.includes('everything')`,
    "sweep summary",
  );
  await confirmYes();
  await waitFor(
    `T.sec('Send')?.querySelector('p.err') && !T.sec('Send').querySelector('p.err').textContent.includes('nothing was sent')`,
    "sweep fails against the mock",
  );
  await press("Send", "Cancel");
});

await test("reveal: the secret appears in view, even when the button is far down the page", async () => {
  await cdp("Emulation.setDeviceMetricsOverride", {
    width: 360,
    height: 740,
    deviceScaleFactor: 2,
    mobile: true,
  });
  await new Promise((r) => setTimeout(r, 300));
  try {
    await settings("wallet");
    await evaluate(`window.scrollTo(0, 0)`);
    await sec(
      "Wallet",
      `const b = T.btn(s, 'Reveal key'); b.scrollIntoView({ block: 'center' }); b.click();`,
    );
    await waitFor(`T.sec('Key: embedded wallet')`, "secret card");
    await new Promise((r) => setTimeout(r, 300));
    const r = await evaluate(
      `(() => { const s = T.sec('Key: embedded wallet'); const b = s.getBoundingClientRect(); return { top: b.top, h: innerHeight, hex: s.querySelector('pre').textContent } })()`,
    );
    expect(
      /^[0-9a-f]{64}$/.test(r.hex),
      `secret is a 32-byte hex key: ${r.hex}`,
    );
    expect(
      r.top >= -1 && r.top < r.h,
      `secret card is off screen (top ${r.top}, viewport ${r.h})`,
    );
    await sec("Key: embedded wallet", `T.click(s, 'Done')`);
    await waitFor(`!T.sec('Key: embedded wallet')`, "secret dismissed");
  } finally {
    await cdp("Emulation.clearDeviceMetricsOverride");
  }
});

await test("CIP-30: a fake extension wallet connects (two pages), then disconnects", async () => {
  await evaluate(
    `window.cardano = { fake: { name: 'Fake', enable: async () => ({ getNetworkId: async () => 0, getUsedAddresses: async () => [${JSON.stringify(cip30Hex)}], getUnusedAddresses: async () => [], getUtxos: async () => [], getChangeAddress: async () => ${JSON.stringify(cip30Hex)} }) } }`,
  );
  await use("tx");
  await settings("wallet");
  await waitFor(
    `T.btn(T.sec('Wallet'), 'Fake')`,
    "the detected extension is offered as a button",
  );
  await sec("Wallet", `T.click(s, 'Fake')`); // one click: switch embedded -> extension
  await waitFor(
    `T.sec('Wallet')?.querySelector('#wallet-pick .on')?.textContent.trim() === 'Fake'`,
    "cip30 connected and selected",
  );
  expect(
    await sec(
      "Wallet",
      `return s.querySelector('#wallet-info').textContent.includes('Fake') && s.textContent.includes('0 ₳') && !!T.btn(s, 'Embedded')`,
    ),
    "cip30 state: its name and balance shown, embedded still one click away",
  );
  await sec("Wallet", `T.click(s, 'Embedded')`); // and back: the key was not forgotten
  await waitFor(
    `T.sec('Wallet')?.querySelector('#wallet-pick .on')?.textContent.trim() === 'Embedded'`,
    "switched back to the embedded key in one click",
  );
  await waitFor(
    `!T.btn(T.sec('Wallet'), 'Fake').disabled`,
    "the switch has finished",
  );
  await sec("Wallet", `T.click(s, 'Fake')`);
  await waitFor(
    `T.sec('Wallet')?.querySelector('#wallet-pick .on')?.textContent.trim() === 'Fake'`,
    "extension again",
  );
  await shot("wallet-cip30");
  await use("channels");
  await waitFor(
    `[...document.querySelectorAll('#conn button.conn')].some((b) => b.title.includes('Fake'))`,
    "header shows the wallet",
  );
  await settings("wallet");
  await sec("Wallet", `T.click(s, 'Disconnect')`);
  await waitFor(
    `T.sec('Wallet').textContent.includes('Not connected')`,
    "disconnected",
  );
});

await test("the selected wallet persists: a reload reconnects the embedded key (one click ever)", async () => {
  await settings("wallet");
  await sec("Wallet", `T.click(s, 'Embedded')`);
  await waitFor(
    `T.sec('Wallet')?.querySelector('#wallet-pick .on')?.textContent.trim() === 'Embedded'`,
    "embedded",
  );
  await goto0(SITE);
  await waitFor(
    `[...document.querySelectorAll('#conn button.conn')].some((b) => b.title.includes('Embedded wallet'))`,
    "embedded reconnected on reload",
  );
  await settings("wallet");
  await sec("Wallet", `T.click(s, 'Disconnect')`);
  await goto0(SITE);
  await new Promise((r) => setTimeout(r, 800));
  expect(
    await evaluate(
      `![...document.querySelectorAll('#conn button.conn')].some((b) => b.title.includes('Embedded wallet'))`,
    ),
    "Disconnect is remembered too",
  );
});

await test("CIP-30: the connected extension is remembered; a reload reconnects (even when it injects late); Disconnect forgets it", async () => {
  const { identifier } = await cdp("Page.addScriptToEvaluateOnNewDocument", {
    source: `setTimeout(() => { window.cardano = { fake: { name: 'Fake', enable: async () => ({ getNetworkId: async () => 0, getUsedAddresses: async () => [${JSON.stringify(cip30Hex)}], getUnusedAddresses: async () => [], getUtxos: async () => [], getChangeAddress: async () => ${JSON.stringify(cip30Hex)} }) } }; }, 400);`,
  });
  try {
    await goto0(SITE);
    await new Promise((r) => setTimeout(r, 800)); // the extension injects late
    await settings("wallet");
    await sec("Wallet", `T.click(s, 'Fake')`);
    await waitFor(
      `T.sec('Wallet')?.querySelector('#wallet-pick .on')?.textContent.trim() === 'Fake'`,
      "connected",
    );
    await goto0(SITE);
    await waitFor(
      `[...document.querySelectorAll('#conn button.conn')].some((b) => b.title.includes('Fake'))`,
      "reconnected on reload, without touching Settings",
    );
    await settings("wallet");
    expect(
      await evaluate(
        `T.sec('Wallet').querySelector('#wallet-pick .on')?.textContent.trim() === 'Fake'`,
      ),
      "the session is the same extension",
    );
    await sec("Wallet", `T.click(s, 'Disconnect')`);
    await goto0(SITE);
    await new Promise((r) => setTimeout(r, 1500));
    expect(
      await evaluate(
        `![...document.querySelectorAll('#conn button.conn')].some((b) => b.title.includes('Fake'))`,
      ),
      "after Disconnect a reload does not reconnect",
    );
  } finally {
    await cdp("Page.removeScriptToEvaluateOnNewDocument", { identifier });
  }
});

await test("links: ?open=<provider> asks, fetches its terms, opens New channel with it chosen; /open/ forwards", async () => {
  const prov = `${MOCK}/prov`;
  const newChannelFor = async (label) => {
    await waitFor(
      `T.dlg()?.querySelector('select')?.value === ${JSON.stringify(label)}`,
      `New channel with ${label} chosen`,
    );
    expect(!(await evaluate(`location.search`)), "?open= is taken off");
    await dlg(`T.click(s, 'Cancel')`);
    await waitFor(`!T.dlg()`, "dialog closed");
  };
  await goto(`${SITE}?open=${encodeURIComponent(prov)}`);
  await waitFor(
    `document.querySelector('dialog[open] [data-confirm]')`,
    "an unknown provider is asked about first",
  );
  await evaluate(
    `document.querySelector('dialog[open] [data-confirm]').click()`,
  );
  await newChannelFor("127.0.0.1");
  // Known now: no question; the web+subbit: form (protocol_handlers) is the same.
  await goto(`${SITE}?open=${encodeURIComponent(`web+subbit:${prov}`)}`);
  await newChannelFor("127.0.0.1");
  await settings("providers");
  await waitFor(
    `T.sec('Providers')?.textContent.includes('127.0.0.1: ${prov} (terms known')`,
    "the provider is listed with its terms",
  );
  expect(
    !(await evaluate(`T.sec('Providers').textContent.includes('127.0.0.1-2')`)),
    "one provider entry, not a second",
  );
  // The provider-facing link: first a choice (this console), then it forwards by itself.
  await navigate(`${SITE}open/?provider=${encodeURIComponent(prov)}`);
  await evaluate(`document.getElementById('here').click()`);
  await waitFor(`T.dlg()`, "forwarded to the console");
  await newChannelFor("127.0.0.1");
  await navigate(`${SITE}open/?provider=${encodeURIComponent(prov)}`);
  await waitFor(`T.dlg()`, "remembered: forwarded straight away");
  await newChannelFor("127.0.0.1");
  // /open/ alone shows the choice and forgets it.
  await navigate(`${SITE}open/`);
  await evaluate(`document.getElementById('forget').click()`);
  await waitFor(
    `document.getElementById('forget')?.hidden && !localStorage.getItem('subbit-open.console')`,
    "forgotten",
  );
  await goto(SITE);
});

await test("dev store: button appears when served, loads keys, replaces the store", async () => {
  serveDevStore = true;
  await goto(SITE);
  await settings("data");
  await waitFor(`T.btn(T.sec('Data'), 'Load test store…')`, "button");
  await sec("Data", `T.click(s, 'Load test store…')`);
  await press("Load test store", "Replace");
  await settings("keys");
  await waitFor(`T.sec('Keys')?.textContent.includes('zed')`, "zed loaded");
  expect(!(await text()).includes("alice"), "old store replaced");
  serveDevStore = false;
});

await test("delete all data needs a typed confirmation, then it is a true fresh start: no store, the setup wizard again", async () => {
  await settings("data");
  await sec("Data", `T.click(s, 'Delete all data…')`);
  expect(
    await sec("Delete all data", `return T.btn(s, 'Delete').disabled`),
    "Delete enabled before confirming",
  );
  await sec("Delete all data", `T.set(s, 'delete', 'delete')`);
  await press("Delete all data", "Delete");
  await waitFor(
    `T.sec('Welcome to the Subbit console')`,
    "the first-run wizard is back",
  );
  expect(
    await evaluate(
      `!document.querySelector('#tabs') && Object.keys(localStorage).length === 0`,
    ),
    "nothing stored (store and preferences gone) and no navbar",
  );
  await goto0(SITE);
  await waitFor(
    `T.sec('Welcome to the Subbit console')`,
    "still a first run after a reload",
  );
  expect(
    await evaluate(`Object.keys(localStorage).length === 0`),
    "a reload stores nothing either",
  );
  // Restore a usable app for the tests that follow.
  await tile("Welcome", "new");
  await press("Welcome", "Next");
  await press("Welcome", "Finish");
  await waitFor(
    `document.querySelector('#tabs button')`,
    "the app opens again",
  );
});

await test("icons only: every label goes, in the navbar, settings strip and buttons alike (names kept for tooltips and screen readers), and persists", async () => {
  const everywhere = () =>
    evaluate(
      `(() => { const ls = [...document.querySelectorAll('.lbl')]; return { n: ls.length, shown: ls.filter((l) => getComputedStyle(l).display !== 'none').length, anon: [...document.querySelectorAll('button:has(.lbl)')].filter((b) => !b.getAttribute('aria-label')).length }; })()`,
    );
  const labels = () =>
    evaluate(
      `(() => { const l = document.querySelector('#tabs .lbl'); return { shown: getComputedStyle(l).display !== 'none', aria: document.querySelector('#tabs button').getAttribute('aria-label'), title: document.querySelector('#tabs button').title }; })()`,
    );
  await use("channels");
  expect((await labels()).shown, "labels shown by default");
  await settings("display");
  await sec("Display", `T.check(s, 'icons only', true)`);
  await waitFor(`${checked("icons only")}`, "the setting took");
  const l = await labels();
  expect(
    !l.shown && l.aria === "Channels" && l.title === "Channels",
    `labels hidden, names kept: ${JSON.stringify(l)}`,
  );
  await waitFor(
    `!document.querySelector('button:has(.lbl):not([aria-label])')`,
    "buttons get their names",
  );
  const e = await everywhere();
  expect(
    e.n > 8 && e.shown === 0 && e.anon === 0,
    `no label shown anywhere (settings strip, Edit button), none anonymous: ${JSON.stringify(e)}`,
  );
  await use("channels");
  await waitFor(
    `!document.querySelector('button:has(.lbl):not([aria-label])')`,
    "new buttons get their names",
  );
  const e2 = await everywhere();
  expect(
    e2.shown === 0 && e2.anon === 0,
    `same on Channels (Refresh, New channel): ${JSON.stringify(e2)}`,
  );
  // A bordered button with only its icon is square, at a standard size, the icon in its middle.
  const off = await evaluate(`(() => {
    const bad = [];
    for (const b of document.querySelectorAll('main button:has(> .ic), section button:has(> .ic)')) {
      const r = b.getBoundingClientRect();
      if (!r.width || getComputedStyle(b).borderTopStyle === 'none') continue;
      const i = b.querySelector(':scope > .ic').getBoundingClientRect();
      const name = b.getAttribute('aria-label');
      if (Math.abs(r.width - r.height) > 1) bad.push(name + ' is ' + r.width + 'x' + r.height);
      if (![28, 36].includes(Math.round(r.height))) bad.push(name + ' is ' + r.height + ' high');
      const dx = i.left + i.width / 2 - (r.left + r.width / 2);
      const dy = i.top + i.height / 2 - (r.top + r.height / 2);
      if (Math.abs(dx) > 1 || Math.abs(dy) > 1) bad.push(name + ' icon off by ' + dx.toFixed(1) + ',' + dy.toFixed(1));
    }
    return bad;
  })()`);
  expect(!off.length, `icon buttons: ${off.join("; ")}`);
  await settings("display");
  await shot("navbar-icons");
  await goto(SITE);
  expect(!(await labels()).shown, "preference survives a reload");
  await settings("display");
  await sec("Display", `T.check(s, 'icons only', false)`);
  await waitFor(`!${checked("icons only")}`, "back to icons and text");
  expect(
    (await labels()).shown && (await everywhere()).shown > 8,
    "labels back, everywhere",
  );
});

await test("setup wizard: import path restores an existing store", async () => {
  await evaluate(`localStorage.clear()`);
  await goto0(SITE);
  await waitFor(
    `T.sec('Welcome to the Subbit console')`,
    "wizard again with no store",
  );
  await tile("Welcome", "import");
  await press("Welcome", "Next");
  expect(
    await sec("Welcome", `return T.btn(s, 'Finish').disabled`),
    "Finish waits for a file",
  );
  await sec(
    "Welcome",
    `const dt = new DataTransfer(); dt.items.add(new File([${JSON.stringify(devStoreText)}], 'store.json', { type: 'application/json' })); const i = s.querySelector('input[type=file]'); i.files = dt.files; i.dispatchEvent(new Event('change', { bubbles: true }));`,
  );
  await press("Welcome", "Finish");
  await waitFor(
    `document.querySelector('#tabs button')`,
    "app opens after import",
  );
  await settings("keys");
  await waitFor(
    `T.sec('Keys')?.textContent.includes('zed')`,
    "the imported key is there",
  );
});

await test("setup wizard: a served dev store is a start tile; it loads and connects the embedded key", async () => {
  await evaluate(`localStorage.clear()`);
  await goto0(SITE);
  await waitFor(
    `T.sec('Welcome to the Subbit console')`,
    "wizard again with no store",
  );
  expect(
    !(await sec("Welcome", `return !!s.querySelector('[data-kind=dev]')`)),
    "no test-store tile without a dev store",
  );
  serveDevStore = true;
  await goto0(SITE);
  await waitFor(
    `T.sec('Welcome')?.querySelector('[data-kind=dev]')`,
    "test-store tile",
  );
  await tile("Welcome", "dev");
  await press("Welcome", "Finish");
  await waitFor(
    `document.querySelector('#tabs button')`,
    "app opens after loading the dev store",
  );
  await waitFor(toastIs("embedded wallet connected"), "embedded connected");
  await settings("keys");
  await waitFor(`T.sec('Keys')?.textContent.includes('zed')`, "zed loaded");
  serveDevStore = false;
  await goto0(SITE);
  await settings("wallet");
  await waitFor(
    `T.sec('Wallet')?.querySelector('[aria-pressed=true]')?.textContent.includes('Embedded')`,
    "a reload keeps the embedded choice",
  );
});

await test("setup wizard: new path is one page, all optional but the Floe; a provider that can't be reached keeps its URL", async () => {
  await evaluate(`localStorage.clear()`);
  await goto0(SITE);
  await tile("Welcome", "new");
  await press("Welcome", "Next");
  await sec(
    "Welcome",
    `T.set(s, 'floe.example.com', ${JSON.stringify(MOCK)});`,
  );
  expect(
    await evaluate(`T.sec('Welcome').textContent.includes('Step 2 of 2')`),
    "after the start choice, new is one page",
  );
  await tile("Welcome", "provider");
  await sec(
    "Welcome",
    `T.set(s, 'label', 'p1'); T.set(s, 'provider.example.com', 'http://127.0.0.1:1');`,
  );
  await tile("Welcome", "import");
  expect(
    await sec(
      "Welcome",
      `return !!s.querySelector('input[placeholder*="hex key"]') && !T.btn(s, 'Next')`,
    ),
    "importing a key shows its field on the same page",
  );
  await tile("Welcome", "generate");
  expect(
    await sec(
      "Welcome",
      `return !s.querySelector('input[placeholder*="hex key"]')`,
    ),
    "and generating hides it",
  );
  await press("Welcome", "Finish");
  await waitFor(
    `T.sec('Key: embedded wallet')`,
    "the generated key is shown once, on Settings → Wallet",
  );
  expect(
    await evaluate(
      `[...document.querySelectorAll('#conn button.conn')].some((b) => b.title.includes('127.0.0.1:${mockPort}'))`,
    ),
    "Floe from the wizard applied",
  );
  await sec("Key: embedded wallet", `T.click(s, 'Done')`);
  await settings("providers");
  await waitFor(
    `T.sec('Providers')?.textContent.includes('p1: http://127.0.0.1:1')`,
    "provider kept without terms",
  );
  await settings("mode");
  expect((await text()).includes("provider"), "role applied");
});

await test("persistence: asked for at the end of setup; a refusal is warned about; Data shows the state", async () => {
  await evaluate(
    `sessionStorage.setItem('noPersist', '1'); localStorage.clear()`,
  );
  await goto0(SITE);
  await tile("Welcome", "new");
  await press("Welcome", "Next");
  await press("Welcome", "Finish");
  await waitFor(
    `document.querySelector('.banner.warn')?.textContent.includes('did not agree to keep your data')`,
    "warning banner after a refusal",
  );
  await waitFor(errShown, "and the status line says so");
  await shot("persist-warning");
  await evaluate(
    `T.btn(document.querySelector('.banner.warn'), 'Back up now').click()`,
  );
  await waitFor(
    `T.sec('Data')?.textContent.includes('not guaranteed')`,
    "Data shows storage is not guaranteed",
  );
  await evaluate(
    `T.btn(document.querySelector('.banner.warn'), 'Dismiss').click()`,
  );
  await waitFor(`!document.querySelector('.banner.warn')`, "dismissed");
  await evaluate(`sessionStorage.setItem('noPersist', '0')`);
  await sec("Data", `T.click(s, 'Ask to keep it')`);
  await waitFor(
    `T.sec('Data').textContent.includes('persistent')`,
    "granted on a later ask",
  );
  expect(
    await evaluate(`!document.querySelector('.banner.warn')`),
    "no warning once persistent",
  );
});

await test("storage blocked: its own screen, carry on without saving, and nothing stored is touched", async () => {
  const before = await evaluate(`localStorage.getItem('subbit-console.store')`);
  expect(before, "there is a stored store to protect");
  const { identifier } = await cdp("Page.addScriptToEvaluateOnNewDocument", {
    source: `Storage.prototype.setItem = function () { throw new DOMException('blocked', 'SecurityError'); };`,
  });
  try {
    await goto0(SITE);
    await waitFor(
      `T.sec("This browser won't let the console keep data")`,
      "the blocked screen, not a wizard loop",
    );
    expect(
      await evaluate(`!document.querySelector('#tabs')`),
      "no app behind it",
    );
    await shot("storage-blocked");
    await sec("This browser", `T.click(s, 'Continue without saving')`);
    await waitFor(
      `T.sec('Welcome to the Subbit console')`,
      "then a fresh setup, in memory",
    );
    await tile("Welcome", "new");
    await press("Welcome", "Next");
    await press("Welcome", "Finish");
    await waitFor(`document.querySelector('#tabs button')`, "the app opens");
    expect(
      await evaluate(
        `document.querySelector('.banner.warn')?.textContent.includes('Session only')`,
      ),
      "a session-only banner stays up",
    );
    await settings("data");
    await waitFor(
      `T.sec('Data').textContent.includes('this session is not saved')`,
      "Data says so too",
    );
    expect(
      await evaluate(`!document.querySelector('.toast.error')`),
      "no stream of 'could not save' errors",
    );
  } finally {
    await cdp("Page.removeScriptToEvaluateOnNewDocument", { identifier });
  }
  const after = await evaluate(`localStorage.getItem('subbit-console.store')`);
  expect(
    after === before,
    "the stored store was neither read into the session nor overwritten",
  );
  await goto0(SITE);
  await waitFor(
    `document.querySelector('#tabs button')`,
    "back to normal once storage works",
  );
});

await test("unreadable store: surfaced, never overwritten; raw data downloadable; restore or start over", async () => {
  const bad = "{not json";
  await evaluate(
    `localStorage.setItem('subbit-console.store', ${JSON.stringify(bad)})`,
  );
  await goto0(SITE);
  await waitFor(
    `T.sec("Your saved data couldn't be read")`,
    "the corrupt-data screen",
  );
  const t = await sec("Your saved data", `return s.textContent`);
  expect(t.includes("Nothing has been changed or deleted"), `reassures: ${t}`);
  expect(
    await sec(
      "Your saved data",
      `return !T.btn(s.parentNode, 'Download the raw data').disabled`,
    ),
    "the raw data is offered for download",
  );
  await shot("storage-corrupt");
  await new Promise((r) => setTimeout(r, 500));
  expect(
    (await evaluate(`localStorage.getItem('subbit-console.store')`)) === bad,
    "the unreadable data is still exactly as it was (not replaced by defaults)",
  );
  // restore from a backup
  await evaluate(
    `(() => { const dt = new DataTransfer(); dt.items.add(new File([${JSON.stringify(devStoreText)}], 'b.json', { type: 'application/json' })); const i = document.querySelector('input[type=file]'); i.files = dt.files; i.dispatchEvent(new Event('change', { bubbles: true })); })()`,
  );
  await waitFor(
    `document.querySelector('#tabs button')`,
    "the app opens from the backup",
  );
  expect(
    await evaluate(
      `JSON.parse(localStorage.getItem('subbit-console.store')) && true`,
    ),
    "and the restored store is saved",
  );
  await settings("keys");
  await waitFor(
    `T.sec('Keys')?.textContent.includes('zed')`,
    "restored keys are there",
  );
  // start over
  await evaluate(
    `localStorage.setItem('subbit-console.store', ${JSON.stringify(bad)})`,
  );
  await goto0(SITE);
  await waitFor(`T.sec("Your saved data couldn't be read")`, "corrupt again");
  expect(
    await evaluate(
      `[...document.querySelectorAll('button')].find((b) => b.textContent.includes('Erase and start over')).disabled`,
    ),
    "erasing needs the typed confirmation",
  );
  await evaluate(
    `(() => { const i = document.querySelector('input[placeholder^="type delete"]'); i.value = 'delete'; i.dispatchEvent(new Event('input', { bubbles: true })); })()`,
  );
  await evaluate(
    `[...document.querySelectorAll('button')].find((b) => b.textContent.includes('Erase and start over')).click()`,
  );
  await waitFor(
    `T.sec('Welcome to the Subbit console')`,
    "then the setup wizard",
  );
  expect(
    await evaluate(`localStorage.getItem('subbit-console.store') === null`),
    "the bad data is gone",
  );
  await tile("Welcome", "new");
  await press("Welcome", "Next");
  await press("Welcome", "Finish");
  await waitFor(
    `document.querySelector('#tabs button')`,
    "the app opens again",
  );
});

const wantReal =
  process.env.E2E_REAL !== "0" &&
  (await fetch(`${REAL_FLOE}/query/search-utxos`, { method: "OPTIONS" }).then(
    (r) => r.ok,
    () => false,
  ));
if (wantReal) {
  await test(`real Floe (${REAL_FLOE}): refresh lists real channels`, async () => {
    await goto(SITE);
    await settings("connections");
    await sec("Connections", `T.click(s, 'Edit')`);
    await sec(
      "Edit connections",
      `T.set(s, 'floe.example.com', ${JSON.stringify(REAL_FLOE)});`,
    );
    await press("Edit connections", "Save");
    await use("channels");
    await evaluate(`T.click(T.sec('Channels'), 'Refresh')`);
    // A first Floe-mode sync reads the validator's whole history; on
    // preprod that is thousands of channels (about 100 s in Nov 2026).
    await waitFor(
      `T.sec('Channels').querySelector('[aria-pressed]') && /under all on chain/.test(T.sec('Channels').textContent)`,
      "channels outside my scope are hidden by default, and counted",
      240000,
    );
    // Widen to all on chain, done groups open: many real channels.
    await evaluate(`location.hash = '#/channels?scope=all&done=1'`);
    await waitFor(
      `T.sec('Channels').querySelectorAll('tbody[data-lines] tr').length > 10`,
      "many real channels",
      60000,
    );
    const n = await evaluate(
      `T.sec('Channels').querySelectorAll('tbody[data-lines] tr').length`,
    );
    const sample = await evaluate(
      `T.sec('Channels').querySelector('tbody[data-lines] tr').innerText`,
    );
    expect(
      /Opened|Closed|Settled|Ended|Elapsed|Terminated/.test(sample),
      `a real state: ${sample}`,
    );
    console.log(
      `     ${n} real channels; first row: ${sample.replace(/\s+/g, " ")}`,
    );
    // Channels are listed as channels, each with its lines -- never one row per line.
    const ofN = await evaluate(
      `(T.sec('Channels').textContent.match(/(\\d+) of (\\d+)\\s*·/) || [])[2]`,
    );
    expect(Number(ofN) > 50, `a long list is paged: ${ofN}`);
    await sec("Channels", `T.click(s, 'more')`);
    await waitFor(
      `T.sec('Channels').querySelectorAll('tbody[data-lines]').length === ${Math.min(100, Number(ofN))}`,
      "more shows another page",
    );
    // Every view change is a route: "all" is undone by Back, and "fewer" too.
    await sec("Channels", `T.click(s, 'all')`);
    await waitFor(`location.hash.includes('n=all')`, "all is in the route");
    await waitFor(
      `T.sec('Channels').querySelectorAll('tbody[data-lines]').length >= ${ofN}`,
      "all shown",
      60000,
    );
    await evaluate(`history.back()`);
    await waitFor(
      `!location.hash.includes('n=all') && T.sec('Channels').querySelectorAll('tbody[data-lines]').length === ${Math.min(100, Number(ofN))}`,
      "Back undoes all",
    );
    await sec("Channels", `T.click(s, 'fewer')`);
    await waitFor(
      `T.sec('Channels').querySelectorAll('tbody[data-lines]').length === 50`,
      "fewer: one page again",
    );
    // The page size is a display setting; 0 lists everything.
    const setPage = async (n) => {
      await settings("display");
      await sec(
        "Display",
        `const i = [...s.querySelectorAll('label')].find((l) => l.textContent.includes('Per page')).querySelector('input'); i.value = '${n}'; i.dispatchEvent(new Event('change', { bubbles: true }))`,
      );
      await use("channels");
    };
    await setPage(0);
    // Leaving the page resets its view: widen it again.
    await evaluate(`location.hash = '#/channels?scope=all&done=1'`);
    // Everything listed: no "more", one group per channel (the canary may
    // add channels meanwhile, so compare with the count shown now).
    await waitFor(
      `!T.btn(T.sec('Channels'), 'more') && T.sec('Channels').querySelectorAll('tbody[data-lines]').length >= ${ofN}`,
      "one group per channel once everything is shown",
      60000,
    );
    // A reopened channel is one row; its details list every line.
    const reopened = `[...T.sec('Channels').querySelectorAll('tbody[data-lines]')].find((t) => Number(t.dataset.lines) > 1)`;
    expect(
      await evaluate(`!!${reopened}`),
      "channels that were reopened are one row, with their lines",
    );
    await evaluate(`${reopened}.querySelector('[data-details]').click()`);
    await waitFor(
      `document.querySelector('section.channel-page')?.innerText.includes('Line 2') && document.querySelectorAll('section.channel-page section.line ol.tl').length >= 2`,
      "details list every line",
    );
    await shot("real-floe-details");
    await evaluate(`history.back()`);
    await waitFor(
      `location.hash.startsWith('#/channels')`,
      "Back returns to the list",
    );
    await shot("real-floe");
  });
} else console.log("skip real Floe (unreachable or E2E_REAL=0)");

// --- done -----------------------------------------------------------------------

const failed = results.filter(([, ok]) => !ok).length;
console.log(`\n${results.length - failed}/${results.length} passed`);
browser.kill();
site.close();
mock.close();
fs.rmSync(tmp, { recursive: true, force: true });
process.exit(failed ? 1 : 0);
