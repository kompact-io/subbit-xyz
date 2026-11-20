# Proposal: make `subbit-console` a platform-independent engine

- **Status:** proposed
- **Scope:** `packages/console`, its two UI adapters, `www/app.js`, and native
  consumers (`subbit-canary`)
- **Goal:** turn the current "core logic + in-crate adapters" arrangement into
  a compiler-enforced core/ports/adapters split, so a new platform supplies
  effects and representations while reusing all decisions unchanged.

## 1. Why

`packages/console/src/lib.rs:1-10` already states the target: the host supplies
storage, fetch, logging and rendering; everything else lives in the library.
The code largely honours this, but four classes of divergence remain:

1. **Host effects are chosen by file location, not injected.** Storage is
   duplicated (`ui/cli.rs:20-34`, `ui/wasm.rs:57-61`, `:282-315`), Floe and
   provider clients are constructed inside the wasm adapter
   (`ui/wasm.rs:77-95`, `:459-486`), and clock/sleep are hardwired target shims
   (`sleep.rs:15-30`, `time.rs:10-16`, called from `tx/submit.rs:143`, `:271`,
   `:285`, `:292`, `:361`).
2. **Decisions still live in the browser.** `www/app.js` owns Floe/network
   config (`:11-60`), wallet-network policy (`:246-271`), manual `Terms`
   construction including defaults (`:927-1008`), and submit preparation
   (`:1128-1158`).
3. **Boundaries are not mechanically checked.** The Rust/JS contract has
   already drifted: Rust `submit(&mut self)` (`ui/wasm.rs:835-836`) vs JS
   `store.submit(config.floe.network)` (`app.js:1158`), and Rust
   `queueRefreshTxosJson(network, utxos_json)` (`ui/wasm.rs:534-539`) vs JS one
   argument (`app.js:698`). Comments are stale in both directions
   (`app.js:14-17`, `ui/wasm.rs:20-22`).
4. **Core types carry boundary representations.** `Ctx` is serde-derived and
   its public API names `floe_dto_http::query::Utxo` (`ctx.rs:41`, `:188`,
   `:247-248`, `:359`, `:379`); `Error` mixes `serde_json`/`std::io` and
   stringifies foreign failures (`error.rs:18-46`).

The historical plan is explicit about the desired shape: "a unified core with
thin wrappers to make it Native or Wasm" (`git show 4bac96e^:plan-subbit-console.md`).
This proposal finishes that work.

## 2. Success criteria

- The engine crate has **no** dependency on `wasm-bindgen`, `web-sys`, `js-sys`,
  `gloo-net`, `tokio`, `clap`, or a Floe transport. `cargo tree` proves it.
- Every effect crosses a **trait**; every platform decision crosses a **typed
  input**. No `#[cfg(target_arch)]` inside engine logic modules.
- JS/CLI only bind fields, call typed methods, and render returned views. No
  validation, defaults, network policy, or orchestration remains in `app.js`.
- All engine behaviour is testable with in-memory ports and no browser,
  filesystem, socket, or real clock.
- The generated wasm bindings are checked against JS calls in CI, so the two
  known drifts cannot recur.

## 3. Non-goals

- Rewriting Cardano/tx construction, `subbit-tx`, `subbit-core`, or the Aiken
  validators.
- A plugin ABI, `dyn` dispatch, or a generic "UI framework" abstraction.
  Ports are compile-time generics; the wasm wrapper is a concrete type.
- Moving display formatting into the engine. Views stay data; widgets stay in
  the host. Shared narration strings may remain in the engine via `Reporter`.

## 4. Target architecture

```
packages/console/            subbit-console        rlib, pure engine
  Ctx, settings, channels, views, tx, admin, ports
  deps: subbit-core/-tx/-wallet/-dto, floe-client (bare), serde
        NO tokio / wasm-bindgen / web-sys / js-sys / gloo-net / clap

packages/console-cli/        subbit-console-cli    bin
  FileStore, TokioTimer, clap parsing, stderr rendering

packages/console-wasm/       subbit-console-wasm   cdylib + www/
  LocalStorageStore, BrowserTimer, GlooHttp, CIP-30/embedded wallets, DOM

packages/canary/             uses engine + TokioTimer + Floe gRPC Backend
```

The engine exposes a facade that owns the model plus injected ports:

```rust
pub struct Engine<S: Store, T: Timer, H: HttpClient, R: Reporter> {
    ctx: Ctx,
    store: S,
    timer: T,
    http: H,
    reporter: R,
}
```

`wasm-bindgen` cannot export a generic struct, so `JsConsole` wraps a
_concrete_ `Engine<LocalStorageStore, BrowserTimer, GlooHttp, Logs>`. That is
the intended thin wrapper, not a leak.

## 5. Ports

Add `src/ports.rs` to the engine. Use RPITIT/generics (no trait objects) so the
same code compiles for native and wasm:

```rust
pub trait Timer {
    fn now(&self) -> subbit_core::Instant;
    fn sleep(&self, dur: std::time::Duration) -> impl Future<Output = ()>;
}

pub trait Store {
    fn load(&self) -> Result<Option<Ctx>, StoreError>;
    fn save(&self, ctx: &Ctx) -> Result<(), StoreError>;
}

/// The host performs a GET; it does not choose or decode a representation.
pub struct HttpResponse {
    pub content_type: Option<String>,
    pub body: Vec<u8>,
}

pub trait HttpClient {
    fn get(
        &self,
        url: &str,
        accept: &str,
    ) -> impl Future<Output = Result<HttpResponse, FetchError>>;
}

pub trait Reporter {
    fn push(&mut self, level: Level, message: String);
}
```

**Why bytes + content-type, not text?** Provider discovery fetches a provider's
own `.well-known/subbit` URL (`subbit_l2_dto::WELL_KNOWN_PATH`), not a Floe
server, so the existing `floe_client::Backend` port cannot express it — that is
why `ui/wasm.rs:459-486` reaches for `gloo_net` today. `Terms` has **two**
representations: it derives both `serde` and `minicbor`
(`packages/l2-dto/src/terms.rs:17-18`, round-trip test at `:89-90`), and the
dialects differ (`packages/l2-dto/Cargo.toml:14-19`: vanilla CBOR, x402 JSON).
The shipped gate currently serves plain JSON at that route
(`packages/gate/src/app.rs:180-184`), but choosing JSON in the _port_ would bake
a wire-format decision into the wrong layer and break a CBOR-serving provider.

So the port is only "do a GET with this `Accept` header, give me the status,
content-type and bytes back." `Engine::providers_fetch` owns the decisions:
append the well-known path, choose the `Accept` value, decode via
`serde_json::from_slice` or `minicbor::decode` (content-type when present,
fallback sniff/parse otherwise), validate, and stamp `fetched_at` from
`Timer::now`. That keeps representation policy in the engine and out of every
host. A coarser `ProviderDiscovery::terms(...)` port would push URL, negotiation
and parsing back into each adapter — exactly the divergence being removed.
`FetchError` is opaque so the engine never names `reqwest`/`gloo-net` errors;
`minicbor` must move from dev-dependency to a real engine dependency (it is
distinct from the existing `minicbor_old` used for Floe datum conversion).
A typed `&url::Url` argument instead of `&str` is a reasonable refinement.

Existing ports are kept, not reinvented:

- `subbit_wallet::Wallet` (`packages/wallet/src/wallet.rs:42-74`) for signing,
  UTXOs and submission.
- `floe_client::Backend` for chain queries; `discover_history` stays generic
  (`settings/floe.rs:33-49`).
- `Logs` implements `Reporter`; the wasm adapter drains it into JS and the CLI
  flushes it to stderr.

Precedent for injected time already exists: `subbit-wallet`'s
`wait_for_landing_with` takes a caller-supplied `sleep`
(`packages/wallet/src/wallet.rs:84-89`), and `tx/plain.rs:141` already passes
`crate::sleep::sleep` explicitly.

Host implementations:

| Port         | Native                                               | wasm                                                      |
| ------------ | ---------------------------------------------------- | --------------------------------------------------------- |
| `Timer`      | `TokioTimer` (tokio sleep + `web-time`/`SystemTime`) | `BrowserTimer` (`window.setTimeout`, `js_sys::Date`)      |
| `Store`      | `FileStore` (`--path`, currently `ui/cli.rs:20-34`)  | `LocalStorageStore` (`ui/wasm.rs:288-315`)                |
| `HttpClient` | `ReqwestHttp` for CLI/canary                         | `GlooHttp` for `.well-known` GET                          |
| `Wallet`     | `Embedded` over gRPC (`canary/src/chain.rs`)         | `WalletHandle` (CIP-30 or embedded, `ui/wasm.rs:167-234`) |
| `Backend`    | `floe_client::grpc::Client`                          | `floe_client::http::json::Client`                         |

## 6. Logic moved into the engine

| Today                                                              | After                                                                                                                           |
| ------------------------------------------------------------------ | ------------------------------------------------------------------------------------------------------------------------------- |
| `time.rs::pick_bounds()` reads the clock                           | `time::pick_bounds(now: Instant) -> Bounds`, pure; `submit` calls `timer.now()`                                                 |
| `sleep.rs` target shims                                            | engine calls `timer.sleep(dur)`; shims move into host crates                                                                    |
| `submit<W: Wallet>(wallet, ctx)` (`tx/submit.rs:96`)               | `submit<W: Wallet, T: Timer>(wallet, ctx, &timer)`                                                                              |
| `ui/wasm.rs:459-486` builds URL, GETs, hardcodes JSON, stamps time | `Engine::providers_fetch` uses `WELL_KNOWN_PATH`, `HttpClient`, `Timer`; core negotiates JSON/CBOR, adapter supplies only bytes |
| `app.js:11-60` config in JS localStorage                           | `FloeConfig { base_url, network }` in `Ctx`/settings, persisted via `Store`, exposed by typed setters                           |
| `app.js:246-271` network mismatch policy                           | `network_policy(expected, actual) -> Result<(), Error::NetworkMismatch>` in settings; wasm connect calls it                     |
| `app.js:927-1008` manual `Terms` + defaults                        | `providers_set_manual(label, base_url, ManualTerms)` in settings; JS binds form fields only                                     |
| `app.js:1128-1158` fetch/filter/resolve before submit              | `Engine::prepare_submit()` / `submit()` using `Backend` + `Store`; JS calls `store.submit()` and renders                        |
| duplicated `*Json` calls in both adapters                          | shared `views` module with `statuses_json`, `briefs_json`, etc.; adapters call the same functions                               |

The engine's decision rule for review: **if code reads a clock, socket,
filesystem, DOM, or formats a widget, it belongs in a host; if it decides what
is legal, what is mine, or what transaction to build, it belongs here.**

## 7. Representations and errors

- Add a domain `ChainView` as the boundary for chain snapshots. Wire
  `SearchUtxosResponse`/`Utxo` conversion stays in the `floe` module or the
  host adapter; `Ctx::{queue_refresh_txos, channels_lineage,
queue_set_reference_utxo}` stop naming `floe_dto_http` types in their public
  signatures. Serde remains the snapshot/backup codec and one of the two
  discovery decoders; the JSON-vs-CBOR choice is engine policy, not a host's.
- Replace `Queue(String)` / `Wallet(String)` with typed sources where the
  upstream type permits (`BuildError`, a wallet error enum), and add
  `Store(StoreError)`, `Fetch(FetchError)`, `NetworkMismatch { expected,
actual }`. Keep `JsError` conversion at exactly one place: the wasm adapter's
  `js_err`.
- Both adapters consume the same serde-derived view structs (`Status`, `Brief`,
  `LineageView`, `WalletView`) from engine `views`; JS never recomputes `mine`
  or `can`.

## 8. Migration plan

1. **Freeze and fix the contract.** Correct `app.js:698` and `:1158` to match
   Rust signatures, fix stale comments, add the CI binding check (§9). No
   architecture change yet.
2. **Introduce ports in place.** Add `ports.rs`, `Timer`/`Store`/
   `HttpClient`/`Reporter`, and in-memory fakes. Refactor `submit` and
   `plain.rs` to take `Timer`; move `sleep.rs`/`time.rs` implementations into
   the adapters; make `providers_fetch` a core method. Keep everything in one
   crate for this step so each commit is reviewable.
3. **Move decisions out of JS/CLI.** Add typed config, network policy,
   `providers_set_manual`, and submit orchestration to the engine. Reduce
   `app.js` to binding + rendering; delete its config/validation/orchestration
   helpers. Update the CLI to use the same APIs.
4. **Split the crates.** Move engine modules into `packages/console` (rlib
   only, feature `admin` retained), create `packages/console-cli` and
   `packages/console-wasm` with their `www/`, update workspace `Cargo.toml`,
   `xtask`, `nix/console-www.nix`, `www/build.sh`, and the README orientation.
   Point `canary` at the engine + `TokioTimer`.
5. **Finish representation/error cleanup.** Introduce `ChainView`, typed error
   sources, shared `views` helpers; strip platform dependencies from the
   engine manifest and target sections (`Cargo.toml:93-132`).

## 9. Verification

Engine tests use `MemoryStore`, `ManualTimer` (advanceable time, no sleeps),
`StubHttp`, `RecordingReporter`, `ScriptedWallet`, and `MockBackend`. Add cases
for config validation, network mismatch, manual terms defaults, provider
discovery (both JSON and CBOR bodies, missing/incorrect content-type, malformed
payloads, and `fetched_at` stamping), submit backoff with fake time, and
prepare-submit filtering. Keep the existing 78 tests as a regression baseline.

CI gates:

```sh
cargo test -p subbit-console
cargo check -p subbit-console --target wasm32-unknown-unknown
cargo check -p subbit-console --no-default-features
! cargo tree -p subbit-console | grep -E 'wasm-bindgen|web-sys|js-sys|gloo-net|tokio|clap'
node --check packages/console-wasm/www/app.js
tsc --noEmit --allowJs --checkJs packages/console-wasm/www/app.js
```

The `tsc` check against generated `pkg/subbit_console.d.ts` is what makes the
`submit`/`queueRefreshTxosJson` class of drift a build failure.

## 10. Risks and mitigations

- **API churn for `canary`.** `submit` gains a timer parameter; one call site
  (`canary/src/chain.rs`) plus its tests. Pass `TokioTimer` there.
- **Async traits are not dyn-compatible.** Use generics throughout; the wasm
  wrapper is already a concrete type. No trait objects needed.
- **Snapshot compatibility.** Adding config to `Ctx` changes JSON. Use
  `#[serde(default)]` and a migration test over an existing
  `subbit-console.json`.
- **Crate-split churn.** Do it last (phase 4), after ports and logic are in
  place; the split then becomes mechanical file moves.
- **Over-abstraction.** Do not add ports for pure data conversion, domain
  validation, or view construction; those belong in the engine directly.

## 11. Open questions

1. Should `FloeConfig` live inside the persisted `Ctx` snapshot or in a separate
   host-owned settings blob? Recommendation: inside `Ctx`, so one `Store`
   handles both and no config state is lost on export/import.
2. Should `ChainView` fully replace `floe_dto_http::Utxo` now, or only hide it
   behind an opaque type until the converter is settled? Recommendation: hide
   first, replace in phase 5.
3. Should the wasm adapter gain `wasm-bindgen-test` coverage once ports make
   it trivial? Recommendation: yes, but only for glue; engine behaviour stays
   native-tested.
