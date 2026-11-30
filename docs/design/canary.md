---
title: "Canary: load and lifecycle harness"
authors: "@waalge"
date: 2026-11-24
---

## Intro

`packages/canary` drives simulated consumers through the full channel lifecycle
(`Open`, `Add`, `Close`, `Settle`/`Elapse`, `End`) against real Cardano preprod via
Floe, and spends against a real `subbit-gate` on the same host. It spawns `subbit-gate`,
`lineage-index` and `subbit-claim` itself, and uses `subbit-console`'s engine for every
chain step.

It is both an end-to-end check and the L2 throughput benchmark. Measured numbers live in
[`../canary-results.md`](../canary-results.md) and predate the rewrite described here.

Consumers run on the gate's host, so round trips are unrealistically short, and about a
third of the CPU goes to consumer-side signing. Always run `--release`: debug-mode
signing is 50-60x slower.

## Running

```sh
cargo xtask run start cfg.toml --name r1   # release build, preflight status, launch detached
cargo xtask run status                     # alive/exited, round, alerts, latest telemetry
cargo xtask run watch                      # block until a stall, an alert or exit
cargo xtask run stop                       # SIGINT, then status, tidy, status
cargo xtask run tidy <rundir|cfg.toml>     # close and end everything this seed ever opened
```

`run start` builds `--release` (the sibling binaries must sit beside `canary`), makes
`_runs/<UTC time>-<name>/` with the config copied to `run.toml` (mode 0600), `run.log`,
`metrics.jsonl` (`METRICS_LOG` overrides the config's `metrics_log`) and `notes.txt` (commit,
binaries, cpu layout, wallet totals, config without its keys), and refuses if a run is live or
`status` finds channels of the config's keys. Canary runs in its own session, so closing the
terminal does not stop it. On the bench laptop it pins the providers to cpu0-1
(`scripts/canary/pin.sh`), canary to cpu4-11, and builds started while a run is live to cpu2-3;
`--no-pin` and the `--*-cpus` flags change that. Underneath it is
`canary --config run.toml run|status|tidy`.

Interrupting a run orphans its channels and the spawned processes die with it. Run `tidy`
before reusing a seed (`run stop` does unless `--no-tidy`): a consumer that finds a channel at
its own index adopts it rather than opening a new one. `status` and `tidy` only look at consumer indices below
`scan_consumers`, which must cover `spawn.total` (or however many an endurance run
reached).

`examples/wallet_utxos` prints the balance and UTxOs of the main or claim wallet and can
top up the claim wallet (`fund-claim`).

### Watching a run in subbit-app

Set `app_store` and the canary mirrors its console store to that file as the run goes:
every consumer's key as it spawns, the provider key, and the URL of the subbit-index it
spawned. The app's dev server serves `packages/app/dev-store.json`, so point it there:

```toml
app_store = "packages/app/dev-store.json"    # relative to where canary runs
app_floe_url = "https://floe.kompact.io"     # HTTP Floe for the browser (default)
```

```sh
(cd packages/app && npm run wasm && npm run dev)   # once per console change / per session
canary --config run.toml run                        # from the repo root
```

In the app, go to Settings → Data → "Load test store", then use Channels → Refresh. Consumers
spawned since the last load only appear after you load again, and so does a new index port
after a canary restart. The file holds signing keys in the clear, so it is for dev only (it
is gitignored). Missing pieces are listed in `packages/app/TODO.md` under "Watching a canary
run".

## Model

A **consumer** owns its whole life: an on-chain schedule (L1) and an off-chain spend loop
(L2). The **orchestrator** brings consumers up when due, asks each what it wants every
round, submits the lot in one flush, and winds them down. It holds no per-consumer
state beyond the consumer itself.

### Rounds

A round is one pass of the orchestrator's loop and takes at least `round_secs` (longer
when its chain step does). Consumers know time only as rounds. Anything wall-clock-gated is resolved by the
orchestrator before the consumer sees it. The one case today is `Elapse`, which is
withheld from the `Can` list until `after + elapse_margin`.

Rounds are a count, not a clock. A slow flush stretches a round, so N rounds take at least
N times `round_secs`, never exactly that.

### Consumer

- Built by the spawner when due, which also connects its stamp (the `/v1/terms` fetch).
  Nothing spends before its channel is first seen.
- `run(view)` returns `Open` while it has no channel; then an `Add` whenever its balance
  runs low (see Add threshold); then `Close` once the `Add` budget is spent and the
  balance is low again, or once its L2 loop has stopped; then `Elapse`/`End`. It is a
  function of what it sees: no clock, no memory of what it asked before.
- A consumer's effective balance is `amount + subbed` from its channel (everything paid in;
  only an `Add` raises it) less the L2 loop's `spent`. How much of the `Add` budget is used
  is read off the chain the same way: `funded - deposit`.
- A consumer with a step still in the chain queue is skipped: not asked at all that round.
  A step stays queued while it is staged, in the tx next in line, or in a tx the lifecycle
  still follows (in the mempool or in a block not yet final), and while a tx that died puts
  it back. The orchestrator flushes
  whenever the queue holds anything. A consumer is told nothing about its steps: being
  asked again with no sign of its last one means that step disappeared (its block rolled
  back, say), and asking again is right.
- Every consumer step is staged against its channel's identity (keytag), not the utxo the
  consumer saw. `subbit-claim` moves channels all the time (each Sub spends one), so a step
  pinned to a utxo dies whenever a Sub lands first. Staged by keytag, it follows the
  channel. When its tx dies because another tx spent the channel, the spent utxo leaves the
  view and the step stays queued. It resolves to nothing until the next refresh shows the
  channel's new utxo, then it is built against that (`Queue::forget_spent`). The spender
  did something else to the channel, so the step is not done. Only a step pinned to an
  exact utxo is dropped with it. r8 dropped 134 Closes that way, and each consumer was
  asked again.
- This relies on the view being as fresh as `submit`'s own finality check: `submit` follows
  each tx until it is `finality_depth` deep and every round starts with a refresh. A view lagging that check
  would duplicate an `Open` (a second channel; seen once in three early smoke runs, before
  the `Mule`).
- A flush puts one tx at a time into the mempool, and at most `max_in_flight` of ours at
  once (default 6, shared with `subbit-claim`): a full mempool (`Rejection::Busy`) holds the
  same tx back and it is submitted again until it gets in. amaru's mempool holds 180,224
  bytes (two blocks), about 11 of our ~16 KB txs; before backpressure, "Mempool is full" was
  a refusal that failed the flush (r5: 48 canary and 100 claim submits).
- Its L2 loop records a `Tally` in the stamp's and gate's own words: `ious` (accepted),
  `committed` and `spent` (the stamp's own view after the latest reply), and a count per
  rejection reason. It also records a
  `StopReason` when it ends. A stalled loop (no event for `agent_stall_timeout_secs`) is
  killed.
- `tidy` uses placeholders: no L2, never opens, adopts any channel it finds.

### L2 behaviour

A `Behaviour` decides only `Wait(d)` or `Spend(level)` from a context (the tally,
the consecutive-failure streak, time since start). The guards every behaviour shares live
in one loop:

| guard          | effect                                                                                                                                                                                                                                                                                                     |
| -------------- | ---------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------- |
| reject backoff | every rejected spend pauses _issuing_ for `reject_backoff_secs`, even when flat out (without it a firehose floods gate with 402s while `Open` clears finality); requests already in flight carry on                                                                                                        |
| failure cap    | `failure_cap` consecutive counted failures stop the loop, counted in completion order; any success resets the streak. Requests already in flight when the cap trips still finish and are tallied                                                                                                           |
| amount cutoff  | stops issuing once what has been served plus the cost of what is in flight reaches the persona's cutoff, so it overshoots by nothing more than a request that was already counted; if an in-flight request is then rejected there is room again, and the loop ends `Cutoff` only when nothing is in flight |
| close signal   | the consumer staging its L1 `Close` stops the loop (`Closing`): no more requests are issued, the requests in flight finish, the final tally is published, even with `Add`s still pending                                                                                                                   |
| stop reasons   | `Inactive` is `Closed`, `NoChannel` after a success is `Completed`, `MutualNotSupported` is `Unsupported`                                                                                                                                                                                                  | (the first one to fire is reported; later in-flight outcomes are tallied but do not change it) |

`NoChannel` before the first success and `InsufficientFunds` are awaited, not counted: an
`Open` or an `Add` is expected to resolve them and may take minutes.

A persona with `pipeline = [lo, hi]` (default `[1, 1]`) draws a window `W` per consumer. `W = 1` is the stamp in by-id mode, one request at a time, exactly as before. `W > 1` builds the stamp in standard mode with `with_max_in_flight(W)` (by-id cannot pipeline), both dialects, and the loop keeps up to `W` requests in flight through the one shared client. Each `Spend` the behaviour decides issues one request, so `paced { every_ms = [0, 0] }` keeps the window full; a `Wait(d)` delays only the next issue. The stamp itself waits internally when its window is full or a top-up IOU is outstanding. A stamp's gate-side `OldIou` under pipelining would be a finding, not something the loop papers over. The first x402 request, the one that learns the terms, is sent alone; the others wait for it.

Presets: `paced { every_ms = [lo, hi] }` (steady when equal, jitter when wider, flat out
at zero) and `bursty { n, spacing_ms, gap_ms }`. Levels are drawn per spend from the
persona's list.

### Personas and spawning

A persona is a distribution over consumers (deposit, dialect, adds, behaviour, levels,
cutoff, pipeline window). `[spawn].mix` weights personas; consumers are dealt from a shuffled deck, so each
block of `sum(weights)` has exactly that ratio. Every draw is seeded from `l2_seed` and the
consumer index, so a config reproduces its population.

The arrival rate starts at `target_live / expected_lifetime_rounds`, which holds the target
on average if the lifetime guess is right (Little's law), and then integrates the error
each round, so a wrong guess slows settling but leaves no bias. Arrivals are spread over
rounds, so consumers do not all finish together. `max_per_round` bounds one round's `Open`
batch; `total` stops spawning on count.

### Add threshold

`add_below` (lovelace, per persona, required) is worked out before a run, not estimated by
the consumer: about four `Sub`s' worth at the persona's spend rate,

    add_below ~ 4 x max(claim_min_single, r x T_sub)

where `r` is the achieved spend rate (lovelace/s, not the nominal pacing: pipelining and
latency change it) and `T_sub` is how often `subbit-claim` lands a `Sub` on one channel.
Four `Sub`s should also cover an `Add`'s latency (up to a round of waiting plus a flush),
or the consumer runs into `insufficient_funds` while its `Add` lands.

Worked example (r5 endurance, 2026-11-27: paced 25-35 ms, pipeline 2, 600 lovelace per
spend, ~450 live on preprod): mean `Sub` 1.24 ADA (86.1 bn subbed over 65.6k `Sub`s + 3.7k
`Settle`s), r ~ 24 spends/s = 14.6k lovelace/s, so T_sub ~ 85 s and `add_below` ~ 5 ADA.
That is ~340 s of spending: one 180 s round plus a p95 flush (155 s). On a quiet chain
T_sub is shorter (claim ticks every 5 s; a batch lands within a block or two), so ~30-40 s.

If `add_below` exceeds the deposit, `Add`s fire as soon as the channel is seen and the
consumer runs hand to mouth; raise the deposit if that is not the point.

`max_rounds` is the last round in which consumers are spawned. After it consumers finish on
their own schedules. `drain_grace_rounds` later, every spend loop is killed and what is
left is tidied.

### Chain step

Every round: refresh, spawn what is due, ask every consumer, stage the requests, flush
once. A step is `Open` or a `Want`. An `Add` is staged by channel identity, so a
concurrent claim `Sub`/`Settle` moving the utxo does not strand it.

A flush returns only when every tx it sent is final (`finality_depth` deep), dead or refused,
so that is when a consumer's `Open` counts as landed. Everything else about a submission is
the console `Ctx`'s one `Lifecycle` (`docs/design/submit-lifecycle.md`): every node answer is
classified once, and whether a tx landed, how deep, or died is read only from what Floe shows
of its inputs and its first output. A tx whose input was spent by something else
(`subbit-claim` on the same channel, say) is `Dead` at once: its steps go back to the queue
and the spent utxos leave the view. Canary second-guesses none of this. Nothing times out: a
tx the mempool still holds is followed however long it takes, and `chain_step_timeout_secs`
is the only backstop.

### Claim wallet

`subbit-claim` pays its own fees and collateral from a derived wallet, funded at start with
`claim_fee_lovelace`. Its change goes to the canary wallet (claim's `change_address`):
everything a batch does not keep, Sub gains and Settle payouts included. The claim wallet
keeps only `FUEL_UTXOS` (4) fuel utxos, each big enough to fuel a batch and be its
collateral (`BuildConfig::fuel_lovelace`, 4 ADA). While it holds fewer, a batch pays it new
ones out of what that batch claims, then stops (`BuildConfig::fuel_utxos`). Each batch in
flight locks the fuel it spends until it lands, so 4 fuel utxos means up to 4 batches in
flight. Nothing accumulates in the claim wallet and nothing is swept mid-run, so
`claim_fee_lovelace` only has to start it off.

How it got here:

- r7: a periodic sweep took the fuel along with the proceeds. Claiming stopped once the
  wallet fell under the 4 ADA minimum collateral.
- r8: proceeds paid out, fuel left in one utxo, so one batch at a time (130
  `Fuel(Uncovered)` ticks).
- r9 and pilot re-run: the change was split into pieces, but each batch's fee wore its piece
  below 4 ADA. The wallet filled with unusable leftovers and was back to one batch at a time.

`run` leaves the fuel in the claim wallet for the next run; the `tidy` subcommand sweeps it
back. The sweep's landing signal is its inputs being spent (`wait_for_spent_with`): it
creates no output at the source wallet, so waiting for the sweep tx to appear there never
returns.

## Reconciliation

At the end of a run canary prints, after the per-dialect summary:

- `L1 steps`: for each step kind, how many were staged, how many landed (their flush
  confirmed), and the difference. `Open` is re-staged every round until it lands, so its
  staged count exceeds the number of consumers.
- `L2 vs gate`: accepted, `committed`, `spent` and each rejection reason as counted by the
  consumers against gate's own `/metrics` (final scrape, `iou_funds_total` and
  `spent_funds_total`), with the difference. `spent` should match exactly. `committed`
  runs ahead by the consumers' last rejected IOU each, which gate never accepted.

**Pipelined personas.** While several requests are in flight the stamp's `spent` is only an upper bound (up to about `(W-1) * cost` above gate's), so a pipelined consumer's tally does not read it. Its `spent` is the sum of the costs of the requests it saw served, a fact it has exactly, so `spent` still reconciles with gate exactly. `committed` is the highest value read from the stamp. One-at-a-time personas keep the stamp's own `spent`, unchanged. The tally also carries `peak_in_flight`, the most requests the stamp had outstanding at once as seen when a request settled (a lower bound on real overlap); the per-consumer end lines and the summary print it, and a pipelined run showing `peak_in_flight=1` means pipelining did not happen. A reply lost to a transport error that gate nonetheless served shows as a `spent` delta, which is a finding.

Expect small differences: requests in flight when a loop is killed, and x402
`challenge` handshakes, which gate counts and the client absorbs.

**Flat-L2 guard.** Every round the orchestrator sums accepted spends over the whole run (live consumers plus finished ones; the round log prints both "by live consumers" and "cumulative"). If that sum has not risen for `l2_flat_rounds` consecutive rounds (default 10, 0 = off) while at least one consumer is spending and not closing, it prints `canary: L2 FLAT ...` each round. A run that ever tripped it prints `canary: FAILED -- L2 FLAT ...` after the summary and exits non-zero. Plain reconciliation cannot see a dead L2, since consumers and gate agree about the rejections.

Every consumer ends with exactly one `spend loop stopped (...)` line, or `spend loop never ran`: a consumer reaped (or drained) before its loop published a stop reason prints `killed: <why>`.

At spawn canary prints the metrics URLs of the index and of `subbit-claim` (`canary: claim metrics at http://127.0.0.1:PORT/metrics`).

### Telemetry and dashboard

During a run canary ticks every `metrics_interval_secs` (`packages/canary/src/telemetry.rs`):
it scrapes gate's, the index's and claim's `/metrics` and claim's `/landed?since_height=`,
samples `/proc` for gate, index, claim and itself (CPU ticks, RSS, threads, fds) and the
host load, and folds in its own landed txs (drained from its console `Ctx` after every
flush). `telemetry/derive.rs` turns that into a snapshot (pure, unit-tested): L1 per-block
numbers over a 15-minute window and the whole run, L2 rates, per-process CPU %. The
dashboard draws those numbers and computes none of its own.

L1 numbers come from our own record of landed txs, not from the chain: every tx the
lifecycle sees in a block is reported with its height and footprint (size, redeemer steps
and memory, fee), and a rollback retracts it. Our txs are nearly all of the blocks we use
on preprod, so our footprint approximates block fill. It is labelled "our share" for that
reason. Block limits are preprod's, as constants in `derive.rs`.

`metrics_log` appends one JSONL line per tick. `ts` and `metrics` (gate's map) are what they
always were; beside them are `index`, `claim`, `proc`, `landed` (new records since the last
line, tagged `who`), `retracted` and `derived` (the snapshot). A failed scrape is recorded as
an error and the tick carries on.

`dashboard_listen = "127.0.0.1:9900"` serves the page at `/`, plus
`/api/snapshots?since=<unix secs>` and `/api/blocks?since_height=<n>`. The page embeds
everything it needs and needs no network beyond canary itself.

## Open items

- Re-measure `canary-results.md`; its numbers predate the error-handling rewrite and this
  one.
- Not yet run live at length: `spawn.target_live` endurance mode, long-horizon
  memory/fd growth.
- The 200-consumer `Close` that never lands after `Open` was put down to amaru's validation
  context lagging. Unverified, and probably wrong: a 10-minute stall seen in a smoke run was a
  tx whose input `subbit-claim` had spent, retried unchanged because the submit loop took
  "still live in our own view" for lag. That path is gone (see the Chain step), so re-run the
  200 before trusting the old explanation.
- A consumer closes once its `Add` budget is spent and its balance is at `add_below`, or as
  soon as its L2 loop stops (cutoff, failure cap). It still holds up to `add_below` when it
  closes: that is refunded at `Settle`, not spent. A persona whose deposit is under
  `add_below` and has no `Add`s closes in the first round its channel is seen.
- The refund interval is a flat guess; a balance-triggered refund was deferred because
  `Chain` has no balance query.
- Reaping drops concluded consumers, so `status` can only recognise channels by index.
- `max_rounds` is the last round in which consumers spawn. With arrival rate `r` per round
  only about `r * max_rounds` consumers ever spawn, so a `total` larger than that is never
  reached (a smoke config with `total = 8`, `max_rounds = 5` spawned 5).

## Smoke result (2026-11-24)

Eight consumers (steady, jitter, bursty; both dialects), 10s rounds, preprod. All channels
opened, spent and concluded, the claim wallet was swept, and `status` showed none left.

After the two stamp fixes below, consumers and gate agreed on accepted spends (918 = 918)
and on `spent` (37,500,000 = 37,500,000). Before them, consumers over-counted `spent` by
6-7M.

- A rejected request's IOU is committed but not spent: the stamp now hands the charge back on
  a failure reply, so the next IOU is `committed + 1`.
- A status-bearing reply resyncs `spent` from the server's IOU (`iou - spendable`), not from
  the stamp's own `committed`, which runs ahead by any IOU the server rejected.

By default the stamp assumes one request in flight; a persona with `pipeline` above 1 uses the stamp's windowed mode (see L2 behaviour). A request that got no reply is not refunded.

### x402 retry

`AnyStamp::spend` retried every failed first x402 attempt, so each rejection after the
handshake cost gate two requests and the consumer counted one. It now retries only the very
first request, which learns the server's terms. A rerun matched gate exactly:
`insufficient_funds` 61 = 61 and `no_channel` 195 = 195.
