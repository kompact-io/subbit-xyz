import assert from "node:assert/strict";
import { test } from "node:test";
import { stampFetch } from "./stamp-fetch.mjs";

const server = "http://127.0.0.1:6435";
const object = `${server}/ddd/v1/r/${"A".repeat(43)}`;

test("only scoped writes are stamped, and a paid DDD error keeps its response", async () => {
  const calls = [];
  const stamp = {
    quote: () => 5n,
    spend: (cost) => (calls.push(cost), "stamp"),
    response: (receipt) => calls.push(receipt),
  };
  const fetch = stampFetch({
    server,
    stamp,
    fetch: async (url, init) => {
      if (!init?.headers?.has("subbit"))
        return new Response("missing", { status: 404 });
      assert.equal(url, object);
      assert.equal(init.redirect, "error");
      return new Response("condition failed", {
        status: 412,
        headers: { subbit: "refunded" },
      });
    },
  });
  assert.equal((await fetch(object)).status, 404);
  assert.equal(
    (await fetch(object.replace("6435", "6436"), { method: "PUT" })).status,
    404,
  );
  const response = await fetch(object, { method: "PUT" });
  assert.equal(response.status, 412);
  assert.equal(await response.text(), "condition failed");
  assert.deepEqual(calls, [5n, "refunded"]);
});

test("a refusal goes to the stamp, and the next request waits for it", async () => {
  const calls = [];
  let release;
  const first = new Promise((resolve) => {
    release = resolve;
  });
  const stamp = {
    quote: () => 5n,
    spend: () => (calls.push("spend"), "stamp"),
    failure: (status, bytes) => {
      calls.push([status, bytes[0]]);
      throw new Error("no channel");
    },
  };
  const fetch = stampFetch({
    server,
    stamp,
    fetch: async () => {
      await first;
      return new Response(Uint8Array.of(123), { status: 402 });
    },
  });
  const a = assert.rejects(fetch(object, { method: "PUT" }), /no channel/);
  const b = assert.rejects(fetch(object, { method: "PUT" }), /no channel/);
  await Promise.resolve();
  assert.deepEqual(calls, ["spend"]);
  release();
  await Promise.all([a, b]);
  assert.deepEqual(calls, ["spend", [402, 123], "spend", [402, 123]]);
});
