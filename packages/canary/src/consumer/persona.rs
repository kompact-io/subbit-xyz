//! A persona is a distribution over consumers: every range is sampled once per consumer
//! into a concrete `Plan`. Personas are defined in config; which one a consumer is comes
//! from the spawner's mix.

use rand::rngs::StdRng;
use rand::{Rng, RngExt};
use serde::{Deserialize, Serialize};

use super::Dialect;
use super::behaviour::{Behaviour, Span, Spec};

#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(default)]
pub struct Persona {
    /// Lovelace.
    pub deposit: Span<u64>,
    /// Probability of x402 over vanilla.
    pub x402: f64,
    /// The `Add` budget: at most this many `Add`s, each one's size a fraction of the
    /// deposit. An `Add` fires only when needed (see `add_below`); once the budget is spent
    /// and the balance runs low the consumer closes.
    pub adds: Span<u32>,
    pub add_frac: Span<f64>,
    /// Lovelace. The consumer wants its next `Add` once its effective balance (paid in
    /// less spent on L2) is at or below this, and closes there once the budget is gone.
    /// Required: work it out per persona as about four `Sub`s' worth at its spend rate
    /// (see docs/design/canary.md, "Add threshold").
    pub add_below: Span<u64>,
    pub behaviour: Spec,
    /// Catalog routes the behaviour draws from per spend.
    pub levels: Vec<char>,
    /// The L2 loop stops once it has spent this fraction of the deposit.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub cutoff_frac: Option<Span<f64>>,
    /// The stamp's `max_in_flight`: how many spends one consumer keeps in flight. `[1, 1]`
    /// is one at a time (by-id mode); above 1 the stamp runs in standard mode.
    pub pipeline: Span<usize>,
}

impl Default for Persona {
    fn default() -> Self {
        Self {
            deposit: Span(20_000_000, 20_000_000),
            x402: 0.5,
            adds: Span(0, 0),
            add_frac: Span(0.1, 0.1),
            add_below: Span(0, 0),
            behaviour: Spec::default(),
            levels: vec!['i'],
            cutoff_frac: None,
            pipeline: Span(1, 1),
        }
    }
}

/// One consumer's sampled plan.
pub struct Plan {
    pub dialect: Dialect,
    pub deposit: u64,
    pub add_amounts: Vec<u64>,
    pub add_below: u64,
    pub behaviour: Box<dyn Behaviour>,
    pub amount_cutoff: Option<u64>,
    /// The stamp's `max_in_flight`.
    pub window: usize,
}

impl Persona {
    pub fn validate(&self, name: &str) -> anyhow::Result<()> {
        anyhow::ensure!(
            (0.0..=1.0).contains(&self.x402),
            "persona {name:?}: x402 must be a probability"
        );
        anyhow::ensure!(
            self.add_below.0 > 0 && self.add_below.0 <= self.add_below.1,
            "persona {name:?}: add_below must be [lo, hi] lovelace with 0 < lo <= hi (about \
             four Subs' worth at the persona's spend rate)"
        );
        anyhow::ensure!(!self.levels.is_empty(), "persona {name:?}: levels is empty");
        for level in &self.levels {
            anyhow::ensure!(
                crate::catalog::LEVELS.contains(level),
                "persona {name:?}: unknown level {level:?} (known: {:?})",
                crate::catalog::LEVELS
            );
        }
        anyhow::ensure!(
            self.pipeline.0 >= 1 && self.pipeline.0 <= self.pipeline.1,
            "persona {name:?}: pipeline must be [lo, hi] with 1 <= lo <= hi"
        );
        Ok(())
    }

    /// Samples a concrete plan. `rng` draws the plan; `behaviour_rng` is handed to the
    /// behaviour for its own per-spend draws.
    pub fn sample(&self, rng: &mut impl Rng, behaviour_rng: StdRng) -> Plan {
        let deposit = self.deposit.sample(rng);
        let dialect = if rng.random_bool(self.x402) {
            Dialect::X402
        } else {
            Dialect::Vanilla
        };
        let add_amounts = (0..self.adds.sample(rng))
            .map(|_| (deposit as f64 * self.add_frac.sample(rng)) as u64)
            .collect();
        let amount_cutoff = self
            .cutoff_frac
            .map(|frac| (deposit as f64 * frac.sample(rng)) as u64);
        Plan {
            dialect,
            deposit,
            add_amounts,
            add_below: self.add_below.sample(rng),
            behaviour: self.behaviour.build(self.levels.clone(), behaviour_rng),
            amount_cutoff,
            window: self.pipeline.sample(rng),
        }
    }
}

#[cfg(test)]
mod tests {
    use rand::SeedableRng;

    use super::*;

    #[test]
    fn a_plan_samples_inside_the_persona_ranges() {
        let persona = Persona {
            deposit: Span(10, 20),
            adds: Span(2, 4),
            ..Persona::default()
        };
        let mut rng = StdRng::seed_from_u64(3);
        for i in 0..50 {
            let plan = persona.sample(&mut rng, StdRng::seed_from_u64(i));
            assert!((10..=20).contains(&plan.deposit));
            assert!((2..=4).contains(&plan.add_amounts.len()));
        }
    }

    #[test]
    fn a_bad_level_or_probability_is_rejected() {
        let mut p = Persona {
            add_below: Span(1, 2),
            ..Persona::default()
        };
        assert!(p.validate("p").is_ok());
        p.add_below = Span(0, 2);
        assert!(p.validate("p").is_err());
        p.add_below = Span(1, 2);
        p.levels = vec!['z'];
        assert!(p.validate("p").is_err());
        p.levels = vec!['i'];
        p.x402 = 1.5;
        assert!(p.validate("p").is_err());
    }

    #[test]
    fn pipeline_defaults_to_one_and_parses_as_a_span() {
        let one: Persona = toml::from_str("deposit = [1, 2]").unwrap();
        assert_eq!(one.pipeline, Span(1, 1));
        let wide: Persona = toml::from_str("pipeline = [4, 8]").unwrap();
        assert_eq!(wide.pipeline, Span(4, 8));
        let mut rng = StdRng::seed_from_u64(5);
        for i in 0..50 {
            let w = wide.sample(&mut rng, StdRng::seed_from_u64(i)).window;
            assert!((4..=8).contains(&w));
        }
        assert_eq!(one.sample(&mut rng, StdRng::seed_from_u64(0)).window, 1);
    }

    #[test]
    fn a_bad_pipeline_is_rejected() {
        for bad in [Span(0, 1), Span(5, 2)] {
            let p = Persona {
                pipeline: bad,
                add_below: Span(1, 1),
                ..Persona::default()
            };
            assert!(p.validate("p").is_err());
        }
    }

    #[test]
    fn a_persona_round_trips_through_toml() {
        let text = toml::to_string(&Persona::default()).unwrap();
        let back: Persona = toml::from_str(&text).unwrap();
        assert_eq!(back.deposit, Persona::default().deposit);
    }
}
