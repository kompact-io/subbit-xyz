# Results

Contents:

- [Host and method](#host-and-method)
- [Where the limits are](#where-the-limits-are): provider, L1, memory, claim thresholds
- [Canary campaign 2026-12-10](#canary-campaign-2026-12-10): smoke, firehose, L1 saturation, anomalies (devnet and preprod)
- [1. Gate without a chain](#1-gate-without-a-chain): firehose bench, inline vs `spawn_blocking`, micro-benchmarks, ed25519, pipelined spends
- [2. Canary pilots on preprod](#2-canary-pilots-on-preprod)
- [3. Endurance: 8 h, then 24 h at saturation](#3-endurance-8-h-then-24-h-at-saturation)
- [4. Lessons](#4-lessons)

Newest first. Canary numbers from before the 2026-12-10 campaign are kept only where it did not
re-measure them (§2, §3); the 2026-11-26 pipelined-live firehose (~50k/s at 514% gate CPU) and
gate stack profiles predate the inline spend path and are gone.

## Host and method

Host: Intel i5-1335U laptop (cpu0–1 = P-core A, cpu2–3 = P-core B, cpu4–11 = 8 E-cores),
package power-limited. **The provider (index, gate, claim) is pinned to one physical core
(cpu0–1)**, cpu2–3 idle (builds go there during a run), load generator on cpu4–11. This host
cannot measure multi-core scaling, and it did other work during runs, so throughput carries
noise; CPU time per request is the steadier metric. CPU % is of one hyperthread (200% = the
whole core).

- **Clocks:** the gate alone on cpu0 runs at 4.3–4.4 GHz; with cpu0–3 loaded the P-cores drop to
  2.2–2.3 GHz and the E-cores from 3.2 to 1.8. Two separate P-cores (cpu0, cpu2) gave only
  26–27k ById/s. The same single-core config swung 24k to 19k between reps. Compare modes at the
  same pin; don't read capacity from this host.
- **Gate profile:** a gdb profile of the gate on 4 cores (90 thread samples: 54 in ed25519
  verify, 9 db flush, 3 other logic, no lock waits) rules out gate contention.
- **Campaign method:** spends and rates come from the gate's
  `subbit_gate_requests_total{verb="spend",outcome="ok"}` (canary's own counter moves once a
  round, so its 1-min rates are lumpy). The busy window is the minutes at ≥ 50% of the peak 1-min
  rate. CPU and RSS come from `process_cpu_seconds_total` / `process_resident_memory_bytes`.
  Steps staged/landed come from canary's `canary::reconcile` lines. Devnet blocks come from
  amaru's `forge.block_body`; preprod blocks from Koios `blocks` + `block_tx_info`, summing
  redeemer steps per block, our txs matched against claim's and canary's `tx_final` ids. Block
  limits (both networks): 20 bn steps, 62 M mem, 90,112 B.

## Where the limits are

**Provider: not reached.** One physical core runs gate, index and claim at 8.2k accepted
spends/s sustained and 11.7k/s peak, at about 90 µs of provider CPU per spend (pilot A), with the
gate at 71% of one hyperthread. Without a chain the gate alone saturates at **about 23k signed
(ById) requests/s per physical core** (19.8k on one hyperthread), 84–88 µs of gate CPU each, 36 µs
of it the ed25519 verify. That is the ceiling to plan with. The 2026-12-10 campaign reproduced it on both networks (22.7k/s, 85 µs). Cached-MAC traffic reads higher (92k/s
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

## Canary campaign 2026-12-10

Eight canary runs on the local process-compose stack (`examples/stack/bin/run.sh`), 2026-12-10 02:46–07:54
UTC: smoke, firehose-1-1, firehose-8-8 and L1 saturation, first on devnet (amaru + Floe, ~2 s
blocks), then on preprod (public, ~25 s blocks, shared). Build: `a8b9b8e` plus the uncommitted
`docs-alignment` working tree (`0.0.0 (a8b9b8e-dirty)`), release binaries from `target/release`.

Where the limits sit, from this campaign:

**Provider: same ceiling as the bench, on both networks.** firehose-1-1 (every spend signed, one
ed25519 verify each) held **22.7k spends/s for 28 min** with the gate at 193–194% of the core,
**85 µs of gate CPU per spend**: devnet 22,720/s at 85.4 µs, preprod 22,713/s at 84.8 µs. That
matches §1's ById bench (23.1k/s, 83.7 µs at 64 stampers) to within 2%. The chain
under the provider makes no difference to the gate. firehose-8-8 (cached MAC, a signed IOU about
every 16th spend) ran 68.9k/s (devnet) and 70.8k/s (preprod) at 26 µs per spend, gate 182%, with
canary at ~590% of the E-cores. That is the bench's "mix" shape (92k/s, 19 µs per spend at 64
stampers), here with 10 stampers, so it's partly client-bound.

**L1: devnet saturates by design, preprod at the scaled-down population does not.** On devnet,
l1-saturate-devnet held blocks at **p50 83% / p90 94% of steps** for 33 min at 2.70 of our txs per
2.1 s block, with claim landing 3,252 Sub/Settle txs and none dead. On preprod the scenario had to
run at 165 live, not 450 (wallet; see L1 saturation). Busy blocks then ran p50 24% / p90 87% of steps at 1.81
of our txs per block, and our txs were 90% of all block steps. §3's 24 h saturate held
p50 77% at 2.81 txs per block. At ~1/3 the flux, claim needs ~1/3 the txs.

**Claim is the provider's biggest CPU cost once L1 is busy:** about **0.5 CPU-s per claim tx**
(build, evaluate, sign) on one hyperthread, on both networks (devnet 1,164 CPU-s / 2,467 txs in
the busy window, preprod 58 CPU-s / 110 txs). At devnet's 50 txs/min that is 59% of a hyperthread,
more than the gate's 29%.

**Every run ended clean.** Canary exited 0 and no step was dropped. Canary's accepted spends equal
the gate's ok spends in all eight runs, no Elapse, no dead or rolled-back tx, and claim sees none
of our channels left on chain. One accounting gap: devnet l1-saturate hit `drain_grace_exhausted`
in the round its last End went final, so canary counted End 617 of 618 staged (see L1 saturation).

### Smoke

`examples/canary/scenarios/smoke`: 8 consumers (steady ×2, jitter, bursty; vanilla/x402 half each), 10 s
rounds, 20 arrival rounds, `require_claim_win`. Claim `min_total` 10 ADA, `min_single` 0.7 ADA,
close period 60 s.

|                                           | devnet                                    | preprod                                                     |
| ----------------------------------------- | ----------------------------------------- | ----------------------------------------------------------- |
| run dir                                   | `20261210T024632Z-devnet-canary-smoke`    | `20261210T051144Z-preprod-canary-smoke`                     |
| outcome                                   | exit 0, `done`, 93 rounds, 15 min         | exit 0, `done`, 48 rounds, 21 min                           |
| steps staged = landed: Open/Add/Close/End | 8 / 11 / 8 / 8                            | 8 / 9 / 8 / 8                                               |
| spends, canary = gate                     | 15,310 (67.3 ADA)                         | 13,750 (61.0 ADA)                                           |
| rejections                                | 14 insufficient funds, 3 no channel       | 51 insufficient funds, 6 no channel                         |
| peak 1-min spends/s                       | 61                                        | 35                                                          |
| canary txs final / scrapped               | 24 / 0                                    | 20 / 1                                                      |
| claim txs submitted / landed / dead       | 11 / 11 / 0 (23 Subs, 8 Settles)          | 10 / 10 / 0 (18 Subs, 8 Settles)                            |
| tx accepted → final p50 / p90 / max       | claim 5 / 10 / 10 s; canary 5 / 10 / 10 s | claim 60 / 185 / 185 s; canary 45 / 115 / 180 s             |
| flush p50 / p95 / max                     | 5.1 / 10.0 / 10.1 s                       | 41.9 / 115 / 180 s                                          |
| canary wallet                             | (fresh devnet)                            | 9,670.00 → 9,603.89 tADA (61.0 spent, 5.1 fees over 20 txs) |

Preprod's lower spend count is the jitter consumer's Adds landing later: it closed with fewer
than on devnet (9 Adds vs 11 in total).

### Firehose

Both: 10 consumers spawned in round 1, 10 s rounds, deposit 20 ADA plus 40 ADA of threshold Adds
(top back up to 18 ADA at 8 ADA), all spent, then close. Claim `min_total` 10 ADA, `min_single`
0.7 ADA. **firehose-1-1**: window 1 (by-id, one signed IOU per spend), routes `i`/`v` (5/25
lovelace, mean 15). **firehose-8-8**: window 8 (cached MAC, standard mode), route `i` (5
lovelace).

|                                           | 1-1 devnet                           | 1-1 preprod                                           | 8-8 devnet                           | 8-8 preprod                                           |
| ----------------------------------------- | ------------------------------------ | ----------------------------------------------------- | ------------------------------------ | ----------------------------------------------------- |
| run dir (`20261210T…`)                    | `030257Z-devnet-canary-firehose-1-1` | `053422Z-preprod-canary-firehose-1-1`                 | `033343Z-devnet-canary-firehose-8-8` | `060758Z-preprod-canary-firehose-8-8`                 |
| outcome, rounds, wall                     | exit 0, 180, 30 min                  | exit 0, 132, 33 min                                   | exit 0, 178, 30 min                  | exit 0, 141, 32 min                                   |
| steps staged = landed: Open/Add/Close/End | 10/40/10/10                          | 10/40/10/10                                           | 10/40/10/10                          | 10/40/10/10                                           |
| spends, canary = gate                     | 40.00 M                              | 40.00 M                                               | 120.00 M                             | 120.00 M                                              |
| L2 value spent (gate)                     | 600.0 ADA                            | 600.0 ADA                                             | 600.0 ADA                            | 600.0 ADA                                             |
| busy window mean / peak 1-min spends/s    | **22,720** / 23,006 (28 min)         | **22,713** / 23,896 (28 min)                          | **68,865** / 76,081 (28 min)         | **70,786** / 78,261 (27 min)                          |
| gate CPU, busy                            | 194%                                 | 193%                                                  | 182%                                 | 182%                                                  |
| **provider CPU-µs per spend (gate)**      | **85.5 (85.4)**                      | **85.1 (84.8)**                                       | **26.5 (26.5)**                      | **25.8 (25.7)**                                       |
| canary CPU (cpu4–11)                      | 299%, 132 µs/spend                   | 295%, 130 µs/spend                                    | 589%, 86 µs/spend                    | 599%, 85 µs/spend                                     |
| RSS start → end: gate / index / claim     | 10→10 / 8→9 / 11→13 MB               | 9→10 / 11→12 / 12→15 MB                               | 12→13 / 8→9 / 11→13 MB               | 9→13 / 12→13 / 12→15 MB                               |
| rejections                                | 17 insuff. funds                     | 15 insuff. funds                                      | 81 insuff. funds                     | 202 insuff. funds, 80 no channel                      |
| claim txs landed / dead                   | 60 / 0                               | 41 / 0                                                | 60 / 0                               | 50 / 0                                                |
| claim Subs (per channel)                  | 580 (58)                             | 774 (77)                                              | 570 (57)                             | 554 (55)                                              |
| claim fees                                | 33.3 ADA (0.55/tx)                   | 22.2 ADA (0.54/tx)                                    | 33.0 ADA (0.54/tx)                   | 26.3 ADA (0.52/tx)                                    |
| claim tx accepted → final p50 / p90       | 5 / 10 s                             | 50 / 109 s                                            | 5 / 10 s                             | 40 / 94 s                                             |
| canary txs final / scrapped               | 8 / 0                                | 9 / 7                                                 | 13 / 0                               | 13 / 2                                                |
| L1 (preprod: all blocks in the run)       | ~0.07 txs/block, steps ≤ 6%          | 76 blocks; ours 0.66/block; steps p50 7.6%, p90 14.1% | ~0.08 txs/block, steps ≤ 6%          | 85 blocks; ours 0.74/block; steps p50 8.5%, p90 13.3% |
| canary wallet                             | —                                    | 9,603.89 → 8,999.94 tADA (fees 3.9 over 9 txs)        | —                                    | 8,999.94 → 8,395.19 tADA (fees 4.8 over 13 txs)       |

- **The gate doesn't notice the chain.** Devnet and preprod agree to within 0.5% on CPU per spend,
  and the busy rates are within noise. firehose-1-1 is the gate's real ceiling (ById, gate pegged
  at 193–194% of 200%). It matches §1's ById row (23.1k/s, 83.7 µs).
- **8-8 vs the bench.** The scenario's note (2026-12-01, `93da595`) measured ~65k/s. Now
  68.9–70.8k/s at 26 µs/spend, against the bench's mix at 64 stampers (92.1k/s, 19.2 µs). With 10
  pipelined consumers the gate idles at 182%, and canary uses ~600% of the 8 E-cores, so this is
  a lower bound.
- **Claim on a slow chain batches more.** Preprod claim took 41–50 txs for what devnet did in 60:
  more Subs in flight per tx, same 3,729 B / 6.2% of block steps per tx (10 channels at most).
- **Preprod's 80 `no_channel` rejections** all fell in the first minute: canary spends as soon as
  its Open is final, before the gate's index (5 s poll) shows the channel (8 in flight × 10
  consumers). Harmless.
- **Preprod firehose-1-1 had 7 scrapped canary txs** (inputs spent by claim's concurrent Subs),
  each followed by `subbit_console::tx::submit` logging `ERROR nothing queued to submit`. The
  steps were restaged and landed in the next tx (see Anomalies).

### L1 saturation

`examples/canary/scenarios/l1-saturate`: §3's 24 h saturate shape compressed to ~25 min.
`light` persona: deposit 15–18 ADA, 10–20 ADA of threshold Adds (top up to 16 at 7), routes
`c`/`d` (500/2,500 lovelace, mean 1,500), pipeline 2, paced 60–120 ms. 60 s rounds, 25 arrival
rounds, drain grace 40 rounds, `max_in_flight` 6, `require_claim_win` off, `chain_step_timeout`
720 s. Claim `max_in_flight` 6, `min_total` 60 ADA, `min_single` 1.2 ADA.

- **devnet** (`l1-saturate-devnet`): target_live 450 as written; claim scaled ~10× for ~10× the
  block rate: `min_total` 6 ADA, `min_single` 0.12 ADA, `max_in_flight` 11, polls 2/4 s.
- **preprod**: a scratch copy of `l1-saturate` with **`target_live` 165 (not 450) and `total` 225
  as a hard cap.** The canary wallet held 8,395 tADA at the start. Devnet showed the run spawns
  ~1.37 × target_live and each consumer spends ~31 ADA, so 450 live would need ~19k tADA. Claim
  thresholds unchanged, so claim's L1 demand scales down with the flux.

|                                           | devnet                                                       | preprod (165 live)                           | 24 h saturate (§3)                 |
| ----------------------------------------- | ------------------------------------------------------------ | -------------------------------------------- | ---------------------------------- |
| run dir (`20261210T…`)                    | `040428Z-devnet-canary-l1-saturate-devnet`                   | `064105Z-preprod-canary-l1-saturate-preprod` | —                                  |
| outcome                                   | exit 0 `done`, **drain grace exhausted at round 65**, 65 min | exit 0 `done`, 57 rounds, 73 min             | completed                          |
| consumers, max live                       | 618, 618                                                     | 225, 225                                     | 7,726                              |
| steps staged = landed: Open/Add/Close/End | 618/1,367/621/**618 vs 617**                                 | 225/454/225/225                              | 7,726/50,482/7,744/7,726           |
| spends, canary = gate                     | 12.87 M (19,306 ADA)                                         | 4.62 M (6,932 ADA)                           | 303.3 M                            |
| busy mean / peak 1-min spends/s           | 5,109 / 6,687 (33 min)                                       | 1,805 / 2,349 (32 min)                       | 3.36k / 7.26k                      |
| L2 flux, busy                             | ~460 ADA/min                                                 | ~162 ADA/min                                 | 364 ADA/min                        |
| insufficient-funds rejections             | 17,031 (0.13%)                                               | 2,049 (0.04%)                                | —                                  |
| gate CPU; CPU-µs per spend                | 29%; 57                                                      | 33%; 181                                     | ~41%; ~120                         |
| claim CPU; CPU-µs per spend               | 59%; 115                                                     | 3%; 17                                       | —                                  |
| provider CPU-µs per spend                 | 175                                                          | 199                                          | —                                  |
| RSS start → end: gate / index / claim     | 9→78 / 8→153 / 11→20 MB                                      | 10→19 / 12→20 / 13→17 MB                     | 86→160 / 161→540 / 18→25 MB (24 h) |
| canary RSS                                | 14→112 MB                                                    | 14→53 MB                                     | —                                  |
| flush p50 / p95 / max                     | 15 / 52 / 73 s                                               | 65 / 126 / 145 s                             | 120 / 245 / 454 s                  |
| canary txs final / dead / scrapped        | 100 / 0 / 647                                                | 61 / 0 / 22                                  | 2,035 final / 2,867 dead           |
| claim txs submitted / landed / dead       | 3,252 / 3,252 / 0                                            | 157 / 157 / 0                                | 10,339 / 9,206 / 1,133             |
| claim Subs / Settles                      | 147,600 / 644 (239 Subs per channel)                         | 10,746 / 265 (48 per channel)                | —                                  |
| claim tx size p50; steps p50 per tx       | 15,270 B; 28% of a block                                     | 13,942 B; 26% of a block                     | ~16 KB                             |
| claim tx accepted → final p50 / p90 / max | 6 / 9 / 18 s                                                 | 49 / 99 / 162 s                              | —                                  |
| claim in flight, max                      | 18                                                           | 9                                            | 6 cap                              |
| `Mempool is full` (claim / canary)        | 0 / 0                                                        | 0 / 0                                        | 238 claim                          |
| blocks, busy window                       | 934, one per 2.1 s                                           | 77, one per 24.5 s                           | ~22 s                              |
| our txs per block, busy                   | 2.70 (all txs are ours)                                      | 1.81 (claim 1.43, canary 0.38) of 5.92       | 2.81 (2.30 / 0.51)                 |
| **block steps p50 / mean / p90, busy**    | **83% / 69% / 94%**                                          | **24% / 36% / 87%**                          | 77% / 63% / 93%                    |
| block bytes p50 / p90, busy               | 51% / 59%                                                    | 24% / 60%                                    | —                                  |
| our share of block steps                  | 100%                                                         | 90% (claim 80%, canary 10%)                  | —                                  |
| claim fees; per tx                        | 5,094 ADA; 1.57                                              | 196 ADA; 1.25                                | 13,889 tADA; 1.51                  |
| L2 value per claim tx                     | 5.9 ADA                                                      | 44 ADA                                       | 59 ADA                             |
| claim L1 fees per L2 spend                | 396 lovelace (26% of the mean spend)                         | 42 lovelace (2.8%)                           | 56 lovelace all-in (3.1%)          |
| claim L1 txs per channel lifetime         | 5.3                                                          | 0.70                                         | 1.19                               |

- **Devnet saturates as designed.** Claim's thresholds, scaled 10× down, ask for ~50 txs/min. At
  ~28% of a block's steps each and 2.7 of ours per 2.1 s block, blocks run p50 83%, p90 94%, every
  claim tx lands in 6 s (p50), none die. The cost is the fee line: at `min_total` 6 ADA, claim
  pays 1.57 ADA to collect 5.9, **26% of the L2 value goes to L1 fees**. That's a property of the
  scaled thresholds, not a cost to plan with.
- **Preprod at 165 live isn't saturated.** The flux is ~1/3 of the scenario's, so claim (same 60
  ADA `min_total`) needs ~1.4 txs per block, not ~2.5. Blocks ran p50 24% of steps, but p90 87%:
  the busy blocks are ours. Other preprod traffic was ~4.1 txs per block, almost no steps. To
  reproduce §3's 77% on preprod needs ~450 live (~19k tADA) or `min_total` scaled down with
  target_live.
- **Spawn overshoot.** The spawn controller integrates live-vs-target error, and no consumer
  finishes within the 25 arrival rounds, so devnet spawned 618 for a target of 450 (live peaked
  at 618). On preprod the `total` cap bound at 225 (live peaked at 225).
- **Devnet drain ran out of rounds.** Rounds 26–65 drained 618 consumers. At round 65, 5
  consumers were still live and the last End (one step) went final in that round's flush. Canary
  then stopped (`drain_grace_exhausted`) before counting it, so End reads 617 landed of 618
  staged. The chain is clean: claim saw 0 of our channels after the run, the gate shows all 618
  channels `backed=false`, and `tidy` found nothing waiting. A sizing and reporting edge, not a
  lost step. Close is also staged and landed 621 times for 618 channels, so three Closes were
  counted twice.
- **Gate CPU per spend tracks load, not the chain.** The gate's fixed cost spreads over fewer
  spends: 57 µs at 5.1k/s (devnet), 181 µs at 1.8k/s (preprod). Both sit near §3's fit
  (≈ 22% of a hyperthread + 48 µs per spend): devnet predicts 46%, preprod 31% (measured 29% and
  33%). The preprod point fits the fixed cost. Devnet sits below the fit's base: fewer IOUs per
  spend at pipeline 2 with longer-lived channels (2.9 M IOUs for 12.9 M spends).
- **Memory grows with channels and claim txs.** Index 8 → 153 MB and gate 9 → 78 MB over 65 min,
  618 channels and 3,252 claim txs on devnet. At 1/14 the claim activity on preprod: 12 → 20 and
  10 → 19 MB. Same growth as §3's memory finding (lineage items kept for the Floe
  window). Devnet's 2 s blocks reach it ~10× faster.
- **Oversized builds are routine and self-correcting** under load. `build_oversized` on the
  first attempt: claim 2,232 (devnet) and 66 (preprod), canary 408 (devnet) and 7 (preprod),
  all rebuilt under a smaller limit at `retries_left` 9. Devnet canary also had 5 node-side
  `tx_oversize` rejections (limit 8,066), halved and resubmitted. None in smoke or firehose.
- **L2 vs gate.** Canary's accepted spends equal the gate's ok spends exactly in every run. The
  gate's committed IOU funds exceed its spent funds by 234,500 lovelace (devnet) and 69,500
  (preprod). Pipelined IOUs signed for spends that then failed, as in §3's "committed"
  line. firehose-8-8 shows the same at 40–65 lovelace. This canary build doesn't log a lovelace
  L2-vs-gate delta, so the check here is by spend count.

### Anomalies

- **`ERROR nothing queued to submit` on handled races.** `subbit_console::submit` is
  `#[tracing::instrument(err(Display))]`, so its `Error::NothingStaged` return (nothing went final
  this flush: a scrapped tx's inputs were spent by claim's Sub) logs at ERROR, while canary's
  `Chain::flush` treats exactly that as not a failure. Preprod smoke 1, firehose-1-1 7,
  firehose-8-8 2: one per scrapped canary tx, where the scrapped tx was the flush's only one.
  None on either l1-saturate run (647 and 22 scraps), where other txs in the same flush went
  final. Every affected step landed in a later tx. The run's health reads as worse than it is.
- **The devnet End undercount** (see L1 saturation): a step that went final in the last drain round isn't
  counted when `drain_grace_exhausted` stops the run.
- **Close counted 621 times for 618 channels** on devnet l1-saturate, both staged and landed.
- **The canary metrics counter moves in round-sized steps**, not continuously (`spends_total` is
  polled from consumer tallies per round). Its 1-min rates showed zero minutes and a 12.9k/s
  phantom peak on devnet l1-saturate while the gate's counter was smooth.
- **Not measured:** canary's L1 fees on devnet (fresh chain each run; no wallet balance at the
  end), and the preprod l1-saturate canary wallet after the run (no later run started). There is
  no per-tx build → landing latency: the logs give submit-accepted → final only.

Raw data: run dirs under `examples/stack/.state/runs/` (logs, `vm/` snapshot reloadable with
`victoria-metrics -storageDataPath=<run>/vm`). Koios dumps and analysis scripts live in the
campaign scratch dir, not in the repo.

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

Outcome: the gate calls `Ctx` inline on the tokio worker (the blocking handoff was 76% of busy
gate samples under canary). Inline serves 1.3–1.6× the MAC requests/s on the same 2 cores, stable
across reps; ById is unchanged (~100 µs of gate CPU per request goes to signatures either way).
The cost is tail fairness once the gate is saturated. A hybrid (inline for cached MAC, blocking
with an IOU) sat just below inline everywhere and was dropped. An `update_exposed` checkpoint
(fsync) now blocks a worker; the bench config never triggers it.

### Micro-benchmarks (one P-core thread, cpu0)

- `benches/iou_spend.rs`, `Db` level: IOU + spend in one merge 128 ns (two merges 229 ns),
  auth-only 116 ns, `verify_iou` 36.4 µs. Contended, one merge: 6.2–7.8 M/s at 4 threads,
  3.0–5.2 M/s at 16.
- One-merge gate change (IOU + spend in one `update_exposed`): contended in the first run, two
  merges to one, 2.75 → 5.29 M/s at 4 threads, 1.65 → 2.81 M/s at 16. Auth-only did not regress.
  On an IOU-carrying request the merge is under 2% of the work.

### ed25519 verify

Measured 2026-11-26, one P-core thread, ±10% with turbo.

| library                                                  | µs per verify |
| -------------------------------------------------------- | ------------- |
| cryptoxide 0.5 (the gate's former verifier)              | ~34           |
| libsodium                                                | ~34           |
| ring                                                     | ~31           |
| ed25519-dalek 3 `verify_strict` (AVX2)                   | ~29–31        |
| dalek with a per-key precomputed table (~15 µs to build) | ~28–30        |
| dalek `verify_batch`, 16 or 64 per batch                 | **~12.7**     |

- Single verifies are within ~15% of each other; per-key precomputation gains nothing.
- Batching (2.6×) is the only big lever, and it isn't semantics-preserving: a torsion-tainted
  signature can pass a batch it fails alone. Only safe with a per-signature fallback before an
  IOU counts as claimable.
- **Semantics:** the validator's verify is libsodium's `crypto_sign_verify_detached`.
  cryptoxide accepted a small-order `R` (identity, `s = k·a`), so a consumer could forge IOUs the
  chain rejects. Accepts that forgery: cryptoxide, dalek `verify`, ring. Rejects: libsodium,
  dalek `verify_strict`. The gate now uses `verify_strict` plus libsodium's canonical-key check
  (`subbit_core::crypto::verify`, regression tests in `packages/core/src/crypto.rs`).

### Pipelined spends

- A "spend" is any metered request the gate served. W = 1 is ById (a signed IOU on every
  request); W > 1 is Standard: one Pop, then cached-MAC requests plus a top-up IOU about every 16.
  In the 10.72 M-spend saturation run 6.3% carried an IOU.
- Top-up sizing: due when `committed < spent + W·cost`, commits up to `spent + (3W−2)·cost`, so
  one IOU per ~2W−1 requests (W = 8: ~15, observed ~16) and exposure about 3W−2 requests (~22).
  The multiplier 3 is the stamp's choice, not derived; no W × multiplier sweep has been run.
- One IOU in flight: the gate rejects a non-newer IOU (`OldIou`), so reordered IOUs would fail a
  request.
- The pipelined live runs (preprod, 2026-11-26) reconciled exactly, consumers against gate
  (delta 0 on ok, committed, spent). Their throughput figures are superseded by the campaign's
  firehose-8-8.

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
