import { createServer } from "node:http";
import { once } from "node:events";
import assert from "node:assert/strict";
import { test } from "node:test";
import { proxy } from "./server.mjs";

const path = `/ddd/v1/r/${"A".repeat(43)}`;
const blob = `/ddd/v1/b/${"A".repeat(43)}`;

test("only DDD PUTs spend; refusals, upstream statuses and refunds stay distinct", async (t) => {
  const listen = async (server) => {
    server.listen(0, "127.0.0.1");
    await once(server, "listening");
    t.after(() => server.close());
    return `http://127.0.0.1:${server.address().port}`;
  };
  const gateCalls = [];
  const gate = await listen(
    createServer((req, res) => {
      gateCalls.push(req.url);
      if (req.url === "/v1/terms") return res.writeHead(200).end("terms");
      if (!req.headers.subbit)
        return res
          .writeHead(402, { "content-type": "application/cbor" })
          .end("refusal");
      res
        .writeHead(200, {
          subbit: req.url.includes("refund") ? "refunded" : "admitted",
        })
        .end();
    }),
  );
  const upstreamCalls = [];
  const upstream = await listen(
    createServer(async (req, res) => {
      const chunks = [];
      for await (const chunk of req) chunks.push(chunk);
      upstreamCalls.push([
        req.method,
        req.url,
        req.headers,
        Buffer.concat(chunks).toString(),
      ]);
      if (req.method === "GET") return res.writeHead(404).end("missing");
      if (req.method === "HEAD")
        return res
          .writeHead(200, { "content-length": 184, expires: "tomorrow" })
          .end();
      if (req.headers["if-match"])
        return res.writeHead(412).end("condition failed");
      res.writeHead(204, { etag: '"2"' }).end();
    }),
  );
  const edge = await listen(proxy({ upstream, gate }));
  const send = (init) => fetch(edge + path, init);
  assert.equal(
    await (await fetch(edge + "/.well-known/subbit")).text(),
    "terms",
  );
  const preflight = await send({ method: "OPTIONS" });
  assert.match(preflight.headers.get("access-control-allow-headers"), /subbit/);
  const read = await send();
  assert.equal(read.status, 404);
  assert.equal(await read.text(), "missing");
  const head = await send({ method: "HEAD" });
  assert.equal(head.headers.get("content-length"), "184");
  assert.equal(await head.text(), "");
  assert.deepEqual(gateCalls, ["/v1/terms"]);

  const refusal = await send({ method: "PUT" });
  assert.equal(refusal.status, 402);
  assert.equal(await refusal.text(), "refusal");
  assert.equal(upstreamCalls.length, 2);
  const accepted = await send({
    method: "PUT",
    headers: { subbit: "stamp" },
    body: "ref",
  });
  assert.equal(accepted.status, 204);
  assert.equal(accepted.headers.get("etag"), '"2"');
  assert.equal(accepted.headers.get("subbit"), "admitted");
  assert.match(accepted.headers.get("access-control-expose-headers"), /subbit/);
  assert.equal(upstreamCalls[2][2].subbit, undefined);
  assert.equal(upstreamCalls[2][3], "ref");
  const conflict = await send({
    method: "PUT",
    headers: { subbit: "stamp", "if-match": '"1"' },
  });
  assert.equal(conflict.status, 412);
  assert.equal(conflict.headers.get("subbit"), "refunded");
  assert.equal(await conflict.text(), "condition failed");
  assert.equal(upstreamCalls[3][2]["if-match"], '"1"');
  assert.deepEqual(gateCalls, [
    "/v1/terms",
    `/v1/spend${path}`,
    `/v1/spend${path}`,
    `/v1/spend${path}`,
    `/v1/refund${path}`,
  ]);

  const oversized = await fetch(edge + blob, {
    method: "PUT",
    headers: { subbit: "stamp" },
    body: Buffer.alloc(32769),
  });
  assert.equal(oversized.status, 413);
  assert.equal(gateCalls.length, 5);
});

test("a refused or unreachable Gate cannot forward writes; upstream outage refunds once", async (t) => {
  const gateCalls = [];
  const gate = createServer((req, res) => {
    gateCalls.push(req.url);
    res.writeHead(200, { subbit: "receipt" }).end();
  });
  gate.listen(0, "127.0.0.1");
  await once(gate, "listening");
  t.after(() => gate.close());
  const absent = createServer();
  absent.listen(0, "127.0.0.1");
  await once(absent, "listening");
  const endpoint = `http://127.0.0.1:${absent.address().port}`;
  absent.close();
  await once(absent, "close");
  const edge = proxy({
    upstream: endpoint,
    gate: `http://127.0.0.1:${gate.address().port}`,
  });
  edge.listen(0, "127.0.0.1");
  await once(edge, "listening");
  t.after(() => edge.close());
  const send = () =>
    fetch(`http://127.0.0.1:${edge.address().port}${path}`, {
      method: "PUT",
      headers: { subbit: "stamp" },
    });
  assert.equal((await send()).status, 502);
  assert.deepEqual(gateCalls, [`/v1/spend${path}`, `/v1/refund${path}`]);
  await new Promise((resolve) => gate.close(resolve));
  assert.equal((await send()).status, 502);
  assert.equal(gateCalls.length, 2);
});
