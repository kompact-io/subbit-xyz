# subbit-index

An in-memory cache over Floe that reconstructs subbit channel lineage and serves it to the gate
and the console (`POST /query/search-channels`).

- `lineage-index`: the server (`src/bin/lineage.rs`), `--config <toml>`.
- `mock-index`: a fixed-data server for tests; `subbit_index::fake` for in-process tests.
- `subbit_index::state::IndexState`: the cache itself, also run locally by the console.

Design, API and configuration: [`docs/design/index.md`](../../docs/design/index.md).
