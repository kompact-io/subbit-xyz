---
title: "Constants"
status: accepted
authors: "@waalge"
date: 2025-02-05
tags:
  - params
---

Amended 2026-12: constants are a positional tuple, a datum sibling of `Stage`,
carried unchanged into every stage including `Settled`; currency is now `Asset`.

## Context

Each subbit has values that are particular to the subbit, such as the
credentials of the participants and the asset.

These values endure throughout the life of the subbit. Thus these could be hard
coded into the validator, or fixed in the params, or set in the datum and
verified on each transaction.

## Decision

### Overview

All const values are held in the subbit datum, alongside the stage.

```aiken
// (tag, asset, iou_key, consumer, provider, close_period)
type Constants =
  (Tag, Asset, VerificationKey, VerificationKeyHash, VerificationKeyHash, Int)

// (own_hash, constants, stage)
type Datum =
  (ScriptHash, Constants, Stage)
```

- See [tag](./tag.md) for the definition of `Tag`.
- See [auth](./auth.md) for the relevance of the verification keys.
- See [lifecycle](./lifecycle.md) for the meaning of the close period (in
  milliseconds) and of `Stage`.
- See [funds](./funds.md) for the definition of `Asset`.
- See [batching](./batching.md) for `own_hash`.

Every continuing output must carry constants equal to its input's, whatever the
step. The closed stage requires all but the close period, and the settled stage
requires only the consumer. We keep them all regardless: one equality check per
continuing output, independent of stage.

### Rationale

The decision makes batching straightforward. Embedding values into the
validator, either by hardcoding them or using params, (which is effectively
hardcoding, badly organized) results in a different validator, and thus
different validator hash. Subbits are held a single address, regardless of the
participants or asset. See [batching](./batching.md).

It also makes marketing easier. All subbits exist at a single "subbit address".
It is easy to track and easy to make claims of usage and "TVL".

However, the additional flexibility does have additional overheads. Every step
must check the constants are preserved.

In typical use, a subbit spends almost all its life at the opened stage.

### Considered Alternatives

It would be more efficient, and simplify the code base to hardcode the values.
This does require the validator to be recompiled before use, which has an
additional overhead but in the much less resource constrained context of
off-chain.

Using params is more cumbersome than hardcoding since the values must be passed
down from the top of the function down to each place the value is used.
Otherwise, it shares the benefit of not requiring the preservation of constants
check.

If a version with either of these is of interest to future users, we can revisit
this decision.

## Consequences

There will be more checks on each action on the subbit than would be the case
otherwise.
