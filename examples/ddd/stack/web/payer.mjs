// The payer widget's core, against the stamp's wasm surface (`JsStamp`:
// quote, spend, response, failure, committed, catalog, setCatalog). No DOM
// here and no storage: this file composes the stamp's synchronous steps with
// the environment's effects, and the one thing the app consumes is
// `transport` — a callable shaped as the platform `fetch`.
//
// The design is docs/design/payer-widget.md; the shell that composes this
// with a portal is payer-widget.mjs, and the reference DOM surface is
// payer-portal.mjs.

const writePath = /^\/ddd\/v1\/[br]\/[A-Za-z0-9_-]{43}$/;
const loopback = ["127.0.0.1", "[::1]", "localhost"];

// Vanilla's OldIou (subbit_l2_dto's vanilla::http_status): the stamp was
// behind — a fresh page, another tab spent — so the refusal's CBOR body
// carries the channel status, `failure` folds it in, and one fresh `spend`
// signs from corrected state. Every other refusal is a real answer;
// resending would only double the load.
const RESYNC = 409;

// A refusal's status names its cause (vanilla again); the status picks the
// retry and the outcome the human sees.
const CAUSES = {
  402: "insufficient_funds",
  404: "no_channel",
  403: "channel_closed",
  429: "rate_limited",
  401: "invalid_auth",
  400: "invalid_iou",
};

export function checkServer(server) {
  const url = new URL(server);
  if (
    url.pathname !== "/" ||
    url.username ||
    url.password ||
    url.search ||
    url.hash ||
    !(
      url.protocol === "https:" ||
      (url.protocol === "http:" && loopback.includes(url.hostname))
    )
  ) {
    throw new Error("The payer needs an HTTPS origin, or loopback HTTP.");
  }
  return url;
}

// Is this request a paid write to `origin`? Reads — and writes to any other
// origin — pass through: an IOU is not path-bound, so the stamp never signs
// for a host the human did not choose.
export function dddWrite(input, init, origin) {
  if (init?.method !== "PUT") return false;
  try {
    const url = new URL(input);
    return url.origin === origin && writePath.test(url.pathname);
  } catch {
    return false;
  }
}

export function createPayer({ stamp, env, server }) {
  const target = checkServer(server);
  let last;
  let queue = Promise.resolve();

  const abortOf = (signal) =>
    new Promise((_, reject) => {
      const fail = () =>
        reject(signal.reason ?? new Error("The app aborted the request."));
      if (signal.aborted) fail();
      else signal.addEventListener("abort", fail, { once: true });
    });

  // One paid write: quote, consent, then the rounds. Refusal rounds collapse
  // here — the app's operation sees exactly one final response, never a 402
  // or a 409, because its protocol has no payment semantics: a refusal
  // handed to `read()` would read as a denied write.
  async function paidWrite(input, init) {
    init.signal?.throwIfAborted();
    const path = new URL(input).pathname;
    const cost = stamp.quote(path);
    if (cost == null) throw new Error("This write has no agreed quote.");
    const ask = env.consent?.({ path, cost }) ?? true;
    const allowed = init.signal
      ? await Promise.race([ask, abortOf(init.signal)])
      : await ask;
    if (!allowed) {
      last = { kind: "declined", path, cost };
      throw new Error("You declined to pay for this write.");
    }
    for (let round = 1; ; round++) {
      init.signal?.throwIfAborted();
      const headers = new Headers(init.headers);
      headers.set("subbit", stamp.spend(cost));
      const response = await env.fetch(input, {
        ...init,
        headers,
        redirect: "error",
      });
      const receipt = response.headers.get("subbit");
      if (receipt) {
        stamp.response(receipt);
        last = {
          kind: "paid",
          path,
          cost,
          committed: stamp.committed(),
          rounds: round,
        };
        return response;
      }
      if (response.ok) {
        throw new Error(
          "Missing Subbit receipt; the outcome of this write is unknown.",
        );
      }
      const bytes = new Uint8Array(await response.arrayBuffer());
      // The refusal's body carries the channel status; `failure` folds it
      // in and throws. Whatever the fold said, the status decides below.
      try {
        stamp.failure(response.status, bytes);
      } catch {
        // folded, or refused outright
      }
      if (response.status === RESYNC && round === 1) continue;
      last = {
        kind: "refused",
        cause: CAUSES[response.status] ?? "other",
        status: response.status,
      };
      throw new Error(`Subbit rejected the write (${response.status}).`);
    }
  }

  return {
    // The one callable the app consumes (the proposal's DddTransport).
    transport: (input, init) => {
      if (!dddWrite(input, init, target.origin)) return env.fetch(input, init);
      // Writes serialize: the stamp is one state machine, and consent asks
      // one question at a time.
      const run = queue.then(() => paidWrite(input, init));
      queue = run.catch(() => {});
      return run;
    },
    isWrite: (input, init) => dddWrite(input, init, target.origin),
    // No key material — only what the stamp itself projects. Spent, mac and
    // in-flight need cache bindings the wasm does not expose yet; until then
    // the cache carries the catalog alone, and a cold stamp self-heals
    // through the OldIou round anyway.
    toCache: () => {
      const catalog = stamp.catalog();
      return catalog == null ? null : { catalog };
    },
    // The view model: plain data for the portal to render.
    view: () => ({
      phase: "ready",
      balance: stamp.committed(),
      ...(last ? { last } : {}),
    }),
  };
}
