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
Channel lineage comes from a `subbit-index` (`config index <url>`) or, with the index URL
empty, from Floe directly through the index's own cache run locally. `config` shows which.

Design (engine and skins, sync worker, channel model):
[`docs/design/console.md`](../../docs/design/console.md).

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
