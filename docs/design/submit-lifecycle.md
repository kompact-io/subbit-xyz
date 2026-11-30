# Submit lifecycle

One owner for every tx we build, from staged want to final. Replaces the queue → console
`drain`/`submit_pass`/`settle` → `Mule` pipeline (see `notes/handoff-submit-lifecycle.md` for
why: two ledgers of "in flight" kept in step only by the caller replaying every resolution).

## Pieces

| piece                                                                                     | crate                        | io                           |
| ----------------------------------------------------------------------------------------- | ---------------------------- | ---------------------------- |
| `Queue`: staged wants and opens, pick, build                                              | `subbit-tx` (`queue.rs`)     | none                         |
| `Lifecycle`: owns the `Queue`, `next_in_line`, every sent tx and its state                | `subbit-tx` (`lifecycle.rs`) | none: the caller passes `at` |
| `Rejection` (what a submit answer means), `sight` (what the chain shows about some utxos) | `subbit-floe`                | `sight` reads Floe           |
| `drive`: the one loop around a `Lifecycle`                                                | `subbit-wallet` (`drive.rs`) | wallet, Floe, clock          |

The `Mule` stays only for one-off plain txs (payments, sweeps, reference scripts).

## States

```
 staged ──build──▶ NextInLine ──accepted──▶ Mempool ──seen in block──▶ Block{height} ──depth──▶ Final
   ▲                 │  │  ▲                  │  ▲                      │
   │   conflict /    │  │  └ busy, not yet    │  └──── rolled back ─────┘
   └── fresher IOU ──┘  │    valid: wait      │
   ▲                    │                     ├─ inputs spent elsewhere ─▶ Dead (rollback, forget)
   └──── oversize ──────┘ (shrink)            └─ refused on recheck ─────▶ Orphan ─▶ (blocks pass,
                                                                               not landed) rollback
   refused: wants dropped and reported
```

- **Staged.** Wants and opens in the `Queue`. A want for a channel whose utxo a sent tx spends
  is not pickable (never build on in-flight inputs, never chain on unconfirmed outputs).
- **NextInLine.** At most one: built, maybe signed, not yet accepted. Built only when fewer than
  `max_in_flight` of our txs are in the mempool. Kept as is until it is accepted, except:
  - a conflicting input: a channel input that left the view, or a fuel input the wallet no
    longer holds;
  - a fresher want for one of its channels (decision 1): a staged want for a channel it steps
    that differs from the one it carries. An identical want is a duplicate and is dropped.

  Either scraps it: its batch goes back to staged (a staged want beats the rolled-back one), and
  the next build picks afresh. Nothing touching its inputs or channels: no rebuild.

  Answers to its submit: `Accepted`/`AlreadyKnown` → Mempool. `Busy`, `Unavailable` → wait
  `retry` and submit the same tx again. `NotYetValid{wait}` → wait that. `MissingInput` → watch
  its inputs: spent by anyone, or absent twice, scraps it (and the spent utxos leave the view);
  live, submit again. `Oversize` → back to staged, the size limit shrinks (below). `Refused` →
  its wants are dropped and reported: the same picks would be refused again.

- **Mempool.** Every `recheck`, the tx is submitted again: Floe has no mempool query (decision 3),
  so the node's answer is the only evidence of presence. `AlreadyKnown`: still there.
  `Accepted`: it had been dropped and is back. `Refused`/`Oversize`: not in the mempool and
  cannot get back in, so it lands only if it is already in a block Floe has not shown yet: it
  becomes an **Orphan**, rolled back once Floe's tip is two blocks past where it was at the
  refusal with the tx still not seen. No timeout otherwise: a tx the mempool holds is waited on.
- **Block{height}.** Seen on chain: its output `#0` exists (every tx we build has a change
  output, last; `#0` is the first output whatever it is). Floe gives the block of that output
  and its ledger tip in the same `ReadUtxos` answer, so depth is `tip − height` (decision 2;
  the gate's convention). Back to Mempool if `#0` disappears (a rollback).
- **Final** at `depth ≥ finality_depth`: the batch is done (`Queue::finalize`), the spent channel
  utxos leave the view, the tx is forgotten.
- **Dead.** An input is spent by another tx, or absent from Floe on two observations in a row.
  The batch goes back to staged; spent utxos leave the view (`Queue::forget_spent`: a by-input
  want goes with its utxo, a by-id want waits for the channel's successor).

## Size

One limit, owned by the `Lifecycle`, passed to `pick` and `build`. It starts at
`BuildConfig::max_tx_size`. A node `Oversize` shrinks it by the ratio the node reported
(`back_off`); the build's own local check shrinks a pick by the same rule. Once a tx is
accepted the limit goes back to the configured one. A limit that cannot shrink further drops
the batch as refused.

## Observing

`Lifecycle::watch()` names the utxos to read: every sent tx's inputs and collateral and its
output `#0`, plus `next_in_line`'s inputs while a `MissingInput` is being checked. The driver
reads them with one `ReadUtxos` (chunked) and hands back a `Sighting { tip, utxos }`.

## The driver

```
loop:
  fuel ← wallet utxos               lifecycle.set_fuel(fuel)   (may scrap next_in_line)
  if room and next due:             build (or keep) next_in_line, sign once, submit, answer
  for each mempool tx due:          submit again, answer
  if observing is due:              sight(watch) → observed
  stop when the caller's `Until` holds, else sleep until the next due time
```

`Until::Idle`: nothing sent and nothing buildable (console, CLI, wasm, canary flush).
`Until::Deadline(at)`: a long-lived caller (claim) drives between its ticks; the lifecycle
outlives every call.

## Config

`max_in_flight` (default 6, below the ~11 full-size txs amaru holds; one default for every
caller, a config option on each), `finality_depth` (default 1), `recheck` (20 s), `retry`
(5 s), `poll` (observe cadence, 5 s).

## Known gaps

- A `NextInLine` with a validity interval (a `Close`) held back by a full mempool for long can
  outlive its interval; the node then refuses it and its wants are dropped and reported.
- Fairness beyond priority order (urgent Settle first) and chaining on unconfirmed outputs are
  out of scope.
