# Backlog

Open work, by theme. Each item says what was seen and where to start. Remove an item when it is
done or decided; numbers behind items are in [`results.md`](../results.md).

## L1 submission and claim policy

- **Step selection: fairness and urgency.** `Queue::pick` ranks by a fixed priority per step kind
  (`will_priority`) and fills by byte budget in that order; nothing weighs urgency within a kind
  or across callers. At chain capacity claim's large Sub batches kill most of a canary round's
  txs, and channels wait several rounds. Ideas: an urgent step (a Settle near its deadline) goes
  out alone; Settles ordered by time left; rebuilt-several-times steps first.
- **Claim vs consumers on the same channels.** Claim could skip channels with a consumer step
  queued, or Sub less often (raise `min_total`). In the 24 h run 58% of canary's accepted txs
  died to claim's Subs.
- **Fresh utxos during a flush.** `Lifecycle::edit` takes them, but `drive` has no hook, so a
  view goes stale for the whole flush.
- **ExUnits.** An ExUnits overrun still shrinks by `shrink_factor`, separate from the size
  back-off, and the local estimate is more optimistic than the node's (End batches go out at
  ~80 and the node halves them to ~38). `Accounting` sizes batches by bytes only; Ends are bound
  by ExUnits.
- **Pin that a Sub never becomes a Settle.** Safe today; a test would lock it in: a Sub staged by
  keytag whose channel becomes Closed is evicted, no Will is built. Needs a signed IOU fixture.
- **Claim out of collateral logs** "driving the lifecycle failed" about 10 times a second.
- **`subbit_tx::queue` writes `tx-dump-*.txt`** into the current directory.

## Provider state and memory

Blocks production.

- **Gate `Follower` view** mirrors every lineage item inside the Floe window, ended channels
  included. It needs only items near `finality_depth` plus the last final item per line.
- **Index history** grows linearly (`pruned_items_total` 0 over 24 h); bound it.
- **Gate store never deletes a channel**, and a new backing under a reused keytag inherits the old
  row's `iou`/`spent`, though keytag reuse is allowed (`docs/adrs/tag.md`). The canary stack
  works around it with a per-run `gate.redb`.
- **`channels_settleable` 4** and claim `channels` 4 at the end of the 24 h run, while tidy found
  no channels left.
- **Exposure checkpoint blocks a worker.** Crossing `max_cumulative_exposure` fsyncs
  (`Durability::Immediate`) on the request path, now a tokio worker. Unmeasured; fix by handing
  it to a background task if it matters.
- **Non-exposed gate writes may never become durable.** Nothing in production calls
  `Db::checkpoint()`; the only forced `Immediate` flush is in `note_exposed_write`. Writes via
  `upsert`/`update`/`upsert_batch` (index decisions, refunds) stay at `Durability::None` until the
  next exposed write. Decide if that is acceptable; else a periodic checkpoint.

## Gate and stamp performance

- **W × k sweep** over request shape: needs H/L configurable and a W = 1 Standard-mode canary
  persona (canary ties W = 1 to ById, mixing pipelining with auth mode).
- **Stamp `Config`** fields for H, L and `max_in_flight` (W is builder-only; the 3 in
  `top_up_span` is hard-coded).
- **Stamp wait counter:** how often a request waits on the IOU in flight or a full window. The
  number to tune H/L from and to decide on lifting the one-IOU limit (`docs/design/stamp.md`).
- **Known stamp gaps:** a request reaching the gate after its ticket timed out can undercount
  `spent` until the next status; waiters hang if a request has no timeout.
- **Pipelined failure cap:** at W = 8 three quick rejections trip the default `failure_cap` in
  one burst.
- **mimalloc:** +3–7% req/s for one dependency. Decide.
- **Scaling on server hardware.** The laptop can't measure it; ById should scale near-linearly
  per physical core (no contention in profiles). Confirm before quoting capacity.

## Cost models

- **Rename** `ByEgress` → `Bytes`, `ByClaim` → `Custom` (quote is the minimum budget; the app
  decides the cost). CBOR indices stay; JSON keys change (terms JSON, sendit's `logic.js`).
  `ByRequest` stays separate so a flat route never reconciles.
- **`Bytes` in both directions:** `Bytes { base, ingress: Option<PerKib>, egress: Option<PerKib> }`,
  quote = base + both caps, the request length reported under a new `gate-dto` header. Then
  sendit's `/post` becomes verifiable `Bytes { base, ingress }`.
- **State the failure rule** in the `Cost` doc comment: price is a maximum billed up front; an
  unserved request is refunded in full at the provider's word. Pick one definition of "not
  served" (sendit: 2xx + app marker; echo proxy: any non-2xx) and say whether consumer-caused 4xx
  is refunded.
- Small: the in-app layer buffers up to 1 MiB to measure `Content-Length` (`size_hint().exact()`
  would avoid it); the raw `gate-client` `Client::spend` has no caller.

## x402

- **Network aliases.** `accepted_matches` (`gate/src/dialect/x402.rs`) compares only the CAIP-2
  form; an echoed `accepted.network` in CIP-34 numeric form (`cip34:0-1`) should match too.

## Console and web app

- **Sweep fee may have no source (unverified).** `tx/plain.rs` `sweep` pays the fee from the change
  left at the wallet, which is `margin`; CLI `--margin` defaults to `0`. Try a default sweep.
- **Real provider on preprod.** Open, use, top up, close, settle against a real provider, with the
  embedded wallet and then a CIP-30 extension (Eternl/Lace); then a guarded `E2E_PROVIDER` e2e.
- **Wallet extras:** token balances, reference-script availability, a "not the consumer of this
  channel" warning.
- **Sync:**
  - filter to our channels (client-side, or an index filter by consumer/provider keys);
  - resolve keyring channels first in Floe mode (needs keys or a predicate in the worker);
  - auto-refresh timer message;
  - live keyring: merge new entries from a re-read store without dropping the follower;
  - cache computed rows per view version if the ~35 ms per re-read starts to show;
  - re-measure both wasm heaps (page + worker);
  - delete the pre-worker `sync-state` IndexedDB entry.
- **Watching a canary run:** a `providers` entry in the mirrored store (gate URL + terms); a fixed
  index port or re-pick a changed `index_url`; decide where a run-level view lives.
- **e2e:** a mock `/query/search-channels`; then rationalise `test/e2e.mjs`: harness as real
  functions, independent files from fixture stores, a Vitest tier for pure JS, `data-testid`
  hooks, conditions instead of sleeps, real Floe as a separate opt-in job, a flake check.
- **Nix build of the Vite app:** `nix/console-www.nix` builds the wasm only.
- **PWA:** icons 192/512/maskable, a real install and offline test; dark-mode and tablet checks.
- **Engine ports.** `Timer`/`Store`/`HttpClient` traits so the engine has no `cfg(target_arch)`
  shims (`sleep.rs`, `time.rs`) and no host transport.
- **Decide:** rename `actions`/`intents` to `steps` in the engine; make "Cancelled: nothing was
  sent." a silent return.

## sendit

- ETag for board updates (check a 304 prices near the base); same styling as subbit; explain the
  configuration.
- Validate the Caddyfile; a CLI client; installability check; a manual CIP-30 checklist.
- Images: PNG/JPEG/WebP/GIF checked by magic bytes (no SVG), their own byte budget, priced by the
  byte, catalog and server flags generated from one place.
- `examples/sendit` is not a workspace member, so `cargo -p subbit-examples-sendit-*` fails from
  the root.

## Canary

- **200-consumer `Close` that never lands** after `Open`: put down to amaru's validation context
  lagging, probably wrong (the stall seen was a tx whose input claim had spent). Re-run it.
- `status` can only recognise channels by index (reaping drops concluded consumers).
- `max_rounds` caps spawns at about `r × max_rounds`, so a larger `total` is never reached.
- Delete leftovers: the per-consumer terms re-fetch in `any_stamp`, `drain_landed`/`take_landed`,
  `require_claim_win`, possibly `StoreMirror`.
- **Devnet stack** (later): one `mkCanaryStack { network }`; open: what serves Floe's API on a
  devnet, and how it is seeded (genesis funds, reference script).

## Upstream

- **Floe:** `spent_at: Option<ChainPoint>` beside `spent_by` on search rows. Removes the
  `ReadTx`-per-spend path (`index/src/ingest.rs`, and in the console's Floe mode); worth ~2 s of
  index cold start now, more for the console's first Floe sync.
- **Floe/amaru:** serve protocol parameters and the network id, so claim and the console stop
  hardcoding per-network values. Blocked on amaru.

## Repo hygiene

- Commit the dirty tree in pieces; treefmt and prettier; commit `packages/app/package-lock.json`.
- Clippy warnings in `subbit-tx`, `subbit-wallet`, `subbit-floe`.
- **Likely dead code:** `index::lineage::{reconstruct, build_channels, spends_to_resolve}` (no
  callers outside the module); `console::Error::MempoolFull` (never constructed); gate
  `config.limiter` (never used); `Stamp::resume`/cache "resume" path justified by the deleted CLI,
  now only `Local`.
