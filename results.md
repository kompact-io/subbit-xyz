# Results

Commits `ca36f61` (firehose, pilot A) and `2b5b11a` (pilot B, which adds claim paying itself
fuel), measured 2026-11-27; endurance runs on `2b5b11a` + the submit lifecycle (uncommitted),
2026-11-28/29, ending in 24 h held at L1 saturation. The aim is to find where throughput runs
out: in the provider, or in L1, and whether the provider holds up for a day.

Host: Intel i5-1335U laptop (cpu0–1 = P-core A, cpu2–3 = P-core B, cpu4–11 = 8 E-cores),
package power-limited. **The provider is pinned to one physical core (cpu0–1, 2 hyperthreads)**,
cpu2–3 idle, load generator on cpu4–11. Numbers are per physical core; this host cannot measure
multi-core scaling. The laptop was also doing other work during both stages, so throughput
numbers carry host noise. CPU time per request or spend is the steadier metric.

## Where the limits are

**Provider: not reached.** One physical core runs the whole provider (gate, index and claim) at
8.2k accepted spends/s sustained and 11.7k/s peak, at about 90 µs of provider CPU per spend
(pilot A). The gate used 71% of one hyperthread's worth of time, so the core has headroom. The
spend rate was set by how many consumers were live. Without a chain, the gate alone serves 31k
signed (ById) requests/s, about 130k/s with a fresh IOU every 15th request, and about 195k/s
with cached MACs (64 stampers, medians). Estimated provider ceiling: about 15–20k spends/s per
core (not measured on chain).

**L1: reached in pilot B, and it is shared by every provider.** With claim submitting in
parallel, blocks ran at a p50 of 85% of their steps budget, and 81% of blocks carried 3 or more
of our txs. A block takes about 3 full script txs before its 20 bn steps run out, and blocks come
about every 22 s: **about 8 of our txs a minute, for the whole chain.** The 24 h run held blocks
at a p50 of 77% of steps (mean 63%, 2.8 of our txs a block) for a day, with every step landing
(section 3).

**Provider memory: grows without bound inside the Floe window.** Over 24 h the index went from
161 to 540 MB (about 16 MB/h, 540k items, none pruned) and the gate from 86 to 160 MB. At that
load a full Floe window (about 7.5 d) projects to about 3M index items, roughly 2.9 GB of index
and 600 MB of gate. This is the one finding that blocks production; CPU and correctness held.

**How many channels L1 carries depends mostly on how often claim Subs:**

|                                              | pilot A (claim one batch at a time) | pilot B (claim parallel) |
| -------------------------------------------- | ----------------------------------- | ------------------------ |
| Subs per channel lifetime                    | 8.5                                 | 42                       |
| L1 txs per channel lifetime                  | 0.39                                | about 1.3                |
| L1 fees per L2 spend                         | 13 lovelace (1.3%)                  | 43 lovelace (4.3%)       |
| claim's share of our block steps, busy       | 67%                                 | 92%                      |
| L2 value collected per Sub                   | about 5.6 ADA                       | about 1.1 ADA            |
| channel lifetimes L1 can carry (whole chain) | about 1,200/h                       | about 370/h              |

Both pilots ran claim with the same thresholds (Sub once a channel owes 0.7 ADA, at least 10 ADA
per batch). What differed is how fast claim could act on them. In pilot B it Subbed each channel
about every 2 minutes, so each Sub collected about 1.1 ADA for about 0.039 ADA of fees (3.6%), and
L1 capacity went on small amounts. The lever is claim's policy: Sub less often, and cap how much
of the mempool claim takes (`max_in_flight`, added after `2b5b11a`). That trades L1 capacity
against credit outstanding in channels.

**Which threshold binds: `min_total`.** In the 24 h run (`min_single` 1.2 ADA, `min_total` 60
ADA) each landed claim tx collected 59.3 ADA on average: claim fires as soon as the batch total
clears, so **claim txs/min ≈ L2 flux / `min_total`** (364 ADA/min / 60 = 6.1/min, as measured).
Raising `min_single` alone does not cut claim's L1 load; raising `min_total` does.

With many providers, these figures are a budget the providers share.

## 1. Firehose: gate only, no chain

`packages/gate/benches/firehose.rs`, 5 s per level, 3 interleaved reps per cell. Medians shown,
with min–max in brackets. CPU-µs/req = gate CPU% / 100 × 1e6 / req/s.

Workloads: **MAC** = cached-MAC spends, with no per-request signature verify. **ById** = every
spend signed, so one ed25519 verify each. **mix** = a fresh IOU every 15th request (≈ W=8, k=3).

### One physical core (cpu0–1)

| workload | stampers | req/s                    | p50     | p99     | gate CPU | CPU-µs/req |
| -------- | -------- | ------------------------ | ------- | ------- | -------- | ---------- |
| MAC      | 64       | **195,339** (191k–204k)  | 0.33 ms | 0.6 ms  | 173%     | 8.9        |
| MAC      | 256      | 113,467 (98k–167k)       | 2.2 ms  | 4.4 ms  | 173%     | 15.2       |
| MAC      | 1024     | 81,948 (80k–86k)         | 5.1 ms  | 47.1 ms | 173%     | 21.1       |
| ById     | 64       | **31,080** (30.3k–31.7k) | 2.1 ms  | 3.1 ms  | 195%     | 62.7       |
| ById     | 256      | 24,418 (24.4k–30.6k)     | 10.1 ms | 21.8 ms | 194%     | 79.4       |
| ById     | 1024     | 20,693 (17.1k–21.5k)     | 36.6 ms | 95.1 ms | 194%     | 93.8       |
| mix      | 64       | **130,335** (89k–149k)   | 0.44 ms | 1.4 ms  | 166%     | 12.7       |
| mix      | 256      | 74,786 (65k–99k)         | 3.4 ms  | 6.5 ms  | 179%     | 23.9       |
| mix      | 1024     | 65,216 (63k–72k)         | 6.7 ms  | 59.9 ms | 179%     | 27.4       |

### One hyperthread (cpu0)

| workload | stampers | req/s                | p50     | p99      | gate CPU | CPU-µs/req |
| -------- | -------- | -------------------- | ------- | -------- | -------- | ---------- |
| MAC      | 64       | 145,457 (138k–163k)  | 0.40 ms | 1.2 ms   | 83%      | 5.7        |
| MAC      | 256      | 80,776 (77k–97k)     | 3.0 ms  | 5.5 ms   | 86%      | 10.6       |
| MAC      | 1024     | 74,243 (72k–76k)     | 2.9 ms  | 166.4 ms | 85%      | 11.4       |
| ById     | 64       | 24,499 (24.4k–24.9k) | 2.6 ms  | 3.1 ms   | 97%      | 39.6       |
| ById     | 256      | 21,252 (17.9k–21.7k) | 11.4 ms | 14.7 ms  | 96%      | 45.2       |
| ById     | 1024     | 15,845 (15.5k–17.7k) | 38.3 ms | 146.2 ms | 97%      | 61.2       |
| mix      | 64       | 109,512 (108k–119k)  | 0.55 ms | 1.5 ms   | 87%      | 7.9        |
| mix      | 256      | 62,593 (58k–82k)     | 4.0 ms  | 7.0 ms   | 89%      | 14.2       |
| mix      | 1024     | 56,359 (53k–64k)     | 3.9 ms  | 167.8 ms | 89%      | 15.8       |

### Reading it

- **Same gate code as the 26 Nov baseline.** No gate source changed between the two runs. Rep 1
  reproduced 26 Nov within about 5% on most cells (mix/64 148.5k vs 153.6k, ById/256 30.6k vs
  30.0k). Reps 2 and 3 came in 10–40% lower, and mean P-core clocks were 3–11% lower than on 26
  Nov. With the host also busy, read the medians as conservative. The 26 Nov medians (MAC/64
  204k, ById/64 32.0k, mix/64 154k on one core) are the cleaner measurement of this same code.
- **Re-run, quieter host (27 Nov, 19:47–19:57 UTC).** Same firehose binary, since only claim had
  changed. One core: MAC/64 196.9k, ById/64 31.5k, mix/64 149.1k. Every cell was equal or faster
  (+1–3% at 64 stampers, +10–41% at 256–1024), and the min–max spreads were within a few %. This
  confirms that the busy host held back reps 2–3 above, mostly at the sustained levels.
  Raw data: scratchpad `campaign3/firehose/`.
- **Clock confound.** The 64-stamper level runs at turbo (about 4.2–4.5 GHz); later levels at
  sustained, power-limited clocks. Read 64 as peak, 256–1024 as sustained.
- **Hyperthreading is worth about +20–27%** at 64 stampers (MAC 1.34×, ById 1.27×, mix 1.19×).
- **Only ById saturates the gate** (194–195% of 200%). MAC and mix sit at 166–179%, so their
  throughput is partly client- or latency-bound: treat it as a lower bound.
- **Tails.** On one hyperthread at 1024 stampers, p99 jumps to 146–168 ms.

## 2. Canary pilots on preprod

Both pilots use the same config. Pilot A (`ca36f61`) is the provider-side result: L1 had room,
because claim ran one batch at a time. Pilot B (`2b5b11a`) is the L1-side result: claim ran in
parallel and blocks saturated.

### Pilot A: the provider (`ca36f61`, 15:50–17:21 UTC)

Live preprod. 600 consumers (staggered Opens, ≤80 per round), target 500 live, 180 s rounds.
Persona: `pipeline [2,2]`, paced 40–60 ms, 1,000 lovelace per spend, deposit 15–18 ADA, an Add
budget of 3–5 Adds of 50–60%, asked for only when the balance falls to 7 ADA. Claim thresholds:
10 ADA per batch, 0.7 ADA per channel, 150 ADA fee float. Provider on cpu0–1. This is the 26 Nov
pilot's config, plus what the current code requires (`add_below`; the periodic claim sweep is
gone).

**Outcome.** Exit 0, nothing left on chain. L2 vs gate deltas are 0 on every counter. Every step
landed once: Open 600, Add 2,427, Close 600, End 139, Elapse 461. No step was dropped or
carried over at the end.

**Throughput.** 28.66 M spends accepted. Busy window (15:58–16:54, 56 min): mean 8.24k
spends/s, peak 1-minute 11.7k/s. Live channels peaked at 600, so every consumer was live at
once. Spends were insufficient-funds rejections 864 times (0.003%). Need-driven Adds landed in
time.

**Provider (one physical core), busy window.** Gate 71% of one core on average. **90 µs of
provider CPU per accepted spend, 85 µs of it the gate.** Index 0.6% CPU, claim 3.7%. P-core clock
range 0.4–4.5 GHz. A clean sub-window (15:58–16:20, before an unpinned build ran on cpu0–1)
gives the same 90.9 µs. RSS start to end: gate 43 → 85 MB, index 114 → 124 MB, claim 15 → 17 MB.

**L1 was not the limit, and was underused.** Busy window, 170 blocks:

- Our txs per block: mean 1.22 (canary 0.58, claim 0.64). 38% of blocks carried none of ours and
  18% carried 3 or more.
- Block steps fill: p50 31%, p90 78%; 9% of blocks over 80% steps. Ours were 91% of steps used.
- Block bytes (p50 21%) and mem (p50 12%) never filled.
- No mempool-full backpressure in either canary or claim.

**Txs are full by bytes.** Claim Sub batches: size 99.6% of 16,384 B (p50), 48 channels, 61% of
per-tx steps. Canary txs: size 99.2%, about 40 steps each, 41% of steps (mem 67%).

**Why blocks were underused: claim ran one batch at a time.** Claim's fee wallet ran out of
collateral-sized utxos (939 "no free collateral" ticks; see lessons below), so it had one batch
in flight. Settles queued behind Subs. 461 of 600 channels hit their 60 s close period before
claim settled them, and the consumer took its channel back with Elapse. Earnings a provider had
not yet subbed on those channels were not claimed (not measured). Fixed in `2b5b11a` (pilot B).

**Costs (preprod fees).**

- Per tx: claim 1.78 ADA, canary 1.46 ADA.
- Per L1 step (p50, lovelace): Sub 38.7k, Settle 38.7k, Open 11.3k, Add 47.1k, Close 48.0k,
  End 32.4k, Elapse 34.3k.
- **Per L2 spend: 13.1 lovelace of L1 fees (1.3% of the 1,000-lovelace price), 7.2 of it
  claim.**
- Per channel lifetime: 0.63 ADA.
- The low per-spend figure partly reflects claim running fewer batches than it should have.

### Pilot A against the 26 Nov pilot (same config)

|                                  | 26 Nov (`58a2f01`)        | pilot A (`ca36f61`) |
| -------------------------------- | ------------------------- | ------------------- |
| spends accepted                  | 8.43 M                    | 28.66 M             |
| busy mean / peak spends/s        | 5.25k / 6.1k              | 8.24k / 11.7k       |
| peak live channels               | ~400                      | 600                 |
| provider CPU-µs per spend (gate) | ~127 (111)                | 90 (85)             |
| our txs per block, busy          | 2.4                       | 1.22                |
| blocks with 3+ of our txs        | 59.5%                     | 18%                 |
| L1 fees per L2 spend             | 49.7 lovelace             | 13.1 lovelace       |
| channels settled by claim (End)  | 600                       | 139 (461 Elapse)    |
| flush failures                   | rounds 6–9 (mempool full) | 0                   |

On 26 Nov, L1 limited the run: flushes failed on a full mempool, Opens were re-asked and live
peaked at about 400. Now every Open lands, so all 600 consumers spend at once, and the spend rate
follows. The gate code is the same in both runs (see section 1), so the lower CPU per spend comes
from the workload, not the gate. A likely cause, not verified: Adds now come only when needed, so
each channel carries about 48k spends instead of about 14k. That leaves more spends per IOU on
the cached-MAC path, and a higher rate spreads fixed costs.

### Pilot B: L1 saturated (`2b5b11a`, 17:27–19:07 UTC)

Same config as pilot A. The only code change: claim's change goes to the main wallet, and it pays
itself up to 4 fuel utxos out of its proceeds, so it can keep several batches in flight.

**Outcome.** The run used up its round budget (12 spawning rounds, then 20 drain rounds of 180
s) with 157 consumers still spending. Those were stopped, and its 3-flush teardown left 132
Settled channels needing an End (End batches still go through the oversize back-off). One
`tidy` cleared them, so nothing is left on chain. The run exited before printing its L2-vs-gate
reconciliation.

**Claim took the chain.** 667 batches submitted, 662 landed, up to 13 in flight, 3 "no free
collateral" ticks (pilot A: 939). A claim batch went from build to landing in p50 39 s, p90 98 s,
max 230 s, because it queued behind claim's own batches in the mempool. Its IOUs aged by that
much: about 0.8 ADA per channel at p50.

**L1, busy window (17:33–19:04, 240 blocks):**

- Our txs per block: mean 3.0 (claim 2.68, canary 0.33). 81% of blocks carried 3 or more.
- Block steps fill: p50 85%, p90 96%; 64% of blocks over 80% steps. Ours were 97% of steps used.
- Claim took 65% of each block's steps, canary 6%.
- Block bytes (p50 55%) and mem (p50 33%) still never filled.

**Consumers felt it.** Canary got 0.33 txs a block, and its flushes hit mempool-full 28 times.
For two rounds, 120 Opens were stuck behind Adds and Closes, which rank ahead of them. Adds landed
late, so spends were rejected for insufficient funds 198k times (pilot A: 864).

**Provider, busy window.** 26.8 M spends at a mean of 4.93k/s, peak 11.0k/s, with up to 599
live. 125 µs of provider CPU per spend (gate 111 µs), higher than pilot A at a lower rate: the
198k rejected spends still cost gate CPU, and fixed costs are spread over fewer spends.

**Costs.** Claim 1,019 ADA over 662 txs (1.54 ADA each), canary 157 ADA over 95 txs, so **43
lovelace of L1 fees per L2 spend (4.3%), 37.5 of it claim**, about 3× pilot A. 25,066 Subs for
600 channels: 42 per channel, against 8.5 in pilot A.

## 3. Endurance: the submit lifecycle, then 24 h at saturation (2026-11-28/29)

The 450-live endurance config (r5, plus claim fee 150 ADA, Add below 7 ADA, 40 drain rounds;
100 spawning rounds of 180 s) failed twice on 27 Nov, both times in the submit pipeline:

| attempt | build                                      | ended              | cause                                                                                                                                             |
| ------- | ------------------------------------------ | ------------------ | ------------------------------------------------------------------------------------------------------------------------------------------------- |
| 1       | `2b5b11a` + claim `max_in_flight`          | round 5 (stopped)  | a tx the node refused as oversize was rebuilt 1 byte smaller 20 times: `gave up after 20 rebuilds (tx too big)`                                   |
| 2       | + signed-size check, proportional back-off | round 32 (aborted) | two txs timed out in the `Mule` and were forgotten while their batches stayed in the queue's `in_flight`; canary's guard failed every flush after |

Both trace to two ledgers of "in flight" (the queue's and the `Mule`'s) kept in step by the
caller. They were replaced by one `Lifecycle` per queue that owns every tx from staged to final
(`docs/design/submit-lifecycle.md`): one tx into the mempool at a time, at most `max_in_flight`
(6) of ours there, depth read from Floe, no timeouts, one size back-off. Console, canary and claim
use it; claim now keeps one lifecycle for its whole life.

Two runs on the lifecycle build, both on cpu0–1 with claim `max_in_flight` 6, 180 s rounds, 450
live:

- **8 h** (00:53–08:44 UTC, 28 Nov): the config above, paced 30 ms, 600 lovelace per spend,
  claim `min_single` 0.7 ADA, `min_total` 10 ADA.
- **24 h saturate** (28 Nov 13:33 – 29 Nov 14:37 UTC, `_configs/canary-saturate-24h.toml`): the
  same population with a third of the spends at 3× the amount (paced 60–120 ms, 600 or 3,000
  lovelace, mean 1,800), so the same intended L2 flux, and claim `min_single` 1.2 ADA, `min_total`
  60 ADA, chosen to hold claim just under its cap and blocks at 70–80% of steps.

**Both completed.** Every consumer stopped `Closing`, 0 `TooManyFailures`, tidy found nothing
left, and no node size rejection, timeout, stranded tx or `gave up` in either.

|                                                    | 8 h                                | 24 h saturate                        |
| -------------------------------------------------- | ---------------------------------- | ------------------------------------ |
| rounds (spawning + drain)                          | 100 + 40                           | 440 + 31                             |
| consumers (vanilla / x402)                         | 2,101 (1,062 / 1,039)              | 7,726 (3,896 / 3,830)                |
| L1 steps staged = landed: Open / Add / Close / End | 2,101 / 13,681 / 2,102 / 2,101     | 7,726 / 50,482 / 7,744 / 7,726       |
| L2 vs gate                                         | delta 0; committed −8,406 lovelace | delta 0; committed −128,462 lovelace |
| spends accepted                                    | 247.4 M                            | 303.3 M                              |
| mean / peak 1-min spends/s                         | 8.79k / 22.4k                      | 3.36k / 7.26k                        |
| spends/s per live consumer                         | —                                  | 7.7 (pacing alone would give ~11)    |
| L2 flux                                            | —                                  | 364 ADA/min (planned 490–540)        |
| gate CPU (% of a hyperthread)                      | 63%                                | ~41%                                 |
| provider CPU-µs per spend (gate)                   | 88.4 (71.8)                        | ~120 (gate)                          |
| flushes p50 / p95 / max (timeout)                  | 117 / 293 / 352 s (400)            | 120 / 245 / 454 s (720)              |
| block steps p50 / mean / p90                       | —                                  | 77% / 63% / 93%                      |
| our txs per block (claim / canary)                 | —                                  | 2.81 (2.30 / 0.51)                   |
| canary txs accepted / final / dead / scrapped      | 1,051 / 556 / 495 / 1,728          | 4,902 / 2,035 / 2,867 / 3,594        |
| canary dead share of accepted                      | 47%                                | 58%                                  |
| claim txs submitted / landed / dead                | 2,904 / 2,779 / 125                | 10,339 / 9,206 / 1,133               |
| claim txs landed per minute                        | —                                  | 6.1                                  |
| `Mempool is full` holds (claim)                    | 9                                  | 238 (181 in 00:00–01:00 UTC)         |
| local size shrinks before submit (ExUnits)         | 4,286 (35)                         | 12,861 (2)                           |
| L1 fees                                            | — (wallets 39,314 → 34,166 tADA)   | 17,057 tADA (claim 13,889)           |
| L1 fees per L2 spend                               | —                                  | 56 lovelace (3.1% of the mean spend) |
| L1 txs per channel lifetime (claim)                | —                                  | 1.45 (1.19)                          |
| RSS start → end: gate / index / claim              | 40 → 176 / 133 → 276 / 14 → 26 MB  | 86 → 160 / 161 → 540 / 18 → 25 MB    |

**The provider held for a day.** Index age never exceeded 5 s, pinning never drifted, threads and
fds stayed flat. Claim landed about 59 ADA per tx at 1.51 ADA of fees (2.5%); canary's txs
averaged 1.56 ADA.

**Gate CPU per spend depends on load, not on the run's length.** A fit over the 24 h run gives
gate CPU ≈ 22% of a hyperthread + 48 µs per spend (+ about 0.2%/h, within noise). At the 8 h
run's 8.79k/s that predicts 63%, which is what the 8 h run measured, so the marginal cost per
spend is unchanged; the higher per-spend figure at 3.4k/s is the base spread over fewer spends.
The base follows the live population, not idle time: in the drain's last rounds gate CPU fell to
0.3%.

**Memory grows linearly.** Index items rose about 16.7k/h (139k → 540k, `pruned_items_total` 0)
and index RSS with them; gate RSS rose about 3 MB/h and stopped once the drain began. Cause: the
index keeps every lineage item inside the Floe window, and the gate's index-client `Follower`
view mirrors it, ended channels included. The gate's store also never deletes a channel: 7,730
sat at `active=true, backed=false` at the end. The gate needs only items near `finality_depth`
plus the last final item per line, so the fix is to compact the gate's view and bound the
index's history. Not fixed.

**The canary/claim race got worse.** Claim keeps six batches in the mempool and covers most live
channels at any time; Floe still shows those channels live, so canary builds on them, and
canary's view, refreshed only between flushes, goes stale during a flush. Canary's dead share rose
from 47% (8 h) to 58% (24 h; about 11% in attempt 1's first five rounds), and claim's from 4% to
11%. Each scrap is a build, a refused submit and a Floe read. It costs flush time, not
correctness: every step landed. The open fixes: give the lifecycle fresh utxos during a flush
(`Lifecycle::edit` takes them; the driver has no hook yet), and claim policy (a higher
`min_total`, see "Which threshold binds"; skip channels with a consumer step queued).

**Mempool-full hour.** Between 00:00 and 01:00 UTC on 29 Nov claim hit `Mempool is full` 181
times and scrapped 105 next-in-line batches as `Fresher`; blocks slowed (30 in 15 min against
about 41) and our share of block steps fell to about 55%. Likely other preprod traffic; not
checked against Koios.

**Open oddity.** At the end gate reports `channels_settleable` 4 and claim `channels` 4, while
tidy found no channels left.

## 4. Lessons learned along the way

From the 26 Nov pilot and the r5–r9 test runs (2026-11-27).

- **A full mempool is backpressure, not failure.** amaru holds about 11 of our 16 KB txs. A
  flush now stops at `Mempool is full` and holds the rest for the next flush. Claim does the
  same per tick. Seen live in r9: 6 canary and 3 claim holds, with the backlog peaking at 491
  channels and draining to 0.
- **A step should follow its channel, not a utxo.** Claim's Subs move channels constantly. A
  consumer step pinned to a utxo died whenever a Sub landed first, and was then dropped and asked
  for again (r8: 134 Closes). Steps are now staged by channel, and a death only takes the spent
  utxo out of the view: the step is rebuilt against the channel's next utxo (r9: 82 deaths, 0
  steps dropped).
- **Skip what is still queued.** A consumer with a step in the queue is not asked again, so a
  slow flush cannot cause a duplicate. The step counter must read the chain a round later:
  Floe's search can trail what the wallet saw land by a few seconds.
- **Ask for an Add only when it is needed.** Adds are asked for when the effective balance (paid
  in, less L2 spent) falls below about 4 Subs' worth at the persona's spend rate. Every run since
  landed exactly its Add budget, and no consumer spent past it.
- **A service that pays its own fees needs several fuel utxos, and must not erode them.** Each
  batch in flight locks the fuel it spends:
  - r7: a periodic sweep returned claim's proceeds and took its fuel with them, so claim stopped.
  - r8: fuel was left in one utxo, so one batch at a time.
  - r9 and pilot A: the change was split into 4 ADA pieces, but each batch's fee wore a piece
    below the 4 ADA collateral minimum, and the wallet filled with unusable leftovers.
  - `2b5b11a` (pilot B): claim's change goes to the provider's main wallet, and a batch pays
    claim new fuel utxos out of its proceeds only while claim holds fewer than 4. Claim then ran
    up to 13 batches in flight.
- **One eager claimer can take the whole chain.** With fuel fixed, claim retried every 5 s tick,
  canary only once per 180 s round, and the mempool admits whoever asks first: claim got 2.68 txs
  a block to canary's 0.33. A tx in the mempool can't be swapped for a fresher one, so batches
  queued there carry stale IOUs. Hence `max_in_flight` (claim, default 6, about half the mempool),
  added after `2b5b11a`. In the 24 h run it held claim to 2.3 txs a block against canary's 0.51,
  but canary still lost 58% of its accepted txs to claim's Subs (section 3). Fairer step selection
  and cross-provider contention are in `notes/backlog.md`.
- **Txs fill by bytes, blocks by steps.** Our txs sit at 96–99% of 16,384 B. A block takes about
  3 full script txs before its 20 bn steps run out, at roughly one block per 22 s. That is about 8
  of our txs a minute.
- **Size the run's time budget for saturation.** At L1 saturation consumers live longer, and
  pilot B ran out of its 32-round budget with 157 still spending. Its teardown's 3 flushes were
  not enough for 132 Ends either, because End batches go through the oversize back-off.
- **Oversize back-off now converges.** The 26 Nov defect, where the budget shrank 1 byte per
  retry, is gone. Pilot A backed off 9 times and pilot B 26 times; neither ran out of rebuilds. Since
  the lifecycle (section 3) a size overrun has one rule, local or from the node; the ExUnits
  shrink is still separate (`notes/backlog.md`).
- **Pin everything, builds included.** An unpinned build ran on cpu0–1 during pilot A, and that
  window (16:22–16:35) had to be left out of the provider-CPU figure. Builds go on cpu2–3 while a
  run is live.

Raw data (logs, metrics JSONL, samples, Koios dumps) is kept in the campaign scratch dirs, not in
the repo.
