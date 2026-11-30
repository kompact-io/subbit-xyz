> **Historical.** Measured before the consumer/orchestrator rewrite described in
> [`design/canary.md`](design/canary.md). Config names and flags below (`--persona`,
> `start_window_rounds`, the `canary-*.toml` files) no longer exist. Re-measure before relying on
> the numbers.

# canary results

`packages/canary` drives a full subbit channel lifecycle (Open -> Add -> Close ->
Settle/Elapse -> End) against real Cardano preprod via Floe, through
`subbit-console`'s `Ctx`/`Wallet` API (the same engine the CLI and wasm UI use),
and doubles as the L2 throughput benchmark for `subbit-gate`.

Limitations: Canary runs consumers L2 via `subbit-stamp` on the same host as `subbit-gate`.
Thus roundtrip times are unrealistically short for real world comparison.
However it does mean that \~1/3 of the CPU is spent on consumer side logic.

WARNING: Run it with `--release` (debug-mode signing is \~50-60x slower and not representative), needs
`WALLET_SKEY`/`L2_SEED_HEX` in the environment. See `canary --help` for flags.

## Latest run: staggered 400 + 200 rerun on the error-handling rewrite (2026-11-20)

Both on the rebuilt binaries (typed errors on every wire, vanilla HTTP status codes, x402 always 402,
`apply_reply` shared by both dialects). `--release`, git tree dirty, debug log of every rejection.

| run                                         | outcome | wall    | agents                                                           | spent = committed |
| ------------------------------------------- | ------- | ------- | ---------------------------------------------------------------- | ----------------- |
| 200 paced (`canary-paced-200.toml`)         | exit 0  | ~65 min | **200 Completed, 0 TooManyFailures** (was 116 / 84, all 84 x402) | 5,089,620,000     |
| 400 staggered (`canary-staggered-400.toml`) | exit 0  | ~83 min | 398 Completed, 2 never reported (below); **0 TooManyFailures**   | 11,033,122,692    |

x402 `TooManyFailures` is gone at 200. Cause not proven (no per-cause counts on the old build), but
the corrective 402 previously decoded as `Other` and counted toward the cap; it now carries its typed
error.

**Staggered 400:** `alice:steady:adds0-6=400` (new `adds<lo>-<hi>` persona modifier), starts uniform
over rounds 0-27 (`start_window_rounds = 28`), `max_rounds = 45`, wallet fanned into 300 x 50 ADA.
Peak 83 channels active+backed at the gate (~75-100 live); 194 Vanilla / 206 x402.

- Gate: 345,977 spends ok, 41,968 `insufficient_funds`; 0 `invalid_auth`, `invalid_iou`, `inactive`,
  decode or other. Peak ~530 accepted/s (per scrape).
- Agent-side rejections (debug): 27,592 `InsufficientFunds` (waiting on an `Add`), 710 `NoChannel`
  (pre-`Open` lag + one per finished agent). Nothing counted toward `failure_cap`.
- Illustrative txs ([preprod cexplorer](https://preprod.cexplorer.io)):
  [fan-out 300 x 50 ADA](https://preprod.cexplorer.io/tx/58ec010de34b864b5a48af803fe99582ba2ad4bc3397670f23a33425c3e33a1f),
  [first Opens, 6](https://preprod.cexplorer.io/tx/a12fafd298e9e43a54010988bd4c8ca4c14906b21d5dd57e7364e2ba707edf28),
  [15 Opens + 6 Adds](https://preprod.cexplorer.io/tx/a1bc5ec3fde94934426a5db182d1d37e9bdb3e18f912613d234379ba85b06e23),
  [16 Opens + 21 steps](https://preprod.cexplorer.io/tx/1e48ba1a405c1fcb46d90aed980e66ff1996c41fdd89347a9869da6c5c7efadf),
  [41 steps, no Opens](https://preprod.cexplorer.io/tx/a351e921205f762a64798912a6d98b89507f14484fac6708ed382977a3bf855b),
  [last batch](https://preprod.cexplorer.io/tx/663b2d1c9d99b56d1cde1591ebf2621cb91dd34a93b241bf4a1be8fbbb8f942f).

**Errors and failures** (log WARN/ERROR lines, `RUST_LOG=info,canary=debug`):

| event                                                                                                  | 200         | 400           | recovered?                                                                           |
| ------------------------------------------------------------------------------------------------------ | ----------- | ------------- | ------------------------------------------------------------------------------------ |
| agent `TooManyFailures`                                                                                | 0           | 0             | n/a                                                                                  |
| agent rejections that count toward `failure_cap` (`Other`, `OldIou`, `RateLimited`, auth, `Transport`) | 0           | 0             | n/a                                                                                  |
| agent `InsufficientFunds` (not counted, waits on an `Add`)                                             | not logged  | 27,592        | yes, all resolved                                                                    |
| agent `NoChannel`                                                                                      | not logged  | 710           | yes: pre-`Open` lag, then one per finished agent                                     |
| claim: `building claim batch failed ... Balancing("no collaterals set")`                               | 12          | 423           | yes, retried next tick                                                               |
| claim: rebroadcast failed (`MissingInput`, parent landed a tick earlier)                               | 9           | 21            | yes, retried                                                                         |
| claim: submit failed (`Floe InvalidArgument`)                                                          | 0           | 11            | yes, retried                                                                         |
| claim: `in-flight claim batch can no longer land` (input spent by another tx)                          | 2           | 16            | batch dropped, channels later swept by another batch (end state clean)               |
| console submit: `tx did not land: Dead`                                                                | 0           | 8             | yes: canary found the targeted inputs already spent and treated the step as resolved |
| console submit rejected by amaru, backed off                                                           | 4           | 2             | yes                                                                                  |
| tx build: exceeds `ExUnits` / `max_tx_size`, shrink and re-pick                                        | 21          | 0             | yes                                                                                  |
| canary claim-wallet refund failed                                                                      | 2           | 0             | yes (next interval: "nothing worth reclaiming")                                      |
| stall watchdog "no event for 180s -- killing it"                                                       | not counted | 379           | **false positive**: nothing killed (see below)                                       |
| agent never reported `stopped`                                                                         | 0           | 2 (#25, #307) | **not recovered / not traced**; run still ended spent == committed                   |

Not recovered: the two silent agents, and the 200 run ended on `round budget (14) exhausted -- killing
every agent and tidying` rather than all channels finishing on their own. Post-run `status` on the 400
run: Opened/Closed/Settled all 0, no channels left.

**Open issues:**

- Stall watchdog is a false positive for seats that haven't started: it logged "produced no event for
  180s -- killing it" 379 times, but `kill_agent` is a no-op before the agent task is spawned, so
  nothing was killed (e.g. #4 later `Completed` after 812 spends). Needs a guard on "agent not yet
  spawned".
- Consumers #25 and #307 (both start=22, 0 `Add`s) never printed `agent stopped`; the run still ended
  `full lifecycle complete` with spent == committed. Not traced.
- Wall time grew vs the ladder (200: 26 -> 65 min); rounds spent in slow flushes (60 s+).
- 400-paced and 4-consumer not rerun on this build.

## Previous run: paced ladder 4 -> 40 -> 200 -> 400, no firehose (2026-11-20)

Configs `canary-paced-{4,40,200,400}.toml`, personas `alice:steady=N` (pace 100ms, 3-8 `Add`s,
no cutoff), `unit_cost = 30_000` (was 100), all consumers start in round 0, `max_rounds = 14`,
`max_loop_time_secs = 8000`, gate scraped every 15s into `canary-paced-metrics.jsonl` (the file
also holds lines from two aborted 200 attempts). `--release`, git tree dirty.

Sizing: ~10 req/s per channel; a channel's total funds (deposit 18-22 ADA + its Adds) are ~30-48
ADA, so at 30,000 lovelace/request it spends ~1,000-1,600 requests, i.e. ~60-180 s of subs.

| consumers | outcome                           | wall   | requests/channel | active subs/channel | spent = committed | peak accepted/s (per scrape) | agents                             |
| --------- | --------------------------------- | ------ | ---------------- | ------------------- | ----------------- | ---------------------------- | ---------------------------------- |
| 4         | exit 0, `full lifecycle complete` | 17 min | 1,204-1,355      | ~2 min              | 136,350,000       | 40                           | 4 Completed                        |
| 40        | exit 0                            | 18 min | ~1,000-1,120     | ~100-110 s          | 1,260,840,000     | 397                          | 37 Completed, 3 TooManyFailures    |
| 200       | exit 0                            | 26 min | ~620-730         | ~60-75 s            | 5,625,690,000     | 1,733                        | 116 Completed, 84 TooManyFailures  |
| 400       | exit 0                            | 46 min | ~700-730         | ~70-75 s            | 10,392,450,000    | 3,957                        | 221 Completed, 179 TooManyFailures |

Post-run `tidy` and `status`: no recognized channels left, Opened/Closed/Settled all 0, at every size.
Gate health: `buffer_draining` max 1 (200) / 0 elsewhere, `index_age_seconds` max 5. Peak active
channels matched the consumer count (4/40/200/400). Throughput scales linearly with channels at the
set pace (~10/s each); this ladder says nothing about gate's ceiling -- see the firehose runs below.

**Found and fixed along the way (the first two 200 attempts did not complete):**

- `console::tx::plain::build_sign_submit` spent **every** scriptless wallet utxo as an input, so any
  plain tx (canary's claim-wallet funding / reference-script upload at startup) consolidated the
  wallet into one utxo. `submit::drain` fires batches back-to-back and `Wallet::utxos` doesn't show
  an in-flight tx's unconfirmed change, so the second `Open` batch saw only the leftover small
  utxos: `Funds exhausted, but value uncovered` (identical 1,839,284,933 both attempts), 83 of 200
  channels opened, 117 never could, and canary spun in tidying until killed. Now selects only the
  inputs the outputs need (`PLAIN_FEE_MARGIN` 5 ADA). Confirmed live: `fuel_utxos=156` at the 200
  Open, all batches landed.
- Added `subbit_console::send_payments` (one tx, many outputs) and a `fan-out <count> <lovelace>`
  mode in `examples/wallet_utxos.rs`; the ladder fanned the wallet into 150 x 100 ADA before each
  run. Added an info log of fuel utxo count/total before each batch (`wallet fuel for next batch`).
- **Not fixed:** the underlying limit stands -- a wallet whose funds sit in one utxo cannot fund a
  multi-batch `Open`, since `drain` can't spend an in-flight batch's change. A run's own batches
  re-consolidate the wallet, so back-to-back runs need a fan-out between them.

**Unexplained -- look at these:**

- x402 agents end `TooManyFailures` at scale: exactly the x402 count at 200 (84) and 400 (179),
  vs 3 of 15 at 40 and 0 at 4; every Vanilla agent is `Completed`. `spent == committed` still holds
  for x402, so no money is lost, but I did not find the rejection that accumulates to the 60-failure cap.
- Gate-side accepted count vs `spent / unit_cost` no longer agrees: 4,451 vs 4,545 (4 consumers),
  40,224 vs 42,028, 163,482 vs 187,523, 274,767 vs 346,415. The last scrape may precede the final
  spends, but the gap growing with scale (2% -> 21%) isn't explained by that alone. The 11-19 run
  agreed to 0.02%.
- subbit-claim at 200/400: 45/86 `building claim batch failed ... Fuel(Uncovered)` and 77/57
  `Balancing("no collaterals set ...")` WARNs (recovered next tick), plus 13/50 `real tx exceeds
its ExUnits budget, shrinking`. The collateral one was already on the 11-19 list.
- Active subs per channel came out at the low end of the target (60-75 s) at 200/400, vs 100+ s
  at 4/40.

**Not covered:** `tx ... did not land: Dead` logged 2/4/1/1 times (4/40/200/400 consumers) and was
not traced per batch; no staggered starts in this ladder.

## Previous run: endurance, 60 staggered consumers (2026-11-19)

`canary-endurance.toml` as written, against real preprod via Floe, on the
`Mule<W, B>` tx-landing refactor (`subbit_wallet::Mule`: tracked, resubmitted
and watched through its own Floe backend; replaces `wait_for_landing_tenaciously`
and the `Submitter`/`SpentCheck`/`Runtime` generics). Built `--release`, git
tree dirty (uncommitted refactor).

Note the config says "30 consumers" in its comments but `personas =
["alice=60"]` is 60 -- 29 Vanilla and 31 x402. Starts were staggered over
`start_window_rounds = 20`. Wallet held ~25,357 ADA, so funds were never a limit.

|                          |                                                                                                                    |
| ------------------------ | ------------------------------------------------------------------------------------------------------------------ |
| outcome                  | `full lifecycle complete`, exit 0, 60/60 `agent stopped (Completed)`                                               |
| duration                 | ~44 min wall (19:40:57Z -> ~20:24Z), 24 rounds (0-23) of the 30 cap, no hit on `max_loop_time` (8000s)             |
| total spend = committed  | 1,406,308,900 (Vanilla 687,612,900; x402 718,696,000)                                                              |
| gate-side check          | 14,059,877 accepted requests at the last 15s scrape vs 14,063,089 implied by `spent / unit_cost` -- agree to 0.02% |
| peak concurrent channels | 15 (`channels{active=true,backed=true}`), not the ~10 the config comment predicted -- it assumed 30 consumers      |
| L2 throughput            | peak 26,075 accepted/s between scrapes; median 11,660/s over the 73 scrape intervals with load (>1k/s)             |
| gate health              | `buffer_draining` peak 0, `index_age_seconds` max 5, no queue backing up                                           |
| chain steps              | 3-27 per round; flush 2-91 s                                                                                       |
| post-run `tidy`          | `no recognized channels left`; `status`: Opened 0 / Closed 0 / Settled 0                                           |

Counts are from the log and `canary-endurance-metrics.jsonl` (171 scrapes in
this run; the file also holds earlier runs' lines).

**What the Mule did, live:**

- Every Close/Settle/Elapse landed; none stalled at Close (the old 200-Close
  stall, in the open-issues memory, did not show up at 60 consumers -- this is
  **not** a 200-scale result).
- `Dead` resolutions are prompt, not timeouts: 10 `tx ... did not land: Dead`
  from `subbit_console::tx::submit`, each followed by canary's "treating this
  step's effect as resolved". subbit-claim logged 9 `in-flight claim batch can
no longer land ... freeing its inputs for a fresh attempt (resolution=Dead)`.
- `MissingInput` is read from the rejection and retried: 17 `rebroadcasting an
in-flight claim batch failed, will retry (rejection=MissingInput)` -- the
  known amaru validation-context lag; claim kept retrying. I did not trace each
  batch to its landing -- the evidence is that the run ended with spent equal
  to committed and no channels left, and no `TimedOut` resolution anywhere.

**New / unexplained -- look at these:**

- subbit-claim, 2 WARNs: `building claim batch failed, will retry next tick
error=Balancing("no collaterals set, but the transaction requires at least
one phase-2 script execution")`. Recovered on the next tick, but it is not on
  the earlier list of known-recoverable WARNs and comes from claim's tx build,
  not the Mule.
- Canary's 180s watchdog logged `agent reports active but produced no event ...
killing it` for **57 of 60** consumers (`stuck at 0 event(s), 0 spend(s)`),
  all within the first rounds, and yet all 60 finished `Completed`. It looks
  like a false positive on staggered seats that have not reached their start
  round, not 57 lost channels -- but the log message reads as an error and
  should not fire for a seat that has not started. Not confirmed.
- `round N: ... total spend(s) observed` is not monotonic (4,211,156 at round 17,
  3,368,416 at round 22) -- it appears to count live agents only, so it drops as
  consumers complete. Use the gate counter or the L2 summary for totals.

**Not covered:** 200+ consumers; SIGINT mid-run; the two-connection overhead
(claim and canary each hold two Floe connections per `Mule`); the browser
console against the new async `connectCip30`.

## Previous run: severity ladder 1 -> 4 -> 40 -> 200 -> 400 (2026-11-16)

Written before the `Mule` refactor above: `wait_for_landing_tenaciously` and
`subbit_wallet::wait_for_landing` named below no longer exist.

Full ladder against real preprod. Headline fix: the ~18-minute, silent,
non-resubmitting tx-landing wait (`subbit_wallet::wait_for_landing`, used by
`subbit_console::tx::submit`) was replaced with `wait_for_landing_tenaciously` --
resubmits the exact same signed tx every 20s, classifies the response (still
pending vs. positively dead), gives up after 3 minutes, logs every cycle. This
is what let canary survive contention it previously just hung on for 15 minutes
before crashing.

| severity | total spend = committed              | notes                                                                                                                                                                                                                                                                         |
| -------- | ------------------------------------ | ----------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------- |
| 1        | 23,042,700                           | full lifecycle, clean                                                                                                                                                                                                                                                         |
| 4        | 81,603,400                           | full lifecycle, clean                                                                                                                                                                                                                                                         |
| 40       | 800,861,300                          | full lifecycle, clean                                                                                                                                                                                                                                                         |
| 200      | 1,967,129,200                        | full lifecycle, clean (after two further fixes below)                                                                                                                                                                                                                         |
| 400      | n/a (34,226,322 observed at round 4) | all 400 channels opened, all 5 active rounds clean, zero zero-spend agent kills -- but tidy hit `MAX_LOOP_TIME` (2400s) before every channel's `End` landed; no `Error:`/crash otherwise, and a follow-up `tidy` cleaned the remainder (0 channels, claim wallet fully swept) |

**L2 throughput: ~24,000-26,000 accepted spends/sec, flat and stable** at 200
consumers (derived from real `subbit-gate` `/metrics` counters, newly scraped by
canary every 15s and logged -- not canary's own after-the-fact bookkeeping).
Identical whether 83 or 200 channels were live, and every downstream gauge
(`buffer_draining`, `exposure_at_risk`, `index_age_seconds`) stayed flat/healthy
throughout -- no queue backing up anywhere. An isolated `cargo bench --bench
worker_threads` run against the same build found gate's own standalone ceiling
is higher (~37,000-39,000 req/s) and does **not** improve past 4 worker threads
on this box's 12 cores -- the live ~25k/s reflects gate and canary's 200 real
client tasks sharing the same finite cores, not gate's serving logic alone.
The previously-documented tracing-overhead fix (`docs/design/observability.md`,
two `info!` events per request) is confirmed already in the tree and not the
current bottleneck.

### Fixes shipped this session

- Moved `subbit-claim`'s `Pending` tracker into `subbit-tx` (it had zero
  claim-specific coupling to begin with) so `is_duplicate_rejection` is one
  shared function instead of two hand-synced copies; `Pending::insert` now
  derives channel inputs from the tx's own `Spend` redeemers instead of
  needing caller-supplied state.
- `subbit_console::tx::submit`'s tx-landing wait rewritten as
  `wait_for_landing_tenaciously` (see headline above) -- replaces an
  ~18-minute silent budget with a 20s-resubmit/3-minute-cap active one.
- `chain.rs::flush`'s existing contention-recovery (resolve a dead sub-tx
  without crashing if its target already landed under another hash)
  generalized to cover batched `Open`s, not just `Will`s -- previously a
  200-channel `Open` splitting into several sub-txs had no recovery path at
  all and crashed outright on the first self-collision.
- `orchestrator.rs::open_pending` given an actual retry loop: re-checks the
  dashboard after every attempt and re-stages a fresh `Open` for whoever's
  still missing, instead of treating "didn't crash" as "done." Without this,
  the contention-recovery above still silently dropped lost channels --
  confirmed live: 127/200 consumers ended up with no channel at all before
  this fix, 0/200 after.
- `packages/canary/src/metrics_poll.rs`: polls the spawned `subbit-gate`'s
  own `/metrics` every 15s and logs it -- previously no gate-side metrics
  were ever scraped during a canary run (its listener wasn't even enabled).

### Still to do

- `MAX_LOOP_TIME` (2400s) is too short for a 400-channel tidy -- confirmed
  live (see table). Needs either a larger cap or the underlying slowness
  (next bullet) fixed.
- The `End` batch's `queue::pick` doesn't know its ExUnits budget up front --
  discovers it by repeated submission failure, shrinking from a 16,133-wide
  guess down to ~8,000 each time, costing several minutes per large tidy.
  Three separate tx budgets exist (size/mem/cpu); `End` has no output, so
  it's mem-dominated while every other step is size-dominated -- the shrink
  loop doesn't know this and treats all steps the same.
- `tidy`'s admin-forced `Settle` can be silently overwritten by that same
  round's own `Elapse` proposal for the same channel -- both stage into the
  identical `Queue` slot (`Ref::ByInput`) and the later one wins with no
  conflict check. Diagnosed, not fixed.
- `console::tx::plain`'s sweep (claim-wallet reclaim) has no
  duplicate-rejection handling, unlike `submit.rs` now does -- a "this tx
  already landed elsewhere" signal surfaces as a fatal error instead of
  "wait and retry." Not confirmed as a real-world trigger this session (the
  one time it fired was a self-inflicted concurrent-tidy race), but the gap
  is real.
- Canary still has no signal handler (pre-existing, unchanged): a raw
  `kill`/SIGTERM orphans the spawned `subbit-gate`/`lineage-index`/
  `subbit-claim` children despite `kill_on_drop(true)` being set, because a
  signal skips Rust destructors entirely.

## Appendix: historical numbers and learnings (terse)

**Headline numbers (still broadly representative):**

- L2 steady-state throughput: 23,000-28,000 req/s (40 consumers, mixed
  vanilla/x402); this session's 200-consumer gate-metrics-confirmed figure
  (~24,000-26,000/s) lands in the same band, and an isolated bench puts
  gate's own standalone ceiling higher (~37,000-39,000/s, not scaling past 4
  worker threads on a 12-core box) -- the live number reflects shared-core
  contention with canary's own client load, not gate's serving limit.
- L2 latency: p50 ~1.4ms, p90 ~2.1ms, p99 ~2.9ms.
- Firehose ceiling (no gate business logic, cached-`Mac` liveness proof):
  ~175,000-210,000 req/s.
- Fully-authenticated floor (`always_by_id`, no liveness amortization):
  ~50,000-51,000 req/s.
- L1 fees (Blockfrost-confirmed, 200-consumer run): Open
  ~11,100-13,800 lovelace/channel; Add/Close (consumer-signed)
  ~38,700-47,100 lovelace/channel.
- `spent == committed` alone is not sufficient evidence of a clean run -- it
  holds trivially (0 == 0) for a consumer whose channel never existed; the
  2026-11-16 session's `open_pending` retry-loop fix was motivated by exactly
  this (127/200 consumers reconciled at zero before the fix).

**Problems found and fixed (one line each, most recent first):**

- _2026-11-16_ -- `subbit_console::tx::submit`'s tx-landing wait was an
  ~18-minute silent single-shot poll with no resubmission; replaced with an
  active, logged, 3-minute-capped resubmit-and-classify loop (headline fix
  above).
- _2026-11-16_ -- `chain.rs::flush`'s contention-recovery covered `Will`s
  but not batched `Open`s, so a self-colliding 200-channel `Open` crashed
  outright instead of recovering.
- _2026-11-16_ -- `open_pending` didn't retry a lost-but-not-crashed `Open`
  sub-batch, silently leaving up to 127/200 consumers with no channel at
  all despite a clean-looking exit.
- _2026-11-16_ -- gate's own `/metrics` was never scraped during a canary
  run (listener not even enabled); added a 15s poller.
- _2026-11-12_ -- `subbit-stamp` ById mint accounting (`Stamp::commit`): a
  resync could land the next mint exactly on `committed`, which gate rejects
  as `OldIou` forever; now mints strictly above it.
- _2026-11-12_ -- Vanilla dialect adopts the channel status a rejection
  carries, for every error except `NoChannel`/`Inactive`/`Other`.
- _2026-11-12_ -- Gate's write-buffer `take` carried forward entries from a
  failed-commit generation instead of dropping them (root cause of a
  `NoChannel`-forever bug).
- _2026-11-12_ -- Gate now bounds every accepted IOU by on-chain backing
  (`Backing::backs`); a rejected IOU is not recorded. Before this, every run
  accepted several times the locked funds.
- _2026-11-12_ -- `CHAIN_STEP_TIMEOUT` added to the orchestrator so a hung
  `Open`/`flush` fails fast instead of blocking silently until
  `MAX_LOOP_TIME` (superseded in spirit by 2026-11-16's tenacious-wait fix,
  which addresses the same symptom closer to its root).
- `subbit-claim` rebroadcast backoff on a duplicate rejection (doubling,
  capped at 32x base interval) instead of hammering an already-landed-or-
  pending tx every tick.
- Reference-script lookup searched the wrong address (validator's, not the
  funding wallet's).
- Fuel-input spending never got an unconditional wallet witness.
- A submitted-but-unconfirmed tx raced the next round (only multi-batch
  `Open` waited for confirmation, not every call).
- A transient backend read error during landing-poll aborted the wait
  instead of retrying.
- Burst-mode round throughput was computed off the L1 chain step's timer,
  not the L2 firehose's own elapsed time -- off by ~6.6x.
- `subbit-gate`'s flush/checkpoint thresholds were sized for lovelace, not
  ADA -- ~30% latency drop once rescaled.
- Firehose benchmark re-signed a fresh `Pop` every request instead of
  reusing a cached `Mac` -- ~57k -> 175k req/s once fixed.
- `subbit_stamp::Stamp` had the same unconditional-`verify_iou` bug in a
  different shape; fixed to only verify when the echoed amount increases.
- x402 dialect was missing vanilla's mac-invalidation reaction on
  `InvalidAuth`.
- `subbit-gate`'s `spawn_blocking` thread pool was unbounded -- bounded via
  a semaphore, p99 19-21ms -> 7.7-8.3ms.
- Canary's own latency instrumentation serialized every request on one
  `Mutex<Vec<Duration>>`, undercounting throughput ~30%.
- `:burst` personas all raced to `Close` on round 0 (round-indexed, not
  time-indexed), skewing live concurrency down over a run.
- `MAX_LOOP_TIME` didn't track `close_upper`'s margin when the latter was
  bumped, so runs timed out before `Elapse` could land; raised 900s -> 2400s
  -- the same constant the 2026-11-16 session's 400-run then hit again at
  400-channel tidying scale (still open, see "Still to do" above).

**Resolved (carried forward):** "consumer-signed batched step sometimes
never lands" -- reproduced twice, resolved after Floe's 2026-11-05
stalling-bug fix; zero recurrences since, across every severity run through
2026-11-16 included.

**L1 batching, confirmed (2026-11-12, reconfirmed 2026-11-16 at 400):** a
batched `Open` saturates as many channels per transaction as the chain
accepts, and `subbit-claim` bundles many channels' commits into one
transaction each -- at 200 channels this produced same-block settlement for
the full set (illustrative preprod tx ids captured 2026-11-12, not
independently re-verified against an explorer):

- `https://preprod.cexplorer.io/tx/1b4f80d395a9412bdea7d5663f15086bccd1203147ef829bee801759346b9073`
- `https://preprod.cexplorer.io/tx/043242efcf8c1fad38931baeb17cb67a9afe6ede2fa9e6a15114d7c34ca4bac3`
- `https://preprod.cexplorer.io/tx/75ed7eeb84dd5fce6a100354f07a50ea512dfedb8fcb1817427b682b1503723f`

**Still open, not chased further:**

- `subbit-gate`'s commit-phase cost under canary's concurrent topology
  (~350us) is higher than the isolated `verify_iou` cost (~33-105us) -- not
  explained.
- Canary's own round-trip latency is a stable ~2.5x the firehose's at equal
  concurrency -- not isolated to client vs. server vs. network.
- Even with the round-0 race fixed, ~half of 40 simultaneous `Close`
  proposals still take many extra rounds to land -- a `console::submit`
  batching/retry constraint, not chased further (partially addressed
  2026-11-16 by the tenacious-wait fix, but the underlying amaru
  validation-context lag itself -- current slot visibly behind the wallet's
  own view -- is outside canary's control).
