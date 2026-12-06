---
title: "Observability: tracing, health, metrics"
authors: "@waalge"
---

## Intro

The services run unattended: `subbit-gate` (hot path, HTTP), `subbit-index`, `subbit-claim`
(pollers), and the `canary`. All of them share one crate, `packages/telemetry`
(`subbit-telemetry`): `init_tracing`, `Line`, `Heartbeat`, `Render`, `Ready`, `health_router`,
`metrics_router`, `serve`. The routers sit behind an `http` feature so gate's library build
pulls no axum.

Constraints, in order:

1. Nothing on gate's request path may add a lock or a syscall.
2. Health is public and cheap. Metrics are private and only served when configured.
3. Prefer `#[instrument]` spans over hand-placed events, but not where a span would be created
   and discarded thousands of times a second for nothing.

## Tracing

### Levels mean who is at fault

| Level | Meaning                                    | Examples                                                      |
| ----- | ------------------------------------------ | ------------------------------------------------------------- |
| error | this process is broken or losing data      | redb commit failed, checkpoint failed, listener bind failed   |
| warn  | a dependency misbehaved, we will retry     | Floe unreachable, index pull failed, claim tx rejected        |
| info  | lifecycle and batch progress, bounded rate | startup, config summary, index batch applied, claim submitted |
| debug | per request / per item detail              | one spend's outcome, one channel's backing transition         |
| trace | internals                                  | buffer flush, carry-forward                                   |

A client sending an old IOU is not a warning: it is a `debug` event and a counter increment.

### Spans at boundaries, events inside

`#[instrument]` goes on the unit of work a human filters on: one request, one admin batch, one
poller tick. Events inside carry only what the span doesn't know.

Gate's `handle_spend`/`handle_refund` carry `#[instrument(level = "debug", ...)]`. With the
default `info` filter the callsite is marked uninterested once and each later call costs one
relaxed atomic load: no span is allocated, no field formatted.
`RUST_LOG=subbit_gate::ctx=debug` gives one structured line per request (method, url, dialect,
status, error kind). The spend classification is one `Outcome` (`Ok`, `Challenge`, `Decode`,
`Rejected`, `Failed`) that feeds the span, the metrics and the response; `Failed` (db/backend,
our fault) is where `error!` fires, with the redb error text.

Index and claim have one span per tick; each failure is a typed tick error, which also gives
readiness its "last failure".

### One subscriber

Every binary calls `init_tracing(default)`: env filter, stderr, one JSON object per event
(`timestamp`, `level`, `target`, `type`, `fields`, `spans`), or rendered for people as
`<timestamp> <LEVEL> <type> {fields}`: on a tty unless `LOG_FORMAT=json`, elsewhere with
`LOG_FORMAT=text` (the canary stack sets it). Coloured on a tty or with `FORCE_COLOR` (the
stack sets that too), never with `NO_COLOR`.

### Values are Display

Fields are `%value` (Display) or a plain number/bool/str, never `?value` (Debug): Debug output
is unstable and unreadable. A value that renders as a JSON object or array (`%event.log()`,
`%serde_json::json!(..)`) is inlined as JSON. An `Option` field is `x.map(field::display)`
and is left out when `None`. `#[instrument]` takes `skip_all` plus explicit `fields`, and
`err(Display)`. An `anyhow::Error` is logged once, where it is handled, as `format!("{e:#}")`.

## Health

Public, on the main listener, no auth, no payment, no secrets, O(1).

| Route               | 200 when                             | Body (JSON)                                                      |
| ------------------- | ------------------------------------ | ---------------------------------------------------------------- |
| `GET /health/live`  | the process is serving               | `{"status":"ok","build":..}`                                     |
| `GET /health/ready` | live, and the service can do its job | the same, or `{"status":"unready","reason":..,"build":..}` (503) |

`build` is the `<version> (<git hash>)` line `--version` prints. Readiness:

- **Gate:** `Db` opened, and the last index batch applied is younger than
  `health.max_index_staleness` (default 5 min). A gate that hasn't heard from the index can't
  back new channels. One `AtomicU64`, no db access in the handler.
- **Index, claim:** the last good tick within two poll intervals. For claim a good tick ran to
  the end; a batch that failed inside it is not a tick failure.

## Metrics

### Overhead budget

The request path touches metrics only through `AtomicU64::fetch_add(Relaxed)`: no mutex, no map
lookup, no label hashing, no allocation. Hot counters are cache-line aligned (`Line`, 64 bytes)
in fixed arrays indexed by enum discriminant; labels are static strings rendered on scrape. This
rules out the `metrics` facade, whose `counter!` hashes key and labels on every call. If
contention ever shows, stripe per thread and sum on scrape.

Gauges that need a scan are computed on scrape, on a blocking thread, rate limited.

### Series

Every name carries its service prefix (`subbit_gate_`, `subbit_index_`, `subbit_claim_`,
`canary_`), plus `build_info{version, git_hash}`. Every service also emits the standard process
series from `/proc/self` at scrape time (`process_cpu_seconds_total`,
`process_resident_memory_bytes`, `process_open_fds`, `process_threads`,
`process_start_time_seconds`; Linux only).

- **Gate:** `requests_total{verb, outcome, reason}`, `dialect_requests_total{dialect}`,
  `ious_total`, `iou_funds_total` (in `Ctx::spend`, the only site that tells an IOU delta from a
  spend cost), `spent_funds_total`, `refunded_funds_total`, `flushes_total`,
  `index_batches_total`, `index_age_seconds` (absent until the first batch); gauges
  `buffer_pending`, `buffer_entries`, `buffer_draining`, `exposure_at_risk`, and a cached
  channel scan (one read transaction, at most every `metrics.channel_scan_interval`, default
  30 s): `channels{active, backed}`, `channels_settleable`, `channels_committed_funds`,
  `channels_spent_funds`.
- **Index:** `ticks_total`, `tick_duration_millis`, `last_ok_age_seconds`, `tip_height`,
  `items`, `partitions`, `spends`, `known_points`, `pruned_items_total`, `rebuilds_total`,
  `read_tx_total`, `delta_*`, `page_items*`, `search_requests_total`.
- **Claim:** `ticks_total`, `tick_duration_millis`, `last_ok_age_seconds`, `tip_height`,
  `proposed_total{kind}`, `batches_total{event}`, `pending_batches`, `channels`,
  `rebroadcasts_total{result}`, `landed_{txs,bytes,steps,mem,fee_lovelace}_total`,
  `rolled_back_txs_total`.
- **Canary:** see [canary](./canary.md#metrics).

### Serving

Metrics are private by network position, not by token: a separate listener, bound to loopback
or a cluster-internal interface. Gate: `[metrics] listen` serves `GET /metrics` only (health
stays on the public listener; `[health] max_index_staleness` sets readiness). Index and claim:
one optional `[telemetry] listen` serves `/health/*` and `/metrics` together, since they have
no public surface; canary's serves `/metrics` only. When unconfigured no listener opens; the
atomics still increment.

## Non-goals

- Request latency histograms: the benches own latency. Bucketed atomics fit the budget if
  wanted later.
- OpenTelemetry export: a subscriber change in `subbit-telemetry` alone, when there is
  somewhere to send it.
- Per-channel series: cardinality grows with channels; that view is the admin routes' job.
