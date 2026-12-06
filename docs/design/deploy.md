---
title: "Deploy: provider config and ad-hoc deployment"
authors: "@waalge"
date: 2026-12-04
---

## Intro

A provider is three services: `subbit-index`, `subbit-gate`, `subbit-claim`, plus the
optional Echo demo (`echo-server`, `echo-proxy`) and the static console app. This doc covers
how their config is written and checked, and how they are run on a test host.

Two rules shape it:

- **Each value has one owner.** Config splits by who decides it:
  - _identity and tuning_ (network, Floe, validator, provider key, terms, catalog, polling)
    is the provider's: it lives in the service TOMLs, written by `subbit-gate-setup`;
  - _wiring_ (listeners, the URLs services reach each other on, db paths) is the
    deployer's: it comes from one Nix ports table, `nix/ports.nix`, as env, in both the
    stack and the systemd units. The TOMLs never hold it.
- **Services are defined once.** The NixOS module is the only definition of how a service
  runs. Ad-hoc deployment installs the units that module generates, temporarily.

## Config

### Files

A config dir holds a base, `{index,gate,claim}.toml` and `secrets/*.key`, one 32-byte hex
key per file, referenced from the TOMLs as `<name>_file` paths relative to the TOML
(`subbit_config`). A scenario dir holds overlays with the same names; a missing overlay
file is an empty layer.

| Secret             | Used by                       | Note                              |
| ------------------ | ----------------------------- | --------------------------------- |
| `gate-mac.key`     | gate `mac_key`                |                                   |
| `provider.key`     | claim `keyring.keys.provider` | its hash is gate `terms.provider` |
| `claim-wallet.key` | claim `wallet_key`            | fund it: fees, collateral         |

### `subbit-gate-setup`

A second binary in `packages/gate` (feature `setup`), depending on `subbit-index`,
`subbit-claim` and `subbit-tx`. Building against their config types is what keeps it from
drifting: a field change is a compile error here.

`setup <dir>` writes or updates the base. On a terminal it is a walkthrough; with
`--defaults`, or without a terminal, it takes each value from its flag, else the dir's
files, else the default, keeps existing keys and generates missing ones, and fails naming
the flag when a value has none.

- Walkthrough, in order: network, Floe endpoint (preprod has a default); the three
  secrets, each keep / generate / enter (hex), showing what a key implies (provider hash,
  claim wallet address) and confirming a replacement; claim's `ref_script_host` and
  `change_address` (claim's own wallet, existing, or entered); the offer
  (`terms.close_period`, `confirmation_depth`, `min_iou_amount`; each has a flag); the
  catalog, shown, not asked (edited in the TOML). Keys are never taken as flags or env.
- Nothing is written until the review is confirmed (declining exits 0); the plan is
  computed in full first, so a failed run leaves the dir as it was. Then keys, then
  configs, then `check`'s summary.
- Secrets: `0600`, `secrets/` `0700`. A replaced key file moves to
  `<name>.key.old-<unix secs>`, never deleted.
- On a re-run, existing files, read raw (no secret needed), give the defaults;
  everything else in them (tuning, catalog) is kept.
- Derived, never asked: validator hash and `min_ada_buffer` (from `subbit_tx`),
  `terms.network`, `terms.script`, `terms.provider` (the provider key's hash).
- Each config is built by its own crate's constructor (`subbit_index::Config::new`,
  `subbit_gate::Config::new`, `subbit_claim::Config::new`), which takes only the joined
  inputs and defaults the rest. The setup tool collects inputs; it does not know a
  service's defaults.
- Wiring keys are not written (see below).
- A file holds only what differs from its type's default, and what the type requires.
  Tuning (polling, thresholds, limiter, db buffers, dialects) has serde defaults, so a
  changed default in code reaches every config; the commercial `terms` do not, so the
  offer is always written out. Re-running drops comments, never values.

`check <dir> [--overlay <dir>] [--json]` loads each service's layered config exactly as the
service does, with placeholder wiring, then checks what spans files:

- one network: claim `network` = gate `terms.network`; claim's addresses on that network
  (mainnet or testnet: an address does not tell preprod from preview);
- one Floe: index `cardano.endpoint` = claim `floe.endpoint`;
- validator: index `cardano.validator_hash` = gate `terms.script` = `subbit_tx::VALIDATOR`;
  index `min_ada_buffer` = `subbit_tx::MIN_ADA_BUFFER`;
- provider: gate `terms.provider` = hash of claim's provider key;
- depth: gate `finality_depth` <= index `retained_depth`;
- no layer sets a wiring key.

It reads files only, never env, so a local env cannot hide a bad file. It reports every
failure, not the first, and exits non-zero on any. `--json` prints
`{network, floe, validator, provider, claim_wallet_address, secrets: {index: [], gate:
[path], claim: [path]}}`, secret paths absolute; `just push` copies exactly these.

The stack runs `check` as `config-check` before any provider. It replaces the services'
`init` subcommands and the stack's `base.sh` and `secrets.sh`.

### Wiring

Set by the deployer, as env, from `nix/ports.nix`:

| Service    | Keys (env, after the prefix)                             |
| ---------- | -------------------------------------------------------- |
| index      | `LISTEN`, `TELEMETRY__LISTEN`                            |
| gate       | `LISTEN`, `METRICS__LISTEN`, `INDEX__URL`, `DB__DB_PATH` |
| claim      | `SERVER_ENDPOINT`, `TELEMETRY__LISTEN`                   |
| echo-proxy | `LISTEN`, `UPSTREAM`, `SUBBIT__GATE` (no config file)    |

A service run on its files alone fails on the missing key, by name.

### Canary

Not a provider service, so not in `setup`. `canary init <dir>` writes `canary.toml`'s
identity (network, Floe) and `secrets/{canary-seed,canary-wallet}.key`, and prints the
wallet address. Its gate and index URLs are wiring.

## Units

Both modules import `nix/nixos/wiring.nix`: `services.subbit.{host, ports}`, `ports`
defaulting per entry from `nix/ports.nix`.

`nixosModules.provider`:

- `services.subbit.provider.{enable, configDirectory, overlayDirectory}`, and per service
  `enable` (default on), `package`, `environment` (over the wiring). `configDirectory`
  defaults to `/etc/subbit/provider`, `overlayDirectory` to its `overlay/`.
- `ExecStart`: `--config <dir>/<svc>.toml --config <overlay>/<svc>.toml`; wiring as env.
- One user, `subbit`, for the three: they share one config dir and its secrets, so
  per-service users would isolate nothing. A `StateDirectory` each; hardening. Configs and
  secrets are owned by `subbit`, `0600`.
- gate wants and follows index, claim gate: starting one starts what it needs.

`nixosModules.echo`: listeners as env, no config file (`--config /dev/null`).
`DynamicUser`: stateless and secretless, so a static user would own nothing. The proxy
follows the gate when the provider is on the host, without wanting it.

## Ad-hoc deployment

For testing, on any systemd host with Nix. Two jobs, each with the tool made for it; the
`justfile`'s recipes are a line or two each (`deploy/README.md`).

**Files** (`just push`): `check DIR --json`, then rsync of the three configs and the
secrets they reference (from `check`'s `secrets`; nothing else in DIR, such as canary's
keys) to `/etc/subbit/provider/`, owned by `subbit`. A scenario overlay goes to
`overlay/`, or `overlay/` is removed. Local wins: a host copy that differs is drift.
Running services are restarted.

**Services** (`just up`, `just down`): `packages.adhoc-deploy` (`nix/adhoc-deploy.nix`)
evaluates a minimal NixOS system importing both modules, all enabled, and collects:

```
units/subbit-{index,gate,claim,echo-server,echo-proxy}.service
sysusers.d/subbit.conf     the user, for systemd-sysusers
app                        the console app
manifest.json              {rev, host, ports, units}
bin/activate [UNIT...]     (`app`: no restart) sysusers; units linked into /run/systemd/system; app linked at
                           /var/www/subbit-xyz/app; GC root; /run/subbit-adhoc; restart
bin/deactivate             stop and unlink all; keeps user, configs, secrets, state
bin/check                  the host's configs, as this bundle's gate reads them; `push` runs it
                           before restarting anything
```

The units are the modules' own (`config.systemd.units.<name>.unit`), so ad-hoc and NixOS
cannot disagree on how a service runs. Everything under `/run` goes on reboot.

## Production

The same modules imported into a host's NixOS config, with secrets provisioned by the
host. Not built out yet.
