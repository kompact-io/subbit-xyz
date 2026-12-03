# stack

## About

A process-compose stack for running tests. It is comprised of:

- provider services: `subbit-index`, `subbit-gate`, `subbit-claim`;
- the consumer load generator: `canary`;
- auxiliary: `canary-init` (fuels claim), `canary-tidy` (on demand), VictoriaMetrics,
  `canary-stats`, `vm-snapshot`.

It is defined in `nix/canary-stack.nix`. Nix users run it with `nix run .#canary-stack`;
everyone else with `stack/bin/run.sh`, which runs the same stack from
`stack/process-compose.yaml` (see [Run](#run)).

## Setup

### Preamble

The stack runs a **scenario** on a **base**. By default it runs `smoke` on `preprod`. Keys,
and a funded wallet are required to make this work.

- The **base** is what a network and the provider's keys fix, and is the same for every
  test: Floe, the validator, the provider key, the wallets, addresses. One per network, in
  `stack/<network>/`.
- A **scenario** is everything a test varies: what canary does, the terms and catalog it
  agrees to, how often the services poll, the gate's tuning. One dir per scenario, in
  `stack/scenarios/<name>/`, usable on any base.

Each process loads its base file, then its scenario file over it (see
[Configuration](#configuration)).

```
stack/
  <network>/               a base, e.g. preprod/
    index.toml             Floe, validator
    gate.toml              mac key, terms.network/script/asset/provider
    claim.toml             network, Floe, wallet and provider keys, addresses
    canary.toml            network, Floe, canary's keys
    secrets/*.key          gitignored: one 32-byte hex key per file
  scenarios/<name>/        a scenario, e.g. smoke/
    canary.toml            what canary does
    gate.toml              the rest of the terms, the catalog, tuning
    claim.toml             polling, claim thresholds
    index.toml             polling
  bin/                     scripts: base.sh, secrets.sh, run.sh, and the stack's helpers
  process-compose.yaml     the stack for run.sh; generated, see Run
  victoriametrics.yml      its scrape config; generated
  canary-stats/            the dashboard page
  .state/                  gitignored: VictoriaMetrics data and runs/
```

There is some coupling between config files to be aware of. See below.

The scripts need `git`, `jq` and `openssl` on `PATH`, and `subbit-console`: a cargo build
in `target/` (`cargo build --release -p subbit-console`), or on `PATH`. See
[Without nix](#without-nix).

### Configs

A base is four files, `stack/$net/{index,gate,claim,canary}.toml` (see the
[base reference](#base-reference)). The scenarios in `stack/scenarios/` already exist and
run on any base. There are three ways to write a base.

**With the script** (recommended):

```sh
stack/bin/base.sh $net --floe <url>
```

It writes the four files: the network, the Floe endpoint, and the validator hash (from
`packages/tx/plutus.json`). Existing files are kept unless `--force`. Its options:

- `--network <preprod|preview|mainnet>`: by default the dir name.
- `--floe <url>`: Floe's gRPC endpoint; only preprod's is known.
- `--ref-script-host <addr>`, `--change-address <addr>`: where claim finds the validator's
  reference script, and where claimed funds go. Both default to claim's own wallet.

**From a template.** Each binary's `init` writes a starter config with every key and its
default:

```sh
subbit-index --config /tmp/index.toml init
subbit-gate  --config /tmp/gate.toml  init
subbit-claim --config /tmp/claim.toml init
```

Keep only the base keys (the [base reference](#base-reference)) in `stack/$net/`; the rest
belong to scenarios. Canary has no `init`: copy `stack/preprod/canary.toml`.

**By hand**, from the [base reference](#base-reference) or a copy of `stack/preprod/`.

Either way, the configs point at their secrets by file, relative to the config:
`mac_key_file = "secrets/gate-mac.key"` sets `mac_key` from that file (see
[Configuration](#configuration)). The `init` templates do too. Those files are the next
step.

### Create the secrets

The base names five key files under `stack/$net/secrets/`:

| File                | Used by                       | What                                   |
| ------------------- | ----------------------------- | -------------------------------------- |
| `gate-mac.key`      | gate `mac_key`                | keys gate's auth-token MACs            |
| `provider.key`      | claim `keyring.keys.provider` | the provider key: signs Sub/Settle     |
| `claim-wallet.key`  | claim `wallet_key`            | claim's wallet: fees and collateral    |
| `canary-seed.key`   | canary `l2_seed_hex`          | every consumer key derives from it     |
| `canary-wallet.key` | canary `wallet_skey`          | pays for every `Open`, and fuels claim |

Each is 32 bytes, hex. Generate them with helper:

```sh
stack/bin/secrets.sh $net
```

It writes each missing key (existing ones are kept), sets `terms.provider` in
`stack/$net/gate.toml` to the provider key's hash, and prints the two wallets' addresses.
Commit a changed `terms.provider` only if the key is meant to be shared.

### Fund wallet

Canary's wallet funds all consumers.
It also can provide initial funds to subbit-claim if required.
It requires funds. On a testnet this can be done via the [faucet](https://docs.cardano.org/cardano-testnets/tools/faucet)).

`secrets.sh` will print the address to fund.
Alternatively, subbit-console cna be used.

```sh
export SUBBIT_CONSOLE_PATH=$(mktemp -d)/store.json
subbit-console wallet import < stack/$net/secrets/canary-wallet.key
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
subbit-console wallet import < stack/$net/secrets/canary-wallet.key
subbit-console reference upload --address <ref_script_host>
# Tidy if required
# rm -r "$(dirname "$SUBBIT_CONSOLE_PATH")"; unset SUBBIT_CONSOLE_PATH
```

`<ref_script_host>` is the base's `ref_script_host`, or claim's wallet address (printed by
`secrets.sh`) if it is unset.

## Scenarios

A scenario is a dir of up to four files, one per process, each layered over that process's
base file. `canary.toml` is required; the others hold what the scenario sets for that
service. The base holds only the network-fixed terms, and no catalog, polling or tuning,
so in practice a scenario has all four. None holds keys or network details, so scenarios
can be committed and run on any base.

| File          | Holds                                                                                                                  |
| ------------- | ---------------------------------------------------------------------------------------------------------------------- |
| `canary.toml` | consumers, personas, rounds: every key of `Scenario` in `packages/canary/src/config.rs`                                |
| `gate.toml`   | `terms.close_period`, `confirmation_depth`, `min_iou_amount`, `catalog`; `finality_depth`, `limiter`, `db`, `dialects` |
| `claim.toml`  | `poll_interval_secs`, `wait_interval_secs`, `min_total`, `min_single`, `panic_settle_ms`                               |
| `index.toml`  | `poll_interval_secs`                                                                                                   |

**To make one**, copy a scenario and change what the test is about:

```sh
cp -r stack/scenarios/smoke stack/scenarios/slow-close
$EDITOR stack/scenarios/slow-close/gate.toml      # e.g. terms.close_period = 600_000
STACK_SCENARIO=slow-close nix run .#canary-stack  # or stack/bin/run.sh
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
  `SUBBIT_GATE_LIMITER__CAPACITY=60000 nix run .#canary-stack`.

## Run

```sh
nix run .#canary-stack                       # smoke on preprod, with the TUI
nix run .#canary-stack -- -t=false           # headless
STACK_SCENARIO=firehose-8-8 nix run .#canary-stack
STACK_NETWORK=<network> nix run .#canary-stack
```

Without nix, `stack/bin/run.sh` takes the same env and process-compose's arguments
(`stack/bin/run.sh -t=false`).

- `STACK_SCENARIO` is a dir under `stack/scenarios/` (or a path to one), by default
  `smoke`. It runs when the stack starts, and canary exits when it is done.
- `STACK_NETWORK` is the base, a dir under `stack/`, by default `preprod`.
- `STACK_CPUS_*` pin the processes to cpus; off by default (see
  [Benchmarking](#benchmarking)).

Launch from anywhere in the repo: paths are relative to its root. Each launch starts a new
run (see [Observation](#observation)), so talk to a running stack with `process-compose`
itself.

Everything listens on `127.0.0.1`:

| Process           | Service | Health / metrics                  |
| ----------------- | ------- | --------------------------------- |
| `subbit-index`    | 7823    | 9823                              |
| `subbit-gate`     | 7822    | 9822 (`/metrics`; health on 7822) |
| `subbit-claim`    | none    | 9824                              |
| `canary`          | none    | 9825 (`/metrics` only)            |
| `victoriametrics` | 8428    | 8428 (`/health`)                  |
| `canary-stats`    | 7826    | none                              |

The gate's db is per run (`<run>/gate.redb`): canary derives its keytags from its seed, so
a db kept across runs would count an old channel's spent against a new one with the same
keytag.

### Without nix

`stack/bin/run.sh` runs `stack/process-compose.yaml`, the same stack as
`nix run .#canary-stack` but with the repo's cargo builds, tools from `PATH`, and every
helper from `stack/bin/`. It needs:

- the subbit binaries, built with cargo (`rust-toolchain.toml` pins the toolchain, so
  rustup fetches it):

  ```sh
  cargo build --release -p subbit-index -p subbit-gate -p subbit-claim -p subbit-canary -p subbit-console
  ```

  `run.sh` finds them itself: in `target/release`, else `target/debug`, or in
  `STACK_BIN=<dir>`. It says which it uses.

- [process-compose](https://github.com/F1bonacc1/process-compose),
  [VictoriaMetrics](https://github.com/VictoriaMetrics/VictoriaMetrics) (`victoria-metrics`)
  and [darkhttpd](https://github.com/emikulic/darkhttpd), on `PATH`;
- `git`, `jq`, `curl`, `sha256sum`, and `taskset` (util-linux) if you pin cpus.

It checks for all of them before starting anything, and names what is missing. On its
first run it fetches the dashboard's uPlot into `stack/canary-stats/vendor/` (gitignored),
at the version and hash nix pins.

`secrets.sh` finds `subbit-console` the same way: `target/release`, else `target/debug`,
else `PATH`, or `SUBBIT_CONSOLE=<path>`.

`stack/process-compose.yaml` and `stack/victoriametrics.yml` are generated from
`nix/canary-stack.nix`: don't edit them. The `nix-sync` pre-commit hook rewrites them on
every commit, so a change to the stack's definition reaches both ways of running it.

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
  per process (`job` label = the process name), and keeps 7 days in `stack/.state/vm`.
  Every service also reports its own `process_cpu_seconds_total`,
  `process_resident_memory_bytes`, `process_open_fds`, `process_threads` and
  `process_start_time_seconds` (from `subbit-telemetry`, Linux only). VMUI is at
  `http://127.0.0.1:8428/vmui`.
- **canary-stats.** `http://127.0.0.1:7826/`: a static uPlot page (`stack/canary-stats/`)
  whose charts are PromQL queries against VictoriaMetrics; `(?)` on a chart shows its
  queries. Ranges: the last 15 min, 1 h, 6 h, or the last canary process (`run`).
  `?vm=<url>` points it at another VictoriaMetrics, such as a reloaded archive.
- **Runs.** Each launch is a run: `stack/.state/runs/<UTC>-<network>-<scenario>/`, with
  `runs/current` pointing at it. Each process writes its own lines there as
  `<process>.log`. When canary ends (done, failed or stopped), `vm-snapshot` copies a
  VictoriaMetrics snapshot into `<run>/vm`. Reload it on its own with
  `victoria-metrics -storageDataPath=stack/.state/runs/<run>/vm -httpListenAddr=127.0.0.1:8429`
  and open `canary-stats` with `?vm=http://127.0.0.1:8429`.

## Configuration

Each process loads its config with `subbit-config`, in this order (later wins):

1. **files**: each `--config`, in order. The stack passes two: the base,
   `stack/<network>/<name>.toml`, then the scenario's, `<scenario>/<name>.toml`. A missing
   file is an empty layer.
2. **env**: under the binary's own prefix (`SUBBIT_INDEX_`, `SUBBIT_GATE_`, `SUBBIT_CLAIM_`,
   `SUBBIT_CANARY_`), always read, with `__` for nesting: `SUBBIT_GATE_METRICS__LISTEN`
   sets `metrics.listen`. The stack sets only how processes connect this way: listen
   addresses, URLs between them, and the gate's per-run db path.

**File references.** In any layer, `<key>_file = "<path>"` sets `<key>` to the file's
contents, whitespace trimmed. A relative path is from the TOML that sets it, or from the
working directory when set by env. A layer may set `<key>` or `<key>_file`, not both;
across layers the later wins, whichever form. Every secret in the configs, and in the
`init` templates, is a file reference. A literal still works, e.g. for a one-off:
`SUBBIT_GATE_MAC_KEY=<hex>`.

## Base reference

What `base.sh` writes. Keys the stack sets by env are listed so you leave them out.

| File          | Key                                                   | Value                                                               |
| ------------- | ----------------------------------------------------- | ------------------------------------------------------------------- |
| `index.toml`  | `cardano.endpoint`                                    | the network's Floe                                                  |
|               | `cardano.scheme`                                      | how to talk to Floe: `grpc`, `http-json` or `http-cbor`             |
|               | `cardano.validator_hash`                              | the validator's hash (below)                                        |
|               | `cardano.min_ada_buffer`                              | `subbit_tx::MIN_ADA_BUFFER`, `2_000_000`                            |
|               | `listen`, `telemetry.listen`                          | stack: set by env                                                   |
| `gate.toml`   | `mac_key_file`                                        | `secrets/gate-mac.key`                                              |
|               | `terms.network`                                       | `Preprod`, `Preview` or `Mainnet`                                   |
|               | `terms.script`                                        | the validator's hash (below)                                        |
|               | `terms.asset`                                         | what channels are funded in: `Lovelace`                             |
|               | `terms.provider`                                      | hash of `secrets/provider.key`; `secrets.sh` sets it                |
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

| What           | Where                                                              | Checked                                           |
| -------------- | ------------------------------------------------------------------ | ------------------------------------------------- |
| network        | gate `terms.network`, claim `network`, canary `network`            | canary vs gate at startup; claim not              |
| validator hash | index `cardano.validator_hash`, gate `terms.script`                | no                                                |
| provider       | gate `terms.provider` = hash of claim's `keyring.keys.provider`    | no: claim ignores channels that are not its keys' |
| history depth  | index `retained_depth` ≥ scenario gate `finality_depth`            | gate stays unready                                |
| priced routes  | scenario canary personas' `levels` ⊆ scenario gate `terms.catalog` | no: spends on unlisted routes fail                |

`base.sh` and `secrets.sh` write the first four consistently. The validator hash is the
same on every network: `subbit_tx::VALIDATOR`, the `subbit.subbit.spend` hash in
`packages/tx/plutus.json`:

```sh
jq -r '.validators[] | select(.title == "subbit.subbit.spend") | .hash' packages/tx/plutus.json
```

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
  STACK_SCENARIO=firehose-8-8 nix run .#canary-stack
```

Keep the observation off the providers' cpus, so it never competes with what it measures,
and run builds during a benchmark on the observation's (`taskset -c 2-3 nix build ...`).
