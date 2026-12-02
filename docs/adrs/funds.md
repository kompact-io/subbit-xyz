---
title: "funds"
status: accepted
authors: "@waalge"
date: 2025-02-08
tags:
  - funds
---

Amended 2026-12: `Currency{Ada,ByHash,ByClass}` became `Asset{Lovelace,
Native{hash,name}}` (by-hash dropped); value handling on inputs and outputs
stated.

## Context

Cardano since the Mary era supports "native assets". Native assets behave in the
ledger very similarly to the core currency, ada. For example, at any point in
time a native asset at tip necessarily appears in the value field of a single
utxo.

Native assets can be minted and burned according to custom logic, sometimes
called the minting script, minting policy, currency policy _etc_. Our preferred
term is simply "validator" which is "invoked with purpose mint". We might use
the term "token", "asset", "asset class" almost interchangeably.

This ADR is to provide a decision on whether a subbit funds are:

- only ada
- one native asset
- multi-assets

## Decision

### Overview

A subbit supports mono-asset funds. The **asset** of the subbit is either ada
or a native asset identified by script hash and asset name.

```aiken
type Asset {
  Lovelace
  Native { hash: ScriptHash, name: ByteArray }
}
```

On a subbit input, the amount is the quantity of the asset; any other assets are
ignored. A continuing output must hold nothing but ada and the subbit asset.

### Rationale

The decision to not be ada only is based on a hunch. The hunch being that
providers would be keen to charge for services in a way that most accurately
reflects their costs. Many services involve cloud infrastructure, which is
defacto billed for in fiat currency such as usd. Thus there will be interest in
the ability to use "stable coins" or similar native assets.

The strict check on continuing outputs prevents token spamming: a participant
cannot bloat a subbit's value with unrelated assets.

The option of multi-asset subbits might be of interest in some application.
However, it surely introduces additional complexity. We await requests for such
functionality in order to begin to interrogate its utility and design
implications further.

## Consequences

The subbit datum must record its own asset. See the ADR on
[constants](./constants.md).

Ious will include an amount, and this is a single integer, rather than a more
complex data structure such as a list or map.
