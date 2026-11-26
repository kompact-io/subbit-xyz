# packages/app: backlog

Things we know we want and have deliberately not done yet. Newest first.

## Refresh: off the main thread, and not re-entrant

Reported 2026-11-25 after the switch to subbit-index (both lineage sources affected):
Refresh froze the page, then threw "recursive use of an object detected" from
`logsClear`.

### Done (2026-11-25)

- **Caching, both sources.** Both modes end in the same `Follower`, and `lineage()`
  reads it in place.
  - Index mode: a delta in-session, and the follower is saved.
  - Floe mode: the console runs the index's own cache locally (a
    `subbit_index::state::IndexState`, ticked from Floe by the index's own ingest:
    `search_since` deltas from a checkpoint a few blocks behind the tip, `ReadTx` only for
    newly spent channels, a full rebuild on 409/410/inconsistent).
  - Resolved spends are never re-read once they are deeper than the reorg margin.
- **Concurrent `ReadTx`**, 8 at a time (`buffer_unordered`, fine on single-threaded
  wasm). The CLI's gRPC build and the index server stay sequential (their clients are not
  `Clone`).
- **The freeze's real cause: per-channel key derivation.** `brief()` (consumer and iou
  labels, "mine", "can sign") walked the keyring once per lookup and re-derived every
  entry's public key each time (an ed25519 scalar multiplication). The canary store
  holds 897 keys and the index 2,561 channels, so one rows computation was about 11M
  derivations: a single main-thread task of 138 s (first sync) or 121 s (refresh after a
  reload), measured in headless Chromium. Now each keyring entry caches its derived keys
  (`Entry::derived`), `channels_lineage` builds one label/signer index per call
  (`brief::Known`), and the page derives the keys in 64-key slices at startup
  (`warmKeys`), so no single task pays for all of them.
- **The sync is a service of its own, in a Web Worker** (`src/sync.worker.js`, its own
  wasm instance, `JsSync` over `subbit_console::Syncer`). It owns only the sync state
  (follower, plus the local `IndexState` in Floe mode) and does every fetch, decode and
  local ingest. It persists its state to IndexedDB (one entry per setup key) and sends
  the page CBOR `Batch`es (view deltas of at most 200 channels, and the live set) as it
  goes:
  - index mode: each page as it is applied (`subbit_index_client::sync_pages`);
  - Floe mode: all rows before any spend is resolved, then the resolved spending blocks
    64 at a time (`subbit_index::ingest::tick_in_steps` with `IndexState::add_spends`).
    Unresolved end-markers sit at the ledger tip meanwhile, so a line reads as ended
    "now", never final too early. The view is re-read and diffed per step, because a
    resolved spend can move a marker back in time, which the follower's cursor protocol
    cannot express.

  The page merges each batch with `syncMerge` (short and synchronous; a batch for
  another source, URL or network is ignored) and is never waited on. A reload shows the
  kept view at once (the worker sends it whole), and the next refresh is a delta.

- **Rows are cheap.** `channelRowsPageJson(depth, query)`: the engine filters (known,
  state, mine), tallies and cuts to one page (`LineageView::page`). Only the page crosses
  into JS, not 2,561 rows of JSON. Views re-read at most every 250 ms while batches
  stream in (`tickSoon`). The Channels view shows "syncing… index page n, m channels" or
  "resolving spends n/m", and Refresh just posts to the worker.
- **No re-entrancy, for real.** `JsConsole` has no async methods left, so nothing holds
  it across a wait:
  - The wallet is a separate `JsWallet`. Each wallet op is a synchronous `*Begin` on the
    console that copies out what it needs (`connectCip30Begin`, `connectEmbeddedBegin`,
    `paymentBegin`, `sweepBegin`, `referenceBegin`), then the async `JsWallet` call.
    Wallet ops still run one at a time (`serial`), and `run` no longer waits on them.
  - Submit runs on a working copy (`Ctx::submit_begin` / `JsWallet.submit` /
    `submit_finish`). Queue edits are refused with `SubmitBusy` while it runs; reads,
    merges and refreshes go on.
  - Provider terms: `fetchProviderTerms` (a free function), then `providersIngest`.
  - Old cause: an async `&mut self` method (`submit`, `walletInfoJson`, `connect*`,
    ...) was still mid-await when `run` touched the console. `submit` was never
    serialised at all, and `run`'s `walletIdle()` left a micro-task gap.
- **Interrupted spend resolution heals** (review finding). `IndexState::unresolved_spends`
  is over the whole state, so a tick after a failed or partial resolution (or after a
  restore) picks up what is left, not just its own rows' spends. A tx Floe cannot find is
  marked (`mark_unfound`) and not asked for again until the next rebuild; the server's
  atomic `tick` is unchanged.

Measured 2026-11-25, headless Chromium 156, canary dev store (897 keys), live canary
index (2,561 channels), Refresh pressed on the Channels tab (`perf.mjs` probe, not
committed):

|                                               | before           | after                                                                          |
| --------------------------------------------- | ---------------- | ------------------------------------------------------------------------------ |
| longest main-thread task, first sync          | 138,551 ms       | 55 ms (none over 100 ms)                                                       |
| longest task, refresh after reload            | 121,491 ms       | none over 50 ms                                                                |
| first rows                                    | after the freeze | ~100 ms                                                                        |
| all 2,561 rows                                | ~2 min           | ~400 ms; whole sync incl. Floe live set ~0.7 s (fetched alongside)             |
| rows on reload, before any refresh            | no               | yes, ~2 ms                                                                     |
| Floe mode (real preprod Floe, 2,267 channels) | not measured     | rows at 8.5 s (Floe history), 230 spends in 4 steps over ~1.3 s, no long tasks |

### Left

- **Keyring channels first** when resolving spends in Floe mode: needs the keys in the
  worker (or a predicate over `Constants` sent with the config). Not done; spends are
  resolved in hash order.
- **Auto-refresh** (see "Watching a canary run"): the worker makes it cheap. Add a
  timer message.
- **Filter to our channels.** The first index sync pulls every channel the index serves,
  and Floe mode caches every channel at the validator. Decide whether the client filters
  or the index takes a filter (by consumer or provider keys). That would also shrink the
  persisted state and both wasm heaps.
- **Rows still build every channel** per re-read (about 35 ms native debug for 2,561), then
  cut to a page. Cache the computed rows per view version if it starts to show.
- **First Floe-mode sync waits on Floe's history** (8.5 s for the canary validator).
  **Upstream Floe:** put the spending block on the utxo (`spent_at: ChainPoint` next to
  `spent_by`, floe-dto-http `query.rs:165`), or add a light "block of tx" query, so no
  full tx is fetched per end-marker. That would help subbit-index's ingest too.
- **Memory.** Two wasm instances now (page and worker). The worker holds the follower
  (and the Floe-mode `IndexState`), and the page holds a mirror of the view. Earlier
  measurement: 30.75 MB total after a canary refresh, 20.84 MB of it wasm linear memory.
  Re-measure both heaps.
- **Old IndexedDB entry.** The pre-worker key `sync-state` is no longer read (entries are
  now `sync-state:<setup key>`). The first sync after upgrading is a full one; the old
  entry could be deleted.
- **e2e has no index mock** (see below). The browser checks above ran against the live
  canary index.

## Watching a canary run

Today: the canary's `app_store` mirrors its console store (consumer and provider keys,
the index URL) into `dev-store.json`. You load it with "Load test store" and refresh by
hand (see `docs/design/canary.md`, "Watching a run in subbit-app"). Missing:

- **Live updates.** Refresh is manual. Add an auto-refresh toggle (poll the index every
  few seconds; the `Follower` already makes each poll a small delta).
- **Live keyring.** New consumers only show after another "Load test store", which
  replaces the whole store and the follower. Wanted: re-read the served store and merge
  only the new keyring entries, keeping the follower and view.
- **Index port changes per run.** The canary starts subbit-index on a free port, so the
  store's `index_url` is only right for that run. Either give the canary an optional fixed
  index port, or have the app pick up a changed `index_url` on re-load (as above).
- **No provider entry.** The store holds the provider's key but not a `providers` entry
  (gate URL plus fetched terms), so nothing in the app ties channels to the spawned gate.
  Add one when the gate spawns (its `/terms` is already CORS-open).
- **Run-level view.** What a canary watcher wants is not in the app: consumers by persona
  and state, L2 spend rate and rejections (gate `/metrics`), index readiness and lag,
  and the canary's own staged-vs-landed counts. Decide whether this belongs in the app or
  in a small separate page fed by `metrics_log`.
- **e2e has no index.** The mock Floe in `test/` has no subbit-index, so `refresh` in the
  e2e will fail. Add a mock `/query/search-channels` (or a fixed-page `mock-index`).
- **Key flags.** The canary registers consumers with `is_consumer` only (not `is_iou`),
  matching how it signs. Check the app's channel view doesn't need `is_iou` to mark them
  as ours.

## Testing

- **Test against a real provider.** Everything so far runs against a mock
  Floe, plus a read-only look at the real Floe. Nothing has opened, topped up,
  closed or settled a channel against a _real_ provider. Do it on preprod:
  add a real provider (fetch its terms), open a channel with it, use the
  channel (get a service paid with an IOU), top up, close, and settle, with the
  embedded wallet and then with a real CIP-30 extension (Eternl/Lace). Check at
  each step what the console shows against what the chain and the provider say,
  note every surprise (terms mismatches, reference script, validity intervals,
  fees, finality timing), and turn the repeatable parts into a guarded e2e
  (`E2E_PROVIDER=…`, off by default, like `E2E_REAL`). Needs: a provider
  endpoint, a funded preprod key, and the reference script.

## UI

- **Faster refresh.** Refresh fetches the whole history from genesis, page
  after page, every time (~4 s for ~1,600 lines; building the rows is ~30 ms).
  Next: keep the last snapshot and ask Floe only `since_slot` the old tip,
  merging new utxos and newly-set `spent_by`; show the old list while it runs.

- **Wallet: balance of tokens, reference-script availability, and a "not the
  consumer of this channel" warning.** (Address, balance, utxo count, name and
  one-click switching are done.)

## Tests: rationalise

Where we are: one e2e script, `test/e2e.mjs` (~1,600 lines, 45 steps), plus
the Rust unit tests in `packages/console` (the engine, including
`channels::lineage`). Nothing tests the JS on its own, and the e2e file has
grown by accretion. Concretely:

- **The e2e steps share state.** Each step relies on what the previous ones
  left behind (keys added, provider saved, a channel queued, the wallet
  connected), so one failure cascades into dozens (this happened repeatedly
  while building this UI) and no step can be run alone. It also hid a bug in
  our own test: a wait on "a toast exists" was satisfied by a stray toast from
  an earlier step, not the one under test.
- **Helpers are a string of JS** (`HELPERS`) evaluated in the page and called
  through more strings (`sec(..., "T.click(s, 'Save')")`). No syntax checking,
  no reuse outside this file, hard to read.
- **Selectors are text and class names** ("Add key…", `.toast.error`,
  `tbody tr`), so copy changes break tests that are not about copy.
- **Fixed sleeps** (300 ms for media queries, 500 ms for "nothing was
  overwritten", 1.5 s for "did not reconnect") are slow and can still flake.
- **Coverage is lopsided.** Lots of happy-path flow, little on: the Rust
  grouping of channels by line (only Rust unit tests, plus one assertion
  against the real Floe), the router's parsing, the toast and wizard logic,
  dark mode, a real phone, and accessibility beyond a few aria assertions.
- **Real Floe is a mode of the same run** (`E2E_REAL`), and its assertions
  depend on live preprod data, so it can fail for reasons unrelated to a change.

Plan, in order:

1. **Split the harness from the tests.** Move the browser driver and page
   helpers into `test/harness.mjs` (real functions, not strings); tests become
   small files by area: `first-run`, `settings`, `channels`, `queue`, `wallet`,
   `storage`, `routing`, `a11y`, `mobile`.
2. **Independent steps.** Each file starts from a known state, built by
   importing a fixture store (we already have the CLI-made `dev-store`) or
   running the first-run wizard once, then does its own thing. Use a fresh
   browser profile per file so files can run in parallel.
3. **Add a fast tier for pure JS** (Vitest, no browser): `router.parse/format`,
   `toast` (dedupe, max, expiry), the wizard's step/skip/early-finish rules,
   `copy`. Keep logic out of components so this stays easy (it matches the
   rule that skins carry no logic).
4. **Keep engine logic in Rust tests**, and delete e2e assertions that merely
   re-check them (amount formatting, state labels). Keep the one real-data
   check that rows are per channel.
5. **Stable hooks:** add `data-testid` for what tests need; stop selecting by
   visible text or class.
6. **Replace sleeps with conditions** (wait for the state, not the time);
   where "nothing happens" must be asserted, assert after a deterministic
   event instead.
7. **Make the real-Floe check a separate opt-in job** with loose assertions
   (it lists channels, groups them, pages them), not part of the default run.
8. **Fill the gaps:** dark-mode and phone-width screenshots reviewed in CI
   artefacts, an axe accessibility pass over each screen, and one test per
   storage failure mode (already present, keep).
9. **Wire it into Nix/CI** as a flake check (needs `nix/console-www.nix` to
   build the Vite app first: `nix/console-www.nix` still packages the old static layout).

Done when: any single test file runs alone and passes, the default run needs
no network, and a UI change shows up as one or two failing tests, not forty.
