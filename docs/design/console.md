---
title: "Console"
authors: "@waalge"
---

## Intro

`subbit-console` manages channels as a consumer (or a provider): keys, providers and their
terms, asset classes, the step queue, channels, submit. One logic engine, `Ctx`, serves every
skin:

```
              ┌──────────────── Ctx (src/ctx.rs) ────────────────┐
 ui::cli ───▶ │ keys · providers · asset classes · queue ·       │ ◀─── ui::wasm ◀─── packages/app
 (clap, I/O,  │ channels · tags · amounts · submit · claims      │      (wasm-bindgen)  (Vue, binds only)
  render)     └──────────────────────────────────────────────────┘
```

The host supplies storage, fetch, entropy, a clock and rendering. Everything that decides what
is legal, what is mine, what to build, and how to format it (`fmt`, `config::Display`) is the
engine. A skin carries no logic, so the CLI, the web app and the canary cannot drift apart.
Submission goes through the shared `Lifecycle` ([submit lifecycle](./submit-lifecycle.md)).

## Lineage and sync

Channel lineage has two sources, both feeding the same incremental `subbit_index_client`
`Follower`, so every refresh after the first is a delta:

- **Index mode:** pages from a `subbit-index`.
- **Floe mode** (no index URL): the console runs the index's own cache locally, a
  `subbit_index::state::IndexState` ticked by the index's ingest code (`search_since` deltas,
  `ReadTx` only for newly spent channels, 8 concurrent). Resolved spends deeper than the reorg
  margin are never re-read; an interrupted resolution heals on the next tick
  (`unresolved_spends` is over the whole state).

Sync state survives restarts (`sync_state_export`/`import`: CBOR tagged with source, URL and
network; a mismatch starts over). The CLI keeps it next to its store; the web app in IndexedDB,
which stores bytes natively, is usable from workers and doesn't block like localStorage.

In the web app the sync runs in a Web Worker (`src/sync.worker.js`, its own wasm instance,
`JsSync` over `Syncer`). It owns the follower (and the local `IndexState`), does every fetch,
decode and ingest, and posts CBOR batches (deltas of at most 200 channels, and the live set):
each index page as applied; in Floe mode all rows first, then resolved spends 64 at a time,
with unresolved end-markers held at the tip so a line never reads as ended too early. The page
merges batches with the short synchronous `syncMerge` and reads one filtered, counted page of
rows from Rust (`channelRowsPageJson`, `LineageView::page`), so 2,500 channels never cross into
JS as JSON.

## No re-entrancy

A wasm `async fn(&mut self)` holds its borrow across every await, so any other call into the
object meanwhile panics ("recursive use of an object"). Hence no `JsConsole` method is async:
each wallet op is a synchronous `*Begin` that copies out what it needs, then an async
`JsWallet` call; submit runs on a working copy (`submit_begin`/`submit_finish`) and queue edits
are refused with `SubmitBusy` meanwhile; provider terms are fetched by a free function and saved
with `providersIngest`.

## Channel model

The index records what each txo is, not the step that made it. Steps are deduced from
consecutive txos (`channels/timeline.rs`): more funds with the same subbed is an Add, more
subbed a Sub; now Closed is a Close, now Settled a Settle; Closed then Ended an Elapse, Settled
then Ended an End. A line whose oldest txo already has something subbed was first seen mid-way.

An `Ended`/`Terminated` marker repeats the (spent) txo it ends, and a live set fetched a moment
earlier can still list that txo, so a marker is never actionable.

Slot to time: every channel txo is post-Shelley, where a slot is a second, so time is
`slot + offset` with the offset from the network's `posix_to_slot`.

In-flight txs are finalized by any sync that sees the channel txo they made
(`Ctx::finalize_seen_in_flight`), not only by the submit that sent them; an End makes no txo, so
the Queue offers "forget".

## Performance

Derived public keys are cached per keyring entry (`Entry::derived`) and label/signer lookups use
one index per call (`brief::Known`). Re-deriving them per channel was ~11M ed25519 derivations
per render on a canary store and froze the page for two minutes; moving work to a worker did
not help until that was fixed. Profile before moving work around.

## Links

A provider links `<console>/open/?provider=<base URL>` (e.g. the Echo page links
`https://app.subbit.xyz/open/`). That static page (`packages/app/public/open/`) forwards to
the console the visitor chose, which it remembers, else offers its own, so a provider links
one place whatever console its visitors use. `/open/` alone changes or forgets the choice.
The console takes it as `?open=<base URL>` (`src/link.js`): an unknown provider is added,
after asking, under its host name, its terms are fetched, and New channel opens with it
chosen.

The manifest adds `protocol_handlers` for `web+subbit:<base URL>`, which lands as
`?open=web+subbit:…`, and `launch_handler: navigate-existing`. A web app can't claim a URI
scheme beyond that: only an installed app in desktop Chromium takes `web+subbit:`. On
Android an installed app opens its own in-scope links, the forwarding page included.

Back the other way, once a channel's open is final and its IOU signing key is held here, the
channel page offers "Copy stamp setup": one `subbit-stamp:1:<key>:<tag>` line
(`subbit_stamp::StampSetup`) that a client's stamp is built from (`JsStamp.fromSetup`). The
key stays the console's; the client only borrows it to spend.

## Browser notes

- A `<dialog>` opened with `showModal()` sits in the top layer above any `z-index`. Toasts are a
  `popover="manual"` stack, re-raised whenever a dialog opens or a toast appears. Reset popover
  defaults in the plain `.toasts` rule, not `.toasts[popover]`. While a modal is open the page
  doesn't scroll (`:root:has(dialog[open])`).
- Check new symbols in headless screenshots: `⧗` has no glyph in common fonts; `↩` is used for
  elapse.
- Number notation is `compact` (`12.3K`, `3e-6`); state is sent as parts (`StateCells`) so views
  lay it out in columns.

## Testing

`packages/app/test/e2e.mjs` drives headless Chromium over the DevTools protocol against a mock
Floe (and, opt-in, the real one); see `packages/console/README.md` for how to run it. Gotchas:
`innerText` follows `text-transform`; leaving a view remounts it and resets its filters;
`pkill -f <pattern>` from a shell whose command line contains the pattern kills that shell; the
browser logs failed health probes whatever the page does, so the e2e ignores those URLs; a
`Page.navigate` that changes only the hash fires no load event (`navigate` reloads instead).
