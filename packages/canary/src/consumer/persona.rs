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
    /// How many `Add`s, and each one's size as a fraction of the deposit.
    pub adds: Span<u32>,
    pub add_frac: Span<f64>,
    pub behaviour: Spec,
    /// Catalog routes the behaviour draws from per spend.
    pub levels: Vec<char>,
    /// The L2 loop stops once it has spent this fraction of the deposit.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub cutoff_frac: Option<Span<f64>>,
}

impl Default for Persona {
    fn default() -> Self {
        Self {
            deposit: Span(20_000_000, 20_000_000),
            x402: 0.5,
            adds: Span(0, 0),
            add_frac: Span(0.1, 0.1),
            behaviour: Spec::default(),
            levels: vec!['i'],
            cutoff_frac: None,
        }
    }
}

/// One consumer's sampled plan.
pub struct Plan {
    pub dialect: Dialect,
    pub deposit: u64,
    pub add_amounts: Vec<u64>,
    pub behaviour: Box<dyn Behaviour>,
    pub amount_cutoff: Option<u64>,
}

impl Persona {
    pub fn validate(&self, name: &str) -> anyhow::Result<()> {
        anyhow::ensure!(
            (0.0..=1.0).contains(&self.x402),
            "persona {name:?}: x402 must be a probability"
        );
        anyhow::ensure!(!self.levels.is_empty(), "persona {name:?}: levels is empty");
        for level in &self.levels {
            anyhow::ensure!(
                crate::catalog::LEVELS.contains(level),
                "persona {name:?}: unknown level {level:?} (known: {:?})",
                crate::catalog::LEVELS
            );
        }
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
            behaviour: self.behaviour.build(self.levels.clone(), behaviour_rng),
            amount_cutoff,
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
        let mut p = Persona::default();
        assert!(p.validate("p").is_ok());
        p.levels = vec!['z'];
        assert!(p.validate("p").is_err());
        p.levels = vec!['i'];
        p.x402 = 1.5;
        assert!(p.validate("p").is_err());
    }

    #[test]
    fn a_persona_round_trips_through_toml() {
        let text = toml::to_string(&Persona::default()).unwrap();
        let back: Persona = toml::from_str(&text).unwrap();
        assert_eq!(back.deposit, Persona::default().deposit);
    }
}
