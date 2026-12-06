//! Wall clock for building `subbit_tx::Bounds`, which never reads a clock
//! itself. `web-time` works natively and on wasm.

pub(crate) fn now() -> subbit_core::Instant {
    let ms = web_time::SystemTime::now()
        .duration_since(web_time::UNIX_EPOCH)
        .expect("system clock before unix epoch")
        .as_millis() as u64;
    subbit_core::Instant::from_millis(ms)
}

/// Hedge against our clock running fast relative to the slot the tx lands in.
const VALIDITY_PAD: std::time::Duration = std::time::Duration::from_secs(60);
const VALIDITY_SPAN: std::time::Duration = std::time::Duration::from_secs(5 * 60);

/// The one `Bounds` every pick uses: one validity interval per tx, used only
/// by staged `Close`/`Elapse` wants (see `Queue::pick`).
pub(crate) fn pick_bounds() -> subbit_tx::Bounds {
    subbit_tx::Bounds::around(
        now(),
        subbit_core::Duration::from(VALIDITY_SPAN),
        subbit_core::Duration::from(VALIDITY_PAD),
    )
}
