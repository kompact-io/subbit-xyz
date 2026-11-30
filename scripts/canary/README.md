# Canary run scripts

Offline helpers for a canary run. Each takes a **run directory** that holds `run.log`
(canary's output). None of them prints secrets. `analyze.sh` and `backlog.sh` read
`metrics.jsonl`, which canary no longer writes; they go with the move to VictoriaMetrics.

| script                                         | when   | what                                                                                                                                                     |
| ---------------------------------------------- | ------ | -------------------------------------------------------------------------------------------------------------------------------------------------------- |
| `sample.sh <rundir>`                           | during | `/proc` samples every 60 s: CPU ticks, RSS, threads and fds per process, plus clock speed and load (`samples.tsv`).                                      |
| `claimscrape.sh <rundir> <port>`               | during | Scrapes `subbit-claim`'s `/metrics` every 30 s (`claim-metrics.txt`).                                                                                    |
| `analyze.sh <rundir> [t1 t2]`                  | after  | Spends total, rate over a window, peak 1-min rate, index age (from gate's metrics).                                                                      |
| `backlog.sh <rundir>`                          | after  | Claim backlog per minute: proposals per tick, pending batches, gate's fund gauges.                                                                       |
| `koios-fetch.mjs <rundir>`                     | after  | Our tx ids from the log, their `tx_info`, every tx of the blocks they span, cached in `<rundir>/koios/`. Sends only public hashes; about 1.6 requests/s. |
| `koios-analyze.mjs <rundir> [busy_t1 busy_t2]` | after  | Block fill (steps, mem, bytes), our share of it, txs per block, fees per L2 spend. Set `PRICE=<mean lovelace per spend>` (default 1000).                 |
| `split.mjs <rundir> busy_t1 busy_t2`           | after  | Steps and mem share by canary, claim and other, whole run against the busy window.                                                                       |

The Koios scripts are an independent check: they count other people's txs in our blocks,
which canary's own record cannot see.
