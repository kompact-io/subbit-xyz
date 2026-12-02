//! Cross-platform async sleep for the `Mule`'s [`clock`]: tokio natively,
//! `setTimeout` on wasm.

use std::time::Duration;

#[cfg(not(target_arch = "wasm32"))]
pub(crate) async fn sleep(duration: Duration) {
    tokio::time::sleep(duration).await;
}

#[cfg(target_arch = "wasm32")]
pub(crate) async fn sleep(duration: Duration) {
    let millis = duration.as_millis().min(i32::MAX as u128) as i32;
    let promise = js_sys::Promise::new(&mut |resolve, _reject| {
        let window = web_sys::window().expect("sleep: no global `window`");
        window
            .set_timeout_with_callback_and_timeout_and_arguments_0(&resolve, millis)
            .expect("set_timeout_with_callback_and_timeout_and_arguments_0 failed");
    });
    let _ = wasm_bindgen_futures::JsFuture::from(promise).await;
}

/// `web-time`'s monotonic time (a browser's `std::time::Instant` panics).
pub(crate) fn clock() -> subbit_wallet::Clock {
    subbit_wallet::Clock::real(|d| Box::pin(sleep(d)))
}
