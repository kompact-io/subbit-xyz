//! When a consumer's L2 loop spends, and on what. A `Behaviour` only decides: every
//! guard (backoff, failure cap, stop reasons) lives in `l2`, shared by all.

use std::collections::BTreeMap;
use std::time::Duration;

use rand::rngs::StdRng;
use rand::{Rng, RngExt};
use serde::{Deserialize, Serialize};

use super::tally::Tally;

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Action {
    Wait(Duration),
    /// Spend against this catalog route.
    Spend(char),
}

#[derive(Debug, Clone)]
pub struct Ctx {
    pub tally: Tally,
    /// Consecutive counted failures since the last accepted spend.
    pub streak: u32,
    /// How long the loop has been spending (nothing to do with `Elapse`).
    pub spending_for: Duration,
    /// The latest outcome, in completion order, was `InsufficientFunds`.
    pub insufficient_funds: bool,
}

pub trait Behaviour: Send {
    fn decide(&mut self, ctx: &Ctx) -> Action;
}

/// An inclusive `[lo, hi]` draw, written in config as `[lo, hi]` (`lo <= hi`) or as a bare
/// number (fixed).
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct Span<T>(pub T, pub T);

impl<T: Copy> Span<T> {
    pub fn fixed(v: T) -> Self {
        Span(v, v)
    }
}

impl<T: Copy + PartialOrd + rand::distr::uniform::SampleUniform> Span<T> {
    pub fn sample(&self, rng: &mut impl Rng) -> T {
        if self.0 >= self.1 {
            self.0
        } else {
            rng.random_range(self.0..=self.1)
        }
    }
}

impl<T: Serialize + PartialEq> Serialize for Span<T> {
    fn serialize<S: serde::Serializer>(&self, s: S) -> Result<S::Ok, S::Error> {
        if self.0 == self.1 {
            self.0.serialize(s)
        } else {
            [&self.0, &self.1].serialize(s)
        }
    }
}

impl<'de, T: Deserialize<'de> + Copy + PartialOrd + std::fmt::Debug> Deserialize<'de> for Span<T> {
    fn deserialize<D: serde::Deserializer<'de>>(d: D) -> Result<Self, D::Error> {
        #[derive(Deserialize)]
        #[serde(untagged, expecting = "a number or a [lo, hi] array")]
        enum Raw<T> {
            Fixed(T),
            Range([T; 2]),
        }
        match Raw::deserialize(d)? {
            Raw::Fixed(v) => Ok(Span(v, v)),
            Raw::Range([lo, hi]) if lo <= hi => Ok(Span(lo, hi)),
            Raw::Range([lo, hi]) => Err(serde::de::Error::custom(format!(
                "[lo, hi] needs lo <= hi, got [{lo:?}, {hi:?}]"
            ))),
        }
    }
}

/// Catalog route to weight; one route is drawn per spend.
pub type Levels = BTreeMap<char, u32>;

#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(rename_all = "snake_case", deny_unknown_fields)]
pub enum Spec {
    /// One spend every `every_ms`, drawn per spend. Fixed is steady, a range is jitter, 0 is
    /// flat out.
    Paced { every_ms: Span<u64> },
    /// `n` spends `spacing_ms` apart, then a `gap_ms` pause, repeating.
    Bursty {
        n: Span<u32>,
        spacing_ms: u64,
        gap_ms: Span<u64>,
    },
}

impl Spec {
    /// `levels` is validated non-empty with a positive total weight (`Persona::validate`).
    pub fn build(&self, levels: &Levels, rng: StdRng) -> Box<dyn Behaviour> {
        let levels = Weighted::new(levels);
        match self {
            Spec::Paced { every_ms } => Box::new(Paced {
                every_ms: *every_ms,
                levels,
                rng,
                wait_next: false,
            }),
            Spec::Bursty {
                n,
                spacing_ms,
                gap_ms,
            } => Box::new(Bursty {
                n: *n,
                spacing: Duration::from_millis(*spacing_ms),
                gap_ms: *gap_ms,
                levels,
                rng,
                left: 0,
                spacing_next: false,
                started: false,
            }),
        }
    }
}

/// Routes with their cumulative weights, for one draw per spend.
struct Weighted {
    cumulative: Vec<(u64, char)>,
}

impl Weighted {
    fn new(levels: &Levels) -> Self {
        let mut total = 0u64;
        let cumulative = levels
            .iter()
            .filter(|(_, w)| **w > 0)
            .map(|(level, w)| {
                total += u64::from(*w);
                (total, *level)
            })
            .collect();
        Self { cumulative }
    }

    fn pick(&self, rng: &mut impl Rng) -> char {
        let total = self.cumulative.last().expect("a positive total weight").0;
        let x = rng.random_range(0..total);
        self.cumulative
            .iter()
            .find(|(upto, _)| x < *upto)
            .expect("x is below the total")
            .1
    }
}

struct Paced {
    every_ms: Span<u64>,
    levels: Weighted,
    rng: StdRng,
    wait_next: bool,
}

impl Behaviour for Paced {
    fn decide(&mut self, _: &Ctx) -> Action {
        if self.wait_next {
            self.wait_next = false;
            let ms = self.every_ms.sample(&mut self.rng);
            if ms > 0 {
                return Action::Wait(Duration::from_millis(ms));
            }
        }
        self.wait_next = true;
        Action::Spend(self.levels.pick(&mut self.rng))
    }
}

struct Bursty {
    n: Span<u32>,
    spacing: Duration,
    gap_ms: Span<u64>,
    levels: Weighted,
    rng: StdRng,
    left: u32,
    spacing_next: bool,
    /// The first burst starts straight away; later ones follow a gap.
    started: bool,
}

impl Behaviour for Bursty {
    fn decide(&mut self, _: &Ctx) -> Action {
        if self.left == 0 {
            self.left = self.n.sample(&mut self.rng).max(1);
            self.spacing_next = false;
            if std::mem::replace(&mut self.started, true) {
                return Action::Wait(Duration::from_millis(self.gap_ms.sample(&mut self.rng)));
            }
        }
        if self.spacing_next {
            self.spacing_next = false;
            return Action::Wait(self.spacing);
        }
        self.left -= 1;
        self.spacing_next = self.left > 0;
        Action::Spend(self.levels.pick(&mut self.rng))
    }
}

#[cfg(test)]
pub(crate) fn only(level: char) -> Levels {
    BTreeMap::from([(level, 1)])
}

#[cfg(test)]
mod tests {
    use rand::SeedableRng;

    use super::*;

    fn ctx() -> Ctx {
        Ctx {
            tally: Tally::default(),
            streak: 0,
            spending_for: Duration::ZERO,
            insufficient_funds: false,
        }
    }

    fn rng() -> StdRng {
        StdRng::seed_from_u64(7)
    }

    #[derive(Debug, Deserialize)]
    struct Holder {
        s: Span<u64>,
    }

    fn span(text: &str) -> Result<Span<u64>, toml::de::Error> {
        toml::from_str::<Holder>(&format!("s = {text}")).map(|h| h.s)
    }

    #[test]
    fn a_span_is_a_bare_number_or_an_ordered_pair() {
        assert_eq!(span("5").unwrap(), Span(5, 5));
        assert_eq!(span("[2, 9]").unwrap(), Span(2, 9));
        assert_eq!(span("[4, 4]").unwrap(), Span(4, 4));
    }

    #[test]
    fn other_span_forms_are_rejected() {
        for bad in [
            "[9, 2]",
            "{ lo = 2, hi = 9 }",
            "[1, 2, 3]",
            "[1]",
            "[]",
            "\"5\"",
            "-1",
        ] {
            assert!(span(bad).is_err(), "{bad} parsed");
        }
    }

    #[test]
    fn a_span_round_trips_in_its_short_form() {
        #[derive(Serialize)]
        struct Out {
            a: Span<u64>,
            b: Span<u64>,
        }
        let text = toml::to_string(&Out {
            a: Span(3, 3),
            b: Span(1, 2),
        })
        .unwrap();
        assert_eq!(text, "a = 3\nb = [1, 2]\n");
    }

    #[test]
    fn paced_zero_never_waits() {
        let mut b = Spec::Paced {
            every_ms: Span::fixed(0),
        }
        .build(&only('i'), rng());
        for _ in 0..5 {
            assert_eq!(b.decide(&ctx()), Action::Spend('i'));
        }
    }

    #[test]
    fn paced_alternates_spend_and_wait() {
        let mut b = Spec::Paced {
            every_ms: Span::fixed(100),
        }
        .build(&only('i'), rng());
        assert_eq!(b.decide(&ctx()), Action::Spend('i'));
        assert_eq!(b.decide(&ctx()), Action::Wait(Duration::from_millis(100)));
        assert_eq!(b.decide(&ctx()), Action::Spend('i'));
    }

    #[test]
    fn jitter_stays_inside_its_range() {
        let mut b = Spec::Paced {
            every_ms: Span(10, 50),
        }
        .build(&only('i'), rng());
        for _ in 0..200 {
            if let Action::Wait(d) = b.decide(&ctx()) {
                assert!((10..=50).contains(&(d.as_millis() as u64)));
            }
        }
    }

    /// Weights 3:1 over 4,000 draws: about 3,000 and 1,000. A zero weight is never drawn.
    #[test]
    fn levels_are_drawn_by_weight() {
        let levels = BTreeMap::from([('d', 1), ('m', 3), ('x', 0)]);
        let mut b = Spec::Paced {
            every_ms: Span::fixed(0),
        }
        .build(&levels, rng());
        let mut seen = BTreeMap::<char, u32>::new();
        for _ in 0..4_000 {
            if let Action::Spend(l) = b.decide(&ctx()) {
                *seen.entry(l).or_default() += 1;
            }
        }
        assert!(!seen.contains_key(&'x'), "{seen:?}");
        assert!((850..=1_150).contains(&seen[&'d']), "{seen:?}");
        assert!((2_850..=3_150).contains(&seen[&'m']), "{seen:?}");
    }

    #[test]
    fn bursty_spends_n_then_gaps() {
        let mut b = Spec::Bursty {
            n: Span::fixed(3),
            spacing_ms: 5,
            gap_ms: Span::fixed(1000),
        }
        .build(&only('i'), rng());
        let spacing = Action::Wait(Duration::from_millis(5));
        let gap = Action::Wait(Duration::from_millis(1000));
        let spend = Action::Spend('i');
        let got: Vec<_> = (0..11).map(|_| b.decide(&ctx())).collect();
        assert_eq!(
            got,
            vec![
                spend, spacing, spend, spacing, spend, gap, spend, spacing, spend, spacing, spend
            ]
        );
    }
}
