import { createServer } from "node:http";
import { readFile } from "node:fs/promises";
import { pathToFileURL } from "node:url";
import { join } from "node:path";

const objectPath = /^\/ddd\/v1\/[br]\/[A-Za-z0-9_-]{43}$/;
const terms = new Set(["/v1/terms", "/.well-known/subbit"]);
const dddRequest = [
  "content-type",
  "ddd-expire-at",
  "if-match",
  "if-none-match",
];
const dddResponse = ["content-type", "etag", "expires"];
const assets = new Map([
  ["/", ["index.html", "text/html; charset=utf-8"]],
  ["/stamp-fetch.mjs", ["stamp-fetch.mjs", "text/javascript"]],
  ["/smoke.mjs", ["smoke.mjs", "text/javascript"]],
  ["/paid-chat.mjs", ["paid-chat.mjs", "text/javascript"]],
  [
    "/subbit-custom-transport.mjs",
    ["subbit-custom-transport.mjs", "text/javascript"],
  ],
  ["/payer-widget.mjs", ["payer-widget.mjs", "text/javascript"]],
  ["/payer-portal.mjs", ["payer-portal.mjs", "text/javascript"]],
  ["/payer.mjs", ["payer.mjs", "text/javascript"]],
]);
const stampAssets = new Map([
  ["/pkg/subbit_stamp.js", ["subbit_stamp.js", "text/javascript"]],
  ["/pkg/subbit_stamp_bg.wasm", ["subbit_stamp_bg.wasm", "application/wasm"]],
]);
const dddAssets = new Map([
  ["/pkg/ddd.js", ["ddd.js", "text/javascript"]],
  ["/pkg/ddd_bg.wasm", ["ddd_bg.wasm", "application/wasm"]],
]);

export function proxy({
  upstream,
  gate,
  www,
  stampPkg,
  dddWasm,
  maxBody = 32 * 1024,
  timeout = 5000,
}) {
  const request = (origin, path, init) =>
    fetch(origin + path, {
      ...init,
      redirect: "error",
      signal: AbortSignal.timeout(timeout),
    });
  return createServer(async (req, res) => {
    // All routes are loopback-only. The app can be served on a separate port.
    res.setHeader("Access-Control-Allow-Origin", "*");
    res.setHeader("Access-Control-Expose-Headers", "etag, expires, subbit");
    res.setHeader("Cache-Control", "no-store");
    const end = (status, body) => res.writeHead(status).end(body);
    const relay = async (reply, headers, head = false) => {
      const body = head ? undefined : Buffer.from(await reply.arrayBuffer());
      for (const name of headers) {
        const value = reply.headers.get(name);
        if (value !== null) res.setHeader(name, value);
      }
      end(reply.status, body);
    };
    const path = req.url?.split("?", 1)[0];
    const method = req.method;
    try {
      const asset =
        assets.get(path) ?? stampAssets.get(path) ?? dddAssets.get(path);
      const assetRoot = stampAssets.has(path)
        ? stampPkg
        : dddAssets.has(path)
          ? dddWasm
          : www;
      if (assetRoot && asset && method === "GET") {
        const [file, type] = asset;
        const body = await readFile(join(assetRoot, file));
        res.setHeader("Content-Type", type);
        return end(200, body);
      }
      if (terms.has(path) && method === "GET") {
        return await relay(await request(gate, "/v1/terms"), ["content-type"]);
      }
      const isObject = objectPath.test(path);
      if (!isObject && path !== "/ddd/v1/") return end(404);
      if (method === "OPTIONS") {
        res.setHeader(
          "Access-Control-Allow-Methods",
          isObject ? "GET, HEAD, PUT" : "GET, HEAD",
        );
        res.setHeader(
          "Access-Control-Allow-Headers",
          [...dddRequest, "subbit"].join(", "),
        );
        return end(204);
      }
      if (
        !["GET", "HEAD"].includes(method) &&
        !(isObject && method === "PUT")
      ) {
        res.setHeader("Allow", isObject ? "GET, HEAD, PUT" : "GET, HEAD");
        return end(405);
      }
      if (method !== "PUT") {
        return await relay(
          await request(upstream, path, { method }),
          [...dddResponse, "content-length"],
          method === "HEAD",
        );
      }

      // Bound and finish reading the upload before spending. Only these fixed
      // DDD paths can reach Gate; no proxy input can select its admin routes.
      let size = 0;
      const chunks = [];
      const tooLarge = () => {
        res.setHeader("Connection", "close");
        end(413, "blob over the size limit");
      };
      if (Number(req.headers["content-length"]) > maxBody) return tooLarge();
      for await (const chunk of req.iterator({ destroyOnReturn: false })) {
        size += chunk.length;
        if (size > maxBody) return tooLarge();
        chunks.push(chunk);
      }
      const body = Buffer.concat(chunks, size);
      const auth =
        typeof req.headers.subbit === "string"
          ? { subbit: req.headers.subbit }
          : {};
      const admitted = await request(gate, `/v1/spend${path}`, {
        headers: auth,
      });
      if (!admitted.ok) {
        if (admitted.status < 400 || admitted.status >= 500) {
          await admitted.body?.cancel();
          return end(502, "Gate unavailable");
        }
        return await relay(admitted, ["content-type", "subbit"]);
      }
      const receipt = admitted.headers.get("subbit");
      await admitted.body?.cancel();
      if (!receipt) return end(502, "Gate did not return a payment reply");
      res.setHeader("Subbit", receipt);

      const refund = async () => {
        try {
          const reply = await request(gate, `/v1/refund${path}`, {
            headers: auth,
          });
          const updated = reply.headers.get("subbit");
          await reply.body?.cancel();
          if (!reply.ok || !updated) throw new Error("refund not confirmed");
          res.setHeader("Subbit", updated);
        } catch {
          // No retry: Gate's refund call is not idempotent.
          console.warn("DDD write refund not confirmed");
        }
      };
      const headers = Object.fromEntries(
        dddRequest.flatMap((name) =>
          typeof req.headers[name] === "string"
            ? [[name, req.headers[name]]]
            : [],
        ),
      );
      let reply;
      try {
        reply = await request(upstream, path, { method, headers, body });
      } catch {
        await refund();
        return end(502, "DDD upstream unavailable");
      }
      if (!reply.ok) await refund();
      return await relay(reply, dddResponse);
    } catch {
      if (!res.headersSent) end(502, "Local service unavailable");
      else res.destroy();
    }
  });
}

if (
  process.argv[1] &&
  import.meta.url === pathToFileURL(process.argv[1]).href
) {
  const [, , port, upstream, gate, www] = process.argv;
  proxy({
    upstream,
    gate,
    www,
    stampPkg: process.env.STACK_STAMP_PKG,
    dddWasm: process.env.STACK_DDD_WASM,
  }).listen(Number(port), "127.0.0.1");
}
