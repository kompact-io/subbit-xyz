//! When a consumer's L2 loop spends, and on what. A `Behaviour` only decides: every
//! guard (backoff, failure cap, cutoff, stop reasons) lives in `l2`, shared by all.

use std::time::Duration;

use rand::rngs::StdRng;
use rand::{Rng, RngExt};
use serde::{Deserialize, Serialize};

use super::tally::Tally;

/// What a behaviour asks the loop to do next.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Action {
    Wait(Duration),
    /// Spend against this catalog route. The cost is whatever the shared catalog says.
    Spend(char),
}

/// What a behaviour may read when deciding.
#[derive(Debug, Clone)]
pub struct Ctx {
    /// Everything observed so far (monotonic).
    pub tally: Tally,
    /// Consecutive counted failures since the last accepted spend.
    pub streak: u32,
    pub elapsed: Duration,
}

pub trait Behaviour: Send {
    fn decide(&mut self, ctx: &Ctx) -> Action;
}

/// An inclusive `[lo, hi]` range, written as a two-element array in config.
#[derive(Debug, Clone, Copy, PartialEq, Serialize, Deserialize)]
pub struct Span<T>(pub T, pub T);

impl<T: Copy + PartialOrd + rand::distr::uniform::SampleUniform> Span<T> {
    pub fn sample(&self, rng: &mut impl Rng) -> T {
        if self.0 >= self.1 {
            self.0
        } else {
            rng.random_range(self.0..=self.1)
        }
    }
}

/// The behaviour presets, as written in a persona.
#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum Spec {
    /// One spend every `every_ms`, drawn per spend. `[100, 100]` is steady, a wider range
    /// is jitter, `[0, 0]` is flat out.
    Paced { every_ms: Span<u64> },
    /// `n` spends `spacing_ms` apart, then a `gap_ms` pause, repeating.
    Bursty {
        n: Span<u32>,
        spacing_ms: u64,
        gap_ms: Span<u64>,
    },
}

impl Default for Spec {
    fn default() -> Self {
        Spec::Paced {
            every_ms: Span(100, 100),
        }
    }
}

impl Spec {
    /// `levels` are the catalog routes to draw from per spend.
    pub fn build(&self, levels: Vec<char>, rng: StdRng) -> Box<dyn Behaviour> {
        let levels = if levels.is_empty() { vec!['i'] } else { levels };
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

fn pick(levels: &[char], rng: &mut impl Rng) -> char {
    levels[rng.random_range(0..levels.len())]
}

struct Paced {
    every_ms: Span<u64>,
    levels: Vec<char>,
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
        Action::Spend(pick(&self.levels, &mut self.rng))
    }
}

struct Bursty {
    n: Span<u32>,
    spacing: Duration,
    gap_ms: Span<u64>,
    levels: Vec<char>,
    rng: StdRng,
    /// Spends left in the current burst.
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
        Action::Spend(pick(&self.levels, &mut self.rng))
    }
}

#[cfg(test)]
mod tests {
    use rand::SeedableRng;

    use super::*;

    fn ctx() -> Ctx {
        Ctx {
            tally: Tally::default(),
            streak: 0,
            elapsed: Duration::ZERO,
        }
    }

    fn rng() -> StdRng {
        StdRng::seed_from_u64(7)
    }

    #[test]
    fn paced_zero_never_waits() {
        let mut b = Spec::Paced {
            every_ms: Span(0, 0),
        }
        .build(vec!['i'], rng());
        for _ in 0..5 {
            assert_eq!(b.decide(&ctx()), Action::Spend('i'));
        }
    }

    #[test]
    fn paced_alternates_spend_and_wait() {
        let mut b = Spec::Paced {
            every_ms: Span(100, 100),
        }
        .build(vec!['i'], rng());
        assert_eq!(b.decide(&ctx()), Action::Spend('i'));
        assert_eq!(b.decide(&ctx()), Action::Wait(Duration::from_millis(100)));
        assert_eq!(b.decide(&ctx()), Action::Spend('i'));
    }

    #[test]
    fn jitter_stays_inside_its_range() {
        let mut b = Spec::Paced {
            every_ms: Span(10, 50),
        }
        .build(vec!['i'], rng());
        for _ in 0..200 {
            if let Action::Wait(d) = b.decide(&ctx()) {
                assert!((10..=50).contains(&(d.as_millis() as u64)));
            }
        }
    }

    #[test]
    fn levels_are_drawn_from_the_list() {
        let mut b = Spec::Paced {
            every_ms: Span(0, 0),
        }
        .build(vec!['i', 'x'], rng());
        let mut seen = std::collections::BTreeSet::new();
        for _ in 0..100 {
            if let Action::Spend(l) = b.decide(&ctx()) {
                seen.insert(l);
            }
        }
        assert_eq!(seen.len(), 2);
    }

    #[test]
    fn bursty_spends_n_then_gaps() {
        let mut b = Spec::Bursty {
            n: Span(3, 3),
            spacing_ms: 5,
            gap_ms: Span(1000, 1000),
        }
        .build(vec!['i'], rng());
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
