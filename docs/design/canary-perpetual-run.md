---
title: "Canary: Endurance mode"
authors: "@waalge"
date: 2026-11-16
---

## Intro

To date, Canary has run bounded experiments:

- open N channels,
- run a fixed number of rounds
- Each agent has a pace per round usually configured via persona
- then tear everything down and exit.

From this we have gathered L2 throughput figures.
We have also exhausted both tx and block budgets (tx size and cpu/step budget respectively).

This proposal is to shape Canary for "Endurance" mode: modest L2 usage
while saturating L1 txs and blocks with diverse L1 steps.

## Changes Required

### L1 churn

A fresh seed per cycle is required.
Currently all consumers are instantiated at start.
We require staggering inits.

### Staggered generation

The current round loop is lockstep: every live consumer is asked for a want
in the same pass. We keep this in order to ochestrate tx building.
Each consumer should have random wants from cans.

Have a lower threshold per round. If number of opened drops
below threshold then generate new consumers.

### The orchestrator's round model itself

`Orchestrator::run_until_done` is built around `Round::Active(r)` with a
`max_rounds` ceiling, after which every agent is killed and the run moves to
`Round::Tidying` and exits.

We will allow `r` to be high or unbounded.
Canary has no signal handler today, so needs
`tokio::signal` wired to run a real tidy-and-exit instead of an orphaning
`kill`.

### Claim -> Canary refund mechanism

During a long run, funds should go from claim wallet to canary wallet.
(Orchestrated via Canary).

### Monitoring

**Resource ceiling.** An unbounded run needs an explicit answer to "what
happens if it slowly leaks memory/file descriptors/disk" over days, not
just correctness over a few hundred rounds -- worth a dedicated soak-test
pass once the above is built, not assumed for free.

### L2

L2 behaviour needs to see 1 saturated claim txs every ~10s.

## Proposed config surface

New fields alongside the existing `personas`/`pace`/etc. (exact names
negotiable):

- `spawn_theshold` - when to generate new consumers
- `spawn_distribution` - the distribution of consumers spawned

Details to be established.

## Non-goals

- Not a throughput benchmark -- the severity ladder already owns that job
  and should keep using firehose pacing.
- Not trying to simulate realistic _traffic shape_ (diurnal patterns, bursty
  real-world load) -- "steady and continuous" is the whole ask here, not
  "realistic."
- Not proposing to change anything about `subbit-gate`/`subbit-claim`
  themselves -- this is purely about how canary drives L1/L2 activity over
  time.
