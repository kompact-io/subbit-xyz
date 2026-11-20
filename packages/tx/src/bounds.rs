use minicbor::{Decode, Encode};
use subbit_core::{Duration, Instant};

#[cfg(feature = "serde")]
use serde::{Deserialize, Serialize};

/// A caller-supplied validity window, nothing more -- two optional
/// instants, with no notion of "now", "feasible", or any other
/// subbit-specific meaning baked in. Every bit of business logic that
/// cares what `lower`/`upper` mean for a given step lives where that
/// step is resolved (`Channel::try_will`), not here. The caller is
/// always the one who knows what time it is and what window it wants
/// a transaction to be valid in -- this type just carries that choice.
#[derive(Debug, Clone, Default, Encode, Decode)]
#[cfg_attr(feature = "serde", derive(Serialize, Deserialize))]
pub struct Bounds {
    #[n(0)]
    pub lower: Option<Instant>,
    #[n(1)]
    pub upper: Option<Instant>,
}

impl Bounds {
    /// A `delta`-wide window starting `pad` before `center` -- i.e.
    /// `[center - pad, center - pad + delta]`. Plain arithmetic on
    /// whatever instant the caller hands in as `center`; this doesn't
    /// read a clock itself (see this type's own doc) -- a caller
    /// building a window around its own "now" passes that in.
    pub fn around(center: Instant, delta: Duration, pad: Duration) -> Self {
        let lower = center - pad;
        Self {
            lower: Some(lower),
            upper: Some(lower + delta),
        }
    }
}
