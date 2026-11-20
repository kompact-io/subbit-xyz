---
title: "Canary: Consumer-owned Open and delayed start"
authors: "@waalge"
date: 2026-11-17
---

## Intro

Canary's orchestrator currently owns the channel lifecycle's two ends. Consumers
decide `Add`/`Close`/`Elapse`/`End` through the `Can`/`Want` pipeline, but
`Open` lives outside it:

- `open_pending` opens every seat's first channel in one batch at startup.
- `recycle_terminal_seats` / `recycle_seat` detect a seat with no live channel,
  rebuild its identity and `Consumer`, and call `chain.open`, which flushes
  immediately.
- `pending_recycle`, `cycles` and `behaviors` exist only to support that side
  channel.

Consequences:

- Every seat opens together at t=0, so churn is lockstep (see
  `canary-perpetual-run.md`).
- A round can submit twice: once from the recycle's own flush, once from the
  round's flush.
- The orchestrator has to know which seats are "between channels", a state the
  `Can`/`Want` pipeline can't express, because it only ever iterates existing
  channels.

This proposal makes `Open` a consumer's own request, issued from the same loop
and the same drain as every other step, and replaces recycling with consumers
that start in a later round.

## Consumers own their Open

### A request instead of a want

`Consumer::run` returns a `Request`, not a `Want`:

```rust
enum Request {
    Open(OpenSpec),   // new: the consumer's own first channel
    Want(Want),       // today's Add/Sub/Close/Settle/Elapse/End
}
```

`OpenSpec` carries what `Orchestrator::constants_for` and `Seat::deposit` supply
today (tag, asset, `iou_key`, consumer hash, deposit). The consumer already holds
the identity and deposit; the provider hash and close period are run-wide and
come in through its `Settings`.

`Request` is canary-local. `subbit_tx::step::Can`/`Want` are CBOR-encoded and
matched in `claim`, `gate`, `console` and `Channel::try_will`. An Open has no
channel to run `try_will` against, so adding `Want::Open` there would only
create dummy arms. The consumer decides, the orchestrator stages.

### A view instead of a `can`

A consumer without a channel has no `can`. `run` takes what the chain currently
shows for this consumer:

```rust
enum View<'a> {
    NoChannel,
    Channel(&'a [Can]),
}
```

The orchestrator builds this by looking each consumer up in the dashboard
(`channels_for_consumer`), instead of building a `live` list from the
dashboard and finding the consumer for each entry. The loop's outer iteration
moves from channels to consumers.

### Consumer states

The consumer owns a small state machine. Today `L1` is pure; it gains one enum:

| State                    | Meaning                                                     | Request                          |
| ------------------------ | ----------------------------------------------------------- | -------------------------------- |
| `Pending { start: u64 }` | Hasn't begun.                                               | none before `start`; then `Open` |
| `Opening`                | Open requested, not yet seen on chain.                      | `Open`, re-requested each round  |
| `Live`                   | Channel seen on chain.                                      | `Want`s, as today                |
| `Done`                   | Channel concluded (`End` landed / no channel after `Live`). | none                             |

Transitions are driven by `run(round, view, now)`:

- `Pending -> Opening`: `round >= start` and `view` is `NoChannel`. Emits
  `Open`.
- `Opening -> Live`: `view` is `Channel`.
- `Live -> Done`: `view` is `NoChannel`. A seat in `Live` only loses its channel
  by concluding it.

No other component decides whether a seat is mid-open. `pending_recycle` goes
away.

## Delayed start

### Start round

Each consumer is built with `start: u64`, the first round it may request its
Open. Round 0 is the common case and gives today's bounded-experiment behaviour
unchanged. A later round gives staggered starts with no extra mechanism.

Nothing about "the consumer starts its first round" is special-cased in the
orchestrator: the first round at or after `start` in which `run` returns
`Request::Open` _is_ that consumer's first round.

### Agent start

The consumer's `Agent` (L2) is currently spawned in `Consumer::init`. A consumer
that starts at round 400 shouldn't have a live agent hitting the gate for 400
rounds before it has a channel. This is the 402-flood the `reject_backoff` note
in `paced.rs` already describes.

`Consumer::init` stays as the place the identity and `AgentConfig` are built, but
the agent task is spawned on `Opening -> Live`. `kill_agent` on a consumer that
never spawned one is a no-op, same as for a `tidy` placeholder.

L1 and L2 stay structurally independent: the consumer only triggers the spawn
from its own L1 state, as it already does for `kill_agent`.

### Replacing recycling

There is no recycle. A seat's channel concludes and the consumer is `Done`. Churn
comes from consumers that begin later:

- **Bounded run.** The roster is planned up front with a `start` per consumer
  (`plan_roster` already produces the per-seat plan). A staggered run is a
  roster whose `start`s are spread.
- **Endurance run.** The orchestrator holds a spawner. When the number of
  non-`Done` consumers falls below `spawn_threshold`, it builds new consumers
  with `start = current_round + delay`, where `delay` is uniform over
  `start_window_rounds`. See Config surface.

Identity is derived from `(l2_seed, index)` with a monotonically increasing
index, which replaces `consumer_seed(.., i, cycle)`. Each consumer is a fresh
identity, so the fresh-seed-per-cycle requirement holds without a `cycles`
vector. `Done` consumers are reaped from `self.consumers` so an unbounded run
doesn't grow without bound.

## Loop order

Round order after the change:

1. Slow poll (skipped when `Tidying`).
2. `chain.refresh()`.
3. Spawner: if below `spawn_threshold`, append new consumers (endurance only).
4. Build `dashboard`. For each consumer: `view = lookup(dashboard)`, then
   `consumer.run(round, view, now)`.
5. Stage:
   - `Request::Want` goes to `chain.want` / `want_by_id`, as today.
   - `Request::Open` goes to a new stage-only `chain.stage_open(spec)`. The
     existing `chain.open` becomes `stage_open` plus `flush` and is kept only
     for callers that want that.
6. Admin settles are staged here too (unchanged).
7. One `chain.flush()` if anything is staged.
8. `consumer.next()` for every consumer.
9. Reap `Done` consumers.

Compared to today, step 3 and the Open staging move _into_ the main drain, and
`recycle_terminal_seats` (which ran between steps 2 and 4 and flushed on its
own) is deleted. `open_pending` is deleted: round 0 is just a round where every
`start == 0` consumer returns `Open`. `Queue::pick` already ranks every Open
below every Will and caps the batch by byte budget, so a round that mixes
Opens with `Close`/`End`/`Add` is already handled.

The stop condition changes from "nothing live and not recycling" to "every
consumer is `Done`, or `Pending` and the run is `Tidying`".

## Failure and retry

`Opening` persists until `view` shows a channel, and emits `Open` every round.
Staging is keyed by channel identity, so re-requesting replaces the queued Open
rather than duplicating it. A dropped or failed Open is therefore retried with no
reporting back from the orchestrator, and it holds no per-seat retry state.
A flush that fails in a round that staged an Open is logged and continues; a
round with only Wants still treats it as fatal.

## Tidying

On `Round::Tidying`:

- `Pending` consumers never start. Their `run` returns nothing and they count as
  `Done` for the stop condition.
- `Opening` consumers are left to land, then closed through the normal exit
  path. Dropping a half-submitted Open here would orphan a deposit.
- `Live` consumers exit as today.

## Removed

- `Orchestrator::open_pending`, `recycle_terminal_seats`, `recycle_seat`.
- `pending_recycle`, `cycles`, and the `behaviors` vector that existed only so
  recycling could rebuild a `Consumer` under the same persona. (A consumer built
  later takes its persona from the roster/spawner at construction.)
- `identity::consumer_seed`'s `cycle` argument.
- The separate flush inside recycling.

## Resuming

`check` (the `--resume` path) already finds an existing channel for a seat. Such a
consumer is constructed in `Live`, skipping `Pending` and `Opening`. A consumer
with no existing channel is constructed `Pending { start: 0 }`.

## Config surface

- `start_window_rounds`: each consumer starts uniformly in `[round, round + window)`
  of when it is built. 0 (default) starts everyone in the first round.
- `spawn_threshold`: keep this many consumers not yet `Done`. 0 (default) never
  spawns. Spawned consumers use the same window. Only a uniform window is
  implemented, not a pluggable `spawn_distribution`.

## Tests

- `L1`: `Pending` emits nothing before `start`; emits `Open` exactly once at
  `start`; `Opening` re-requests until a channel appears; `Live` behaves as the
  existing `want` tests, with the `Add` schedule counted from landing.
- Orchestrator (fake chain): two consumers with `start` 0 and 3 open in
  different rounds; a round mixing an `Open` with another consumer's `Close`
  produces a single flush.
- Tidy: `Pending` consumers never open; `Opening` ones land and close.

## Migration

1. Add `stage_open` to `Chain`; make `open` call it.
2. Introduce `View`, `Request` and the consumer state enum in `consumer`,
   defaulting `start` to 0. Keep `open_pending` temporarily; move `L1` tests
   across.
3. Switch the round loop to iterate consumers and stage `Request::Open`. Delete
   `open_pending`.
4. Move agent spawn to `Opening -> Live`.
5. Delete recycling and its fields; add reaping.
6. Add `start` to the roster plan, then the spawner and its two config fields.

Steps 1-5 are behaviour-preserving for bounded runs; step 6 is the first
user-visible change.

## Open questions

- **Open spec ownership.** `constants_for` reads orchestrator-level
  `provider_identity`/`close_period`. Pass these into `Consumer::init` through
  `Settings`, or have `run` take a small run-wide context? The first keeps `run`
  pure.
- **`Opening` timeout.** If an Open sits in the queue without ever being
  picked, should the consumer give up and re-request? The orchestrator already
  bounds the whole loop with `max_loop_time`; a per-consumer bound is probably
  not needed yet.
- **Reaping and the dashboard.** A `Done` consumer's concluded channel is gone
  from the dashboard, but `status.rs` scans consumers by index (see the note
  about "a mid-endurance-run recycled seat's later cycles"). Reaping changes what
  that scan sees and needs a look.
- **Unverified.** I haven't confirmed that `Queue::pick` packs an `Open` and a
  `Will` for different channels into the _same_ transaction, rather than as
  separate sub-txs in one drain. The proposal holds either way (one submit pass
  per round), but "one tx" wording should be checked against `queue.rs` before
  it goes in any results write-up.
