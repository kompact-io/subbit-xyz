---
title: "Stamp"
authors: "@waalge"
---

## Intro

`subbit-stamp` is the consumer's client library: it authenticates each request to a gate and
keeps the consumer's running view of a channel (`committed`, `spent`). It works over both
dialects, natively and in wasm.

## Modes

- **ById:** every request carries a fresh signed IOU, which is also its authorization. One
  ed25519 sign per request (and one verify at the gate). One request at a time.
- **Standard:** one Pop earns a session MAC; later requests are cached-MAC `ByPopMac` with no
  IOU, plus a top-up IOU when runway runs low. Far cheaper for the gate.

## Pipelining

`with_max_in_flight(W)` lets up to `W` requests be outstanding on one channel. Standard mode
only; ById refuses `W > 1`. `W = 1` is the one-at-a-time behaviour.

- Each request holds a **ticket** (`in_flight`, `next_ticket`, `needs_resync`, persisted).
- At most one IOU is in flight. Bare requests are sized against `confirmed`, the highest IOU the
  server has acknowledged, so a bare request can't overtake the IOU meant to fund it.
- A request with no protocol reply (transport error, dropped future, undecodable reply, crash
  with tickets outstanding) settles as unknown: `spent` is left alone and capacity drops to 1
  until a status-bearing reply.
- On a reply, `spent = server_spent + others`, where `others` is the cost of tickets still
  outstanding plus those settled after this request was issued. Local `spent` is therefore an
  upper bound under any reply order (up to `(W−1)·cost` high under load, which only enlarges
  IOUs).
- Waiters use `tokio::sync::Notify`; the stamp's lock is never held across a send.

## Top-up sizing

A top-up is due when `committed < spent + L·cost` with `L = W`, and commits
`spent + H·cost` with `H = 3W − 2` (`Stamp::top_up_span`; the 3 is a choice, not derived). One
top-up lasts about `H − L ≈ 2W − 1` requests: one IOU per ~15 requests at `W = 8`. Exposure,
committed beyond served, is about `H` requests.

`H` must sit well above `L`: at `H ≈ L` each IOU arrives already mostly spent by the requests in
flight, and requests stall waiting on it.

## Why one IOU in flight

The gate rejects an IOU that isn't strictly newer (`OldIou`), so two IOUs in flight that arrive
reordered fail a request. One in flight keeps IOU order equal to send order with no protocol
change. It could be lifted safely by sending top-ups as `ByPopMac { commit: Some(Iou) }`
(separately authenticated) and having the gate treat an older IOU there as a no-op, keeping
`OldIou` for ById, where the IOU is the authorization.

## Failure accounting

- A rejected request's IOU is committed but not spent: the stamp hands the charge back on a
  failure reply, so the next IOU is `committed + 1`, not inflated.
- A status-bearing reply resyncs `spent` from the server's IOU (`iou − spendable`), not from the
  stamp's own `committed`, which runs ahead by any IOU the server rejected.
- A request that got no reply is not refunded.
