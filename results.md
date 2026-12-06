# Results

Firehose on `93da595` (2026-11-30); canary pilots on `ca36f61` (A) and `2b5b11a` (B, claim pays
itself fuel), 2026-11-27; endurance on `2b5b11a` + the submit lifecycle, 2026-11-28/29, ending in
24 h held at L1 saturation. The aim: find where throughput runs out (provider or L1), and whether
the provider holds up for a day.

Host: Intel i5-1335U laptop (cpu0–1 = P-core A, cpu2–3 = P-core B, cpu4–11 = 8 E-cores),
package power-limited. **The provider is pinned to one physical core (cpu0–1)**, cpu2–3 idle
(builds go there during a run), load generator on cpu4–11. This host cannot measure multi-core
scaling, and it did other work during runs, so throughput carries noise; CPU time per request is
the steadier metric.

## Where the limits are

**Provider: not reached.** One physical core runs gate, index and claim at 8.2k accepted
spends/s sustained and 11.7k/s peak, at about 90 µs of provider CPU per spend (pilot A), with the
gate at 71% of one hyperthread. Without a chain the gate alone saturates at **about 23k signed
(ById) requests/s per physical core** (19.8k on one hyperthread), 84–88 µs of gate CPU each, 36 µs
of it the ed25519 verify. That is the ceiling to plan with. Cached-MAC traffic reads higher (92k/s
with a fresh IOU every 15th request, 118k/s with none) but never saturates the gate and swings with
clocks.

**L1: reached in pilot B, shared by every provider.** A block takes about 3 full script txs before
its 20 bn steps run out, and blocks come about every 22 s: **about 8 of our txs a minute, for the
whole chain.** Pilot B ran blocks at p50 85% of steps; the 24 h run held p50 77% for a day with
every step landing.

**Provider memory grows without bound inside the Floe window.** Over 24 h the index went from 161
to 540 MB (about 16 MB/h, 540k items, none pruned) and the gate from 86 to 160 MB. A full Floe
window (about 7.5 d) at that load projects to about 3M index items, roughly 2.9 GB of index and
600 MB of gate. This is the one finding that blocks production.

**How many channels L1 carries depends mostly on how often claim Subs:**

|                                              | pilot A (claim one batch at a time) | pilot B (claim parallel) |
| -------------------------------------------- | ----------------------------------- | ------------------------ |
| Subs per channel lifetime                    | 8.5                                 | 42                       |
| L1 txs per channel lifetime                  | 0.39                                | about 1.3                |
| L1 fees per L2 spend                         | 13 lovelace (1.3%)                  | 43 lovelace (4.3%)       |
| claim's share of our block steps, busy       | 67%                                 | 92%                      |
| L2 value collected per Sub                   | about 5.6 ADA                       | about 1.1 ADA            |
| channel lifetimes L1 can carry (whole chain) | about 1,200/h                       | about 370/h              |

Same claim thresholds in both (Sub once a channel owes 0.7 ADA, at least 10 ADA per batch); pilot
B could act on them faster, so each Sub collected less. **`min_total` is the threshold that
binds:** claim fires as soon as the batch total clears, so claim txs/min ≈ L2 flux / `min_total`
(24 h run: 364 ADA/min / 60 ADA = 6.1/min, as measured, at 59.3 ADA per tx). Raising
`min_single` alone does not cut claim's L1 load.

## 1. Gate without a chain

`packages/gate/benches/firehose.rs`, 5 s per level, 3 interleaved reps per cell, gate pinned with
`FIREHOSE_GATE_TASKSET`, client on cpu4–11. Medians, min–max in brackets.
CPU-µs/req = gate CPU% / 100 × 1e6 / req/s.

- **ById:** every spend signed, one ed25519 verify each. The gate's real cost.
- **mix:** cached MAC with a fresh IOU every 15th request (≈ W=8, k=3).
- **MAC:** cached MAC, no verify. A best case, not capacity.

### One physical core (cpu0–1)

| workload | stampers | req/s                    | p50     | p99     | gate CPU | CPU-µs/req |
| -------- | -------- | ------------------------ | ------- | ------- | -------- | ---------- |
| ById     | 64       | **23,100** (22.4k–23.1k) | 2.8 ms  | 4.4 ms  | 193%     | 83.7       |
| ById     | 256      | 22,600 (22.2k–23.3k)     | 11.3 ms | 22.6 ms | 192%     | 84.9       |
| ById     | 1024     | 21,800 (21.0k–22.3k)     | 53.3 ms | 82.7 ms | 192%     | 87.9       |
| mix      | 64       | 92,100 (90.4k–93.0k)     | 0.67 ms | 1.4 ms  | 177%     | 19.2       |
| mix      | 256      | 86,100 (85.4k–87.2k)     | 2.9 ms  | 6.1 ms  | 177%     | 20.5       |
| mix      | 1024     | 77,700 (76.0k–78.6k)     | 5.3 ms  | 55.9 ms | 175%     | 22.5       |
| MAC      | 64       | 118,100 (116.6k–198.1k)  | 0.53 ms | 1.1 ms  | 171%     | 14.5       |
| MAC      | 256      | 111,500 (109.8k–135.3k)  | 2.3 ms  | 4.1 ms  | 171%     | 15.3       |
| MAC      | 1024     | 92,400 (92.1k–93.6k)     | 4.4 ms  | 54.1 ms | 169%     | 18.3       |

### One hyperthread (cpu0)

| workload | stampers | req/s                    | p50     | p99      | gate CPU | CPU-µs/req |
| -------- | -------- | ------------------------ | ------- | -------- | -------- | ---------- |
| ById     | 64       | **19,800** (19.8k–20.1k) | 3.2 ms  | 6.1 ms   | 95%      | 48.0       |
| ById     | 256      | 18,900 (18.9k–19.5k)     | 13.3 ms | 25.8 ms  | 94%      | 49.6       |
| ById     | 1024     | 18,100 (17.6k–18.2k)     | 16.9 ms | 165.2 ms | 95%      | 52.6       |
| mix      | 64       | 79,700 (78.2k–80.0k)     | 0.78 ms | 1.4 ms   | 88%      | 11.0       |
| mix      | 256      | 73,300 (71.1k–73.3k)     | 3.3 ms  | 7.8 ms   | 87%      | 11.9       |
| mix      | 1024     | 67,400 (67.2k–67.9k)     | 3.2 ms  | 166.1 ms | 87%      | 12.9       |
| MAC      | 64       | 103,100 (101.5k–104.0k)  | 0.61 ms | 1.2 ms   | 83%      | 8.0        |
| MAC      | 256      | 94,200 (94.0k–94.6k)     | 2.7 ms  | 4.9 ms   | 82%      | 8.7        |
| MAC      | 1024     | 88,200 (87.0k–88.2k)     | 2.4 ms  | 170.0 ms | 82%      | 9.3        |

- **ById is the number to plan with:** the only workload that saturates the gate (192–193% of
  200%), reps within 3%. MAC and mix are partly client- or latency-bound (169–177%), so lower
  bounds; MAC/64 swung 117k–198k with thermal state.
- **Hyperthreading is worth about +17%** on ById, +15% on mix.
- **Tails:** on one hyperthread at 1024 stampers, p99 jumps to 165–170 ms in every workload.

### Spend path: inline vs `spawn_blocking` (2 hyperthreads, 64 / 256 / 1024 stampers)

| mode     | MAC                        | MAC + IOU every 16th     | ById                     | threads |
| -------- | -------------------------- | ------------------------ | ------------------------ | ------- |
| blocking | 65–102k / 60–75k / 49–50k  | 53–57k / 49–52k / 43–45k | 18–22k / 17–21k / 16–20k | 14–24   |
| inline   | 104–105k / 95–96k / 78–80k | 78–82k / 70–76k / 61–64k | 20–22k / 19k / 18k       | 3       |

At 1024 stampers inline trades tail for median: MAC p50 5 ms / p90 36 ms (blocking ~20 / ~22 ms);
ById p90 85–102 ms (blocking 51–67 ms). mimalloc +3–7% req/s, jemalloc +1–5%, CPU unchanged.

### Micro-benchmarks (one P-core thread, cpu0)

- `benches/iou_spend.rs`, `Db` level: IOU + spend in one merge 128 ns (two merges 229 ns),
  auth-only 116 ns, `verify_iou` 36.4 µs. Contended, one merge: 6.2–7.8 M/s at 4 threads,
  3.0–5.2 M/s at 16.
- ed25519 verify, µs each: cryptoxide 0.5 ~34, libsodium ~34, ring ~31, dalek `verify_strict`
  ~29–31, dalek with a per-key table ~28–30, dalek `verify_batch` (16 or 64) **~12.7**. Only
  batching is a real lever, and it isn't semantics-preserving (see `docs/design/gate.md`).

## 2. Canary pilots on preprod

Same config for both: 600 consumers (staggered Opens, ≤80 per round), target 500 live, 180 s
rounds; `pipeline [2,2]`, paced 40–60 ms, 1,000 lovelace per spend, deposit 15–18 ADA, 3–5 Adds of
50–60% asked for when the balance falls to 7 ADA. Claim: 10 ADA per batch, 0.7 ADA per channel,
150 ADA fee float.

### Pilot A: the provider (`ca36f61`)

- **Outcome.** Exit 0, nothing left on chain, L2 vs gate deltas 0. Every step landed once: Open
  600, Add 2,427, Close 600, End 139, Elapse 461.
- **Throughput.** 28.66 M spends. Busy window (56 min): mean 8.24k/s, peak 1-min 11.7k/s, all 600
  live at once. 864 insufficient-funds rejections (0.003%).
- **Provider, busy window.** Gate 71% of one core; **90 µs of provider CPU per spend, 85 µs of it
  the gate**; index 0.6%, claim 3.7%. RSS start → end: gate 43 → 85 MB, index 114 → 124 MB, claim
  15 → 17 MB.
- **L1 underused** (170 blocks): our txs per block 1.22 (canary 0.58, claim 0.64); block steps
  p50 31%, p90 78%; bytes p50 21%, mem p50 12%. Claim ran one batch at a time (out of
  collateral-sized utxos), so 461 of 600 channels hit their 60 s close period unsettled and the
  consumer took them back with Elapse.
- **Txs fill by bytes.** Claim Sub batches 99.6% of 16,384 B (p50), 48 channels, 61% of per-tx
  steps; canary txs 99.2%, ~40 steps each.
- **Costs.** Per tx: claim 1.78 ADA, canary 1.46 ADA. Per step (p50, lovelace): Sub 38.7k, Settle
  38.7k, Open 11.3k, Add 47.1k, Close 48.0k, End 32.4k, Elapse 34.3k. **Per L2 spend 13.1 lovelace
  (1.3%), 7.2 of it claim**; 0.63 ADA per channel lifetime.

### Pilot B: L1 saturated (`2b5b11a`)

- **Claim took the chain.** 667 batches, 662 landed, up to 13 in flight. Build to landing p50 39 s,
  p90 98 s, max 230 s, queued behind its own batches; IOUs aged about 0.8 ADA per channel (p50).
- **L1** (240 blocks): our txs per block 3.0 (claim 2.68, canary 0.33), 81% of blocks with 3+;
  steps p50 85%, p90 96%; claim 65% of each block's steps, canary 6%. Bytes p50 55%, mem p50 33%.
- **Consumers felt it.** Canary flushes hit mempool-full 28 times; Adds landed late, so 198k
  insufficient-funds rejections.
- **Provider.** 26.8 M spends, mean 4.93k/s, peak 11.0k/s, up to 599 live. 125 µs provider CPU per
  spend (gate 111): rejected spends still cost CPU, and fixed costs spread over fewer spends.
- **Costs.** Claim 1,019 ADA over 662 txs (1.54 each), canary 157 ADA over 95 txs: **43 lovelace
  per L2 spend (4.3%), 37.5 of it claim**. 25,066 Subs: 42 per channel.

## 3. Endurance: 8 h, then 24 h at saturation

Both on the lifecycle build, provider on cpu0–1, claim `max_in_flight` 6, 180 s rounds, 450 live.

- **8 h:** paced 30 ms, 600 lovelace per spend, claim `min_single` 0.7 ADA, `min_total` 10 ADA.
- **24 h saturate** (`_configs/canary-saturate-24h.toml`): a third of spends at 3× the amount
  (paced 60–120 ms, 600 or 3,000 lovelace, mean 1,800), claim `min_single` 1.2 ADA, `min_total`
  60 ADA, to hold blocks at 70–80% of steps.

Both completed: every consumer stopped `Closing`, 0 `TooManyFailures`, nothing left on chain, no
node size rejection, timeout, stranded tx or rebuild give-up.

|                                                    | 8 h                                | 24 h saturate                        |
| -------------------------------------------------- | ---------------------------------- | ------------------------------------ |
| rounds (spawning + drain)                          | 100 + 40                           | 440 + 31                             |
| consumers (vanilla / x402)                         | 2,101 (1,062 / 1,039)              | 7,726 (3,896 / 3,830)                |
| L1 steps staged = landed: Open / Add / Close / End | 2,101 / 13,681 / 2,102 / 2,101     | 7,726 / 50,482 / 7,744 / 7,726       |
| L2 vs gate                                         | delta 0; committed −8,406 lovelace | delta 0; committed −128,462 lovelace |
| spends accepted                                    | 247.4 M                            | 303.3 M                              |
| mean / peak 1-min spends/s                         | 8.79k / 22.4k                      | 3.36k / 7.26k                        |
| L2 flux                                            | —                                  | 364 ADA/min (planned 490–540)        |
| gate CPU (% of a hyperthread)                      | 63%                                | ~41%                                 |
| provider CPU-µs per spend (gate)                   | 88.4 (71.8)                        | ~120 (gate)                          |
| flushes p50 / p95 / max (timeout)                  | 117 / 293 / 352 s (400)            | 120 / 245 / 454 s (720)              |
| block steps p50 / mean / p90                       | —                                  | 77% / 63% / 93%                      |
| our txs per block (claim / canary)                 | —                                  | 2.81 (2.30 / 0.51)                   |
| canary txs accepted / final / dead / scrapped      | 1,051 / 556 / 495 / 1,728          | 4,902 / 2,035 / 2,867 / 3,594        |
| canary dead share of accepted                      | 47%                                | 58%                                  |
| claim txs submitted / landed / dead                | 2,904 / 2,779 / 125                | 10,339 / 9,206 / 1,133               |
| `Mempool is full` holds (claim)                    | 9                                  | 238 (181 in one hour)                |
| L1 fees                                            | wallets 39,314 → 34,166 tADA       | 17,057 tADA (claim 13,889)           |
| L1 fees per L2 spend                               | —                                  | 56 lovelace (3.1% of the mean spend) |
| L1 txs per channel lifetime (claim)                | —                                  | 1.45 (1.19)                          |
| RSS start → end: gate / index / claim              | 40 → 176 / 133 → 276 / 14 → 26 MB  | 86 → 160 / 161 → 540 / 18 → 25 MB    |

- **The provider held for a day.** Index age never exceeded 5 s; threads and fds flat. Claim
  landed about 59 ADA per tx at 1.51 ADA of fees (2.5%).
- **Gate CPU per spend depends on load, not run length.** Fit over 24 h: gate CPU ≈ 22% of a
  hyperthread + 48 µs per spend (+ ~0.2%/h, noise). That predicts the 8 h run's 63% at 8.79k/s.
  The base follows the live population (0.3% in the drain's last rounds).
- **Memory grows linearly.** Index items +16.7k/h (139k → 540k, `pruned_items_total` 0); gate RSS
  +3 MB/h, stopping once the drain began. The index keeps every lineage item inside the Floe
  window and the gate's `Follower` view mirrors it, ended channels included; the gate's store
  never deletes a channel (7,730 rows at `active=true, backed=false` at the end).
- **Canary/claim race.** Claim keeps six batches in the mempool over most live channels; canary's
  view goes stale during a flush, so 58% of its accepted txs died to claim's Subs (claim's own:
  11%). It costs flush time, not correctness.
- **Mempool-full hour.** 00:00–01:00 UTC on 29 Nov: 181 claim holds, blocks slowed (30 in 15 min
  against ~41), our share of block steps fell to ~55%; likely other preprod traffic.

## 4. Lessons

- **A full mempool is backpressure, not failure.** amaru holds about 11 of our 16 KB txs.
- **A step follows its channel, not a utxo.** Claim's Subs move channels constantly; steps staged
  by keytag survive them (r8, by utxo: 134 Closes dropped; r9, by keytag: 82 deaths, 0 dropped).
- **Ask for an Add only when needed** (balance below about 4 Subs' worth): every run since landed
  exactly its Add budget.
- **A service that pays its own fees needs several fuel utxos and must not erode them.** Claim's
  change goes to the provider's main wallet; a batch pays claim new fuel utxos out of proceeds
  while it holds fewer than 4 (pilot A, eroded fuel: 939 "no free collateral" ticks; pilot B: 3).
- **One eager claimer takes the whole chain.** Claim retries every 5 s tick, canary once per round,
  and the mempool admits whoever asks first. `max_in_flight` (6, about half the mempool) held
  claim to 2.3 txs a block against canary's 0.51 in the 24 h run.
- **Txs fill by bytes, blocks by steps** (96–99% of 16,384 B; ~3 full script txs per block).
- **Size the run's time budget for saturation:** consumers live longer at L1 saturation.
- **Pin everything, builds included:** an unpinned build on cpu0–1 spoiled 13 minutes of pilot A.

Open work: [`docs/backlog.md`](docs/backlog.md). Raw data (logs, metrics, Koios dumps) lives in
the campaign scratch dirs, not in the repo.
