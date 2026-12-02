use minicbor::{Decode, Encode};
use subbit_core::{Duration, Instant};

#[cfg(feature = "serde")]
use serde::{Deserialize, Serialize};

/// Caller-supplied validity window, no semantics. What it means for a step
/// lives in `Channel::try_will`.
#[derive(Debug, Clone, Default, Encode, Decode)]
#[cfg_attr(feature = "serde", derive(Serialize, Deserialize))]
pub struct Bounds {
    #[n(0)]
    pub lower: Option<Instant>,
    #[n(1)]
    pub upper: Option<Instant>,
}

impl Bounds {
    /// `[center - pad, center - pad + delta]`.
    pub fn around(center: Instant, delta: Duration, pad: Duration) -> Self {
        let lower = center - pad;
        Self {
            lower: Some(lower),
            upper: Some(lower + delta),
        }
    }
}
