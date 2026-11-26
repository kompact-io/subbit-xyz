# subbit-console

Manage `subbit` channels as a consumer (or, switched on in Setup, a
provider), from a command line or a browser. Both are thin skins over one
logic engine, `Ctx`, so they cannot drift apart.

## Run

```sh
# CLI
cargo run -p subbit-console -- channels            # list channels (live set from Floe, lineage from the index)
cargo run -p subbit-console -- --help              # everything else; add --json to any command

# Web
(cd packages/app && npm install)                   # once
npm --prefix packages/app run wasm                 # after any Rust change (~2 min)
npm --prefix packages/app run dev                  # then open the URL Vite prints

# Prefill a throwaway store to click around with (dev only, holds keys)
bash packages/app/dev-store.sh                     # then Setup → Data → "Load test store"

# Tests
cargo test -p subbit-console
```

Defaults to preprod at `https://floe.kompact.io`; change it in Setup
(`config floe <url> <network>` on the CLI).
Channel lineage comes from one of two sources, and both feed the same incremental
`Follower` (so a refresh after the first is a delta either way). With an index URL (no
default; set it in Setup, or `config index <url>` on the CLI) it is read from a
`subbit-index` (an in-memory cache over Floe). With the index URL empty (`config index
""`) the console runs the index's own cache locally: a `subbit_index::state::IndexState`
ticked from Floe (`search_since` deltas, `ReadTx` only for newly spent channels, 8 in
flight), the same code the index server runs. The index is still the efficient path (the
first Floe-mode sync resolves every ended channel). `config` shows which source is active.

The synced state survives a restart: `Ctx::sync_state_export`/`sync_state_import` (compact
CBOR, tagged with the source, URL and network; anything that does not match, or is stale,
is ignored and the next refresh starts from scratch). The CLI keeps it in `<store>.sync`
next to the store; the web app's sync worker keeps it in IndexedDB (see below).

The CLI (and tests) refresh in-process: `Ctx::refresh_all` is `Ctx::refresh_begin` (sync,
returns a `RefreshJob` that owns what it needs), `RefreshJob::run` (all the I/O) and
`Ctx::refresh_finish` (sync).

The web app runs the sync as a service of its own, off the page's thread: a `Syncer`
(`src/refresh.rs`) in a Web Worker with its own instance of the wasm bundle (`JsSync`,
driven by `packages/app/src/sync.worker.js`). It owns only the sync state (the follower,
plus the local `IndexState` in Floe mode), does every fetch, decode and local ingest,
persists its state to IndexedDB, and sends the page what changed as CBOR `Batch`es (a
`subbit_index_client::Delta` of at most 200 channels, or Floe's live set) as it goes:
each index page as it is applied; in Floe mode the rows before any spending block is
resolved (`subbit_index::ingest::tick_in_steps`, with unresolved end-markers at the tip
meanwhile), then the resolved blocks 64 at a time. The page merges each batch into its
`JsConsole` with `syncMerge` (short and synchronous; a batch for another source or URL is
ignored) and reads rows with `channelRowsPageJson` (filtered, counted and cut to one page
in Rust, `LineageView::page`). The page sends `syncConfigJson()` with each refresh; a new
key drops the worker's state.

No `JsConsole` method is async, so nothing ever holds the console across a wait (the old
"recursive use of an object" panic). The wallet is a separate `JsWallet`: each wallet op
is a synchronous `*Begin` on the console that copies out what it needs, then the async
`JsWallet` call. A submit runs on a working copy (`Ctx::submit_begin`, folded back by
`submit_finish`), and queue edits are refused with `SubmitBusy` meanwhile. Provider terms
are fetched by the free function `fetchProviderTerms` and saved with `providersIngest`.
Browser tests: see [Test](#test).

```
              ┌──────────────── Ctx (src/ctx.rs) ────────────────┐
 ui::cli ───▶ │ keys · providers · asset classes · queue ·       │ ◀─── ui::wasm ◀─── packages/app
 (clap, I/O,  │ channels · tags · amounts · submit · claims      │      (wasm-bindgen)  (DOM only)
  render)     └──────────────────────────────────────────────────┘
```

The host (CLI or browser) supplies only: storage, fetch, entropy, a clock and
rendering. Everything else, including formatting (`fmt`), amount and tag
parsing, and what the queue holds, is the engine.

## Build

```sh
cargo build -p subbit-console              # CLI: target/debug/subbit-console
cargo run -p subbit-console -- --help
cargo build -p subbit-console --features grpc  # CLI over Floe gRPC (e.g. https://grpc.floe.kompact.io)
npm --prefix packages/app run wasm         # web: wasm bundle into packages/app/pkg (gitignored, ~2 min)
```

The web UI is a Vue + Vite PWA in `packages/app` (`npm run dev`, or `npm run build` for `dist/`;
installable from the browser). Rebuild the wasm after any Rust change.

The CLI talks to Floe over HTTP/JSON by default. A Floe whose HTTP side does not
route `/submit` (floe.kompact.io at the time of writing) needs the `grpc` build
feature, with the gRPC host as the Floe URL. It is a build choice, not a runtime
one, and the web build is unaffected.

## Use

Amounts are base units (`5000000`) or carry the asset's symbol (`5 ₳`,
`10.5 usd`); a decimal point without the symbol is refused. Tags are hex when
they parse as hex, otherwise text; `@name` forces text, `\@name` is a literal
`@`. Every CLI command takes `--json` (stdout is data, stderr is narration);
secrets are read from stdin, never arguments.

```sh
subbit-console config floe https://floe.kompact.io preprod
subbit-console config index http://127.0.0.1:7823
subbit-console keyring generate me --consumer --iou
subbit-console providers add demo https://provider.example
subbit-console channels                    # fetch + show every channel
subbit-console queue open --provider demo --iou me --consumer me --tag my-service "5 ₳"
subbit-console queue close <keytag>        # one queued action per channel
subbit-console submit                      # build, sign (embedded wallet), submit
```

The store is one JSON file (`--path`, `SUBBIT_CONSOLE_PATH`), written
atomically and owner-only; it holds signing keys.

## Test

```sh
cargo test -p subbit-console               # engine unit tests + CLI tests (tests/cli.rs)
```

The browser test needs a Chromium and Node (no npm packages), the wasm bundle
and the CLI built:

```sh
(cd packages/app && npm run wasm && npm run build) && cargo build -p subbit-console
CHROMIUM=/path/to/chromium node packages/app/test/e2e.mjs
```

It serves the page itself, drives headless Chromium over the DevTools
protocol, uses a mock Floe for deterministic ownership flows
(`packages/app/test/fixtures/search_utxos.json`, regenerate with
`cargo run -p subbit-console --example mock_floe_fixture`) and, when
reachable, also refreshes through a real Floe. Environment:

| variable    | meaning                                                  |
| ----------- | -------------------------------------------------------- |
| `CHROMIUM`  | browser binary (default `chromium` on `PATH`)            |
| `FONT_DIR`  | a fonts directory, if the browser has no system fonts    |
| `CLI`       | the `subbit-console` binary (default `target/debug/...`) |
| `E2E_REAL`  | `0` to skip the real-Floe step                           |
| `REAL_FLOE` | the real Floe's URL (default `https://floe.kompact.io`)  |
| `SHOTS`     | a directory to save screenshots into                     |

A headless Chromium with no fonts renders no text at all; set `FONT_DIR` to any
directory of `.ttf` files.

## Test store (dev only)

`packages/app/dev-store.sh [floe-url] [network]` writes a gitignored
`packages/app/dev-store.json` (a couple of keys, an embedded wallet, an asset class and
a provider). While it is served, Setup → Data shows "Load test store". The
file holds signing keys in the clear.
