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

- **Rate limiter unwired.** `gate::limiter` (`Limiter`, `Bucket`, per-action token buckets) is
  built and tested, but nothing on the request path calls it; `gate.md` (refund) assumes it bounds
  free 4xx requests. Wire it in with a `limiter` config section (removed 2026-12-10 while unread;
  the old scenario values are in `106e63e`).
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

- **Stamp on a non-2xx app response:** the reqwest middleware reads any non-2xx as the gate
  refusing and errors, though the gate accepted and the proxy relayed its status header. The
  refund lands on the gate; the stamp only learns it from the next reply.

## Console and web app

- **Sweep fee may have no source (unverified).** `tx/plain.rs` `sweep` pays the fee from the change
  left at the wallet, which is `margin`; CLI `--margin` defaults to `0`. Try a default sweep.
- **Real provider on preprod.** Open, use, top up, close, settle against a real provider, with the
  embedded wallet and then a CIP-30 extension (Eternl/Lace); then a guarded `E2E_PROVIDER` e2e.
- **Connected wallet's channels are not "mine".** `mine` counts only keyring consumers/IOU keys
  (`channels/brief.rs` `Known::brief`); the connected wallet only sets `can_sign`, so its
  channels sit behind the "unknown" filter. Count the active signer's vkh as mine.
- **Inline IOU key in New channel.** `NewChannel.vue` only selects an existing IOU key, so a
  first channel detours through Settings → Keys; offer to create one in the dialog.
- **Client-side channel state (Echo / stamp users).** Show committed, spent, left (`balance()`
  plus the gate's `Spent` report) and a "running low" link to the console's top-up; on close,
  show when funds return (Elapse) and drop the setup. Start: `examples/echo/www`.
- **Channels by provider.** The list groups by action state only; a subscription view groups by
  provider with what each has spent. Start: `channels/list.rs`.
- **Provider-side visibility (optional):** IOUs taken and claims landing, with explorer links.
- **Stamp setup in the e2e.** "Copy stamp setup" needs a final channel whose IOU key the store
  holds; the browser e2e never presses it, and it has not been tried live.
- **Wallet extras:** token balances, reference-script availability, a "not the consumer of this
  channel" warning.
- **Sync:**
  - filter to our channels (client-side, or an index filter by consumer/provider keys);
  - resolve keyring channels first in Floe mode (needs keys or a predicate in the worker);
  - live keyring: merge new entries from a re-read store without dropping the follower;
  - cache computed rows per view version if the ~35 ms per re-read starts to show;
  - re-measure both wasm heaps (page + worker);
  - delete the pre-worker `sync-state` IndexedDB entry.
- **Watching a canary run:** a `providers` entry in the mirrored store (gate URL + terms); a fixed
  index port or re-pick a changed `index_url`; decide where a run-level view lives.
- **e2e:** a mock `/query/search-channels`; then rationalise `test/e2e.mjs`: harness as real
  functions, independent files from fixture stores, a Vitest tier for pure JS, `data-testid`
  hooks, conditions instead of sleeps, real Floe as a separate opt-in job, a flake check.
- **PWA:** icons 192/512/maskable, a real install and offline test; dark-mode and tablet checks.
- **Engine ports.** `Timer`/`Store`/`HttpClient` traits so the engine has no `cfg(target_arch)`
  shims (`sleep.rs`, `time.rs`) and no host transport.
- **Decide:** rename `actions`/`intents` to `steps` in the engine; make "Cancelled: nothing was
  sent." a silent return.
- **Help text:** rewrite the help messages and prose in `packages/app/src/text/en.js` (the user
  edits the words; `console.md` § Text).
- **Provider-mode needs action, live:** "settle before <time>" on a provider-mine Closed channel
  is unit-tested (`channels/list.rs`) but not yet seen in a browser on devnet.
- **Echo browser nits (2026-12-10, recheck):** a binary tag renders as garbled text on the
  channel page; a loaded test store's embedded wallet isn't connected; FUNDS lacks ₳.
- **Leftovers from the 2026-12-10 app iteration:**
  - `submit` builds a `TxView` on every note even when nobody watches (canary pays for it);
  - `queueForgetInFlight` is no longer used by the app: delete or give it a place in the Tx tab;
  - a history entry's time is when the console saw it final, not the block time;

## Canary

- **200-consumer `Close` that never lands** after `Open`: put down to amaru's validation context
  lagging, probably wrong (the stall seen was a tx whose input claim had spent). Re-run it.
- `canary init` gives up on the first failure; it should try again.
- `status` can only recognise channels by index (reaping drops concluded consumers).
- `max_rounds` caps spawns at about `r × max_rounds`, so a larger `total` is never reached.
- Delete leftovers: the per-consumer terms re-fetch in `any_stamp`, `drain_landed`/`take_landed`,
  `require_claim_win`, possibly `StoreMirror`.
- **Endurance on the persona API.** `results.md`'s pilots and 8 h/24 h runs predate the
  rewrite; the 2026-12-10 campaign covered smoke, firehose and saturation only.
- **A backing from an earlier run?** Preprod smokes reuse keytags (same seed), and one
  consumer showed `backing: Some` and an IOU off the 2,500 grid, while its siblings had
  none. An old channel still on chain may back it, which could also mislead Gate's
  settle-safety decisions.

## Upstream

- **Floe:** `spent_at: Option<ChainPoint>` beside `spent_by` on search rows. Removes the
  `ReadTx`-per-spend path (`index/src/ingest.rs`, and in the console's Floe mode); worth ~2 s of
  index cold start now, more for the console's first Floe sync.
- **Floe/amaru:** serve protocol parameters and the network id, so claim and the console stop
  hardcoding per-network values. Blocked on amaru.
- **Konduit SDK preprod `start_time`.** `7c4fc97` (branch `subbitify`) made `start_time` the
  POSIX time of `first_shelley_slot` but kept a stale preprod value, `1_595_967_611_000`
  (2020-07-28); it should be `1_655_769_600_000` (2022-06-21, slot 86400). Every preprod slot
  came out ~59.8M too high. `NetworkParameters::for_public` re-anchors it (FIXME); not reported
  upstream yet.

## Documentation

For newcomers, without claiming production readiness (alpha; `deploy.md` has the status).

- **README as a landing page:** who it's for, the channel flow in brief, alpha status, links
  (demo, console, provider, stack, contributing), a current repo map.
- **"Try Subbit" quickstart:** the Echo demo on devnet from a fresh checkout. Write it only
  once each step has been tried.
- **Provider integration path:** in-app (`gate-client`) vs proxy (Echo); gate, index and claim
  roles; terms and cost model (`gate.md`); what to configure. No deploy recipe.
- **Status and safety note:** funds lock on chain; providers must settle within the close
  period; a provider can claim a valid IOU for service it didn't give, so keep increments
  small. Explain "trustless" or drop it.
- **Glossary audit:** fix wording, check terms against code, point to the overview.
- **L1 spec currentness:** label its status, check it against `aiken/lib/subbit/` and
  `docs/adrs/`, fix FIXMEs and broken examples.
- **Links and entry points:** no dead links (`deploy/README.md` vs `docs/design/deploy.md`); a
  small index by audience.

## Repo hygiene

- **no_std stamp.** The `std` features in core, l1-dto and index-dto-http are groundwork, but
  inert: core has no `#![cfg_attr(not(feature = "std"), no_std)]`, so it builds with std either
  way. Steps: add the attribute to core (only `prelude.rs` touches `std`) and set `base64` to
  `default-features = false, features = ["alloc"]`; then cost and l2-dto (a few `std::fmt`,
  `str`, `collections`, `time` uses; `web-time`); then stamp's own non-`local`/`reqwest`/`cli`
  surface. Guard each step with a no_std target check (`wasm32v1-none` in
  `rust-toolchain.toml`) in the feature checks below.
- **Feature-flag checks.** `cargo test --workspace` unifies features, so no crate is built with
  only its own; 2026-12-10 found gate's tokio-console panic (`--all-features`) and wallet's fake
  `serde` (per crate) this way. Add a nix check: an `--all-features` test run and
  `cargo hack check --workspace --feature-powerset --depth 2 --no-dev-deps` (nixpkgs
  `cargo-hack`; `--each-feature` passes today). Use `--mutually-exclusive-features` /
  `--at-least-one-of` for the dialects, and `--exclude-features wasm` on native.

- **Keep `anyhow` out of libraries.** Replace `anyhow` in library targets with typed errors
  that preserve their sources. Keep `anyhow` for executable targets only. Start with
  `subbit_tx::NetworkParameters` and audit the rest of the workspace.
- Commit the dirty tree in pieces; treefmt and prettier; commit `packages/app/package-lock.json`.
- Clippy warnings in `subbit-tx`, `subbit-wallet`, `subbit-floe`.
- **Dead-code sweep.** Find what nothing uses, systematically: `-W unreachable-pub`,
  `cargo udeps`, and a coverage run for code both untested and unreached. Known candidates:
  `Stamp::resume`/cache "resume" path (justified by the deleted CLI, now only `Local`), the
  canary leftovers and app leftovers listed above, the pre-worker `sync-state` IndexedDB entry.
  Crates stay as they are: no two are pulled in by exactly the same executables, except
  `cost`/`l2-dto` and `l1-dto`/`index-dto-http`, where merging gains nothing (checked
  2026-12-11).
- **Logging:** the convention is [observability.md](design/observability.md) (event names,
  conventional fields and units, `Secret` redaction, quiet dependencies through a normalised
  `log` bridge, typed errors). Remains: run each service's text, colour, piped and JSON output
  and its `RUST_LOG` filters under request load and with Floe down, and check INFO stays
  bounded.
