---
title: "Stack: a base plus apps"
authors: "@waalge"
date: 2026-12-09
---

## Intro

One process-compose stack runs everything local: a **base** (the network) plus any set of
**apps** on top. It replaces `canary-stack`, `echo-stack` and the standalone devnet.

```sh
STACK_NETWORK=devnet  STACK_APPS=echo        stack/bin/run.sh   # Echo demo
STACK_NETWORK=devnet  STACK_APPS=echo,canary stack/bin/run.sh   # Echo + load
STACK_NETWORK=preprod STACK_APPS=canary      stack/bin/run.sh   # today's canary stack
```

Non-nix users are first class: every binary is either built by cargo/npm from this repo or
fetched as a pinned release. Nix is a convenience, never a requirement.

## Launcher

`stack/bin/run.sh` is the only launcher. `nix run .#stack` is a wrapper that puts the
nix-built binaries on `PATH` and execs it. Every process finds binaries by name, so the
`portable` vs store-path split in `nix/*-stack.nix` goes away.

`run.sh`:

1. resolves binaries: `$STACK_BIN`, else `target/release`, else `target/debug`; fetched
   binaries from `stack/.state/bin` (see [Pins](#pins));
2. selects the fragments and config layers, then checks the prerequisites;
3. creates the run directory, sets `runs/current` and exports the config layers and log env;
4. execs `process-compose -f stack/compose/<network>.yaml -f stack/compose/provider.yaml
-f stack/compose/<app>.yaml ...`.

process-compose merges the files. Fragments are generated from nix (one source for
`nix/ports.nix`), checked in, and kept in sync by the nix-sync hook.

On-demand jobs (`smoke`, `canary-tidy`) are `disabled: true`; start them from the TUI
(`F7`). Nothing stops the stack except the user or a failing one-shot.

## Fragments

| Fragment   | Processes                                                                                          |
| ---------- | -------------------------------------------------------------------------------------------------- |
| `devnet`   | `devnet-seed` (one-shot) → `amaru` → `floe` → `devnet-ref` (one-shot) → `chain-ready`              |
| `preprod`  | none: Floe is remote                                                                               |
| `provider` | `setup` → `subbit-index`, `subbit-gate`, `subbit-claim`                                            |
| `canary`   | `canary-init`, `canary`, `canary-tidy` (on demand), VictoriaMetrics, `canary-stats`, `vm-snapshot` |
| `echo`     | `echo-server`, `echo-proxy`, `console`, `smoke` (on demand)                                        |

Cross-fragment dependencies name a process that every base provides: `provider` depends on
a `chain-ready` one-shot, which on devnet waits on `devnet-ref` and on preprod is a probe
of Floe.

## Configuration

Three layers, each loaded over the previous:

1. **base**: `stack/<network>/<service>.toml`, plus `secrets/` (gitignored);
2. **app / scenario**: `stack/scenarios/<name>/<service>.toml` (canary), or
   `stack/apps/<app>/<service>.toml` (echo's gate terms and catalog);
3. **run**: `stack/.state/runs/current/<service>.toml`, values that exist only once a
   chain is up, e.g. devnet's profile path and wallet keys. Written by `devnet-seed`;
   absent on preprod.

Service tuning (poll intervals, claim thresholds) lives in these files, not in env
overrides in nix. Env in fragments is wiring only: listen addresses and URLs from
`ports.nix`.

## Devnet

A fresh chain every launch (Amaru's forging window makes old chains unusable); keys in
`stack/devnet/secrets/` persist across launches. Chain state lives in the run dir.

- `devnet-seed` (`stack/bin/devnet.sh seed`): `amaru-seed` writes the Amaru chain and ledger
  stores, `profile.json` (network params, clock, protocol parameters, anchor) and Floe's seed
  archives (`snapshots/testnet_42/`). Stack-side key generation adds the wallets. It writes
  the run layer: `devnet_profile` for claim and canary, and each service's wallet key.
- `amaru`, `floe`: `stack/bin/devnet.sh`, with readiness probes (Amaru's
  `peer probe --tip` past the seed tip; Floe's `/health` `.run.phase == "volatile"`).
- `devnet-ref`: a one-shot that splits the funder's genesis output into freshly generated
  `claim`, `consumer` (Echo) and `canary` wallets, then publishes the validator reference
  script from claim (`subbit-console reference upload`), before claim starts. Genesis outputs
  are coin-only, so the script can't be seeded.

## Echo

- `console`: darkhttpd serving a dev build of `packages/app` (`npm run build:e2e`; nix
  package `subbit-app-dev`) and a `dev-store.json` beside it, written by the console CLI:
  devnet config, the consumer key imported, the Echo provider added. The user loads it
  from **Settings → Data → Load test store**. The production app carries no devnet code.
- `smoke`: a script over existing clients. The console CLI opens a channel with the
  consumer key and emits the stamp setup; `echo-client` sends one paid `/echo/flat`;
  the script polls claim's `/landed` for the `Sub`. It leaves the stack running.

## Pins

Subbit owns `stack/assets.json` (URL + sha256 per asset, per platform for devnet tools).
Explicit setup via `bash stack/bin/prepare.sh devnet` checks hashes and installs into
`stack/.state/bin`; the optional Nix package `stack-devnet-tools` uses the same pins:

- `amaru`: upstream release tarball (`pragma-org/amaru`, `v10.11.20261210`);
- `floe`: `kompact-io/floe` release `v0.1.2`;
- `amaru-seed`: `kompact-io/amaru-seed` release `v0.1.1`. It seeds one funder wallet;
  `devnet-ref` splits those funds into the stack's three service wallets on chain.

Linux x86-64 only to start.

## Console CLI gaps

The engine already has both; the CLI only exposes them (no logic in UI skins):

- `config devnet <floe> <index> <profile.json>` (`Ctx::config_set_devnet`);
- `channels stamp-setup <keytag>` (`Ctx::stamp_setup`).

## Fixed on the way

Don't rediscover:

- Dialects run on any network; the gate once dropped x402 on devnet.
- Tx builders take `NetworkParameters`, never a network name (a name fell back to preprod's).
- Validity bounds stay within the forecast horizon (3k/f: 36 h public, 60 s devnet); Amaru
  refuses past it. Console `pick_bounds` caps a `Close` at now + horizon/2.
- The SDK pin evaluates with the supplied V3 cost model; older pins under-costed
  `equalsByteString` and Amaru refused Claim's `Sub`.
- The console finds a reference script at a provider's own address (`Ctx::references`).

`stack/README.md` is the user doc; this file is the plan and is deleted once landed.

## Order

1. Shared pins and explicit setup. Done; the launcher no longer fetches assets.
2. Fragments + `run.sh` composition; port canary onto it. Done, except `nix run .#stack`
   has never run.
3. Console CLI gaps. Done.
4. `devnet` fragment, seeded wallets, `devnet-ref`. Done.
5. `echo` fragment: console dev build + dev store, smoke. Done; browser flow verified
   2026-12-10.
6. Deletions, `stack/README.md`, backlog. Done.
