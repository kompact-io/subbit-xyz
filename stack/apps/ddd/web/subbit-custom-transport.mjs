// DDD custom-transport module entry point. Loading this module installs the
// Subbit payer for every request made through the platform fetch.
import init, { JsStamp } from "./pkg/subbit_stamp.js";
import { createPortal } from "./payer-portal.mjs";
import { startPayer } from "./payer-widget.mjs";

// Capture the real fetch before replacing it; the payer uses it for terms and
// for the underlying HTTP exchanges.
const fetch = globalThis.fetch.bind(globalThis);
await init();

const widget = startPayer({
  server: globalThis.location.origin,
  stampFromSetup: (setup, ttl) => JsStamp.fromSetup(setup, ttl),
  createPortal: (options) =>
    createPortal({
      ...options,
      mount: document.querySelector("ddd-transport") ?? undefined,
    }),
  fetch,
});

globalThis.fetch = widget.fetch;
