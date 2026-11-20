# packages/app: backlog

Things we know we want and have deliberately not done yet. Newest first.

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
