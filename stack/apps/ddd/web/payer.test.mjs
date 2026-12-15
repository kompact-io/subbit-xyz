// The payer widget against a scripted server: the conformance properties
// from docs/proposals/ddd-transport-seam.md, checked with a fake stamp and a
// fake portal — no wasm, no DOM. Run: node --test payer.test.mjs
import { test } from "node:test";
import assert from "node:assert/strict";
import { createPayer, dddWrite } from "./payer.mjs";
import { startPayer } from "./payer-widget.mjs";

const SERVER = "http://127.0.0.1:6435";
const BLOB = `${SERVER}/ddd/v1/b/${"A".repeat(43)}`;
const REF = `${SERVER}/ddd/v1/r/${"A".repeat(43)}`;
const BODY = new Uint8Array([1, 2, 3]);

// A stamp with the JsStamp surface: quote, spend, response, failure,
// committed, catalog, setCatalog. `failure` throws, as the wasm's does.
function fakeStamp(quote = () => 2_000_000n) {
  const stamp = {
    spends: [],
    receipts: [],
    failures: [],
    balance: 0n,
    catalogJson: null,
    quote,
    spend: (cost) => {
      const envelope = `spend:${stamp.spends.length + 1}`;
      stamp.spends.push([envelope, cost]);
      return envelope;
    },
    response: (receipt) => {
      stamp.receipts.push(receipt);
      stamp.balance += 2_000_000n;
    },
    failure: (status, bytes) => {
      stamp.failures.push([status, bytes]);
      throw new Error("refused");
    },
    committed: () => stamp.balance,
    catalog: () => stamp.catalogJson,
    setCatalog: (json) => {
      stamp.catalogJson = json;
    },
  };
  return stamp;
}

// A scripted server: `reply(round, request)` -> { status, headers?, body? }.
function fakeServer(reply) {
  const seen = [];
  const fetch = async (url, init) => {
    const request = {
      url: String(url),
      method: init?.method ?? "GET",
      headers: new Headers(init?.headers),
      body: init?.body,
    };
    seen.push(request);
    const r = reply(seen.length, request);
    return new Response(r.body ?? null, {
      status: r.status,
      headers: r.headers ?? {},
    });
  };
  return { fetch, seen };
}

const consentRecording = (answer = true) => {
  const asks = [];
  return {
    asks,
    consent: (quote) => (asks.push(quote), Promise.resolve(answer)),
  };
};

const cacheRecording = () => {
  const saved = [];
  return { saved, load: async () => null, save: async (c) => saved.push(c) };
};

test("the write predicate: only blob and ref PUTs on the chosen origin", () => {
  assert.equal(dddWrite(BLOB, { method: "PUT" }, SERVER), true);
  assert.equal(dddWrite(REF, { method: "PUT" }, SERVER), true);
  assert.equal(dddWrite(`${SERVER}/ddd/v1/`, { method: "PUT" }, SERVER), false);
  assert.equal(dddWrite(BLOB, { method: "GET" }, SERVER), false);
  assert.equal(
    dddWrite(BLOB, { method: "PUT" }, "https://other.example"),
    false,
  );
  assert.equal(dddWrite("/relative", { method: "PUT" }, SERVER), false);
});

test("reads pass through: no stamp, no consent, no payment header", async () => {
  const stamp = fakeStamp();
  const { fetch, seen } = fakeServer(() => ({ status: 200, body: "hi" }));
  const payer = createPayer({ stamp, env: { fetch }, server: SERVER });
  const r = await payer.transport(`${SERVER}/ddd/v1/`, { method: "GET" });
  assert.equal(r.status, 200);
  assert.equal(seen[0].headers.get("subbit"), null);
  assert.equal(stamp.spends.length, 0);
});

test("a paid write: consented, spent once, receipt applied, reported paid", async () => {
  const stamp = fakeStamp();
  const { fetch, seen } = fakeServer(() => ({
    status: 204,
    headers: { subbit: "receipt:1" },
  }));
  const consent = consentRecording(true);
  const payer = createPayer({
    stamp,
    env: { fetch, consent: consent.consent },
    server: SERVER,
  });
  const r = await payer.transport(BLOB, { method: "PUT", body: BODY });
  assert.equal(r.status, 204);
  assert.deepEqual(consent.asks, [
    { path: `/ddd/v1/b/${"A".repeat(43)}`, cost: 2_000_000n },
  ]);
  assert.equal(seen[0].headers.get("subbit"), "spend:1");
  assert.deepEqual(stamp.receipts, ["receipt:1"]);
  assert.deepEqual(payer.view().last, {
    kind: "paid",
    path: `/ddd/v1/b/${"A".repeat(43)}`,
    cost: 2_000_000n,
    committed: 2_000_000n,
    rounds: 1,
  });
});

test("an OldIou refusal collapses: resync, retry once, one app response", async () => {
  const stamp = fakeStamp();
  const { fetch, seen } = fakeServer((round) =>
    round === 1
      ? { status: 409, body: new Uint8Array([9]) }
      : { status: 204, headers: { subbit: "receipt:2" } },
  );
  const payer = createPayer({ stamp, env: { fetch }, server: SERVER });
  const r = await payer.transport(BLOB, { method: "PUT", body: BODY });
  assert.equal(r.status, 204);
  // Two HTTP rounds for one app-level call, with byte-identical bodies…
  assert.equal(seen.length, 2);
  assert.deepEqual(seen[0].body, seen[1].body);
  // …but a fresh spend: the refusal folded the channel status in.
  assert.notEqual(seen[0].headers.get("subbit"), seen[1].headers.get("subbit"));
  assert.deepEqual(stamp.failures, [[409, new Uint8Array([9])]]);
  const last = payer.view().last;
  assert.equal(last.kind, "paid");
  assert.equal(last.rounds, 2);
});

test("a 402 is terminal: one attempt, a classified cause, no retry", async () => {
  const stamp = fakeStamp();
  const { fetch, seen } = fakeServer(() => ({
    status: 402,
    body: new Uint8Array([2]),
  }));
  const payer = createPayer({ stamp, env: { fetch }, server: SERVER });
  await assert.rejects(
    payer.transport(BLOB, { method: "PUT", body: BODY }),
    /Subbit rejected the write \(402\)/,
  );
  assert.equal(seen.length, 1);
  assert.equal(payer.view().last.cause, "insufficient_funds");
});

test("declining consent refuses before any payment round", async () => {
  const stamp = fakeStamp();
  const { fetch, seen } = fakeServer(() => {
    throw new Error("the server must not be reached");
  });
  const consent = consentRecording(false);
  const payer = createPayer({
    stamp,
    env: { fetch, consent: consent.consent },
    server: SERVER,
  });
  await assert.rejects(
    payer.transport(BLOB, { method: "PUT", body: BODY }),
    /declined/i,
  );
  assert.equal(stamp.spends.length, 0);
  assert.equal(seen.length, 0);
  assert.equal(payer.view().last.kind, "declined");
});

test("an unquoted write refuses before consent or any spend", async () => {
  const stamp = fakeStamp(() => null);
  const consent = consentRecording(true);
  const payer = createPayer({
    stamp,
    env: {
      fetch: async () => {
        throw new Error("unreached");
      },
      consent: consent.consent,
    },
    server: SERVER,
  });
  await assert.rejects(
    payer.transport(BLOB, { method: "PUT", body: BODY }),
    /no agreed quote/,
  );
  assert.equal(consent.asks.length, 0);
  assert.equal(stamp.spends.length, 0);
});

test("writes to another origin pass through: an IOU is not path-bound", async () => {
  const stamp = fakeStamp();
  const { fetch, seen } = fakeServer(() => ({ status: 204 }));
  const payer = createPayer({ stamp, env: { fetch }, server: SERVER });
  await payer.transport(
    `https://elsewhere.example/ddd/v1/b/${"A".repeat(43)}`,
    {
      method: "PUT",
      body: BODY,
    },
  );
  assert.equal(seen[0].headers.get("subbit"), null);
  assert.equal(stamp.spends.length, 0);
});

test("the app's signal bounds the whole exchange, consent included", async () => {
  const stamp = fakeStamp();
  const { fetch, seen } = fakeServer(() => ({
    status: 204,
    headers: { subbit: "r" },
  }));
  const payer = createPayer({
    stamp,
    env: { fetch, consent: () => new Promise(() => {}) },
    server: SERVER,
  });
  const controller = new AbortController();
  const call = payer.transport(BLOB, {
    method: "PUT",
    body: BODY,
    signal: controller.signal,
  });
  controller.abort(new Error("the app gave up"));
  await assert.rejects(call, /the app gave up/);
  assert.equal(stamp.spends.length, 0);
  assert.equal(seen.length, 0);
});

test("a success without a receipt is an unknown outcome, never a silent pass", async () => {
  const stamp = fakeStamp();
  const { fetch } = fakeServer(() => ({ status: 204 }));
  const payer = createPayer({ stamp, env: { fetch }, server: SERVER });
  await assert.rejects(
    payer.transport(BLOB, { method: "PUT", body: BODY }),
    /Missing Subbit receipt/,
  );
  assert.equal(stamp.receipts.length, 0);
});

test("the shell: writes need a setup first; the paste readies, pays, persists", async () => {
  const stamp = fakeStamp();
  const catalog = JSON.stringify({ resources: {} });
  const { fetch, seen } = fakeServer((round, request) => {
    if (request.url.endsWith("/v1/terms")) {
      return {
        status: 200,
        body: JSON.stringify({ catalog: { resources: {} } }),
      };
    }
    if (request.method === "PUT") {
      return { status: 204, headers: { subbit: `receipt:${round}` } };
    }
    return { status: 200, body: "read" };
  });
  const cache = cacheRecording();
  let portal;
  const widget = startPayer({
    server: SERVER,
    stampFromSetup: () => stamp,
    createPortal: (options) => {
      portal = {
        ...options,
        renders: [],
        render: (vm) => portal.renders.push(vm),
        consent: () => true,
      };
      return portal;
    },
    fetch,
    cache,
  });

  // Before the paste: reads pass through, writes refuse before spending.
  assert.equal(
    (await widget.fetch(`${SERVER}/ddd/v1/`, { method: "GET" })).status,
    200,
  );
  assert.throws(
    () => widget.fetch(BLOB, { method: "PUT", body: BODY }),
    /Paste a stamp setup/,
  );

  // The paste: terms are fetched, the stamp learns the catalog.
  await portal.onSetup("subbit-stamp:1:<key>:<tag>");
  assert.equal(stamp.catalog(), catalog);
  assert.ok(seen.some((r) => r.url.endsWith("/v1/terms")));

  // The paste also settles once: the portal shows ready, the cache is saved.
  assert.equal(cache.saved.length, 1);
  assert.deepEqual(cache.saved[0], { catalog });

  // A write goes through; the portal shows the fold; the cache is saved.
  assert.equal(
    (await widget.fetch(BLOB, { method: "PUT", body: BODY })).status,
    204,
  );
  const vm = portal.renders.at(-1);
  assert.equal(vm.phase, "ready");
  assert.equal(vm.last.kind, "paid");
  assert.equal(cache.saved.length, 2);
  // The cache carries no key material — only the stamp's own projection.
  assert.ok(!JSON.stringify(cache.saved).includes("subbit-stamp:1"));

  // A read afterwards settles nothing new.
  const saves = cache.saved.length;
  await widget.fetch(`${SERVER}/ddd/v1/`, { method: "GET" });
  assert.equal(cache.saved.length, saves);
});
