//! UI-layer adapters over `Ctx`: `cli` (the command line, `bin/cli.rs` is a
//! one-line shim calling `cli::run`) and `wasm` (the browser bundle driven by
//! `www/app.js`). Each is a skin: it parses its own input, does its own host
//! I/O (the CLI a file, HTTP and the OS rng; the browser `localStorage`, `fetch`
//! and `crypto.getRandomValues`), and renders -- the CLI through one `Render`
//! type, the web through one DOM builder. `Ctx` knows none of that; see
//! `lib.rs` for what a host supplies.
//!
//! `cli` is feature-gated (on by default; a library-only build can drop it).
//! `wasm` is gated by `target_arch` instead: it is `wasm_bindgen` glue that can
//! only compile for wasm32, so the target itself is the only sensible switch.

#[cfg(feature = "cli")]
pub mod cli;

#[cfg(target_arch = "wasm32")]
pub mod wasm;
