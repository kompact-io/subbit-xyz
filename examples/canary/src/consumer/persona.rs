//! A persona is a distribution over consumers: every span is sampled once per consumer
//! (an `Add`'s amount once per `Add`) into a concrete `Plan`. Personas are defined in
//! config; which one a consumer is comes from the spawner's deck.

use rand::Rng;
use rand::rngs::StdRng;
use serde::{Deserialize, Serialize};

use super::Dialect;
use super::behaviour::{Behaviour, Levels, Span, Spec};
use super::l1::AddPolicy;

#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct Persona {
    /// The `Open` amount.
    pub deposit: Span<u64>,
    /// How the consumer tops up. Absent: no `Add`s.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub adds: Option<Adds>,
    pub levels: Levels,
    /// The stamp's `max_in_flight`. 1 is one at a time (by-id mode); above 1 the stamp runs
    /// in standard mode.
    #[serde(default = "one")]
    pub pipeline: Span<usize>,
    pub behaviour: Spec,
}

fn one() -> Span<usize> {
    Span::fixed(1)
}

/// When `l1` asks for an `Add`, and how big. Amounts are in the channel's asset.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(tag = "kind", rename_all = "snake_case", deny_unknown_fields)]
pub enum Adds {
    /// `count` `Add`s of `amount` each, one per round from the round the channel is live.
    Simple { count: Span<u32>, amount: Span<u64> },
    /// An `Add` whenever the remaining balance is at most `trigger_at` or the loop met
    /// `InsufficientFunds`, sized to bring the balance up to `up_to`, until `budget` has
    /// been paid in on top of the deposit.
    Threshold {
        budget: Span<u64>,
        trigger_at: Span<u64>,
        up_to: Span<u64>,
    },
}

pub struct Plan {
    pub dialect: Dialect,
    pub deposit: u64,
    pub adds: Option<AddPolicy>,
    pub behaviour: Box<dyn Behaviour>,
    /// The stamp's `max_in_flight`.
    pub window: usize,
}

impl Persona {
    pub fn validate(&self, name: &str) -> anyhow::Result<()> {
        anyhow::ensure!(
            self.deposit.0 > 0,
            "persona {name:?}: deposit must be above 0"
        );
        anyhow::ensure!(
            self.levels.values().any(|w| *w > 0),
            "persona {name:?}: levels needs a route with a positive weight"
        );
        for level in self.levels.keys() {
            anyhow::ensure!(
                crate::catalog::LEVELS.contains(level),
                "persona {name:?}: unknown level {level:?} (known: {:?})",
                crate::catalog::LEVELS
            );
        }
        anyhow::ensure!(
            self.pipeline.0 >= 1,
            "persona {name:?}: pipeline must be at least 1"
        );
        match &self.adds {
            None => {}
            Some(Adds::Simple { amount, .. }) => anyhow::ensure!(
                amount.0 > 0,
                "persona {name:?}: adds.amount must be above 0"
            ),
            Some(Adds::Threshold {
                trigger_at, up_to, ..
            }) => anyhow::ensure!(
                trigger_at.1 < up_to.0,
                "persona {name:?}: adds.trigger_at must be below adds.up_to, for every draw"
            ),
        }
        Ok(())
    }

    /// Samples a concrete plan. `dialect` is not the persona's: the spawner deals it (see
    /// `spawn::Config::dialects`). `rng` draws the plan; `behaviour_rng` is handed to the
    /// behaviour for its own per-spend draws.
    pub fn sample(&self, dialect: Dialect, rng: &mut impl Rng, behaviour_rng: StdRng) -> Plan {
        let deposit = self.deposit.sample(rng);
        let adds = self.adds.as_ref().map(|adds| match adds {
            Adds::Simple { count, amount } => AddPolicy::Simple {
                amounts: (0..count.sample(rng)).map(|_| amount.sample(rng)).collect(),
            },
            Adds::Threshold {
                budget,
                trigger_at,
                up_to,
            } => AddPolicy::Threshold {
                budget: budget.sample(rng),
                trigger_at: trigger_at.sample(rng),
                up_to: up_to.sample(rng),
            },
        });
        Plan {
            dialect,
            deposit,
            adds,
            behaviour: self.behaviour.build(&self.levels, behaviour_rng),
            window: self.pipeline.sample(rng),
        }
    }
}

#[cfg(test)]
mod tests {
    use rand::SeedableRng;

    use super::*;

    fn persona(extra: &str) -> Result<Persona, toml::de::Error> {
        toml::from_str(&format!(
            "deposit = 10\nlevels = {{ i = 1 }}\nbehaviour = {{ paced = {{ every_ms = 0 }} }}\n\
             {extra}"
        ))
    }

    #[test]
    fn the_spec_personas_parse() {
        let steady = persona(
            "adds = { kind = \"simple\", count = [1, 2], amount = [1_000_000, 1_500_000] }",
        )
        .unwrap();
        assert_eq!(
            steady.adds,
            Some(Adds::Simple {
                count: Span(1, 2),
                amount: Span(1_000_000, 1_500_000)
            })
        );
        let jitter =
            persona("adds = { kind = \"threshold\", budget = [5, 9], trigger_at = 1, up_to = 6 }")
                .unwrap();
        assert_eq!(
            jitter.adds,
            Some(Adds::Threshold {
                budget: Span(5, 9),
                trigger_at: Span(1, 1),
                up_to: Span(6, 6)
            })
        );
        let bursty = persona("").unwrap();
        assert_eq!(bursty.adds, None);
        assert_eq!(bursty.pipeline, Span(1, 1));
    }

    /// `deny_unknown_fields` on an internally tagged enum: another kind's key, a misspelt
    /// key, or a missing or unknown `kind` is an error, never silently dropped.
    #[test]
    fn adds_reject_keys_outside_their_kind() {
        for bad in [
            "adds = { kind = \"simple\", count = 1, amount = 1, up_to = 5 }",
            "adds = { kind = \"simple\", count = 1, amount = 1, trigger_at = 0 }",
            "adds = { kind = \"threshold\", budget = 1, trigger_at = 0, up_to = 5, count = 1 }",
            "adds = { kind = \"threshold\", budget = 1, trigger_at = 0, upto = 5 }",
            "adds = { count = 1, amount = 1 }",
            "adds = { kind = \"often\", count = 1, amount = 1 }",
            "adds = 2",
        ] {
            assert!(persona(bad).is_err(), "{bad} parsed");
        }
    }

    /// The old keys are load errors, not ignored.
    #[test]
    fn retired_keys_are_rejected() {
        for bad in [
            "add_frac = [0.1, 0.2]",
            "add_below = 5",
            "cutoff_frac = 0.8",
            "x402 = 1.0",
        ] {
            assert!(persona(bad).is_err(), "{bad} parsed");
        }
        assert!(
            toml::from_str::<Persona>(
                "deposit = 1\nlevels = [\"i\"]\nbehaviour = { paced = { every_ms = 0 } }"
            )
            .is_err(),
            "levels as a list"
        );
    }

    #[test]
    fn validate_checks_levels_amounts_and_the_threshold() {
        assert!(persona("").unwrap().validate("p").is_ok());
        let mut p = persona("").unwrap();
        p.levels = [('z', 1)].into();
        assert!(p.validate("p").is_err());
        p.levels = [('i', 0)].into();
        assert!(p.validate("p").is_err());
        assert!(persona("pipeline = 0").unwrap().validate("p").is_err());
        assert!(
            persona("adds = { kind = \"simple\", count = 1, amount = 0 }")
                .unwrap()
                .validate("p")
                .is_err()
        );
        // trigger_at must sit below up_to whatever each draws.
        for (trigger_at, up_to, ok) in [
            ("1", "2", true),
            ("2", "2", false),
            ("[1, 3]", "[2, 4]", false),
        ] {
            let p = persona(&format!(
                "adds = {{ kind = \"threshold\", budget = 1, trigger_at = {trigger_at}, \
                 up_to = {up_to} }}"
            ))
            .unwrap();
            assert_eq!(p.validate("p").is_ok(), ok, "{trigger_at} {up_to}");
        }
    }

    #[test]
    fn a_plan_samples_inside_the_persona_spans() {
        let mut p = persona(
            "adds = { kind = \"simple\", count = [2, 4], amount = [5, 7] }\npipeline = [4, 8]",
        )
        .unwrap();
        p.deposit = Span(10, 20);
        let mut rng = StdRng::seed_from_u64(3);
        for i in 0..50 {
            let plan = p.sample(Dialect::Vanilla, &mut rng, StdRng::seed_from_u64(i));
            assert!((10..=20).contains(&plan.deposit));
            assert!((4..=8).contains(&plan.window));
            let Some(AddPolicy::Simple { amounts }) = plan.adds else {
                panic!("simple")
            };
            assert!((2..=4).contains(&amounts.len()));
            assert!(amounts.iter().all(|a| (5..=7).contains(a)));
        }
    }

    #[test]
    fn a_persona_round_trips_through_toml() {
        let p =
            persona("adds = { kind = \"threshold\", budget = [5, 9], trigger_at = 1, up_to = 6 }")
                .unwrap();
        let back: Persona = toml::from_str(&toml::to_string(&p).unwrap()).unwrap();
        assert_eq!(back.adds, p.adds);
        assert_eq!(back.levels, p.levels);
    }
}
