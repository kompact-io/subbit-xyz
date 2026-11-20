//! Wall-clock source for `tx::submit`'s pick loop. `subbit_tx::Bounds` is
//! just a caller-supplied window, nothing more -- it never reads a clock
//! itself (see its own doc), so whoever actually needs "now" to build one
//! has to get it from somewhere that works compiled either way (native
//! `ui::cli`/`subbit-canary`, or wasm `ui::wasm`), same "same logic engine
//! everywhere" rule as `sleep`'s own doc. `web-time` is a drop-in
//! `std::time` on every other target, so this is unconditional rather than
//! wasm32-gated.

pub(crate) fn now() -> subbit_core::Instant {
    let ms = web_time::SystemTime::now()
        .duration_since(web_time::UNIX_EPOCH)
        .expect("system clock before unix epoch")
        .as_millis() as u64;
    subbit_core::Instant::from_millis(ms)
}

/// How far before "now" the chosen validity window's `lower` starts -- a
/// hedge against this process' own clock running fast relative to the slot
/// the tx actually lands in, same reason the old `Bounds::twenty_mins` hack
/// padded its own lower (blockfrost slots not aligning with wall-clock
/// time).
const VALIDITY_PAD: std::time::Duration = std::time::Duration::from_secs(60);
/// How wide the window is, from `now - VALIDITY_PAD` onward.
const VALIDITY_SPAN: std::time::Duration = std::time::Duration::from_secs(5 * 60);

/// The one `Bounds` `tx::submit`'s pick loop (and `ui::wasm`'s own direct
/// pick/build) ever picks against -- see `Queue::pick`'s own doc: there's
/// exactly one validity interval per tx, used only by whichever `Close`/
/// `Elapse` wants happen to be staged (everything else ignores it).
pub(crate) fn pick_bounds() -> subbit_tx::Bounds {
    subbit_tx::Bounds::around(
        now(),
        subbit_core::Duration::from(VALIDITY_SPAN),
        subbit_core::Duration::from(VALIDITY_PAD),
    )
}
