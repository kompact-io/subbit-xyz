# stack

## About

A process-compose stack for running tests and demos: a **base** (the network: `preprod`, or a
private `devnet`), the providers, and a set of **apps** on top (`canary`, `echo`). It is
comprised of:

- `chain-ready` (the base's: on preprod, a probe of Floe; on devnet, see [Devnet](#devnet));
- provider services: `subbit-index`, `subbit-gate`, `subbit-claim`;
- the consumer load generator: `canary`;
- the Echo demo: `echo-server`, `echo-proxy`, `console`, `echo-smoke` (see [Echo](#echo));
- auxiliary: `config-check` (`subbit-gate-setup check`, before the providers start),
  `canary-init` (fuels claim), `canary-tidy` (on demand), VictoriaMetrics, `canary-stats`,
  `vm-snapshot`.

The shared network and provider processes are in `examples/stack/compose/`.
Each example contributes its own `examples/<name>/stack.yaml`. The launcher
merges the shared fragments with every selected example fragment, so multiple
apps share one provider stack. These YAML files are the source of truth for Nix
and non-Nix users. `nix run ./examples#stack` provides the Nix-built tools and
runs `examples/stack/bin/run.sh` (see [Run](#run)).

## Setup

### Preamble

The stack runs a **scenario** on a **base**. By default it runs `smoke` on `preprod`. Keys,
and a funded wallet are required to make this work.

- The **base** is what a network and the provider's keys fix, and is the same for every
  test: Floe, the validator, the provider key, the wallets, addresses. One per network, in
  `examples/stack/<network>/`.
- A **scenario** is everything a test varies: what canary does, the terms and catalog it
  agrees to, how often the services poll, the gate's tuning. One dir per scenario, in
  `examples/canary/scenarios/<name>/`, usable on any base.

Each process loads its base file, then its scenario file over it (see
[Configuration](#configuration)).

```
examples/stack/
  <network>/               a base, e.g. preprod/
    index.toml             Floe, validator
    gate.toml              mac key, terms (identity, plus a starter offer)
    claim.toml             network, Floe, wallet and provider keys, addresses
    canary.toml            network, Floe, canary's keys
    secrets/*.key          gitignored: one 32-byte hex key per file
  bin/                     run.sh, and the stack's helpers
  compose/                 shared network/provider fragments and scrape config
  .state/                  gitignored: VictoriaMetrics data and runs/
examples/canary/
  scenarios/<name>/        Canary scenario config layers
  stats/                   dashboard and downloaded vendor assets
  stack.yaml               Canary processes and its smoke test
examples/echo/stack.yaml    Echo processes and its smoke test
examples/ddd/stack.yaml     DDD processes and its smoke test
```

`subbit-console` is needed only for the one-off steps below (funding, the reference
script): a cargo build in `target/` (`cargo build --release -p subbit-console`), or on
`PATH`.

### Configs

A base is four files, `examples/stack/$net/{index,gate,claim,canary}.toml`, and five keys in
`examples/stack/$net/secrets/` (see the [base reference](#base-reference)). The scenarios in
`examples/canary/scenarios/` already exist and run on any base. Two commands write a base:

```sh
subbit-gate-setup setup examples/stack/$net    # index, gate, claim; a walkthrough, or --defaults
canary init examples/stack/$net                # canary
```

`setup` walks through the network, Floe's gRPC endpoint (only preprod's is known), each
key (keep, generate, or enter one), claim's `ref_script_host` and `change_address`, and the
gate's offer, then writes nothing until you confirm its review. `--defaults` (or no
terminal) skips the walkthrough: flags, else the dir's values, else defaults. It derives
the rest from the code and the keys. Files hold only what differs from the code's
defaults, so a re-run keeps every value and key and drops only comments
([deploy.md](../docs/design/deploy.md#subbit-gate-setup) has the details).

`canary init`, and `setup` without a walkthrough, generate the keys they need if missing
and keep existing ones. Each key is 32 bytes, hex:

| File                | Used by                       | What                                   |
| ------------------- | ----------------------------- | -------------------------------------- |
| `gate-mac.key`      | gate `mac_key`                | keys gate's auth-token MACs            |
| `provider.key`      | claim `keyring.keys.provider` | the provider key: signs Sub/Settle     |
| `claim-wallet.key`  | claim `wallet_key`            | claim's wallet: fees and collateral    |
| `canary-seed.key`   | canary `l2_seed_hex`          | every consumer key derives from it     |
| `canary-wallet.key` | canary `wallet_skey`          | pays for every `Open`, and fuels claim |

Commit a changed `terms.provider` only if the key is meant to be shared.

`subbit-gate-setup check examples/stack/$net --overlay examples/canary/scenarios/<name>` checks a base under a
scenario: what must agree across files (see [values that must agree](#values-that-must-agree)),
and that no file sets what the stack sets by env. The stack runs it first, as
`config-check`, and starts no provider if it fails.

### Fund wallet

Canary's wallet funds all consumers.
It also can provide initial funds to subbit-claim if required.
It requires funds. On a testnet this can be done via the [faucet](https://docs.cardano.org/cardano-testnets/tools/faucet)).

`canary init` prints the address to fund. Alternatively, with subbit-console:

```sh
export SUBBIT_CONSOLE_PATH=$(mktemp -d)/store.json
subbit-console wallet import < examples/stack/$net/secrets/canary-wallet.key
subbit-console wallet address
```

### Upload script

Claim spends channels through the validator's reference script, looked up at
`ref_script_host` in the base's `claim.toml`, and refuses to start until one is there. If
there is none yet, publish one there from canary's wallet:

```sh
# If not already done, set a tmp store dir.
# export SUBBIT_CONSOLE_PATH=$(mktemp -d)/store.json
subbit-console config floe https://floe.kompact.io preprod # Only available on preprod atm
subbit-console wallet import < examples/stack/$net/secrets/canary-wallet.key
subbit-console reference upload --address <ref_script_host>
# Tidy if required
# rm -r "$(dirname "$SUBBIT_CONSOLE_PATH")"; unset SUBBIT_CONSOLE_PATH
```

`<ref_script_host>` is the base's `ref_script_host`, or claim's wallet address (printed by
`subbit-gate-setup`) if it is unset.

## Scenarios

A scenario is a dir of up to four files, one per process, each layered over that process's
base file. `canary.toml` is required; the others hold what the scenario sets for that
service. The base holds the network-fixed terms and a starter offer, and leaves polling
and tuning at the code's defaults, so in practice a scenario has all four. None holds keys or network details, so scenarios
can be committed and run on any base.

| File          | Holds                                                                                                       |
| ------------- | ----------------------------------------------------------------------------------------------------------- |
| `canary.toml` | consumers, personas, rounds: every key of `Scenario` in `examples/canary/src/config.rs`                     |
| `gate.toml`   | `terms.close_period`, `confirmation_depth`, `min_iou_amount`, `catalog`; `finality_depth`, `db`, `dialects` |
| `claim.toml`  | `poll_interval_secs`, `wait_interval_secs`, `min_total`, `min_single`, `panic_settle_ms`                    |
| `index.toml`  | `poll_interval_secs`                                                                                        |

**To make one**, copy a scenario and change what the test is about:

```sh
cp -r examples/canary/scenarios/smoke examples/canary/scenarios/slow-close
$EDITOR examples/canary/scenarios/slow-close/gate.toml      # e.g. terms.close_period = 600_000
STACK_SCENARIO=slow-close nix run ./examples#stack        # or examples/stack/bin/run.sh
```

- The terms and catalog are part of the test: canary reads them from the gate's
  `GET /v1/terms` and agrees to them. Each persona's `levels` must be tiers the catalog
  lists (`m` is `/roman/m`).
- Changing the terms (`close_period`, say) changes which channels are this provider's. Run
  `canary-tidy` under the scenario that opened the channels.
- A table merges key by key with the base's (a scenario's `[terms]` keeps the base's
  `terms.provider`); a list, like `catalog`, replaces the base's whole.
- A scenario kept out of git can live anywhere: `STACK_SCENARIO=path/to/dir` (anything with
  a `/` is a path).
- To try one value without a new scenario, set it by env for one run:
  `SUBBIT_GATE_DB__BUFFER__MAX_PENDING=5000000 nix run ./examples#stack`.

## Run

```sh
nix run ./examples#stack                              # canary's smoke on preprod, with the TUI
nix run ./examples#stack -- -t=false                  # headless
STACK_SCENARIO=firehose-8-8 nix run ./examples#stack
STACK_NETWORK=<network> STACK_APPS=<app>,<app> nix run ./examples#stack
```

Without nix, `examples/stack/bin/run.sh` takes the same env and process-compose's arguments
(`examples/stack/bin/run.sh -t=false`).

- `STACK_NETWORK` is the base, by default `preprod`: config in `examples/stack/<network>/`, its
  processes in `examples/stack/compose/<network>.yaml`.
- `STACK_APPS` is a comma-separated list of apps, by default `canary`, each a
  `examples/<app>/stack.yaml`.

- `STACK_SCENARIO`, with canary, is a dir under `examples/canary/scenarios/` (or a path to one), by
  default `smoke`. It runs when the stack starts, and canary exits when it is done.
- `STACK_CPUS_*` pin the processes to cpus; off by default (see
  [Benchmarking](#benchmarking)).

Launch from anywhere in the repo: paths are relative to its root. Each launch starts a new
run (see [Observation](#observation)), so talk to a running stack with `process-compose`
itself.

Everything listens on `127.0.0.1`:

| Process           | Service                      | Health / metrics                  |
| ----------------- | ---------------------------- | --------------------------------- |
| `subbit-index`    | 7823                         | 9823                              |
| `subbit-gate`     | 7822                         | 9822 (`/metrics`; health on 7822) |
| `subbit-claim`    | none                         | 9824                              |
| `canary`          | none                         | 9825 (`/metrics` only)            |
| `victoriametrics` | 8428                         | 8428 (`/health`)                  |
| `canary-stats`    | 7826                         | none                              |
| `echo-proxy`      | 6432                         | none                              |
| `echo-server`     | 3246                         | none                              |
| `console`         | 6433                         | none                              |
| `amaru` (devnet)  | 18420 (peer), 18421 (submit) | none                              |
| `floe` (devnet)   | 18422 (gRPC), 18423 (HTTP)   | 18424 (`/health`)                 |

Process wiring and ports are defined directly in the shared and per-example
process-compose YAML fragments.

The gate's db is per run (`<run>/gate.redb`): canary derives its keytags from its seed, so
a db kept across runs would count an old channel's spent against a new one with the same
keytag.

### Without nix

`examples/stack/bin/run.sh` is what `nix run ./examples#stack` runs, with the repo's cargo builds and tools
from `PATH`. It needs:

- the subbit binaries, built with cargo (`rust-toolchain.toml` pins the toolchain, so
  rustup fetches it):

  ```sh
  cargo build --release -p subbit-index -p subbit-gate -p subbit-claim -p subbit-canary -p subbit-console
  ```

  `run.sh` finds them itself: in `target/release`, else `target/debug`, or in
  `STACK_BIN=<dir>`. It says which it uses.

- [process-compose](https://github.com/F1bonacc1/process-compose),
  [VictoriaMetrics](https://github.com/VictoriaMetrics/VictoriaMetrics) (`victoria-metrics`)
  and [darkhttpd](https://github.com/emikulic/darkhttpd), on `PATH` (VictoriaMetrics is only
  needed for canary);
- `jq`, `curl`, and `taskset` (util-linux) if you pin cpus.

It checks for what the selected fragments run before starting anything, and names what is
missing. Before your first canary run (or after a dashboard pin changes), run
`bash examples/stack/bin/prepare.sh canary` to install the dashboard's uPlot into the gitignored
`examples/canary/stats/vendor/`. Setup uses `curl` and `sha256sum`; the launcher doesn't install
anything.

The process-compose YAML is directly editable; it is not generated by Nix or
rewritten by a pre-commit hook.

## Devnet

`STACK_NETWORK=devnet`: a private Amaru + Floe chain (magic 42, ~2 s blocks), funded at
genesis, so no faucet.

- Each launch seeds a fresh chain and wallets into `<run>/devnet/` (`devnet.sh seed`) and
  writes the [run layer](#configuration). Provider keys in `examples/stack/devnet/secrets/` persist.
- `amaru` → `floe` → `devnet-ref` (splits the genesis funds and publishes the reference
  script) → `chain-ready`.
- On Linux x86-64, `bash examples/stack/bin/prepare.sh devnet` installs the three pinned release
  binaries into `examples/stack/.state/bin`. You can instead put compatible `amaru`, `floe`, and
  `amaru-seed` binaries on `PATH`, which takes precedence. `amaru-seed` also writes Floe's
  seed archives (`snapshots/testnet_42/` in the run dir).
- On Nix, the optional `stack-devnet-tools` package supplies the same pins without a
  separate download step. `examples/stack/assets.json` holds this repo's pins for both paths.

```sh
STACK_NETWORK=devnet STACK_APPS=echo nix shell ./examples#stack ./examples#stack-devnet-tools -c stack
```

## Echo

```sh
cargo build --release -p subbit-index -p subbit-gate -p subbit-claim -p subbit-console \
  -p subbit-examples-echo-server -p subbit-examples-echo-proxy -p subbit-examples-echo-client
STACK_NETWORK=devnet STACK_APPS=echo examples/stack/bin/run.sh
```

The [Echo demo](../examples/echo/README.md) behind the gate, plus subbit-app at
`http://127.0.0.1:6433/`. It needs an e2e build (`cd packages/app && npm run wasm && npm run
build:e2e`, or `STACK_APP_DEV`).

- **Browser:** Settings → Data → **Load test store**, open a channel to `echo`, **Copy stamp
  setup**, paste it into the Echo page (`http://127.0.0.1:6432/`).
- **`echo-smoke`**: one paid request from the CLI, then waits for claim's `Sub`. It starts
  automatically when Echo is selected and its dependencies are ready. It shares the browser's
  wallet: don't run both at once.

## Canary

Canary is a consumer only. It is given the gate's and the index's URLs; the provider's key,
close period and catalog come from the gate's `GET /v1/terms`, which canary checks before it
starts.

- **Output.** One JSON event per line (the message is the event name; `stopped` ends every
  run), and Prometheus series prefixed `canary_` on `/metrics`.
- **Stopping.** `process-compose process stop canary` interrupts it (SIGINT). Its channels
  stay open.
- **Tidying.** `process-compose process start canary-tidy` takes every channel of canary's
  keys to its end with consumer steps only: it closes, then waits for claim to settle or for
  the close period to pass. The providers must stay up while it runs. Canary refuses to start
  while any of its channels is on chain.

## Observation

- **Metrics.** VictoriaMetrics scrapes the four `/metrics` endpoints every 2 s, one job
  per process (`job` label = the process name), and keeps 7 days in `examples/stack/.state/vm`.
  Every service also reports its own `process_cpu_seconds_total`,
  `process_resident_memory_bytes`, `process_open_fds`, `process_threads` and
  `process_start_time_seconds` (from `subbit-telemetry`, Linux only). VMUI is at
  `http://127.0.0.1:8428/vmui`.
- **canary-stats.** `http://127.0.0.1:7826/`: a static uPlot page (`examples/canary/stats/`)
  whose charts are PromQL queries against VictoriaMetrics; `(?)` on a chart shows its
  queries. Ranges: the last 15 min, 1 h, 6 h, or the last canary process (`run`).
  `?vm=<url>` points it at another VictoriaMetrics, such as a reloaded archive.
- **Runs.** Each launch is a run: `examples/stack/.state/runs/<UTC>-<network>-<apps>[-<scenario>]/`, with
  `runs/current` pointing at it. Each process writes its own lines there as
  `<process>.log`. When canary ends (done, failed or stopped), `vm-snapshot` copies a
  VictoriaMetrics snapshot into `<run>/vm`. Reload it on its own with
  `victoria-metrics -storageDataPath=examples/stack/.state/runs/<run>/vm -httpListenAddr=127.0.0.1:8429`
  and open `canary-stats` with `?vm=http://127.0.0.1:8429`.

## Configuration

Each process loads its config with `subbit-config`, in this order (later wins):

1. **files**: each `--config`, in order. The stack passes one per layer in
   (`examples/stack/bin/layered.sh`): the base, `examples/stack/<network>/<name>.toml`; each app's (canary:
   the scenario's, `<scenario>/<name>.toml`; Echo: `examples/echo/config/<name>.toml`, DDD:
   `examples/ddd/stack/<name>.toml`); then
   the run's, `examples/stack/.state/runs/current/<name>.toml`. A missing file is an empty layer.
   Tables merge key by key and anything else is replaced whole. The gate's catalog is a
   table keyed by route (`[terms.catalog.resources."/echo/flat"]`), so each layer adds
   routes over the base's `"/{*rest}"` catch-all.
2. **env**: under the binary's own prefix (`SUBBIT_INDEX_`, `SUBBIT_GATE_`, `SUBBIT_CLAIM_`,
   `SUBBIT_CANARY_`), always read, with `__` for nesting: `SUBBIT_GATE_METRICS__LISTEN`
   sets `metrics.listen`. The stack sets only how processes connect this way: listen
   addresses, URLs between them, and the gate's per-run db path.

**File references.** In any layer, `<key>_file = "<path>"` sets `<key>` to the file's
contents, whitespace trimmed. A relative path is from the TOML that sets it, or from the
working directory when set by env. A layer may set `<key>` or `<key>_file`, not both;
across layers the later wins, whichever form. Every secret in the configs is a file
reference. A literal still works, e.g. for a one-off:
`SUBBIT_GATE_MAC_KEY=<hex>`.

## Base reference

What `subbit-gate-setup setup` and `canary init` write. Keys the stack sets by env are
listed so you leave them out: `check` refuses a file that sets them.

| File          | Key                                                   | Value                                                               |
| ------------- | ----------------------------------------------------- | ------------------------------------------------------------------- |
| `index.toml`  | `cardano.endpoint`                                    | the network's Floe                                                  |
|               | `cardano.validator_hash`                              | `subbit_tx::VALIDATOR`                                              |
|               | `cardano.min_ada_buffer`                              | `subbit_tx::MIN_ADA_BUFFER`                                         |
|               | `listen`, `telemetry.listen`                          | stack: set by env                                                   |
| `gate.toml`   | `mac_key_file`                                        | `secrets/gate-mac.key`                                              |
|               | `terms.network`                                       | `Preprod`, `Preview` or `Mainnet`                                   |
|               | `terms.script`                                        | `subbit_tx::VALIDATOR`                                              |
|               | `terms.provider`                                      | hash of `secrets/provider.key`                                      |
|               | `terms.{asset,close_period,confirmation_depth,…}`     | the offer: a starter, set per scenario                              |
|               | `listen`, `metrics.listen`, `index.url`, `db.db_path` | stack: set by env                                                   |
| `claim.toml`  | `network`                                             | as `terms.network`                                                  |
|               | `wallet_key_file`                                     | `secrets/claim-wallet.key`                                          |
|               | `keyring.keys.provider_file`                          | `secrets/provider.key`                                              |
|               | `floe.endpoint`                                       | the network's Floe                                                  |
|               | `ref_script_host`                                     | address of the validator's reference script; default claim's wallet |
|               | `change_address`                                      | where claimed funds go; default claim's wallet                      |
|               | `server_endpoint`, `telemetry.listen`                 | stack: set by env                                                   |
| `canary.toml` | `network`                                             | as `terms.network`                                                  |
|               | `floe_endpoint`                                       | the network's Floe                                                  |
|               | `l2_seed_hex_file`                                    | `secrets/canary-seed.key`                                           |
|               | `wallet_skey_file`                                    | `secrets/canary-wallet.key`                                         |
|               | `gate_url`, `index_url`, `telemetry.listen`           | stack: set by env                                                   |

### Values that must agree

| What          | Where                                                              | Checked                            |
| ------------- | ------------------------------------------------------------------ | ---------------------------------- |
| network       | gate `terms.network`, claim `network`                              | `check`                            |
|               | canary `network`                                                   | canary vs gate at startup          |
| Floe          | index `cardano.endpoint`, claim `floe.endpoint`                    | `check`                            |
| validator     | index `cardano.validator_hash`, gate `terms.script`, the code      | `check`                            |
| provider      | gate `terms.provider` = hash of claim's `keyring.keys.provider`    | `check`                            |
| history depth | index `retained_depth` ≥ gate `finality_depth`                     | `check`; gate also stays unready   |
| priced routes | scenario canary personas' `levels` ⊆ scenario gate `terms.catalog` | no: spends on unlisted routes fail |

## Benchmarking

Processes run wherever the OS puts them unless pinned. On a machine with mixed cores (P and
E, hyperthreading) benchmarks are erratic without pinning, so give each group its own cpus
at launch, in `taskset -c` syntax:

| Env var                | Pins                                          |
| ---------------------- | --------------------------------------------- |
| `STACK_CPUS_PROVIDERS` | `subbit-index`, `subbit-gate`, `subbit-claim` |
| `STACK_CPUS_CANARY`    | `canary`, `canary-tidy`                       |
| `STACK_CPUS_OBSERVE`   | VictoriaMetrics, `canary-stats`               |

A group whose var is unset is not pinned. The laptop the stack was set up on used:

```sh
STACK_CPUS_PROVIDERS=0-1 STACK_CPUS_CANARY=4-11 STACK_CPUS_OBSERVE=2-3 \
  STACK_SCENARIO=firehose-8-8 nix run ./examples#stack
```

Keep the observation off the providers' cpus, so it never competes with what it measures,
and run builds during a benchmark on the observation's (`taskset -c 2-3 nix build ...`).
