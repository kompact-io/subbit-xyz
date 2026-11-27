# Backlog

Deferred work, newest first. Each item says what was seen and where to start. None of it blocks a run.

## Step selection: fairness and urgency

`Queue::pick` ranks candidates by a fixed priority per step kind (`will_priority`: Settle, Close,
Elapse, Sub, Add, End, then Opens) and fills a tx by byte budget in that order. Nothing weighs
urgency within a kind or across callers.

Seen in r9 (2026-11-27), at chain capacity: canary's flushes are capped by the mempool (about 10
txs), and claim's large Sub batches (400 to 600 claims) land on the same channels and kill most
of canary's txs in a round (9 of 10 in round 2). Steps are held and rebuilt, so nothing is lost,
but channels can wait several rounds.

Ideas (tweaks, not a redesign):

- An urgent step goes out on its own. A Settle close to its deadline is submitted as a one-step
  tx, so no other step's contention or size can hold it back.
- Urgency within a kind, e.g. Settles by time left, not by input order.
- Fairness across rounds, so a step that has been rebuilt several times is picked first.
- Claim and consumers contend for the same channels. Claim could skip channels with a consumer
  step in flight, or Sub less often per channel.

## One back-off, not two

Two back-offs handle an oversized tx: the queue's local shrink loop (`BuildConfig::shrink_factor`,
on a local size or ExUnits overrun) and `submit`'s halving on an `Oversize` resolution from the
node. The local ExUnits estimate is more optimistic than the node's, so End batches go out at
about 80 and the node halves them to about 38. It works; one smarter back-off would do.

## End batches sized by ExUnits

Ends are bound by ExUnits, not bytes. `Accounting` sizes batches by bytes only, so a full End
batch is refused by the node and then halved (see above).

## Index RSS growth

`lineage-index` RSS grew over the r5 endurance run. Not looked into yet.

## Claim log noise

Claim logs a WARN when rebroadcasting its own batch fails with `MissingInput`, which usually
means the batch has already landed (the next tick confirms it). It should check before warning.

## Pin that a Sub never becomes a Settle

Safe today: claim stages Sub/Settle by input and builds a fresh queue each tick, the queue never
rewrites a `Want`, and `Variables::sub` only accepts an Opened channel. A test would lock it in:
a Sub staged by keytag whose channel becomes Closed is evicted, and no Will is built. It needs a
signed IOU fixture.
