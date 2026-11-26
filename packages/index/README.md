# Index

```sample
| Floe | <--> | index (in-memory cache) | <-- pull -- | subbit-gate, console |
```

The index is an **in-memory cache over Floe**, for subbit applications.
It reconstructs Channel **lineage** from Floe's TxOs and serves it.
Consumers (the gate, the console) pull what changed since blocks they already know.
From this the gate chooses a Backing for each Channel and records the _safe to settle_ Utxos.

Nothing is persisted. On restart the cache is rebuilt from Floe, and returns 503 until the first build completes.
Floe's own error semantics are followed: 410 means "too old / unknown", 503 means "not ready".

## Design assumptions

- The data source (Floe) sees all relevant txs and fully resolves them.
  Thus from a tx we can establish the "continuing" output from input-output ordering.
- Floe retains some depth behind its tip, more than is considered unrollbackable.
- The index polls at a cadence much higher than the close period.

## Design considerations

There are two ways the index can be wrong about a Backing:

- Reporting it exists when it doesn't.
  Very bad: the Provider is exposed to losing funds.
- Reporting it doesn't exist when it does.
  Bad: the Consumer does not receive service, but no funds are at risk.

So on failure the index reports nothing (503, or a stale tip) rather than a guess,
and the gate stops serving when pulls fail or the tip goes stale.

## Scope: well-formedness only

The index serves **every well-formed channel output** at the validator.
It does not filter on provider, asset, close period or stage: that is the consumer's job.

A TxO is well-formed if:

- its payment credential is the validator;
- its inline datum decodes and `own_hash` is the validator;
- its value is lovelace plus exactly the channel's asset when it is native, and nothing else.

A malformed output is dropped. Its parent line ends with a spend that has no continuation.

## Lineage

A line is a sequence of TxOs, one per tx step:

```sample
txo -> txo -> txo
```

Channels are partitioned by `(constants, stake_key)`; mimics are told apart by the transitive `spent_by` relation, then ordering.
Every change is an item carrying the block it happened in, so a client can roll back by itself.
A spend with no continuation appends an end-marker item at the spending tx's block:
`Stagish::Terminated` from `Opened` (an anomaly, needs a human), `Stagish::Ended` from `Closed`/`Settled` (a legitimate end).

A channel with no lines, or an empty line, is treated as `Terminated`.
Lines are trimmed, when served, to the items within `retained_depth` plus the newest older one.
Storage is bounded separately: the server periodically forgets what Floe has pruned (items spent before Floe's cutoff are dropped, older creation points zeroed), so it never holds more than a fresh rebuild from Floe would.

## API: `POST /query/search-channels`

Request and response are JSON or CBOR, chosen by `Content-Type` and `Accept`
(`application/json`, `application/cbor`). Use `subbit-index-client` rather than speaking it by hand.

Request:

- `points`: the client's recent cursors, newest first. Empty means from origin.
- `max_items`: soft page size, clamped by the server's `max_page_size`.

Response:

- `intersect`: the point the index resumed from (`null`: from origin).
- `items`: each changed channel's full current lines, trimmed.
- `point`: the last block included. The client records it as its newest cursor.
- `more`: more pages remain; ask again with the updated points.
- `ledger_tip`: the index's tip when the response was built.
- `retained_depth`: how many blocks behind the tip the index can resume from.

Status codes:

- **410 Gone**: no sent point is canonical and retained. The client drops its view and syncs from origin.
- **503**: not ready (first build not finished).

The index picks `intersect` like chain-sync: the newest sent point that is known and canonical (the normal delta);
otherwise the newest known, canonical point within `retained_depth` (the client was rolled back and truncates its view to it);
otherwise 410.

Channels ascend by **change point**, the block of the channel's newest item.
Paging is by block: once `max_items` is reached the page finishes the current block and stops, so a page can overshoot by one block's contents.
A full sync is the same stream from origin.

## Configuration

TOML, loaded with `--config`.

| key                      | meaning                                                                                                                    |
| ------------------------ | -------------------------------------------------------------------------------------------------------------------------- |
| `cardano.endpoint`       | Floe's address (grpc: host:port or URL; http: host:port)                                                                   |
| `cardano.scheme`         | `grpc` (default), `http-json` or `http-cbor`                                                                               |
| `cardano.validator_hash` | payment-credential hash of the subbit validator (required)                                                                 |
| `cardano.min_ada_buffer` | lovelace held back from a lovelace channel's amount                                                                        |
| `listen`                 | address `POST /query/search-channels` is served on                                                                         |
| `poll_interval_secs`     | Floe poll cadence                                                                                                          |
| `retained_depth`         | blocks behind the tip the index can resume clients from (default 2160). At least every consumer's `finality_depth`         |
| `reorg_margin`           | blocks re-read each tick, so shallow rollbacks need no rebuild (default 10)                                                |
| `max_page_size`          | upper clamp on channels per page (default 1000)                                                                            |
| `floe_k`                 | Floe's prune depth, its `--k` (default 32400); a stand-in until Floe reports its cutoff. Never less than Floe's actual `k` |
| `prune_interval_secs`    | seconds between storage prunes (default 600)                                                                               |
| `telemetry.listen`       | optional `/health/*` and `/metrics` listener, kept separate from `listen`                                                  |

## Downstream

Gate: chooses an open line (not closed, ended or terminated) with an item at `finality_depth`, and the greatest redeemable funds, as the Backing.
If there is none, the Backing is `None`.
All Closed tips still unspent are recorded as `safe_to_settle`; their lines are excluded as Backing.
