# Proposal: sharing subbit's deploy pathway and devnet with Floe

Subbit runs on Floe. While building and load-testing it we built two pieces of tooling
that are not specific to subbit, and we'd like to share them with the Floe team:

1. **The ad-hoc deploy pathway.** A Nix bundle that installs a NixOS module's services on
   any systemd host with Nix, without that host running NixOS. Config and code are pushed
   separately, and the deployed code checks a config before anything restarts on it.
2. **The local devnet.** A private Amaru + Floe chain, built from genesis on every launch,
   with a wallet funded at genesis, so no faucet is needed. It reaches a funded wallet that
   can submit through Floe about 6 s after launch.

The proposal is to share both, settle on who owns which part, and remove the coupling
points listed below. Some of those depend on Floe's internals today.

## The ad-hoc deploy pathway

### What it is

Files: `nix/adhoc-deploy.nix`, `justfile`, `deploy/README.md`.

We deploy to test hosts that have Nix, systemd and sudo but don't run NixOS. We didn't want
a second definition of the services for those hosts, so the bundle reuses the NixOS
modules we already have:

- **One definition of each service.** `nixpkgs.lib.nixosSystem` evaluates the provider
  modules in a throwaway system (`boot.isContainer = true`). The bundle copies the
  generated unit files, the `sysusers.d` entries and a `manifest.json` (rev, host, ports)
  out of that system. A NixOS host imports the same modules directly.
- **Activation leaves nothing on the host that outlives a reboot.** `bin/activate`
  symlinks the units into `/run/systemd/system` and pins the bundle as a gcroot. It also
  runs `systemd-sysusers` and restarts the requested units. `bin/deactivate` removes the
  units and leaves configs, secrets and state alone. A reboot clears the deployment.
- **Code and config are separate jobs:**

  | Job                   | What it does                                                                                                                                                                                                                      |
  | --------------------- | --------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------- |
  | `just up [UNIT...]`   | Builds the bundle, `nix copy`s it to the host, runs `activate`.                                                                                                                                                                   |
  | `just push DIR [OVL]` | Checks the configs locally, rsyncs them and only the secrets they reference (`0600`, owned by the service user), then runs the **deployed** bundle's `bin/check` on them. Services restart only if the running code accepts them. |
  | `just status / logs`  | Shows the manifest, unit states and the journal tail.                                                                                                                                                                             |
  | `just down`           | Stops and removes the units.                                                                                                                                                                                                      |

- **Configs live in the repo, wiring comes from Nix.** Each service reads layered TOML: a
  base, an optional overlay, then env. Listen addresses and URLs between services come from
  one ports file (`nix/ports.nix`) as env, so a config file never names a port.

What this buys us: a config the running code can't read fails `push`, not the service, and
a test host can be reused without leftover units.

### What carries over to Floe

The pattern is generic. The subbit-specific parts are the unit list and our config
checker (`subbit-gate-setup check`). For Floe it would need:

- a NixOS module for `floe run`. If one already exists, the bundle is about 100 lines of
  Nix around it.
- a `check` entry point that loads Floe's config the way `floe run` does and exits
  non-zero on error. This is optional, but it is what makes `push` safe.

### Proposal

We share `nix/adhoc-deploy.nix` and the `justfile` recipes as a template. Better still, we
factor the generic part into a small flake function (`mkAdhocDeploy { modules; units;
check; }`) that both projects call. Floe could then deploy test instances on the same
hosts we use, with the same commands.

## The local devnet

### What it is

Files: `stack/bin/devnet.sh`, `stack/devnet/prepare.sh`,
`stack/compose/devnet.yaml` (generated from `nix/stack.nix`).

A private chain: network magic 42, Conway era, 1 s slots, active slot coefficient ½ (so
about 2 s blocks), k = 10. One Amaru node forges and Floe follows it. Every launch builds a
fresh chain in the run's directory, because Amaru's forging window makes an old chain
unusable.

The processes run in this order under process-compose, each gated on the previous one's
readiness probe. Timings are from a run on 2026-12-14 (the funding round is canary's step,
on top of `chain-ready`):

| Step          | What happens                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                         | Ready when                                                                    | t    |
| ------------- | -------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------- | ----------------------------------------------------------------------------- | ---- |
| `devnet-seed` | `amaru pool create` / `kes` / `vrf` / `cert` make a pool, and fresh keys for four wallets. `amaru-seed`, a released binary adapted from Amaru's test-only minting world, then writes the genesis: Amaru's chain and ledger dbs (synthetic bootstrap blocks at the ends of epochs 1–3, the pool's stake snapshots), one funded output for the `funder` wallet, `era-history.json`, and `profile.json` (protocol parameters, the anchor point, the genesis output), plus **Floe's seed** itself: `<slot>.<hash>.tar.zst` archives under `snapshots/testnet_42/`, one per bootstrap point, each holding the UTxO table. | the process exits 0                                                           | 2 s  |
| `amaru`       | `amaru node run` with the profile's global parameters and the pool's operator keys. It runs as the only peer and opens the submit API.                                                                                                                                                                                                                                                                                                                                                                                                                                                                               | probed tip is past the anchor slot, and the submit route returns 405 to a GET | 4 s  |
| `floe`        | `floe run --magic 42 --seed <newest snapshot>.tar.zst --peer <amaru> --amaru-submit-api <amaru>`                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                     | `/health`: `run.phase == "volatile"` and within 2 blocks of the peer's tip    | 6 s  |
| `devnet-ref`  | Subbit-specific: splits the `funder` output into the `claim` (8 × 1M ₳), `consumer` (1M ₳) and `canary` (1B ₳) wallets, three `wallet send` txs each waited on until Floe indexes it, then uploads our validator as a reference script, through Floe.                                                                                                                                                                                                                                                                                                                                                                | the process exits 0                                                           | 18 s |
| funding round | `canary fund` reads claim's wallet through Floe and tops it up from canary's wallet (funded by the split) to what `subbit-claim fuel` asks for. On a fresh devnet the split already covers it, so it pays nothing; the first real txs through Floe are `devnet-ref`'s funding sends.                                                                                                                                                                                                                                                                                                                                 | the process exits 0                                                           | +2 s |

Genesis funds one wallet, `funder` (2B ₳), with a fresh key each launch; `devnet-ref` splits
it on chain into claim (8 × 1M ₳: fuel and collateral), consumer (1M ₳) and canary (1B ₳),
so the split is itself the first traffic through Floe. The seed writes each key as a hex key
file, and `profile.json` is everything a client needs to build transactions for this chain:
protocol parameters, era, anchor, and the genesis output.

Up to the funding round, nothing here is subbit-specific except `devnet-ref`'s upload of our
validator; the split before it is generic wallet-to-wallet sends. A Floe client that wants a
chain it controls, with money in a wallet, can use this as it stands.

### Where it is fragile

These are the points to settle with the Floe team:

- **Floe's seed format is encoded by `amaru-seed`, not by Floe.** Since v0.1.1 the seeder
  writes the UTxO table (`tables/tvar`) and the `<slot>.<hash>.tar.zst` archives itself, so
  our repo no longer hand-encodes anything. The coupling moved upstream, not away: a change
  to Floe's seed format still breaks the devnet silently, and Floe still does not own the
  format (proposal item 1).
- **The chain seed still tracks Amaru's internals, at a distance.** `amaru-seed`
  (`kompact-io/amaru-seed`, `v0.1.1`) is that minting world extracted into its own released
  binary, no longer a file copied into a pinned Amaru checkout, and is taken as a sha-checked
  download (`stack/devnet/prepare.sh`). It still builds against Amaru's ledger and store
  crates, and it is Linux x86-64 only.
- **Binaries are not pinned by Nix yet.** `amaru` comes from Amaru's release tarball, `floe`
  is the `v0.1.2` release and `amaru-seed` the `v0.1.1` release: sha-checked downloads,
  placed on `PATH` by hand. `amaru-seed`'s repo already pins both under nix (`nix run
.#devnet` starts the whole example), which is the natural home for the shared flake output
  of proposal item 3.
- **Small paper cuts:**
  - Amaru warns about clock drift without NTP.
  - Floe logs a harmless `jemalloc arena purge failed` warning at start.
  - In sandboxed environments, `localhost` may not resolve, so we bind `127.0.0.1`
    everywhere.

### Proposal

1. **Floe owns its genesis seed.** Something like `floe seed --utxos <json> --anchor
<slot.hash>` or a library function, so the snapshot format stays private to Floe. The
   devnet would then hand Floe a list of (address, lovelace) and an anchor point.
2. **The chain seed moves upstream.** The minting world is no longer a file copied into
   someone else's checkout: it is `amaru-seed`, its own repo and release, pinning Amaru
   itself. Either Amaru ships it as a supported tool, or it stays a separate release that
   Floe clients can rely on.
3. **A shared `devnet` flake output.** It would pin Amaru and Floe and expose `seed`,
   `amaru`, `floe` and the readiness probes as one process-compose fragment. It would end
   with a funded wallet and a `profile.json`, before any project-specific step. Subbit
   would layer its reference-script upload and funding round on top, and Floe's own tests
   and other Floe clients could use the base as it is.
4. **Version the readiness contract.** Our `floe-ready` probe depends on `/health`'s
   `run.phase`, `run.block_no` and `run.peer_tip_block_no`. If Floe treats that as a stable
   interface (or adds a `ready` boolean), clients stop guessing at it.

## Open questions for the Floe team

- Does Floe already have a NixOS module or a config-check entry point we should build on?
- Is there an existing or planned way to seed Floe from a synthetic genesis, as opposed to
  a Mithril or Amaru snapshot?
- Should the shared devnet live in Floe's repo, Amaru's, or a third one?
- Which `/health` fields can clients rely on?

## Next steps

On agreement, we'd:

1. Extract the deploy bundle into a reusable flake function and try it against a Floe
   module.
2. Pin Amaru and Floe in Nix and wrap seed → amaru → floe → funded wallet as one flake
   output. The subbit-specific steps would be layered on top.
3. Replace our hand-written Floe seed with whichever interface Floe settles on.
