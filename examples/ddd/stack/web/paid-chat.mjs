import { stampFetch } from "./stamp-fetch.mjs";

const random = (n) => crypto.getRandomValues(new Uint8Array(n));
const now = () => Math.floor(Date.now() / 1000);

export async function paidChat(
  server,
  stamp,
  { Chat, Identity, capsRequest, readCaps },
) {
  const terms = await fetch(`${server}/v1/terms`, {
    signal: AbortSignal.timeout(5000),
  });
  if (!terms.ok)
    throw new Error(`Provider terms unavailable (${terms.status})`);
  stamp.setCatalog(JSON.stringify((await terms.json()).catalog));
  const sample = "A".repeat(43);
  const blob = stamp.quote(`/ddd/v1/b/${sample}`);
  const ref = stamp.quote(`/ddd/v1/r/${sample}`);
  if (blob == null || ref == null) throw new Error("Missing DDD write quote.");
  const send = stampFetch({ server, stamp });

  return {
    quote: blob + ref,
    async send() {
      // The DDD client can retry on conflicts. Only allow the quoted blob and ref.
      const writes = new Map([
        ["/ddd/v1/b/", blob],
        ["/ddd/v1/r/", ref],
      ]);
      async function call(req, read) {
        if (req.method === "PUT") {
          const prefix = req.path.slice(0, "/ddd/v1/b/".length);
          if (
            !writes.has(prefix) ||
            stamp.quote(req.path) !== writes.get(prefix)
          )
            throw new Error("Stopped before an unquoted or repeated write.");
          writes.delete(prefix);
        }
        const r = await send(server + req.path, {
          method: req.method,
          headers: req.headers,
          body: req.body,
          signal: AbortSignal.timeout(10000),
        });
        return read(r.status, r.headers, new Uint8Array(await r.arrayBuffer()));
      }
      async function run(op) {
        for (let req; (req = op.request());)
          await call(req, (...args) => op.read(...args));
        return op;
      }

      const alice = Chat.start(new Identity(random(32)), random(32), server);
      const bob = Chat.join(new Identity(random(32)), alice.setup());
      alice.add(bob.setup());
      const text = "DDD devnet smoke";
      const caps = await call(capsRequest(), readCaps);
      await run(alice.send(caps, text, now(), random(24), random(24)));
      const received = (
        await run(bob.fetch(alice.author, caps, now(), 1))
      ).result();
      if (received?.messages[0]?.text !== text)
        throw new Error("The free read-back did not match.");
    },
  };
}
