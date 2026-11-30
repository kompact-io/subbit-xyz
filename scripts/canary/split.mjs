import fs from "node:fs";
const [D, B1, B2] = process.argv.slice(2);
const K = `${D}/koios`;
const J = (f) => JSON.parse(fs.readFileSync(`${K}/${f}`, "utf8"));
const log = J("ours-log.json"),
  ours = J("ours.json"),
  others = J("others.json"),
  blocks = J("blocks.json"),
  btx = J("block_txs.json");
for (const [lab, bs] of [
  ["whole", blocks],
  ["busy", blocks.filter((b) => b.block_time >= +B1 && b.block_time <= +B2)],
]) {
  let s = { canary: 0, claim: 0, other: 0 },
    m = { canary: 0, claim: 0, other: 0 };
  const fills = [];
  for (const b of bs) {
    let bsum = 0;
    for (const h of btx[b.hash] || []) {
      const t = ours[h] || others[h];
      if (!t) continue;
      const k = ours[h] ? log[h].kind : "other";
      s[k] += t.steps;
      m[k] += t.mem;
      bsum += t.steps;
    }
    fills.push(bsum / 2e10);
  }
  const n = bs.length;
  const pc = (x, L) => ((100 * x) / n / L).toFixed(1);
  console.log(
    `${lab} (${n} blocks): steps % of 20bn per block: canary ${pc(s.canary, 2e10)} claim ${pc(s.claim, 2e10)} other ${pc(s.other, 2e10)}; mem % of 77.5M: canary ${pc(m.canary, 7.75e7)} claim ${pc(m.claim, 7.75e7)} other ${pc(m.other, 7.75e7)}; blocks >80% steps ${fills.filter((x) => x > 0.8).length} (${((100 * fills.filter((x) => x > 0.8).length) / n).toFixed(1)}%), >90% ${fills.filter((x) => x > 0.9).length}`,
  );
}
// fee totals by kind of tx, and canary txs with/without opens
let byk = {};
for (const [h, v] of Object.entries(ours)) {
  if (!v) continue;
  const k = log[h].kind;
  byk[k] ??= { n: 0, fee: 0, steps: 0 };
  byk[k].n++;
  byk[k].fee += v.fee;
  byk[k].steps += v.steps;
}
console.log(JSON.stringify(byk));
