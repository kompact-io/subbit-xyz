# Subbit.xyz Glossary

## About

A simple way to collect terms in one place that we use across the project.

This is exclusively for terms that are used in way with distinct or precise
meaning, not shared by an established context. For example, it includes 'subbit'
and 'account', but not 'utxo' ...accept we do for style guidelines purposes.

Insert a new term in its alphabetic order. Prefer:

- lower case by default although upper case is allowed.
- verbs in their infinitive (without 'to')

In each entry, link the first occurrence of mentioned terms with relative
anchors. Assume that the anchor ref is header with all punctuation and spaces
replaced by single hyphen characters `-`.

(This glossary format was originally developed for
[cardano-lightning](https://github.com/cardano-lightning/cardano-lightning/blob/main/docs/glossary.md),
with which Subbit.xyz share much in common.)

## Terms

### account

The [funds](#funds) of a [subbit](#subbit) attributed to one of its
[participants](#participant). Typically this is represented by a single integer,
since channels are mono-asset.

### add

A [step](#step) on an [opened](#opened) [subbit](#subbit) by the
[consumer](#consumer) that adds funds of one of the [accounts](#account). Note
that this step does not change the stage.

### amount

The preferred term for an integer representing an amount of [funds](#funds). It
is preferred over alternatives such as `value` and `quantity`.

### asset

In relation to a [subbit](#subbit), the single asset class it holds: lovelace or
one native asset (`Asset { Lovelace, Native { hash, name } }`). Fixed in the
[constants](#constants).

### backing

The channel utxo a [gate](#gate) relies on for a [keytag](#keytag): an open
[line](#line) deep enough (at least the finality depth) with the greatest
redeemable funds. A keytag with no backing is not served.

### bit

In relation to service, a bit of service is quanta of service for which the
consumer recompenses the provider with an [iou](#iou). How much each bit costs
is described in the [terms](#terms).

### catalog

The part of the [terms](#terms) that prices each resource: a cost model per route
(`ByRequest`, `ByEgress`, `ByClaim`).

### claim

The provider service (`subbit-claim`) that [subs](#sub) and [settles](#settle)
channels on the L1 from the latest ious the [gate](#gate) holds.

### close

A [step](#step) that changes the [stage](#stage) from [opened](#opened) to
[closed](#closed). It is performed by the [consumer](#consumer) who wishes to
end the [subbit](#subbit).

### close period

The time that must pass between a [close](#close) and an [elapse](#elapse). The
provider must check the L1 at intervals shorter than the close period not to miss
its chance to [settle](#settle).

### closed

The second [stage](#stage). It occurs after a [close](#close) step. The
participants are no longer transacting off-chain (at least for long).

### constants

The values fixed for the life of a [subbit](#subbit), held in its datum beside
the [stage](#stage): [tag](#tag), [asset](#asset), [iou key](#iou-key),
consumer and provider key hashes, and the [close period](#close-period).

### consumer

One of the [subbit](#subbit) [participant](#participant)s, the other being the
[provider](#provider). The consumer is consuming the service, and paying for it
via Subbit.xyz. The consumer sends [iou](#iou)s to the provider for each
[bit](#bit) of service. The consumer does the [step](#step)s [open](#open),
[add](#add), [close](#close), [end](#end) and [elapse](#elapse).

### defer

The redeemer of every subbit input in a tx except the [main](#main) one. A
deferring input only checks that the main input exists and is well formed.

### dialect

A wire format for the L2: `vanilla` (Subbit's own CBOR) or `x402`. Both drive the
same logic.

### elapse

A terminal [step](#step) in which the [consumer](#consumer) recovers the
remaining funds of a [closed](#closed) [subbit](#subbit) once the
[close period](#close-period) has passed. This happens if the provider failed to
[settle](#settle).

### end

A terminal [step](#step) in which the [consumer](#consumer) recovers the
remaining funds of a [settled](#settled) [subbit](#subbit).

### eol

"End of life" [step](#step)s of a [subbit](#subbit): the terminal steps
[end](#end) and [elapse](#elapse), which leave no continuing output.

### funds

The preferred term for amount of assets in the subbit that are locked as
collateral on the L1. Use the term 'funds' over alternatives such as 'value',
'assets', 'tokens', _etc_.

### gate

The provider service (`subbit-gate`) that checks each request's iou or session
against its [backing](#backing), charges it, and tells the gated app who paid.

### index

The service (`subbit-index`) that caches channel [lineage](#line) over Floe and
serves it to the gate and the console.

### iou

The key data object exchanged on the L2 in relation to demonstrating funds owed.
It is attached to each [bit](#bit) of service. It is used on the L1 to prove
what funds are owed, and can be subbed. It is a signature by the
[iou key](#iou-key) over `(tag, amount)`, the amount cumulative.

(More accurately, it may not be explicitly be exchanged on the L2, but is
certainly derivable from whatever is.)

### iou key

The ED25519 key used in the signing and verification of [ious](#iou). Unless the
context suggests otherwise, it usually refers to the verification key part.

### keytag

The pair ([iou key](#iou-key), [tag](#tag)), concatenated: the identity an iou is
valid for, and the key the gate tracks a channel by. Not guaranteed unique.

### L1

Shorthand for layer one ie the Cardano blockchain. It can also be used to refer
to the part of the Subbit.xyz protocol that takes place on the Cardano
blockchain, such as subbit utxos and txs that step channels.

### L2

Shorthand for layer two, also called 'off-chain transacting'. Characterised by
simply 'not L1', it includes messages passed between subbit participants such as
[iou](#iou)s.

### lifecycle

In relation to a [subbit](#subbit), it is the collection of [stage](#stage)s
that are arrived at be a sequence of [step](#step)s.

(This term is include mainly to document that the preferred form is as a single
word. Not to be confused with the submit `Lifecycle`, which follows a built tx
from staged to final.)

### line

The sequence of utxos one channel passes through, one per step, as the
[index](#index) reconstructs it. A channel's lineage is its lines.

### main

The redeemer `Main(steps)` of the lexicographically first subbit input of a tx.
It carries a step for every subbit input and does all the verification.

### mac

A session code the gate issues on a [pop](#pop); a request carrying it is
authenticated without an ed25519 verify.

### open

A [step](#step) that [stages](#staged) [subbit](#subbit) as [opened](#opened).
The [consumer](#consumer) performing an open locks their initial funds and
indicates the credentials of the other participant.

### opened

The main [stage](#stage) of [subbit](#subbit). While the subbit is at this
stage, the [participants](#participant) are transacting off-chain.

### participant

Anyone using Subbit.xyz. In relation to a [subbit](#subbit), there are two
participants: a [consumer](#consumer) and a [provider](#provider).

### pop

Proof of possession: a request signed by the iou key that earns a session
[mac](#mac), so later requests need no signature.

### provider

One of the [subbit](#subbit) [participant](#participant)s, the other being the
[consumer](#consumer). The provider is providing the service, and is recompensed
for it via Subbit.xyz. The provider receives [iou](#iou)s from the consumer for
[bit](#bit) of service. The provider does the [step](#step) [sub](#sub), and
[settle](#settle).

### settle

A [step](#step) done by the [provider](#provider) to a [closed](#closed)
[subbit](#subbit). It is akin to [sub](#sub), but is effectively the ultimate
sub. The result is [settled](#settled) subbit.

### settled

From this [stage](#stage), the only eligible [step](#step) is an [end](#end).

### signing key

Ed25519 signing key. This is the preferred term over 'secret key' or 'private
key'.

### stage

A [subbit](#subbit) stage relates to it's L1 state. A subbit (that
[staged](#staged)), begins [opened](#opened), then [steps](#step) to
[closed](#closed) and possibly [settled](#settled).

### staged

A [subbit](#subbit) is staged if it there is utxo that represents it on tip.
That is to say, it is staged if there is a utxo at tip representing its current
[stage](#stage). See also [unstaged](#unstaged)

### stamp

The consumer's client library (`subbit-stamp`) that authenticates requests to a
[gate](#gate) and keeps the consumer's view of what it has committed and spent.

### step

A Cardano transaction that either spends and/or outputs a utxo representing a
[subbit](#subbit) is said to step the subbit.

The term is used both for a specific step, and to mean a "type of step". For
example, we may say:

- "this tx steps this subbit" or
- "add is a step"

The steps are: [open](#open), [add](#add), [sub](#sub), [close](#close),
[settle](#settle), [elapse](#elapse), [end](#end).

### sub

A [step](#step) on an [opened](#opened) [subbit](#subbit) by the
[provider](#provider) that subs funds they are owed, and attested for by an
[iou](#iou). Note that this step does not change the stage.

### subbit

The barefaced re-branding of the more usual term "channel".

### tag

A [consumer](#consumer) determined byte string associated to a
[subbit](#subbit). The tag is included in what an [iou](#iou) signs, and so
allows for safe [iou key](#iou-key) reuse across subbits.

Warning: an iou is valid for the associated pair (iou-key, tag). Any subbit with
this pair may accept the iou, regardless of whether other fields such as
asset or provider are shared. This may be desirable in more exotic contexts,
but generally a consumer will choose the tag so that this pair is unique.

There is no need for the tag to be unique on its own.

### terms

What a provider publishes (`GET /v1/terms`, `/.well-known/subbit`) for a
[consumer](#consumer) to accept: validator script, [asset](#asset), provider key
hash, close period, confirmation depth, and the [catalog](#catalog).

### tx

Permissible shorthand for transaction. Plural: txs.

### unstaged

Any terminal [step](#step) ceases the subbit. A [subbit](#subbit) that is no
longer [staged](#staged) is ceased.

### utxo

Our preferred style of shorthand for unspent transaction output.

### verification key

Ed25519 verification key. This is the preferred term over 'public key'.
