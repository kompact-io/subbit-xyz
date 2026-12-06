---
title: "Gate"
authors: "@waalge"
---

## Intro

`subbit-gate` is the provider's L2 service. It has two audiences:

- **Consumers** speak a dialect (`subbit-l2-dto`: vanilla CBOR, x402 JSON). The gate decodes
  the request, checks its IOU or session, charges it, and answers in the same dialect.
- **The gated app** speaks `subbit-gate-dto`: who paid, and what a request cost. A gated app
  never learns a dialect.

Channel state comes from `subbit-index` (see [index](./index.md)), which the gate pulls.

## Backing

For each keytag the gate picks a **backing**: an open line (not closed, ended or terminated)
with an item at `finality_depth` and the greatest redeemable funds. No such line, no backing,
and spends are refused (`NoChannel`). Every Closed tip still unspent is recorded as
`safe_to_settle`, and its line is excluded as a backing.

## Spend path

`app::handle_spend` and `handle_refund` call `Ctx` inline on the tokio worker. The work is
microseconds (a MAC check and a buffer merge) or one ed25519 verify (~36 µs), so a hop to
`spawn_blocking` cost more than it saved: on cached-MAC traffic inline serves 1.3–1.6× the
requests on the same cores with 3 threads instead of ~24. The price is tail fairness when the
gate is saturated: a worker runs CPU-bound spends back to back, so p90 rises while p50 falls.

An IOU and the spend it funds are applied in one `update_exposed` merge
(`channel_ops::apply_iou_and_spend`). A concurrent spend can therefore never take the runway an
IOU just added before its own request is charged. A valid, newer IOU still too small for its
request is kept.

## Signature verification

`subbit_core::crypto::verify` (IOUs and Pops) is ed25519-dalek `verify_strict` plus
libsodium's canonical-key check. That is the chain's semantics: Plutus's
`verify_ed25519_signature` follows libsodium, which rejects small-order or non-canonical keys,
a small-order `R` and a non-canonical `s`. A laxer verifier (cryptoxide, dalek `verify`, ring)
accepts an IOU signed with `R` = identity, which the provider could never claim on chain.

Batch verification is 2.6× faster per signature but not used: a torsion-tainted signature can
pass a batch it would fail alone. It is only safe with a per-signature check before an IOU
counts as claimable.

## Cost model

The gate owns each route's cost model; an app or proxy declares none.

- The catalog (`subbit-cost`: `Catalog`, `Cost`, `ResourceInfo`) prices each route:
  - `Flat(n)`: fixed. The quote stands and nothing is reported.
  - `Bytes { base, ingress, egress }`: `base` plus, per priced direction, a
    `PerKib { per_kib, max_bytes }` over the request's (`ingress`) or the response's (`egress`)
    body, ceil-rounded to KiB, bytes clamped at `max_bytes`. The consumer can check the quote,
    `base` plus each cap, from the terms. The provider's own limit must reject an oversized
    request.
  - `Custom(budget)`: the app prices the request, for any reason, within a budget the consumer
    consented to, and reports the cost in `SUBBIT_COST`.
- The price is a maximum, the **quote**, billed in full at spend.
- **Refund = quote − actual.** Nothing reported means actual = 0; a reported cost is clamped
  to the quote. A priced length missing from a report counts as nothing reported.
  `Flat`, and a `Bytes` with neither direction priced, never reconcile.
- Costing is request-response only: a body without `Content-Length` (chunked, streamed) is out
  of scope. Where its direction is priced, the request is refunded in full.

### Failures

- The price is a maximum, billed up front.
- A request the provider does not serve is refunded in full. "Not served" is **any non-2xx
  response**, and that includes a 4xx the consumer caused: an invalid request costs nothing, and
  only the gate's rate limiter bounds it.
- "Not served" is the provider's call. A consumer should treat that refund as a promise, not a
  guarantee: a provider could keep a fee on a failure and nothing in the protocol would show it.
- Under `Bytes` and `Custom` a served request is refunded down to its cost, capped at the quote.

## Integration shapes

One protocol, spend then report, in two shapes:

- **In-app:** the app calls `gate-client` itself: `spend_checked` before it serves, `report`
  after.
- **Proxy:** a pingora proxy fronts an app that knows nothing of subbit (`examples/echo/proxy`).

A reverse proxy alone (Caddy) can only route: a price that depends on the response is quoted at
its cap and reconciled once the response exists, which needs code that sees the response. There
is no embedded gate: the gate owns state (`gate.redb`, the index client, admin routes), and a
loopback call is cheap.

## App-facing API (`subbit-gate-dto`)

- `Spent { channel_id, status, reconcile }`: a spend the gate accepted. `reconcile` is
  `Cost::reconciles`: the price depends on what is served, so the app reports it. When false the
  quote stands and the app makes no refund call, since a refund with nothing to price returns
  the whole quote.
- `COST_HEADER` (`SUBBIT_COST`): set by the app on its response for a `Custom` route. It is for
  the gate, not the consumer.
- `REQUEST_LENGTH_HEADER` (`SUBBIT_REQUEST_LENGTH`): the request's length in a report, set by
  `report`.
- Wire: CBOR (always) or JSON (`serde` feature), chosen by the request's `Accept`, CBOR when
  absent. The dialect's spend success body is empty (status rides in a header), so it carries
  `Spent`. Refunds carry no `Spent`.
- `gate-client`: `spend_checked(path, headers) -> Result<Admitted, Box<Refused>>`. `Admitted` is
  `Spent` plus the reply headers to relay; `Refused` is the status, headers and body to relay
  (502 for an unreachable gate or an unreadable `Spent`). `report(paid, reconcile, served,
request, response)` decides what to send the gate after the app answers, or nothing: a
  request not served reports only `paid`; a served, reconciled one adds the request's length
  (0 for a request with no body), the response's `Content-Length` and any `SUBBIT_COST`.

```mermaid
sequenceDiagram
  participant C as Consumer
  participant A as Gated app
  participant G as subbit-gate
  C->>A: request + dialect header
  A->>G: spend (gate-client), same headers
  G-->>A: 200, dialect headers + Spent body
  A-->>C: response, dialect headers relayed
```

## Write buffer

Channel state lives in a `redb` table. A write-behind buffer (`buffer.rs`) keeps the latest
`Channel` per keytag, so many requests against one channel in a flush window cost one disk
write. A `Channel` is a running total, so only the latest state is worth writing.

```mermaid
flowchart LR
    map["map: live generation"] -- "take()" --> draining["draining: detached generation"]
    draining -- "write + Drained::commit()" --> redb[("redb table")]
```

- **Reads** resolve `map`, then `draining`, then `redb`. Without `draining`, a key written only
  in the generation on its way to disk would be invisible until the commit landed.
- **Writes** (`upsert`, `update`, `update_exposed`) go through `Buffer::merge`: under the map's
  read lock and the key's shard lock, take the baseline (map, else draining, else redb), apply,
  insert, then add to `pending`. The redb read happens inside the shard lock, so two requests
  for one channel cannot start from the same stale value. The read lock only stops `take` from
  swapping the generation mid-insert.
- **Flush** (on `pending > max_pending` or the interval): take the flush mutex, swap the map
  under the write lock, carry over any uncommitted predecessor's keys the new generation lacks,
  set `draining` before releasing the lock, then write the generation in one transaction. On
  success `Drained::commit` clears `draining`; on failure the guard drops, `draining` stays and
  `pending` is restored, so the next flush retries it. One flush at a time (the mutex inside
  `Drained`) is what makes `commit` safe.
- **Durability:** threshold and interval flushes commit at `Durability::None`; they bound
  staleness, not crash safety. `Db` forces an `Immediate` commit when cumulative exposure
  crosses `max_cumulative_exposure` or on `checkpoint()`. The only accepted loss is unflushed
  data on process exit.
