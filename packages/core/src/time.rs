use core::{
    fmt,
    ops::{Add, Deref, DerefMut, Mul, Sub},
    str::FromStr,
    time,
};

use crate::ParseError;

/// Relative span. Newtype over `std::time::Duration` only to fix the wire
/// encoding: bare `u64` milliseconds.
#[derive(Debug, Clone, Copy, PartialOrd, Ord, PartialEq, Eq, Default)]
#[repr(transparent)]
pub struct Duration(time::Duration);

/// Absolute time: milliseconds since the Posix epoch. Not `SystemTime`
/// (no raw constructor, wasm trouble); callers read their own wasm-safe
/// clock and hand in millis.
///
/// Arithmetic mirrors `SystemTime`: abs ± rel = abs, abs - abs = rel;
/// no abs + abs or n * abs.
#[derive(Debug, Clone, Copy, PartialOrd, Ord, PartialEq, Eq, Default)]
#[repr(transparent)]
pub struct Instant(time::Duration);

macro_rules! millis_wire {
    ($ty:ident) => {
        impl $ty {
            pub fn from_secs(secs: u64) -> Self {
                Self(time::Duration::from_secs(secs))
            }

            pub fn from_millis(millis: u64) -> Self {
                Self(time::Duration::from_millis(millis))
            }
        }

        impl fmt::Display for $ty {
            fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
                write!(f, "{}ms", self.0.as_millis())
            }
        }

        impl Deref for $ty {
            type Target = time::Duration;

            fn deref(&self) -> &Self::Target {
                &self.0
            }
        }

        impl DerefMut for $ty {
            fn deref_mut(&mut self) -> &mut Self::Target {
                &mut self.0
            }
        }

        impl From<time::Duration> for $ty {
            fn from(value: time::Duration) -> Self {
                Self(value)
            }
        }

        impl From<$ty> for time::Duration {
            fn from(value: $ty) -> Self {
                value.0
            }
        }

        /// Converting to `u64`, assuming milliseconds.
        impl From<&$ty> for u64 {
            fn from(value: &$ty) -> Self {
                value.0.as_millis() as u64
            }
        }

        /// Converting to `u64`, assuming milliseconds.
        impl From<$ty> for u64 {
            fn from(value: $ty) -> Self {
                value.0.as_millis() as u64
            }
        }

        impl<C> minicbor::Encode<C> for $ty {
            fn encode<W: minicbor::encode::Write>(
                &self,
                e: &mut minicbor::Encoder<W>,
                ctx: &mut C,
            ) -> Result<(), minicbor::encode::Error<W::Error>> {
                e.encode_with(self.0.as_millis() as u64, ctx)?;
                Ok(())
            }
        }

        impl<'b, C> minicbor::Decode<'b, C> for $ty {
            fn decode(
                d: &mut minicbor::Decoder<'b>,
                ctx: &mut C,
            ) -> Result<Self, minicbor::decode::Error> {
                let millis: u64 = d.decode_with(ctx)?;
                Ok(Self(time::Duration::from_millis(millis)))
            }
        }

        #[cfg(feature = "test-utils")]
        impl proptest::arbitrary::Arbitrary for $ty {
            type Parameters = ();
            type Strategy = proptest::strategy::BoxedStrategy<Self>;
            fn arbitrary_with(_: ()) -> Self::Strategy {
                use proptest::prelude::*;
                any::<u64>().prop_map($ty::from_millis).boxed()
            }
        }

        #[cfg(feature = "serde")]
        impl serde::Serialize for $ty {
            fn serialize<S>(&self, s: S) -> Result<S::Ok, S::Error>
            where
                S: serde::Serializer,
            {
                s.serialize_u64(u64::from(self))
            }
        }

        #[cfg(feature = "serde")]
        impl<'de> serde::Deserialize<'de> for $ty {
            fn deserialize<D>(d: D) -> Result<Self, D::Error>
            where
                D: serde::Deserializer<'de>,
            {
                let millis = u64::deserialize(d)?;
                Ok($ty::from_millis(millis))
            }
        }
    };
}

millis_wire!(Duration);
millis_wire!(Instant);

/// e.g. "210s". Units: ms, s, min, h.
impl FromStr for Duration {
    type Err = ParseError;

    fn from_str(s: &str) -> Result<Self, ParseError> {
        let value: u64 = s
            .chars()
            .take_while(|c| c.is_ascii_digit())
            .collect::<String>()
            .parse()?;

        let unit = s
            .chars()
            .skip_while(|c| c.is_ascii_digit())
            .collect::<String>();

        let duration = match unit.as_str() {
            "ms" => time::Duration::from_millis(value),
            "s" => time::Duration::from_secs(value),
            "min" => time::Duration::from_secs(value * 60),
            "h" => time::Duration::from_secs(value * 3600),
            _ => {
                return Err(ParseError::Constraint(
                    "unknown time unit; try one of: 'ms', 's', 'min' or 'h'",
                ));
            }
        };
        Ok(Duration(duration))
    }
}

impl Add for Duration {
    type Output = Duration;

    fn add(self, rhs: Self) -> Self::Output {
        Duration(self.0 + rhs.0)
    }
}

impl Sub for Duration {
    type Output = Duration;

    fn sub(self, rhs: Self) -> Self::Output {
        Duration(self.0 - rhs.0)
    }
}

impl Mul<u32> for Duration {
    type Output = Duration;

    fn mul(self, rhs: u32) -> Self::Output {
        Duration(self.0 * rhs)
    }
}

impl Mul<Duration> for u32 {
    type Output = Duration;

    fn mul(self, rhs: Duration) -> Self::Output {
        Duration(rhs.0 * self)
    }
}

impl Add<Duration> for Instant {
    type Output = Instant;

    fn add(self, rhs: Duration) -> Self::Output {
        Instant(self.0 + rhs.0)
    }
}

impl Add<Instant> for Duration {
    type Output = Instant;

    fn add(self, rhs: Instant) -> Self::Output {
        Instant(rhs.0 + self.0)
    }
}

impl Sub<Duration> for Instant {
    type Output = Instant;

    fn sub(self, rhs: Duration) -> Self::Output {
        Instant(self.0 - rhs.0)
    }
}

/// Panics if `rhs` is later than `self`; see [`Instant::saturating_sub`].
impl Sub for Instant {
    type Output = Duration;

    fn sub(self, rhs: Self) -> Self::Output {
        Duration(self.0 - rhs.0)
    }
}

impl Instant {
    /// Zero instead of panicking when `earlier` is later than `self`.
    pub fn saturating_sub(self, earlier: Instant) -> Duration {
        Duration(self.0.saturating_sub(earlier.0))
    }

    /// `None` rather than panicking before the epoch.
    pub fn checked_sub(self, span: Duration) -> Option<Instant> {
        self.0.checked_sub(span.0).map(Instant)
    }
}
