# stack

The provider services (`lineage-index`, `subbit-gate`, `subbit-claim`) and the `canary`
load generator as one process-compose stack, defined in `flake.nix` as `canary-stack`.
Every binary is Nix-built. The stack starts the index, then the gate once the index is
ready, then claim once the gate is ready, then canary once all three are. The providers are
pinned to cpus 0-1 and canary to cpus 4-11. Each process logs JSON lines.

```sh
nix run .#canary-stack                 # with the TUI
nix run .#canary-stack -- -t=false     # headless
```

Run it from the repo root: config paths are relative to it. State (the gate's db) lives
in `.canary-stack/`.

Everything listens on `127.0.0.1`:

| Process         | Service | Health / metrics                  |
| --------------- | ------- | --------------------------------- |
| `lineage-index` | 7823    | 9823                              |
| `subbit-gate`   | 7822    | 9822 (`/metrics`; health on 7822) |
| `subbit-claim`  | none    | 9824                              |
| `canary`        | none    | 9825 (`/metrics` only)            |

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

## Provider setup (once per network)

- **Provider key.** A 32-byte ed25519 seed. It goes in `claim.secrets.toml` as
  `keyring.keys.provider`, and its key hash goes in `gate.toml` as `terms.provider`.
- **Gate MAC key.** 32 random bytes, hex, as `mac_key` in `gate.secrets.toml`.
- **Claim wallet.** Another 32-byte seed, as `wallet_key` in `claim.secrets.toml`. Fund
  its address by hand: claim pays its own fees and collateral from it.
- **Reference script.** Claim spends channels through the validator's reference script
  and looks it up at `ref_script_host` (`claim.toml`). Claim refuses to start until one
  is there; publish it with `subbit-console reference upload`.

Write the secrets files with mode 0600, and never pass a key as a command-line argument.
