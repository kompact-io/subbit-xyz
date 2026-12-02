---
title: "Index"
authors: "@waalge"
---

## Intro

```sample
| Floe | <--> | index (in-memory cache) | <-- pull -- | subbit-gate, console |
```

`subbit-index` is an in-memory cache over Floe. It reconstructs channel **lineage** from Floe's
txos and serves it; clients (the gate, the console) pull what changed since blocks they already
know. The gate picks each channel's backing from it (see [gate](./gate.md#backing)).

Nothing is persisted: on restart the cache is rebuilt from Floe (seconds, with 1000-row search
pages), returning 503 until the first build completes. Floe's error semantics are followed:
410 means too old or unknown, 503 means not ready.

## Assumptions

- Floe sees all relevant txs and fully resolves them, so a tx's continuing output follows from
  input-output ordering.
- Floe retains more depth behind its tip than can roll back.
- The index polls much more often than any close period.

## Failure stance

The index can be wrong about a backing in two ways:

- reporting one that doesn't exist: the provider can lose funds;
- missing one that does: the consumer goes unserved, no funds at risk.

So on failure the index reports nothing (503, or a stale tip) rather than a guess, and the gate
stops serving when pulls fail or the tip goes stale.

## Scope: well-formedness only

The index serves every well-formed channel output at the validator. It does not filter on
provider, asset, close period or stage: that is the client's job. A txo is well-formed if:

- its payment credential is the validator;
- its inline datum decodes and `own_hash` is the validator;
- its value is lovelace plus exactly the channel's asset when native, and nothing else.

A malformed output is dropped; its parent line ends with a spend that has no continuation.

## Lineage

A line is a sequence of txos, one per tx step. Channels are partitioned by
`(constants, stake_key)`; mimics are told apart by the transitive `spent_by` relation, then
ordering. Every change is an item carrying its block, so a client can roll back by itself. A
spend with no continuation appends an end-marker at the spending tx's block:
`Stagish::Terminated` from `Opened` (an anomaly, needs a human), `Stagish::Ended` from
`Closed`/`Settled`. A channel with no lines, or an empty line, is `Terminated`.

Each tick reads Floe's `search_since` delta from a checkpoint `reorg_margin` blocks behind the
tip, so shallow rollbacks need no rebuild, and a `ReadTx` per newly spent channel to learn the
spending block (Floe rows carry `spent_by` but not its block). A 409/410 or an inconsistency
triggers a full rebuild.

Lines are trimmed when served to the items within `retained_depth` plus the newest older one.
Storage is pruned separately to what Floe still holds (items spent before Floe's cutoff are
dropped, older creation points zeroed), so the index never holds more than a fresh rebuild.

## API: `POST /query/search-channels`

JSON or CBOR, by `Content-Type` and `Accept`. Use `subbit-index-client`.

Request:

- `points`: the client's recent cursors, newest first. Empty means from origin.
- `max_items`: soft page size, clamped by `max_page_size`.

Response:

- `intersect`: the point the index resumed from (`null`: origin).
- `items`: each changed channel's full current lines, trimmed.
- `point`: the last block included; the client's newest cursor.
- `more`: more pages remain; ask again with the updated points.
- `ledger_tip`, `retained_depth`.

`intersect` is chosen like chain-sync: the newest sent point that is known and canonical (the
normal delta); else the newest known canonical point within `retained_depth` (the client
truncates its view to it); else **410**, and the client syncs from origin. **503**: not ready.

Channels ascend by change point (the block of their newest item). Paging is by block: once
`max_items` is reached the page finishes the current block, so it can overshoot by one block.

## Configuration

TOML via `--config` (`subbit-config` layering).

| key                      | meaning                                                                                                |
| ------------------------ | ------------------------------------------------------------------------------------------------------ |
| `cardano.endpoint`       | Floe's address (grpc: host:port or URL; http: host:port)                                               |
| `cardano.scheme`         | `grpc` (default), `http-json` or `http-cbor`                                                           |
| `cardano.validator_hash` | payment-credential hash of the validator (required)                                                    |
| `cardano.min_ada_buffer` | lovelace held back from a lovelace channel's amount                                                    |
| `listen`                 | address of `POST /query/search-channels`                                                               |
| `poll_interval_secs`     | Floe poll cadence                                                                                      |
| `retained_depth`         | blocks behind the tip clients can resume from (default 2160); at least every client's `finality_depth` |
| `reorg_margin`           | blocks re-read each tick (default 10)                                                                  |
| `max_page_size`          | upper clamp on channels per page (default 1000)                                                        |
| `floe_k`                 | Floe's prune depth, its `--k` (default 32400); never less than Floe's actual `k`                       |
| `prune_interval_secs`    | seconds between storage prunes (default 600)                                                           |
| `telemetry.listen`       | optional `/health/*` and `/metrics` listener                                                           |
