<div align="center"> <img src="./.assets/logo.png" alt="subbit-xyz-logo" height="200"/> </div>

# Subbit.xyz

> Cardano's Featherweight L2

## About

Subbit.xyz provides a tiny wrapper around services to make them _trustless
subscriptions_. Fund a channel on Cardano, then pay with signed IOUs instead
of a transaction per request.

For more about Subbit.xyz, check out the [site](https://subbit.xyz) for an
overview.

Status: alpha, under active development. Test funds only.

## Try it

Follow the [Echo setup](examples/echo/README.md) to prepare the local Amaru/Floe
devnet, then run `nix run .#echo-stack` (or `./examples/echo/run.sh` without Nix).
Open [localhost:6432](http://127.0.0.1:6432/) to try Echo on the private chain.
The stack starts Index, Gate, and Claim and funds the local test wallets.

## Repo

This repo uses flakes. If you don't use flakes, you'll want Rust and Aiken on
path along with other dependencies -- see `flake.nix` for the full list.

```
$ tree -L 1
.
├── aiken     # Aiken on-chain validators
├── docs      # ADRs, designs, glossary, backlog
├── examples  # Example integrations (echo demo, vanilla + x402)
├── packages  # Rust workspace: gate, console, canary, etc.
├── flake.lock
└── flake.nix
```

## Orientation

- **`packages/`** -- a mostly Rust workspace.
  - Provider side: `gate` (L2 request authentication/accounting, run as an axum
    service), `gate-client`, `claim` (settles channels on L1, spawned
    independently of `gate`), and the chain indexer `subbit-index` (plus
    `mock-index`, and `subbit_index::fake` for tests).
  - (Mostly) Consumer side: `console` (wallet + tx-building engine and CLI -- the
    shared library the CLI, wasm web UI, and `canary` all build on) and
    `stamp` (the client-side library that authenticates requests against a
    `gate`).
  - Shared: `core`, `cost`, `config`, `tx`, `wallet`, `floe`, `telemetry`,
    `l1-dto`, `l2-dto`, `gate-dto`, `index-dto-http`, `index-client`, `build-info`.
  - Testing: `canary` (load-test/e2e harness against real Cardano preprod --
    see `docs/design/canary.md`, `results.md`), `conformance` (Aiken/Rust cross-checks).
- **`docs/`** -- `adrs/` (design decisions and their rationale), `design/`
  (specs and component designs), `glossary.md` (shared terminology),
  `backlog.md` (open work).
- **`examples/echo`** -- a minimal echo service, with and without Subbit
  wrapping it, in both the vanilla and x402 dialects.

## Running `canary`

`canary` runs as an app of the process-compose stack, on Cardano preprod by default.
See the [stack guide](stack/README.md).

## Deployment

`subbit-gate-setup` writes and checks a provider's configs. The flake provides NixOS
modules for the provider and the Echo demo, and `just push/up/down` runs their units on a
test host. See [`deploy/README.md`](deploy/README.md).
[Production deployment](docs/design/deploy.md#production) isn't built out yet.

## Using Subbit.xyz

If you think Subbit.xyz is a good fit for your needs, please get in touch via
a github issue, or otherwise.

While we're still cooking is a great time to share potential applications.

For opening and managing channels, see the [console guide](packages/console/README.md).

## Catalyst & partners

Subbit.xyz was built with the support of a
[Project Catalyst](https://projectcatalyst.io) F13 proposal, now concluded.
We're very grateful for that support, and for our partners and the wider
community who backed it along the way.

![kompact-io-logo](./.assets/kompact-io-logo.svg)
![orcfax-logo](./.assets/orcfax-logo.svg)
![catalyst-logo](./.assets/catalyst-logo.webp)

[Kompact.io](https://kompact.io) · [Orcfax](https://orcfax.io) ·
[Project Catalyst](https://projectcatalyst.io)
