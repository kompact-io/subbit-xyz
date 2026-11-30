// usage: node koios-analyze.mjs <rundir> [busy_t1 busy_t2]  (epoch secs, block_time)
import fs from "node:fs";
const [D, B1, B2] = process.argv.slice(2);
const PRICE = Number(process.env.PRICE ?? 1000); // mean lovelace per L2 spend
const K = `${D}/koios`;
const J = (f) => JSON.parse(fs.readFileSync(`${K}/${f}`, "utf8"));
const P = {
  max_tx_size: 16384,
  max_block_size: 90112,
  max_block_ex_mem: 77500000,
  max_block_ex_steps: 20000000000,
  max_tx_ex_mem: 17500000,
  max_tx_ex_steps: 10000000000,
};
const log = J("ours-log.json"),
  ours = J("ours.json"),
  others = J("others.json"),
  blocks = J("blocks.json"),
  btx = J("block_txs.json");
const q = (a, p) => {
  if (!a.length) return NaN;
  const s = [...a].sort((x, y) => x - y);
  return s[Math.min(s.length - 1, Math.floor(p * s.length))];
};
const f = (x, d = 3) => (Number.isFinite(x) ? x.toFixed(d) : "-");
const pct = (n, d) => (d ? `${n} (${((100 * n) / d).toFixed(1)}%)` : `${n}`);

// tx tags
const tag = {};
for (const [h, v] of Object.entries(log)) tag[h] = v.kind;
const landed = Object.entries(ours).filter(([, v]) => v);
console.log(
  `== our txs: logged ${Object.keys(log).length}; on chain ${landed.length}`,
);
for (const k of ["canary", "claim"]) {
  const all = Object.keys(log).filter((h) => log[h].kind === k);
  const on = all.filter((h) => ours[h]);
  const dead = all.filter((h) => log[h].events.includes("dead"));
  const conf = all.filter((h) => log[h].events.includes("confirmed"));
  console.log(
    `${k}: logged ${all.length}, on chain ${on.length}, logged dead ${dead.length}${k === "claim" ? `, logged confirmed ${conf.length}` : ""}; dead-but-on-chain ${dead.filter((h) => ours[h]).length}`,
  );
}

function perBlock(bs, label) {
  const rows = bs.map((b) => {
    const txs = btx[b.hash] || [];
    let can = 0,
      cl = 0,
      steps = 0,
      mem = 0,
      known = 0;
    for (const h of txs) {
      const t = ours[h] || others[h];
      if (t) {
        known++;
        steps += t.steps;
        mem += t.mem;
      }
      if (ours[h]) {
        if (tag[h] === "canary") can++;
        else cl++;
      }
    }
    return {
      h: b.block_height,
      time: b.block_time,
      size: b.block_size,
      n: b.tx_count,
      nl: txs.length,
      known,
      can,
      cl,
      steps,
      mem,
    };
  });
  const n = rows.length;
  const dist = [0, 0, 0, 0];
  for (const r of rows) dist[Math.min(3, r.can + r.cl)]++;
  const sumOurs = rows.reduce((s, r) => s + r.can + r.cl, 0);
  console.log(
    `\n== ${label}: ${n} blocks (heights ${rows[0]?.h}..${rows[n - 1]?.h}, ${rows.length ? new Date(rows[0].time * 1000).toISOString() : ""} .. ${rows.length ? new Date(rows[n - 1].time * 1000).toISOString() : ""}), mean interval ${f((rows[n - 1].time - rows[0].time) / Math.max(1, n - 1), 1)} s`,
  );
  console.log(
    `our txs/block: 0: ${pct(dist[0], n)}  1: ${pct(dist[1], n)}  2: ${pct(dist[2], n)}  3+: ${pct(dist[3], n)}; mean ${f(sumOurs / n, 2)} (canary ${f(rows.reduce((s, r) => s + r.can, 0) / n, 2)}, claim ${f(rows.reduce((s, r) => s + r.cl, 0) / n, 2)}); max ${Math.max(...rows.map((r) => r.can + r.cl))}`,
  );
  const dist2 = {};
  for (const r of rows) {
    const k = `${r.can}c+${r.cl}k`;
    dist2[k] = (dist2[k] || 0) + 1;
  }
  console.log(
    `  by (canary c + claim k): ${Object.entries(dist2)
      .sort((a, b) => b[1] - a[1])
      .map(([k, v]) => `${k}:${v}`)
      .join("  ")}`,
  );
  const fill = rows.map((r) => r.size / P.max_block_size),
    fs_ = rows.map((r) => r.steps / P.max_block_ex_steps),
    fm = rows.map((r) => r.mem / P.max_block_ex_mem);
  const ntx = rows.map((r) => r.n);
  console.log(
    `block size fill (size/max_block_size): p10 ${f(q(fill, 0.1))} p50 ${f(q(fill, 0.5))} p90 ${f(q(fill, 0.9))} max ${f(q(fill, 1))} mean ${f(fill.reduce((a, b) => a + b, 0) / n)}; blocks >=0.9 full: ${pct(fill.filter((x) => x >= 0.9).length, n)}, >=0.8: ${pct(fill.filter((x) => x >= 0.8).length, n)}`,
  );
  console.log(
    `block steps fill (all txs): p50 ${f(q(fs_, 0.5))} p90 ${f(q(fs_, 0.9))} max ${f(q(fs_, 1))} mean ${f(fs_.reduce((a, b) => a + b, 0) / n)}`,
  );
  console.log(
    `block mem fill   (all txs): p50 ${f(q(fm, 0.5))} p90 ${f(q(fm, 0.9))} max ${f(q(fm, 1))} mean ${f(fm.reduce((a, b) => a + b, 0) / n)}`,
  );
  console.log(
    `txs/block (all): p50 ${q(ntx, 0.5)} p90 ${q(ntx, 0.9)} max ${q(ntx, 1)} mean ${f(ntx.reduce((a, b) => a + b, 0) / n, 1)}; tx coverage for ExUnits: ${rows.reduce((s, r) => s + r.known, 0)}/${rows.reduce((s, r) => s + r.n, 0)}`,
  );
  const oursBytes = rows.reduce(
    (s, r) =>
      s +
      (btx[bs.find((b) => b.block_height === r.h).hash] || [])
        .filter((h) => ours[h])
        .reduce((a, h) => a + ours[h].size, 0),
    0,
  );
  const allBytes = rows.reduce((s, r) => s + r.size, 0);
  console.log(
    `our share of block bytes: ${f(oursBytes / allBytes)}; of block capacity: ${f(oursBytes / (n * P.max_block_size))}`,
  );
  return rows;
}
const rowsAll = perBlock(
  blocks,
  "whole run (first..last block holding one of ours)",
);
fs.writeFileSync(
  `${D}/blocks.tsv`,
  "height\ttime_utc\tsize\tsize_fill\ttx_count\tours_canary\tours_claim\tsteps_fill\tmem_fill\ttxs_with_info\n" +
    rowsAll
      .map((r) =>
        [
          r.h,
          new Date(r.time * 1000).toISOString(),
          r.size,
          f(r.size / P.max_block_size),
          r.n,
          r.can,
          r.cl,
          f(r.steps / P.max_block_ex_steps),
          f(r.mem / P.max_block_ex_mem),
          r.known,
        ].join("\t"),
      )
      .join("\n") +
    "\n",
);
if (B1)
  perBlock(
    blocks.filter((b) => b.block_time >= +B1 && b.block_time <= +B2),
    `busy window ${new Date(B1 * 1000).toISOString()}..${new Date(B2 * 1000).toISOString()}`,
  );

function txFill(sel, label) {
  console.log(`\n== tx fill: ${label}`);
  for (const k of ["canary", "claim"]) {
    const t = landed
      .filter(([h]) => tag[h] === k && sel(ours[h]))
      .map(([h, v]) => ({ h, ...v }));
    if (!t.length) {
      console.log(`${k}: none`);
      continue;
    }
    const s = t.map((x) => x.size / P.max_tx_size),
      st = t.map((x) => x.steps / P.max_tx_ex_steps),
      m = t.map((x) => x.mem / P.max_tx_ex_mem),
      r = t.map((x) => x.nred);
    console.log(
      `${k} (${t.length}): size p50 ${f(s.length && q(s, 0.5))} p90 ${f(q(s, 0.9))} max ${f(q(s, 1))} | steps p50 ${f(q(st, 0.5))} p90 ${f(q(st, 0.9))} max ${f(q(st, 1))} | mem p50 ${f(q(m, 0.5))} p90 ${f(q(m, 0.9))} max ${f(q(m, 1))} | redeemers p50 ${q(r, 0.5)} max ${q(r, 1)}`,
    );
    if (k === "canary") {
      const lg = t.map((x) => ({
        o: log[x.h].opens ?? 0,
        w: log[x.h].wills ?? 0,
      }));
      const scr = t.filter((x) => x.nred > 0);
      console.log(
        `  canary steps/tx from log: opens p50 ${q(
          lg.map((x) => x.o),
          0.5,
        )} max ${q(
          lg.map((x) => x.o),
          1,
        )}; wills p50 ${q(
          lg.map((x) => x.w),
          0.5,
        )} max ${q(
          lg.map((x) => x.w),
          1,
        )}; script-free (Open-only) txs ${t.length - scr.length}`,
      );
      if (scr.length) {
        const m2 = scr.map((x) => x.mem / P.max_tx_ex_mem),
          s2 = scr.map((x) => x.size / P.max_tx_size);
        console.log(
          `  canary txs with scripts (${scr.length}): size p50 ${f(q(s2, 0.5))} max ${f(q(s2, 1))}; mem p50 ${f(q(m2, 0.5))} p90 ${f(q(m2, 0.9))} max ${f(q(m2, 1))}`,
        );
      }
    }
  }
}
txFill(() => true, "whole run");
if (B1) txFill((v) => v.ts >= +B1 && v.ts <= +B2, "busy window");

// ---- additions: ours vs others ExUnits per block, fees, amortized costs
function split(bs, label) {
  const rows = bs.map((b) => {
    let os = 0,
      om = 0,
      xs = 0,
      xm = 0,
      can = 0,
      cl = 0,
      unk = 0;
    for (const h of btx[b.hash] || []) {
      const t = ours[h] || others[h];
      if (!t) {
        unk++;
        continue;
      }
      if (ours[h]) {
        os += t.steps;
        om += t.mem;
        if (tag[h] === "canary") can++;
        else cl++;
      } else {
        xs += t.steps;
        xm += t.mem;
      }
    }
    return { h: b.block_height, os, om, xs, xm, can, cl, unk };
  });
  const n = rows.length,
    S = P.max_block_ex_steps,
    M = P.max_block_ex_mem;
  const tot = (k) => rows.reduce((a, r) => a + r[k], 0);
  const st = rows.map((r) => (r.os + r.xs) / S);
  console.log(`\n== ExUnits ours vs others: ${label} (${n} blocks)`);
  console.log(
    `steps: ours mean ${f(tot("os") / n / S)} others mean ${f(tot("xs") / n / S)} of limit; our share of used steps ${f(tot("os") / (tot("os") + tot("xs")))}; blocks >80% steps: ${pct(st.filter((x) => x > 0.8).length, n)}, >60%: ${pct(st.filter((x) => x > 0.6).length, n)}`,
  );
  console.log(
    `mem:   ours mean ${f(tot("om") / n / M)} others mean ${f(tot("xm") / n / M)} of limit; our share of used mem ${f(tot("om") / (tot("om") + tot("xm")))}; blocks >80% mem: ${pct(rows.filter((r) => (r.om + r.xm) / M > 0.8).length, n)}`,
  );
  console.log(`txs without info: ${tot("unk")}`);
  return rows;
}
const sAll = split(blocks, "whole run");
fs.writeFileSync(
  `${D}/blocks-exunits.tsv`,
  "height\tours_sub_batches\tours_canary\tours_steps_pct\tother_steps_pct\tours_mem_pct\tother_mem_pct\n" +
    sAll
      .map((r) =>
        [
          r.h,
          r.cl,
          r.can,
          f((100 * r.os) / P.max_block_ex_steps, 1),
          f((100 * r.xs) / P.max_block_ex_steps, 1),
          f((100 * r.om) / P.max_block_ex_mem, 1),
          f((100 * r.xm) / P.max_block_ex_mem, 1),
        ].join("\t"),
      )
      .join("\n") +
    "\n",
);
if (B1) {
  const bw = blocks.filter((b) => b.block_time >= +B1 && b.block_time <= +B2);
  const rs = split(bw, "busy window");
  fs.writeFileSync(
    `${D}/blocks-exunits-busy.tsv`,
    "height\tours_sub_batches\tours_canary\tours_steps_pct\tother_steps_pct\tours_mem_pct\tother_mem_pct\n" +
      rs
        .map((r) =>
          [
            r.h,
            r.cl,
            r.can,
            f((100 * r.os) / P.max_block_ex_steps, 1),
            f((100 * r.xs) / P.max_block_ex_steps, 1),
            f((100 * r.om) / P.max_block_ex_mem, 1),
            f((100 * r.xm) / P.max_block_ex_mem, 1),
          ].join("\t"),
        )
        .join("\n") +
      "\n",
  );
}

// fees
const SPENDS = +(process.env.SPENDS || 0),
  CHANNELS = +(process.env.CHANNELS || 0);
const span =
  (Math.max(...landed.map(([, v]) => v.ts)) -
    Math.min(...landed.map(([, v]) => v.ts))) /
  3600;
console.log(`\n== fees (on-chain txs; span of our landed txs ${f(span, 2)} h)`);
let feeAll = 0,
  feeClaim = 0;
for (const k of ["canary", "claim"]) {
  const t = landed.filter(([h]) => tag[h] === k);
  const fee = t.reduce((a, [, v]) => a + v.fee, 0);
  feeAll += fee;
  if (k === "claim") feeClaim = fee;
  console.log(
    `${k}: ${t.length} txs, total fee ${f(fee / 1e6, 3)} ADA, ${f(fee / 1e6 / span, 2)} ADA/h, mean ${f(fee / t.length / 1e6, 3)} ADA/tx`,
  );
}
// per step
const per = {}; // kind -> [fee per step]
for (const [h, v] of landed) {
  const kinds = { ...(v.kinds || {}) };
  if (tag[h] === "canary") {
    const o = v.nout - 1 - (kinds.Add || 0) - (kinds.Close || 0);
    if (o > 0) kinds.Open = o;
  }
  const nsteps = Object.values(kinds).reduce((a, b) => a + b, 0);
  if (!nsteps) continue;
  const fps = v.fee / nsteps;
  for (const [k, c] of Object.entries(kinds))
    for (let i = 0; i < c; i++) (per[`${tag[h]}:${k}`] ??= []).push(fps);
}
console.log(
  "fee per L1 step (tx fee / steps in that tx; a step inherits its tx's per-step fee):",
);
for (const [k, a] of Object.entries(per).sort())
  console.log(
    `  ${k}: n=${a.length} p50 ${Math.round(q(a, 0.5))} mean ${Math.round(a.reduce((x, y) => x + y, 0) / a.length)} lovelace`,
  );
if (SPENDS) {
  console.log(
    `per L2 spend (${SPENDS} accepted): all fees ${f(feeAll / SPENDS, 2)} lovelace (${f((100 * feeAll) / SPENDS / PRICE, 3)}% of ${PRICE}), claim only ${f(feeClaim / SPENDS, 2)} lovelace (${f((100 * feeClaim) / SPENDS / PRICE, 3)}%)`,
  );
}
if (CHANNELS)
  console.log(
    `per channel lifetime (${CHANNELS} channels): all fees ${f(feeAll / CHANNELS / 1e6, 3)} ADA, claim ${f(feeClaim / CHANNELS / 1e6, 3)} ADA, canary ${f((feeAll - feeClaim) / CHANNELS / 1e6, 3)} ADA`,
  );
