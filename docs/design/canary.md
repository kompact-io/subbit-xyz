---
title: "Canary: load and lifecycle harness"
authors: "@waalge"
date: 2026-11-24
---

## Intro

`packages/canary` drives simulated consumers through the full channel lifecycle
(`Open`, `Add`, `Close`, `Settle`/`Elapse`, `End`) against real Cardano preprod via
Floe, and spends against a real `subbit-gate` on the same host. It is a consumer only: it is
given the gate's URL and the index's URL, reads the provider's terms from the gate, and uses
`subbit-console`'s engine for every chain step. The providers run beside it in the
`canary-stack` process-compose stack (`stack/README.md`).

It is both an end-to-end check and the L2 throughput benchmark. Measured numbers live in
[`../canary-results.md`](../canary-results.md) and predate the rewrite described here.

Consumers run on the gate's host, so round trips are unrealistically short, and about a
third of the CPU goes to consumer-side signing. Always run `--release`: debug-mode
signing is 50-60x slower.

## Running

Canary runs as the `canary` process of the `canary-stack` stack, once the index, the gate
and claim are healthy. `stack/README.md` covers starting a scenario, stopping it and tidying.
The subcommands are `run`, `status` (which channels on chain are this run's, by stage) and
`tidy`.

A channel is this run's when its consumer is one of the keys derived from `l2_seed_hex`
(indices below `scan_consumers`, which must cover `spawn.total`) and its provider is the one in
the gate's terms. `run` refuses to start while any channel is this run's. Interrupting a run
leaves its channels open; `tidy` takes them to their end with consumer steps only (`Close`,
then `End` once claim has settled, or `Elapse` once the close period and `elapse_margin_secs`
have passed), so the stack must be up while it runs.

At startup canary fetches the gate's `GET /v1/terms` and refuses to start unless the script
is this build's validator, the network is canary's own `network`, and the asset is lovelace.
The provider, close period and catalog all come from the terms.

### Watching a run in subbit-app

Set `app_store` and the canary mirrors its console store to that file as the run goes:
every consumer's key as it spawns, and the index URL. The app's dev server serves
`packages/app/dev-store.json`, so point it there:

```toml
app_store = "packages/app/dev-store.json"    # relative to where canary runs
app_floe_url = "https://floe.kompact.io"     # HTTP Floe for the browser (default)
```

In the app, go to Settings → Data → "Load test store", then use Channels → Refresh. Consumers
spawned since the last load only appear after you load again. The file holds signing keys in
the clear, so it is for dev only (it is gitignored).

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
  once (`max_in_flight`, canary's own choice): a full mempool (`Rejection::Busy`) holds the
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

## Reconciliation

Canary's output is JSON events (one per line, the message is the event name) and Prometheus
series prefixed `canary_` on its private `/metrics` (`telemetry.listen`). The vocabulary is in
`notes/plan-canary-consumer-only.md`.

- At the end of a run, one `steps` event per step kind: how many were staged and how many
  landed (showed on chain). `Open` is re-staged every round until it lands, so its staged
  count exceeds the number of consumers. `canary_steps_{staged,landed,dropped}_total` carry
  the same counts live.
- The consumers' totals: `canary_spends_total{dialect}` and `canary_rejections_total{kind}`,
  over every consumer spawned. Comparing them with gate's counters is a query over both
  `/metrics`, not canary's job.

**Pipelined personas.** While several requests are in flight the stamp's `spent` is only an upper bound (up to about `(W-1) * cost` above gate's), so a pipelined consumer's tally does not read it. Its `spent` is the sum of the costs of the requests it saw served, a fact it has exactly. `committed` is the highest value read from the stamp. One-at-a-time personas keep the stamp's own `spent`, unchanged. The tally also carries `peak_in_flight`, the most requests the stamp had outstanding at once as seen when a request settled (a lower bound on real overlap); each consumer's `ended` event carries it, and a pipelined run showing `peak_in_flight=1` means pipelining did not happen.

**Flat-L2 guard.** Every round the orchestrator sums accepted spends over the whole run (live consumers plus finished ones; the `round` event carries both, as `spends` and `spends_total`). If that sum has not risen for `l2_flat_rounds` consecutive rounds (default 10, 0 = off) while at least one consumer is spending and not closing, it warns `l2_flat` each round. A run that ever tripped it ends with `stopped` `reason=failed` and exits non-zero. Plain reconciliation cannot see a dead L2, since consumers and gate agree about the rejections.

Every consumer reports exactly one `consumer` event with `transition=ended`. Its `reason` is the loop's stop reason, or `never_ran`, or `killed` for a consumer reaped (or drained) before its loop published one; those two carry `why`.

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
