const write = /^\/ddd\/v1\/[br]\/[A-Za-z0-9_-]{43}$/;

// A fetch wrapper for DDD's existing client({ fetch }) option. One instance
// per configured HTTPS origin (or loopback dev URL) and channel; no persistence.
export function stampFetch({ server, stamp, fetch = globalThis.fetch }) {
  const target = new URL(server);
  if (
    target.pathname !== "/" ||
    target.username ||
    target.password ||
    target.search ||
    target.hash ||
    !(
      target.protocol === "https:" ||
      (target.protocol === "http:" &&
        ["127.0.0.1", "[::1]", "localhost"].includes(target.hostname))
    )
  ) {
    throw new Error("The stamp needs an HTTPS origin or a local HTTP origin.");
  }
  let queue = Promise.resolve();
  return (input, init) => {
    const url = new URL(input);
    if (
      url.origin !== target.origin ||
      init?.method !== "PUT" ||
      !write.test(url.pathname)
    ) {
      return fetch(input, init);
    }
    const run = queue.then(async () => {
      init.signal?.throwIfAborted();
      const cost = stamp.quote(url.pathname);
      if (cost == null)
        throw new Error("This write has no agreed Subbit quote.");
      const headers = new Headers(init.headers);
      headers.set("subbit", stamp.spend(cost));
      const response = await fetch(input, {
        ...init,
        headers,
        redirect: "error",
      });
      const receipt = response.headers.get("subbit");
      if (receipt) {
        // An admitted write can still return a DDD error, e.g. 412.
        stamp.response(receipt);
      } else if (!response.ok) {
        const bytes = new Uint8Array(await response.arrayBuffer());
        stamp.failure(response.status, bytes);
        throw new Error(`Subbit rejected the write (${response.status}).`);
      } else {
        throw new Error(
          "Missing Subbit receipt; the outcome of this write is unknown.",
        );
      }
      return response;
    });
    queue = run.catch(() => {});
    return run;
  };
}
