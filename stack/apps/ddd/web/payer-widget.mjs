// The shell: the widget's entire async life. It composes the core
// (payer.mjs), a portal (payer-portal.mjs's `createPortal`, injected so
// tests can pass a fake), and the stamp binding the page provides. Every
// effect lives here; the core stays synchronous. See
// docs/design/payer-widget.md for the design and the signature.
import { createPayer, checkServer, dddWrite } from "./payer.mjs";

export function startPayer({
  server = globalThis.location?.origin,
  // The stamp binding, e.g. JsStamp.fromSetup from subbit_stamp.js.
  stampFromSetup,
  createPortal,
  fetch = globalThis.fetch,
  // Recoverable state only — the cache never carries key material, and the
  // setup line (the secret) stays in memory: this widget never persists it.
  cache,
  ttl = 300n,
}) {
  const origin = checkServer(server).origin;
  let payer = null;
  const portal = createPortal({ onSetup: connect });
  portal.render({ phase: "needs-setup" });

  // The paste is the secret's one entrance. The cache is applied
  // best-effort first (it is only the catalog today), then fresh terms
  // replace it; a cold stamp would self-heal through the OldIou round
  // anyway, so nothing here is load-bearing for correctness.
  async function connect(setup) {
    const stamp = stampFromSetup(setup, ttl);
    const saved = await cache?.load();
    if (saved?.catalog) {
      try {
        stamp.setCatalog(saved.catalog);
      } catch {
        // a stale entry; the fresh terms below replace it
      }
    }
    const terms = await fetch(new URL("/v1/terms", origin), {
      signal: AbortSignal.timeout(5000),
    });
    if (!terms.ok) {
      throw new Error(`Provider terms unavailable (${terms.status}).`);
    }
    stamp.setCatalog(JSON.stringify((await terms.json()).catalog));
    payer = createPayer({
      stamp,
      env: { fetch, consent: portal.consent },
      server,
    });
    await settle();
  }

  // After every settled write: show the fold, persist it (best-effort — the
  // cache is an optimization, resync is the mechanism).
  async function settle() {
    if (!payer) return;
    try {
      portal.render(payer.view());
      const cacheable = payer.toCache();
      if (cacheable) await cache?.save(cacheable);
    } catch (e) {
      console.warn("payer: the settle step failed", e);
    }
  }

  return {
    // Hand this to the app: ddd's client({ fetch }) consumes it directly, or
    // a page patches globalThis.fetch with it before the app boots.
    fetch: (input, init) => {
      const write = dddWrite(input, init, origin);
      if (!payer) {
        // Reads pass; a write refuses before any payment round.
        if (write) throw new Error("Paste a stamp setup to pay for writes.");
        return fetch(input, init);
      }
      const call = payer.transport(input, init);
      return write ? call.finally(settle) : call;
    },
  };
}
