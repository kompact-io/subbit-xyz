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
/// by staged `Close`/`Elapse` wants (see `Queue::pick`). Its upper end stays within
/// half the network's `forecast_horizon` of now: a node refuses a bound past the
/// horizon (a local devnet's is a minute; a public network's, 36 hours).
pub(crate) fn pick_bounds(forecast_horizon: subbit_core::Duration) -> subbit_tx::Bounds {
    let now = now();
    let mut bounds = subbit_tx::Bounds::around(
        now,
        subbit_core::Duration::from(VALIDITY_SPAN),
        subbit_core::Duration::from(VALIDITY_PAD),
    );
    let reach = now + subbit_core::Duration::from_millis(u64::from(forecast_horizon) / 2);
    bounds.upper = bounds.upper.map(|upper| upper.min(reach));
    bounds
}
