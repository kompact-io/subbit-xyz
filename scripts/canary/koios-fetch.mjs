// usage: node koios-fetch.mjs <rundir>
// Reads <rundir>/run.clean.log, extracts our tx ids (canary/claim), fetches tx_info for them,
// the block range they span, every tx of those blocks, and caches all JSON under <rundir>/koios/.
// Only public tx/block hashes are sent. <= ~1.6 requests/s.
import fs from "node:fs";
const D = process.argv[2];
const K = `${D}/koios`;
fs.mkdirSync(K, { recursive: true });
const API = "https://preprod.koios.rest/api/v1";
const sleep = (ms) => new Promise((r) => setTimeout(r, ms));
let last = 0;
async function req(path, body) {
  for (let attempt = 0; attempt < 6; attempt++) {
    const wait = 650 - (Date.now() - last);
    if (wait > 0) await sleep(wait);
    last = Date.now();
    try {
      const r = await fetch(
        `${API}/${path}`,
        body === undefined
          ? { headers: { accept: "application/json" } }
          : {
              method: "POST",
              headers: {
                "content-type": "application/json",
                accept: "application/json",
              },
              body: JSON.stringify(body),
            },
      );
      if (r.ok) return await r.json();
      console.error(`HTTP ${r.status} on ${path}; retry`);
    } catch (e) {
      console.error(`fetch error on ${path}: ${e}; retry`);
    }
    await sleep(3000 * (attempt + 1));
  }
  throw new Error(`giving up on ${path}`);
}
const loadJ = (f, d) =>
  fs.existsSync(f) ? JSON.parse(fs.readFileSync(f, "utf8")) : d;
const saveJ = (f, v) => fs.writeFileSync(f, JSON.stringify(v));

// ---- our txs from the log
const log = fs.readFileSync(`${D}/run.clean.log`, "utf8").split("\n");
const ours = {}; // hash -> {kind, ts, opens, wills, events:[]}
const add = (h, kind, ts, extra = {}) => {
  ours[h] ??= { kind, ts, events: [] };
  Object.assign(ours[h], extra);
};
for (const l of log) {
  const ts = (l.match(/^(\d{4}-\d\d-\d\dT[\d:.]+Z)/) || [])[1];
  let m;
  if (
    (m = l.match(/batch submitted hash=([0-9a-f]{64}) opens=(\d+) wills=(\d+)/))
  )
    add(m[1], "canary", ts, { opens: +m[2], wills: +m[3] });
  else if (
    (m = l.match(
      /claim batch submitted; tracking until it lands submitted=([0-9a-f]{64})/,
    ))
  )
    add(m[1], "claim", ts);
  else if ((m = l.match(/in-flight claim batch confirmed id=([0-9a-f]{64})/))) {
    add(m[1], "claim", ts);
    ours[m[1]].events.push("confirmed");
  } else if (
    (m = l.match(/claim batch can no longer land.*? id=([0-9a-f]{64})/))
  ) {
    add(m[1], "claim", ts);
    ours[m[1]].events.push("dead");
  } else if (
    (m = l.match(/claim batch was refused as built.*? id=([0-9a-f]{64})/))
  ) {
    add(m[1], "claim", ts);
    ours[m[1]].events.push("refused");
  } else if (
    (m = l.match(/tx can no longer land, rebuilding id=([0-9a-f]{64})/))
  ) {
    add(m[1], "canary", ts);
    ours[m[1]].events.push("dead");
  }
}
saveJ(`${K}/ours-log.json`, ours);
const hashes = Object.keys(ours);
console.error(
  `our txs in log: ${hashes.length} (canary ${hashes.filter((h) => ours[h].kind === "canary").length}, claim ${hashes.filter((h) => ours[h].kind === "claim").length})`,
);

const txOpts = {
  _inputs: true,
  _metadata: false,
  _assets: false,
  _withdrawals: false,
  _certs: false,
  _scripts: true,
  _bytecode: false,
};
async function txInfo(list, cacheFile) {
  const cache = loadJ(cacheFile, {});
  const todo = list.filter((h) => !(h in cache));
  for (let i = 0; i < todo.length; i += 50) {
    const chunk = todo.slice(i, i + 50);
    const res = await req("tx_info", { _tx_hashes: chunk, ...txOpts });
    for (const t of res) {
      const pcs = t.plutus_contracts || [];
      let steps = 0,
        mem = 0,
        nred = 0;
      const kinds = {};
      const KN = [
        ["Add", "Sub", "Close", "Settle"],
        ["End", "Elapse"],
      ];
      for (const p of pcs) {
        const r = p?.input?.redeemer;
        const u = r?.unit;
        if (u) {
          steps += +u.steps;
          mem += +u.mem;
          nred++;
        }
        const lst = r?.datum?.value?.fields?.[0]?.list;
        if (Array.isArray(lst))
          for (const s of lst) {
            const k = KN[s?.constructor]?.[s?.fields?.[0]?.constructor] ?? "?";
            kinds[k] = (kinds[k] || 0) + 1;
          }
      }
      cache[t.tx_hash] = {
        block_hash: t.block_hash,
        block_height: t.block_height,
        ts: t.tx_timestamp,
        idx: t.tx_block_index,
        size: t.tx_size,
        fee: +t.fee,
        steps,
        mem,
        nred,
        kinds,
        nin: (t.inputs || []).length,
        nout: (t.outputs || []).length,
      };
    }
    for (const h of chunk) if (!(h in cache)) cache[h] = null; // not on chain (yet)
    saveJ(cacheFile, cache);
    console.error(`tx_info ${Math.min(i + 50, todo.length)}/${todo.length}`);
  }
  return cache;
}
const mine = await txInfo(hashes, `${K}/ours.json`);
// refetch nulls once (maybe landed late)
const nulls = hashes.filter((h) => mine[h] === null);
if (nulls.length) {
  for (const h of nulls) delete mine[h];
  saveJ(`${K}/ours.json`, mine);
  await txInfo(nulls, `${K}/ours.json`);
}
const mine2 = loadJ(`${K}/ours.json`, {});
const heights = Object.values(mine2)
  .filter(Boolean)
  .map((t) => t.block_height);
const lo = Math.min(...heights),
  hi = Math.max(...heights);
console.error(`block range ${lo}..${hi} (${hi - lo + 1} blocks)`);

let blocks = [];
for (let a = lo; a <= hi; a += 1000) {
  const b = Math.min(hi, a + 999);
  blocks = blocks.concat(
    await req(
      `blocks?block_height=gte.${a}&block_height=lte.${b}&select=hash,block_height,block_size,tx_count,block_time,abs_slot&order=block_height.asc`,
    ),
  );
}
saveJ(`${K}/blocks.json`, blocks);
const btx = loadJ(`${K}/block_txs.json`, {});
const need = blocks.filter((b) => !(b.hash in btx)).map((b) => b.hash);
for (let i = 0; i < need.length; i += 20) {
  const res = await req("block_txs", { _block_hashes: need.slice(i, i + 20) });
  for (const h of need.slice(i, i + 20)) btx[h] = [];
  for (const r of res) {
    if (Array.isArray(r.tx_hashes)) btx[r.block_hash] = r.tx_hashes;
    else if (r.tx_hash) btx[r.block_hash].push(r.tx_hash);
  }
  saveJ(`${K}/block_txs.json`, btx);
  console.error(`block_txs ${Math.min(i + 20, need.length)}/${need.length}`);
}
const all = [...new Set(Object.values(btx).flat())].filter(
  (h) => !(h in mine2) || mine2[h] === null,
);
await txInfo(all, `${K}/others.json`);
console.error("done");
