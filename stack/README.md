# stack

The provider services (`lineage-index`, `subbit-gate`, `subbit-claim`), the `canary`
load generator and the observation around them (VictoriaMetrics, `canary-stats`) as one
process-compose stack, defined in `flake.nix` as `canary-stack`. Every binary is
Nix-built. The stack starts the index, then the gate once the index is ready, then claim
once the gate is ready and `canary-init` has succeeded, then canary once all three
providers are. VictoriaMetrics and `canary-stats` start at once and depend on nothing.
Each process logs JSON lines.

`canary-init` keeps claim fuelled: it asks `subbit-claim fuel` for claim's wallet address
and the fuel it keeps there (4 plain utxos of 4 ADA), and `canary fund` pays whatever is
missing from canary's wallet, waiting for it to land. Claim cannot build without
collateral.

Pinning: the providers run on cpus 0-1, canary on 4-11, and VictoriaMetrics and
`canary-stats` on 2-3 (where builds go during a run), so the observation never competes
with what it measures.

```sh
nix run .#canary-stack                 # with the TUI
nix run .#canary-stack -- -t=false     # headless
```

Run it from the repo root: config paths are relative to it. VictoriaMetrics' data
lives in `.canary-stack/`. The gate's db is per run (`<run>/gate.redb`, see Archives): canary
derives its keytags from its seed, so a db kept across runs would count an old channel's
spent against a new one with the same keytag.

Everything listens on `127.0.0.1`:

| Process           | Service | Health / metrics                  |
| ----------------- | ------- | --------------------------------- |
| `lineage-index`   | 7823    | 9823                              |
| `subbit-gate`     | 7822    | 9822 (`/metrics`; health on 7822) |
| `subbit-claim`    | none    | 9824                              |
| `canary`          | none    | 9825 (`/metrics` only)            |
| `victoriametrics` | 8428    | 8428 (`/health`)                  |
| `canary-stats`    | 7826    | none                              |

## Config layering

Each process loads its config with `subbit-config`, in this order (later wins):

1. its committed base, `stack/<network>/<name>.toml` (canary: a scenario);
2. its untracked secrets overlay, `_configs/stack/<network>/<name>.secrets.toml`
   (`--secrets`; `_configs/` is gitignored). The index has none.
3. env vars under its prefix (`SUBBIT_INDEX_`, `SUBBIT_GATE_`, `SUBBIT_CLAIM_`,
   `SUBBIT_CANARY_`), with `__` for nesting: `SUBBIT_GATE_METRICS__LISTEN` sets
   `metrics.listen`. The stack sets listen addresses, URLs between processes, the Floe
   endpoint, the network and the data dir this way.

## Canary

Canary is a consumer only. It is given the gate's and the index's URLs; the provider's key,
close period and catalog come from the gate's `GET /v1/terms`, which canary checks before it
starts. Its keys (`l2_seed_hex`, `wallet_skey`) go in `canary.secrets.toml`. The wallet pays
for every `Open` and hosts the validator's reference script.

- **Scenario.** `CANARY_SCENARIO` is the base config path, by default
  `stack/preprod/canary/smoke.toml`. The scenario runs when the stack starts, and the canary
  process exits when it is done.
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
  per process (`job` label = the process name), and keeps 7 days. Every service also
  reports its own `process_cpu_seconds_total`, `process_resident_memory_bytes`,
  `process_open_fds`, `process_threads` and `process_start_time_seconds` (from
  `subbit-telemetry`, Linux only). VMUI is at `http://127.0.0.1:8428/vmui`.
- **canary-stats.** `http://127.0.0.1:7826/`: a static uPlot page (`stack/canary-stats/`)
  whose charts are PromQL queries against VictoriaMetrics; `(?)` on a chart shows its
  queries. Ranges: the last 15 min, 1 h, 6 h, or the last canary process (`run`).
  `?vm=<url>` points it at another VictoriaMetrics, such as a reloaded archive.
- **Archives.** Each launch is a run: `_runs/<UTC>-<scenario>/` (gitignored), with
  `_runs/current` pointing at it. Each process writes its own lines there as
  `<process>.log`. When canary ends (done, failed or stopped), `vm-snapshot` copies a
  VictoriaMetrics snapshot into `<run>/vm`. Reload it on its own with
  `victoria-metrics -storageDataPath=_runs/<run>/vm -httpListenAddr=127.0.0.1:8429` and open
  `canary-stats` with `?vm=http://127.0.0.1:8429`. Each `nix run .#canary-stack`
  starts a new run dir, so talk to a running stack with `process-compose` itself.

## Provider setup (once per network)

- **Provider key.** A 32-byte ed25519 seed. It goes in `claim.secrets.toml` as
  `keyring.keys.provider`, and its key hash goes in `gate.toml` as `terms.provider`.
- **Gate MAC key.** 32 random bytes, hex, as `mac_key` in `gate.secrets.toml`.
- **Claim wallet.** Another 32-byte seed, as `wallet_key` in `claim.secrets.toml`. Claim
  pays its own fees and collateral from it; in the stack, `canary-init` funds it.
- **Reference script.** Claim spends channels through the validator's reference script
  and looks it up at `ref_script_host` (`claim.toml`). Claim refuses to start until one
  is there; publish it with `subbit-console reference upload`.

Write the secrets files with mode 0600, and never pass a key as a command-line argument.
