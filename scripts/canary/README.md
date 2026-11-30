# Canary run scripts

Helpers for a live `canary` run. Each one takes a **run directory** that holds `run.log`
(canary's stdout and stderr) and `metrics.jsonl` (the config's `metrics_log`). None of them
prints secrets: `wallet.sh` reads the keys from the TOML into its own environment only.

`cargo xtask run start <config.toml> [--name <n>]` makes the run directory
(`_runs/<UTC time>-<name>/`, `_runs/current` points at the newest), starts canary detached and
pinned, and starts `pin.sh`; `cargo xtask run status|watch|stop|tidy` cover the rest (see
`cargo xtask --help`). The scripts below still work on their own against any run directory.

| script                                                    | when           | what                                                                                                                                                                                                                                                                                                         |
| --------------------------------------------------------- | -------------- | ------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------ |
| `pin.sh <rundir>`                                         | during         | Started by `cargo xtask run start`. Pins gate, index and claim to `$PROVIDER_CPUS` (default 0-1) as they start, checks the pinning every 5 min, canary itself against `$CANARY_CPUS` (default 4-11), and exits once canary is gone (`pin.log`). Canary's pid comes from `<rundir>/canary.pid`, else `pgrep`. |
| `watch.sh` / `watch2.sh <rundir> <stall_secs> [max_secs]` | during         | Exits on stall (log silent), alert lines (panic, `gave up`, `TooManyFailures`, `L2 FLAT`), canary exit, or a check-in timeout. `watch2` alerts only on new lines; `cargo xtask run watch` runs it with 900 s.                                                                                                |
| `sample.sh <rundir>`                                      | during         | `/proc` samples every 60 s: CPU ticks, RSS, threads and fds per process, plus clock speed and load (`samples.tsv`).                                                                                                                                                                                          |
| `claimscrape.sh <rundir> <port>`                          | during         | Scrapes `subbit-claim`'s `/metrics` every 30 s (`claim-metrics.txt`). The port is printed at canary startup.                                                                                                                                                                                                 |
| `wallet.sh <toml> <main\|claim>`                          | before / after | Wallet total, without printing the address or keys.                                                                                                                                                                                                                                                          |
| `analyze.sh <rundir> [t1 t2]`                             | after          | Spends total, rate over a window, peak 1-min rate, index age (from gate's metrics).                                                                                                                                                                                                                          |
| `backlog.sh <rundir>`                                     | after          | Claim backlog per minute: proposals per tick, pending batches, gate's fund gauges.                                                                                                                                                                                                                           |
| `koios-fetch.mjs <rundir>`                                | after          | Our tx ids from the log, their `tx_info`, every tx of the blocks they span, cached in `<rundir>/koios/`. Sends only public hashes; about 1.6 requests/s.                                                                                                                                                     |
| `koios-analyze.mjs <rundir> [busy_t1 busy_t2]`            | after          | Block fill (steps, mem, bytes), our share of it, txs per block, fees per L2 spend. Set `PRICE=<mean lovelace per spend>` (default 1000).                                                                                                                                                                     |
| `split.mjs <rundir> busy_t1 busy_t2`                      | after          | Steps and mem share by canary, claim and other, whole run against the busy window.                                                                                                                                                                                                                           |

Canary's built-in telemetry (index and claim scrapes, process stats, our landed txs per block,
and the `dashboard_listen` page) is replacing `sample.sh`, `claimscrape.sh` and the in-run use of
the Koios scripts. The Koios scripts stay useful as an independent check: they count other
people's txs in our blocks, which canary's own record cannot see.
