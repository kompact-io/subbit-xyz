//! Shared wall-clock source for validity-interval bounds. Consumers never see it: they know
//! time only as round numbers, which the orchestrator owns.

use subbit_core::Instant;

pub(crate) fn now() -> Instant {
    let ms = std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .expect("system clock before unix epoch")
        .as_millis() as u64;
    Instant::from_millis(ms)
}
