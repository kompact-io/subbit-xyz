---
title: "iou"
status: accepted
authors: "@waalge"
date: 2025-02-01
tags:
  - iou
---

Amended 2026-12: the signed body is the cbor tuple `(tag, amount)`; on-chain the
iou appears as the `n`/`sig` fields of `Sub` and `Settle`.

## Context

The iou is the data object that is passed from the consumer to the provider when
requesting a bit of service. On receipt, the provider verifies its correctness.
In a sub or settle, an iou's correctness is validated on the L1.

We must stipulate the precise definition for of the iou such that its
serialization is consistent where its used.

## Decision

### Overview

```aiken
type Amount = Int
type Signature = ByteArray // 64 Bytes

// Signed message: cbor.serialise((tag, amount)), a 2-element cbor array
type IouBody = (Tag, Amount)
```

An iou is an amount and an ed25519 signature by the iou key over the serialised
body. On-chain, the redeemer steps `Sub { n, sig }` and `Settle { n, sig }`
carry the amount and signature; the tag comes from the constants.

### Rationale

There is not to much to this decision.

The tag is required to allow iou keys to be safely reused. (See
[tags](./tag.md)).
