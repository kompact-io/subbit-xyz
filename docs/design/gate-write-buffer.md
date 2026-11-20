---
title: "Gate write buffer"
authors: "@waalge"
date: 2026-11-14
---

## Intro

Gate persists channel state in a `redb` table. A write-behind buffer
(`packages/gate/src/buffer.rs`) sits in front of it so that many requests
against one channel in a flush window cost one disk write, not one each.

A `Channel` is a running total, so only the latest state per key is worth
writing. The buffer keeps that latest state per `Keytag` and `Db` drains it
in one transaction per flush.

## State

```mermaid
flowchart LR
    subgraph buffer["Buffer"]
        map["map
        live generation
        RwLock&lt;DashMap&gt;"]
        draining["draining
        detached generation
        Option&lt;DashMap&gt;"]
        flush["flush
        Mutex, held by Drained"]
        pending["pending
        AtomicU64"]
    end
    redb[("redb table")]

    map -- "take()" --> draining
    draining -- "write + Drained::commit()" --> redb
```

Reads resolve in the order `map`, then `draining`, then `redb`. `draining`
exists because a generation is on its way to disk for real time; without it
a key written only in that generation would be invisible everywhere until the
commit landed.

## Write path

Every `Db` write (`upsert`, `update`, `update_exposed`) goes through
`Buffer::merge`.

```mermaid
flowchart TD
    start(["request for key K"]) --> rlock["acquire map read lock"]
    rlock --> shard["lock K's DashMap shard (entry)"]
    shard --> inmap{"K in map?"}
    inmap -- yes --> base["baseline = map[K]"]
    inmap -- no --> indrain{"K in draining?"}
    indrain -- yes --> base
    indrain -- no --> redb["baseline = redb[K]
    (read inside the shard lock)"]
    redb --> base
    base --> f["f(baseline) -> (new state, amount)"]
    f --> insert["map[K] = new state"]
    insert --> unlock["release shard, release read lock"]
    unlock --> acc["pending += amount"]
    acc --> trig{"should_flush?
    pending > max_pending
    or interval elapsed"}
    trig -- yes --> flushp["flush (see below)"]
    trig -- no --> done(["done"])
    flushp --> done
```

The `redb` read happens while K's shard is still locked. Two concurrent
requests for the same channel therefore serialise on the baseline read and
cannot both start from the same stale value.

The map read lock is held across the whole read-modify-insert. Its only job is
to stop `take` from swapping the generation out mid-insert.

## Flush path

```mermaid
flowchart TD
    start(["Db::flush_with"]) --> mutex["lock flush mutex
    (blocks while a Drained is alive)"]
    mutex --> wlock["acquire map write lock
    (waits for in-flight merges)"]
    wlock --> swap["gen = map; map = empty"]
    swap --> prev{"draining holds an
    uncommitted predecessor?"}
    prev -- yes --> carry["copy its entries into gen
    where gen lacks the key"]
    prev -- no --> park
    carry --> park["draining = gen"]
    park --> unlock["release write lock"]
    unlock --> swapp["pending -> 0, remember taken amount"]
    swapp --> drained["return Drained guard"]
    drained --> write["write every entry of gen
    in one redb transaction"]
    write --> ok{"commit ok?"}
    ok -- yes --> commit["Drained::commit:
    draining = None"]
    ok -- no --> drop["Drained dropped:
    draining kept,
    pending += taken amount"]
    commit --> release(["flush mutex released"])
    drop --> release
```

`draining` is set before the write lock is released. A `merge` that saw the
new empty map but no `draining` would fall through to `redb`, which does not
have the generation yet.

A key present in both the predecessor and the new generation keeps the newer
value. Every live `merge` already used `draining` as its baseline, so the new
generation's copy is at least as fresh.

## Failure and retry

```mermaid
sequenceDiagram
    participant R as requests
    participant B as Buffer
    participant D as redb

    R->>B: merge K=50
    B->>B: take: map -> gen1, draining = gen1
    B--xD: write gen1 (fails)
    Note over B: Drained dropped. draining = gen1, pending restored
    R->>B: merge K2=10 (baseline for K would come from draining)
    B->>B: take: gen2 = {K2}, carry K=50 from gen1, draining = gen2
    B->>D: write gen2 = {K=50, K2=10}
    D-->>B: ok
    B->>B: Drained::commit: draining = None
```

A failed write is retried by the next flush. The one flush at a time rule,
enforced by the mutex inside `Drained`, is what makes `commit` safe: it can
only ever clear the generation it holds.

## Durability

Threshold and interval flushes commit at `Durability::None`. They bound how
stale the buffer may get, not whether data survives a crash. Durability comes
from `Db`'s checkpoint logic, which forces an `Immediate` commit when
cumulative exposure crosses `max_cumulative_exposure` or when an external
timer calls `checkpoint()`.

The only loss the buffer accepts is unflushed data on process exit.
