---
title: "Gate dto"
authors: "@waalge"
date: 2026-11-20
---

## Intro

`subbit-gate` has two audiences. Consumers speak a dialect (`subbit-l2-dto`:
vanilla CBOR, x402 JSON). The application the gate meters speaks to the gate
about something else: who paid, and what a request cost. `subbit-gate-dto`
holds that second vocabulary, so a gated application never learns a dialect.
It is to the gate what `subbit-index-dto-http` is to the index.

## Contents

- `Spent { channel_id, status, reconcile }`: a spend the gate accepted.
  `ChannelId` and `ChannelStatus` are l2-dto's own, so there is no extra
  `Keytag` type. `reconcile` is true when the route's price depends on what is
  served (`ByEgress`, `ByClaim`): the app then refunds with the response's
  `Content-Length` and any `SUBBIT_COST`, and the gate returns the overshoot.
  When false (`ByRequest`) the quote stands and the app makes no refund call,
  since a refund with nothing to price returns the whole quote. A request the
  app could not serve is refunded either way, reporting nothing. The gate
  owns the cost model; the app never declares one.
- `COST_HEADER` (`SUBBIT_COST`): set by the application on its response to say
  what a `ByClaim` request cost. Moved from `subbit-cost`. `SUBBIT_BUDGET` was
  never sent or read, and is gone.

`Catalog`, `Cost` and `ResourceInfo` stay in `subbit-cost`: they are provider
config shared with the compiled resolver, and moving them buys nothing here.

## Wire

`Spent` is CBOR (minicbor, always) or JSON (serde, the `serde` feature, on by
default). The gate picks by the request's `Accept`: `application/cbor` or
`application/json`, CBOR when absent.

## Flow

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

The app relays the dialect headers untouched and reads only `Spent`. On refusal
it relays the gate's status, headers and body.

## Status

Done, 2026-11-20:

- the crate: `Spent`, `COST_HEADER`, content-type constants, round-trip tests;
- the spend success body is empty in both dialects (the status rides in the
  `subbit` / `PAYMENT-RESPONSE` header), so it carries `Spent`; the app relays
  the dialect headers, never the body;
- the gate attaches `Spent` to a successful spend (`wire::with_spent`): JSON
  when `Accept` contains `application/json`, CBOR otherwise, with a
  `Content-Type`. Tested per dialect (vanilla CBOR, x402 JSON);
- `gate-client`: `spend_checked(path, headers) -> Result<Admitted, Box<Refused>>`.
  It always asks for CBOR. `Admitted` is `Spent` plus the gate's reply headers;
  `Refused` is the gate's status, headers and body to relay, and is also 502 for
  an unreachable gate or an accepted spend with no readable `Spent`. The raw
  `spend` stays for callers that read the dialect themselves; `refund` is the same
  for every caller. `report(paid, reconcile, served, response)` is the one
  decision both integrations share: what to send the gate once the app has
  answered, or nothing when the quote stands. Tested against a fake gate.

Not done: a live run of gate and client.
Refunds carry no `Spent`.
