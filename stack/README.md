# stack

The provider services (`lineage-index`, `subbit-gate`, `subbit-claim`) as one
process-compose stack, defined in `flake.nix` as `canary-stack`. Every binary is
Nix-built. The stack starts the index, then the gate once the index is ready, then claim
once the gate is ready. Each service is pinned to cpus 0-1 and logs JSON lines to stderr.

```sh
nix run .#canary-stack                 # with the TUI
nix run .#canary-stack -- -t=false     # headless
```

Run it from the repo root: config paths are relative to it. State (the gate's db) lives
in `.canary-stack/`.

## Config layering

Each service loads its config with `subbit-config`, in this order (later wins):

1. its committed base, `stack/<network>/<name>.toml`;
2. its untracked secrets overlay, `_configs/stack/<network>/<name>.secrets.toml`
   (`--secrets`; `_configs/` is gitignored). The index has none.
3. env vars under its prefix (`SUBBIT_INDEX_`, `SUBBIT_GATE_`, `SUBBIT_CLAIM_`), with
   `__` for nesting: `SUBBIT_GATE_METRICS__LISTEN` sets `metrics.listen`. The stack sets
   ports, URLs between services, the Floe endpoint and the data dir this way.

The gate's public listen address is its `serve --listen` argument.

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
