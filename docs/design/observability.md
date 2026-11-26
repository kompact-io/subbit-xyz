---
title: "Observability: tracing, health, metrics"
authors: "@waalge"
date: 2026-11-14
---

## Intro

Three services run unattended: `subbit-gate` (hot path, HTTP), `subbit-index`
and `subbit-claim` (pollers against Floe and gate). Today each has ad hoc
`tracing` events and no health or metrics surface. This doc assesses the
current state, sets conventions, and proposes a concrete implementation.

Constraints, in order:

1. Nothing on gate's request path may add a lock or a syscall.
2. Health is public and cheap. Metrics are private and only served when
   configured.
3. Prefer `#[instrument]` spans over hand-placed events, but not where a
   span would be created and discarded thousands of times a second for
   nothing.

Status: implemented 2026-11-14. The sections below are the design; the
"As built" section at the end records where the implementation differs.

## Current state

### Gate

| Site                                               | Level                | Per request? | Note                                                                                |
| -------------------------------------------------- | -------------------- | ------------ | ----------------------------------------------------------------------------------- |
| `Ctx::handle_spend` / `handle_refund` "request in" | info                 | yes          | formatted + written to stderr under the default `info` filter                       |
| `Ctx::log_response` "response given"               | info / warn          | yes          | second write per request                                                            |
| `Ctx::dialect_error`                               | warn                 | on error     | fires for client faults (`OldIou`, `InvalidAuth`) and server faults (`Other`) alike |
| `spend_wire` decode / no-dialect                   | debug                | on error     | fine                                                                                |
| `Ctx::apply_output` backing transitions            | debug                | per batch    | does an extra `db.get` per decision even when debug is off                          |
| `app.rs` admin handlers                            | `#[instrument(err)]` | per batch    | the right shape                                                                     |
| `handle_ious` / `handle_channels`                  | none                 | on error     | db/encode errors are swallowed into a bare 500                                      |
| `From<db::Error> for Error`                        | none                 | on error     | the redb error text is lost at the conversion to `Other`                            |

Two problems. First, cost: under the default filter every request pays two
`info!` events. Each one formats fields and takes the stderr lock. At the
throughput `benches/firehose.rs` drives, that is microseconds per request
on a path measured in tens of microseconds. Second, signal: `warn` cannot
distinguish a misbehaving client from a failing disk, and the one error
that matters (redb) is the one whose text never reaches the log.

Note also that `Db::note_exposed_write` already takes a `Mutex` on every
exposed write. Any metrics added to that path are cheaper than what is
there now, and that mutex should become atomics in the same change.

### Index and claim

Both are tick loops with `info!` on progress and `warn!` on every fallible
step. That is the right shape for a poller: the ad hoc events are the
state machine's edges. Problems are smaller:

- Nothing ties the lines of one tick together.
- "nothing to claim this tick" at `info` every 30 s is noise.
- `error = %e` and `error = ?e` are mixed.
- A tick that fails every time looks identical, from outside, to a tick
  that has nothing to do. No health signal exists.

### Subscriber setup

Five binaries (gate, claim, lineage, naive, mock) each hand-roll the same
`tracing_subscriber::fmt().with_env_filter(...)`. Gate's default filter is
`info`, canary's is `warn`.

## Tracing conventions

### Levels mean who is at fault

| Level | Meaning                                    | Examples                                                        |
| ----- | ------------------------------------------ | --------------------------------------------------------------- |
| error | this process is broken or losing data      | redb commit failed, checkpoint failed, listener bind failed     |
| warn  | a dependency misbehaved, we will retry     | Floe unreachable, gate returned 5xx to index, claim tx rejected |
| info  | lifecycle and batch progress, bounded rate | startup, config summary, index batch applied, claim submitted   |
| debug | per request / per item detail              | one spend's outcome, one channel's backing transition           |
| trace | internals                                  | buffer flush, carry-forward                                     |

A client sending an old IOU is not a warning. It is a `debug` event and a
counter increment. This is the single largest change to current practice.

### Spans at boundaries, events inside

`#[instrument]` goes on the unit of work a human would want to filter on:
one request, one admin batch, one poller tick. Events inside it carry
only what the span does not already know.

Gate hot path, concretely:

```rust
#[tracing::instrument(level = "debug", skip_all, fields(method = "spend", url, dialect, status, err))]
pub fn handle_spend(&self, headers: &HeaderMap, url: &str) -> Wire {
    let outcome = self.spend_outcome(headers, url);
    outcome.record(&tracing::Span::current()); // dialect, status, err
    self.metrics.record(Verb::Spend, &outcome);
    outcome.into_wire()
}
```

`level = "debug"` is the point. With the default `info` filter the span's
callsite is marked uninterested once, and each later call costs one
relaxed atomic load. No span is allocated, no field is formatted. Turn on
`RUST_LOG=subbit_gate::ctx=debug` and every request gets one structured
line with method, url, dialect, status and error kind. The two `info!`
calls and `log_response` go away.

`spend_wire` returns an `Outcome` instead of a bare `Wire`, so the same
classification feeds the span, the metrics, and the response:

```rust
pub(crate) enum Outcome {
    Ok(Wire),
    Challenge(Wire),          // no dialect recognised the headers
    Decode(Wire),             // dialect saw its header, could not parse it
    Rejected(Error, Wire),    // l2 Error, client's fault
    Failed(Error, Wire),      // Error::Other: db/backend, our fault
}
```

`Failed` is where `error!` fires, with the redb error text. That requires
the conversion in `From<db::Error> for Error` to stop discarding it: log
at the conversion site, or carry the source alongside `Other`. Logging at
the conversion is the smaller change.

Admin routes keep their existing `#[instrument(skip_all, err)]` at `info`.
They run a few times a minute. `handle_ious` and `handle_channels` get the
same treatment instead of swallowing errors.

`apply_output`'s transition log wraps its extra `db.get` in
`if tracing::enabled!(tracing::Level::DEBUG)`.

Index and claim get one span per tick:

```rust
#[tracing::instrument(skip_all, fields(tick))]
async fn tick(&mut self, tick: u64) -> Result<(), TickError>
```

The loop body moves into `tick` and the loop becomes `ticker.tick().await;
if let Err(e) = self.tick(n).await { warn!(error = %e, "tick failed") }`.
Each `continue` becomes a `?` with its own error variant, which gives the
health endpoint a typed "last failure" for free. "nothing to claim" drops
to `debug`. Fallible helpers in `floe.rs` and `lineage.rs` take
`#[instrument(skip_all, err)]`.

### One subscriber

A new crate `packages/telemetry` (`subbit-telemetry`) owns:

```rust
pub fn init_tracing(default: &str);  // env filter, stderr, LOG_FORMAT=json switches to JSON
```

Every binary calls it. Gate keeps its `console` feature as an alternative
behind the same function. `subbit-index` must not depend on gate; a
telemetry crate below both is fine.

## Health

Public, on the main listener, no auth, no payment, no secrets, O(1).

| Route               | 200 when                             | Body (JSON)                                                      |
| ------------------- | ------------------------------------ | ---------------------------------------------------------------- |
| `GET /health/live`  | the process is serving               | `{"status":"ok","build":..}`                                     |
| `GET /health/ready` | live, and the service can do its job | the same, or `{"status":"unready","reason":..,"build":..}` (503) |

`build` is the same `<version> (<git hash>)` line the executable prints for
`--version`, so a deployed service says which build it is without a shell on
its host.

Readiness per service:

- **Gate**: `Db` opened, and the last successful `apply_output` is younger
  than `health.max_index_staleness` (default 5 min). A gate that has not
  heard from the index cannot back new channels; that is worth failing
  readiness over. Staleness is one `AtomicU64` of millis set in
  `apply_output`, read in the handler. No db access in the handler.
- **Index** and **claim**: the last tick succeeded within
  `2 * poll_interval_secs`. One `AtomicU64` written at the end of a good
  tick. Both services gain a small axum listener for this; they already
  depend on tokio.

The body carries no version, uptime or config. Those go on the private
side as `build_info`.

## Metrics

### Overhead budget

The request path may touch metrics through `AtomicU64::fetch_add` with
`Ordering::Relaxed`, and nothing else. No `Mutex`, no `HashMap` lookup,
no label-string hashing, no allocation.

A contended relaxed `fetch_add` on x86 costs tens of nanoseconds. At the
tens of thousands of requests per second the firehose bench reaches that
is well under one percent of one core, and it is strictly less than the
exposure `Mutex` the same path already pays. Counters that share a cache
line bounce it between cores; the struct below puts each hot counter on
its own line. If a future bench shows contention, the fix is per-thread
striping summed on scrape, not a different design.

Everything else (gauges that need a scan) is computed on scrape, on a
blocking thread, rate limited, never on a request.

This rules out the `metrics` facade with a Prometheus recorder: its
`counter!` macro hashes the key and labels on every call. A hand-rolled
struct of atomics and a 60-line text renderer is smaller and faster.

### Counters, incremented on the request path

Fixed-size arrays indexed by enum discriminant. Labels are static strings
rendered on scrape.

```rust
#[repr(align(64))]
struct Line(AtomicU64);

pub struct Metrics {
    // requests_total{verb, outcome}
    requests: [[Line; Outcome::COUNT]; Verb::COUNT],
    // requests_total{verb, outcome="rejected", reason}
    rejected: [[Line; Reason::COUNT]; Verb::COUNT],
    // requests_total{dialect}
    dialect: [Line; Dialect::COUNT],
    // ious_total, iou_funds_total: number accepted, sum of committed deltas
    ious: Line,
    iou_funds: Line,
    // spend_funds_total, refund_funds_total
    spent: Line,
    refunded: Line,
    // flushes_total{durability, result}
    flushes: [[Line; 2]; 2],
    flush_failures_restored: Line,
    // index_applied_total, index_applied_at (millis)
    index_batches: Line,
    index_applied_at: AtomicU64,
}
```

Where each increment lives:

| Metric                                            | Site                                                  | Why there                                                                                                                                                                        |
| ------------------------------------------------- | ----------------------------------------------------- | -------------------------------------------------------------------------------------------------------------------------------------------------------------------------------- |
| `requests_total`, `rejected` by reason, `dialect` | `Ctx::handle_spend` / `handle_refund` after `Outcome` | one place, already has the classification                                                                                                                                        |
| `ious_total`, `iou_funds_total`                   | `Db::note_exposed_write`                              | the only call site that sees the applied delta. The `Exposure` mutex becomes `at_risk: AtomicU64` and `last_checkpoint_millis: AtomicU64` in the same change, mirroring `Buffer` |
| `spend_funds_total`, `refund_funds_total`         | `Ctx::spend` / `Ctx::refund` on `Ok`                  | `cost` is in hand                                                                                                                                                                |
| `flushes_total`, `flush_failures_restored`        | `Db::flush_with`, `Drained::drop`                     | off the request path                                                                                                                                                             |
| `index_batches_total`, `index_applied_at`         | `Ctx::apply_output`                                   | feeds readiness too                                                                                                                                                              |

`Reason` is the l2 `Error` enum plus `Challenge`, `Decode`, `NoDialect`.
Eleven plus three variants, so `rejected` is 28 atomics.

### Gauges, computed on scrape

| Metric                     | Source                                                           | Cost                          |
| -------------------------- | ---------------------------------------------------------------- | ----------------------------- |
| `buffer_pending`           | `Buffer::pending`                                                | one load                      |
| `buffer_live_entries`      | `DashMap::len()` on the live generation                          | sums shard lengths, O(shards) |
| `buffer_draining`          | `draining.is_some()`                                             | one read lock                 |
| `exposure_at_risk`         | `Db::exposure`                                                   | one load once atomic          |
| `channels{active, backed}` | one redb read txn iterating the table, overlaid with buffer keys | O(channels), cached           |

The channel scan is the only expensive one. It runs on `spawn_blocking`,
at most once per `metrics.channel_scan_interval` (default 30 s); a scrape
inside the interval returns the cached snapshot. It uses one read
transaction over the table, not `Ctx::channels()` which opens one
transaction per key. Gate does not know L1 stage, only `is_active`,
`backing.is_some()` and `safe_to_settle.is_empty()`; those three bits give
the `channels` label set.

### Index and claim

Index knows stage. After `build_channels` it already holds every channel's
lineage, so counting `channels{stage="opened|closed|settled"}` is a fold
over data it is about to serialise anyway, stored into three atomics.
Plus `ticks_total{result}`, `posted_total{status}`, `tick_duration_seconds`
(last value, not a histogram).

Claim: `ticks_total{result}`, `claims_submitted_total`,
`claims_landed_total`, `claims_dead_total`, `pending_batches` (gauge from
`Pending::len()`), `claimed_funds_total` (sum of `want` amounts on a landed
batch), `rebroadcasts_total{result}`.

### Exposition

Prometheus text format, rendered by `subbit-telemetry`:

```rust
pub struct Render(String);
impl Render {
    pub fn counter(&mut self, name: &str, help: &str, series: impl Iterator<Item = (&[(&str, &str)], u64)>);
    pub fn gauge(&mut self, ...);
}
```

Plus `build_info{version, git_hash} 1` using the existing `GIT_HASH` env.

### Serving

```toml
[metrics]
listen = "127.0.0.1:9822"        # absent: metrics are not served at all
channel_scan_interval_secs = 30

[health]
max_index_staleness_secs = 300
```

Metrics are private by network position, not by token: a second
`TcpListener` on `metrics.listen`, which operators bind to loopback or a
cluster-internal interface and scrape from there. `GET /metrics` is the
only route on it. When `[metrics]` is absent no listener is opened and no
scan task exists; the atomics still increment, which costs nothing worth
avoiding.

`main.rs` becomes:

```rust
let app = app::router(state.clone());
let public = axum::serve(public_listener, app);
match config.metrics {
    Some(m) => tokio::try_join!(public, axum::serve(m.listener().await?, app::metrics_router(state)))?,
    None => public.await?,
};
```

## Implementation order

1. `packages/telemetry`: `init_tracing`, `Line`, `Render`, health
   router. Switch all five binaries to `init_tracing`. No behaviour
   change.
2. Gate `Outcome` and `#[instrument(level = "debug")]` on
   `handle_spend`/`handle_refund`. Remove the two `info!` calls and
   `log_response`. Log redb errors at the `db::Error` conversion. Guard
   `apply_output`'s diagnostic loop. Run `firehose` with
   `RUST_LOG=info` before and after; the delta is the cost the current
   logging was paying.
3. Gate `Metrics` on `Ctx`, exposure mutex to atomics,
   `GET /health/live`, `GET /health/ready`, `[metrics]` listener and
   `GET /metrics` with counters and cheap gauges. Run `l2_throughput`
   with metrics on; the budget is no measurable change.
4. Channel scan gauge with its cache.
5. Index and claim: `tick` span, `TickError`, health listener, their
   counters.

Steps 1 to 3 are the production-readiness bar. 4 and 5 follow without
blocking anything.

## As built

Crate: `packages/telemetry` (`subbit-telemetry`): `init_tracing`,
`Line`, `Heartbeat`, `Render`, `Ready`, `health_router`,
`metrics_router`, `serve`. The routers sit behind an `http` feature so
gate's library build without `main` pulls no axum.

Gate (`packages/gate/src/metrics.rs`, `ctx.rs`, `db.rs`, `app.rs`):

- Metric names carry a `subbit_gate_` prefix. `requests_total` has
  labels `verb`, `outcome` (`ok`, `challenge`, `decode`, `rejected`,
  `failed`) and `reason` (the l2 error name, or `no_dialect`, `decode`,
  `other`). `dialect_requests_total{dialect}` counts recognitions.
- `ious_total` and `iou_funds_total` are incremented in `Ctx::spend`,
  not `Db::note_exposed_write`: that method cannot tell an IOU delta
  from a spend cost, since both go through `update_exposed`.
  `update_exposed` now returns the exposed amount alongside the state.
- The channel scan also sums committed and spent funds
  (`channels_committed_funds`, `channels_spent_funds`), since it has
  every row in hand anyway.
- Age gauges (`index_age_seconds`) are absent until the first beat
  rather than reporting a sentinel.
- `[metrics]` and `[health]` are the config sections proposed.
  `metrics.listen` is a string, parsed at startup.

Index and claim (`packages/{index,claim}/src/metrics.rs`, their
binaries):

- One optional `[telemetry] listen` section serves `/health/live`,
  `/health/ready` and `/metrics` together. Neither service has a public
  surface, so a second listener bought nothing.
- Readiness is "last good tick within two poll intervals". For claim a
  good tick is one that ran to the end; a batch that failed to build or
  submit inside it is not a tick failure.
- Index exports `lines{stage}` (tip stage per line, from the report it
  is about to post), `channels` and `tip_height`. Claim exports
  `proposed_total{kind}`, `batches_total{event}`,
  `rebroadcasts_total{result}`, `pending_batches` and `channels`.
  Claimed funds are not exported: the claimable delta is internal to
  `decide` and nothing tracks the amount a landed batch realised.
- `naive-index` and `mock-index` only switched to the shared
  subscriber. `naive-index` is marked for deprecation.

Not done: the before/after bench runs. The two `info!` events per
request and the exposure mutex are gone, which the budget argued were
the dominant costs, but no number confirms it yet. `cargo bench --bench
firehose -p subbit-gate` against the previous commit is the comparison.

## Non-goals

- Request latency histograms. The benches own latency today. A histogram
  is bucketed atomics, so it fits the budget if wanted later.
- OpenTelemetry export. The `tracing` layer stack makes that a subscriber
  change in `subbit-telemetry` alone, when there is somewhere to send it.
- Per-channel series. Cardinality grows with channels; the per-channel
  view is the admin routes' job.
