//! Decides who turns up and when. A persona is drawn per consumer from a dealt deck (so
//! the mix is exact over every block, not just on average), and the arrival rate holds
//! the number of unfinished consumers near a target.

use std::collections::BTreeMap;

use rand::SeedableRng;
use rand::rngs::StdRng;
use rand::seq::SliceRandom;
use serde::{Deserialize, Serialize};

use crate::consumer::{AgentTuning, Consumer, Persona, Terms};
use crate::identity;

#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(default)]
pub struct Config {
    /// Persona name to weight. Each block of `sum(weights)` consumers has exactly that
    /// ratio, shuffled.
    pub mix: BTreeMap<String, u32>,
    /// Mean number of unfinished consumers to hold.
    pub target_live: usize,
    /// A guess at a consumer's lifetime in rounds, spawn to done. Sets the starting arrival
    /// rate (`target / lifetime`); the rate then adapts, so a wrong guess only slows
    /// settling.
    pub expected_lifetime_rounds: u64,
    /// Cap on consumers built in one round, bounding one round's `Open` batch.
    pub max_per_round: usize,
    /// Stop spawning after this many consumers. Unset: never stop on count.
    pub total: Option<usize>,
}

impl Default for Config {
    fn default() -> Self {
        Self {
            mix: BTreeMap::new(),
            target_live: 10,
            expected_lifetime_rounds: 40,
            max_per_round: 50,
            total: None,
        }
    }
}

pub struct Spawner {
    cfg: Config,
    personas: BTreeMap<String, Persona>,
    deck: Vec<String>,
    deck_rng: StdRng,
    plan_rng: StdRng,
    /// Consumers per round, adjusted every round.
    rate: f64,
    /// Fractional consumers carried between rounds.
    carry: f64,
    spawned: usize,
    l2_seed: [u8; 32],
    gate_url: String,
    tuning: AgentTuning,
    terms: Terms,
}

fn rng_from_seed(l2_seed: &[u8; 32], label: &str) -> StdRng {
    let derived = identity::derive_seed(l2_seed, label);
    StdRng::seed_from_u64(u64::from_le_bytes(derived[..8].try_into().unwrap()))
}

impl Spawner {
    pub fn new(
        l2_seed: &[u8; 32],
        cfg: Config,
        personas: BTreeMap<String, Persona>,
        gate_url: String,
        tuning: AgentTuning,
        terms: Terms,
    ) -> anyhow::Result<Self> {
        anyhow::ensure!(
            cfg.mix.values().sum::<u32>() > 0,
            "[spawn] mix is empty: name at least one persona with a non-zero weight"
        );
        for (name, persona) in &personas {
            persona.validate(name)?;
        }
        for name in cfg.mix.keys() {
            anyhow::ensure!(
                personas.contains_key(name),
                "[spawn] mix names persona {name:?}, which is not defined"
            );
        }
        let start_rate = cfg.target_live as f64 / cfg.expected_lifetime_rounds.max(1) as f64;
        Ok(Self {
            cfg,
            personas,
            deck: Vec::new(),
            deck_rng: rng_from_seed(l2_seed, "deck-rng"),
            plan_rng: rng_from_seed(l2_seed, "persona-rng"),
            rate: start_rate,
            carry: 0.0,
            spawned: 0,
            l2_seed: *l2_seed,
            gate_url,
            tuning,
            terms,
        })
    }

    /// No more consumers will ever be built.
    pub fn exhausted(&self) -> bool {
        self.cfg.total.is_some_and(|t| self.spawned >= t)
    }

    /// How many consumers to build this round given how many are unfinished.
    ///
    /// The arrival rate starts at `target / lifetime`, which holds `target` live on average
    /// if the lifetime guess is right (Little's law). It then integrates the error: it
    /// keeps rising while the population is short and falling while it is over, so a wrong
    /// guess only slows settling and leaves no bias. Arrivals are spread over rounds, so
    /// consumers do not all finish together.
    pub fn due(&mut self, unfinished: usize) -> usize {
        if self.exhausted() {
            return 0;
        }
        let lifetime = self.cfg.expected_lifetime_rounds.max(1) as f64;
        let target = self.cfg.target_live as f64;
        // Fast enough to settle in a few lifetimes, damped enough not to ring.
        let gain = 1.0 / (lifetime * lifetime);
        self.rate = (self.rate + gain * (target - unfinished as f64))
            .clamp(0.0, self.cfg.max_per_round as f64);
        self.carry += self.rate;
        let whole = self.carry.floor();
        self.carry -= whole;
        let mut k = whole as usize;
        if let Some(total) = self.cfg.total {
            k = k.min(total - self.spawned);
        }
        k
    }

    fn next_persona(&mut self) -> String {
        if self.deck.is_empty() {
            for (name, weight) in &self.cfg.mix {
                self.deck
                    .extend(std::iter::repeat_n(name.clone(), *weight as usize));
            }
            self.deck.shuffle(&mut self.deck_rng);
        }
        self.deck.pop().expect("mix has a positive weight")
    }

    /// Builds the next consumer. The caller registers the returned seed's signing key with
    /// the chain.
    pub async fn build(&mut self) -> anyhow::Result<(Consumer, [u8; 32])> {
        let i = self.spawned;
        let name = self.next_persona();
        let persona = &self.personas[&name];
        let seed = identity::consumer_seed(&self.l2_seed, i);
        let tag = identity::tag_for(&self.l2_seed, i);
        let behaviour_rng = rng_from_seed(&self.l2_seed, &format!("behaviour-{i}"));
        let plan = persona.sample(&mut self.plan_rng, behaviour_rng);
        tracing::info!(
            index = i,
            transition = "spawned",
            persona = name.as_str(),
            dialect = plan.dialect.name(),
            deposit = plan.deposit,
            adds = plan.add_amounts.len(),
            add_lovelace = plan.add_amounts.iter().sum::<u64>(),
            cutoff = plan.amount_cutoff,
            "consumer"
        );
        let consumer = Consumer::spawn(
            i,
            seed,
            tag,
            plan,
            self.gate_url.clone(),
            self.tuning,
            self.terms,
        )
        .await?;
        self.spawned += 1;
        Ok((consumer, seed))
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn spawner(cfg: Config) -> Spawner {
        let persona = || Persona {
            add_below: crate::consumer::Span(1, 1),
            ..Persona::default()
        };
        let personas = BTreeMap::from([("a".to_string(), persona()), ("b".to_string(), persona())]);
        Spawner::new(
            &[1u8; 32],
            cfg,
            personas,
            String::new(),
            AgentTuning {
                reject_backoff: std::time::Duration::ZERO,
                failure_cap: 1,
            },
            Terms {
                provider: subbit_core::Hash28::from([0u8; 28]),
                close_period: subbit_core::Duration::from_secs(60),
            },
        )
        .unwrap()
    }

    fn cfg(target: usize, lifetime: u64) -> Config {
        Config {
            mix: BTreeMap::from([("a".into(), 9), ("b".into(), 1)]),
            target_live: target,
            expected_lifetime_rounds: lifetime,
            ..Config::default()
        }
    }

    #[test]
    fn the_deck_deals_the_exact_ratio_in_every_block() {
        let mut s = spawner(cfg(10, 40));
        for _ in 0..5 {
            let block: Vec<_> = (0..10).map(|_| s.next_persona()).collect();
            assert_eq!(block.iter().filter(|n| *n == "b").count(), 1);
        }
    }

    /// Consumers live exactly `lifetime` rounds. The population should average the target
    /// once past the ramp, and not pulse in lockstep.
    #[test]
    fn arrivals_hold_the_target_on_average() {
        for guess in [20, 40, 80] {
            let mut s = spawner(cfg(400, guess));
            let lifetime = 40usize;
            let mut deaths: Vec<usize> = Vec::new();
            let mut live_series = Vec::new();
            for round in 0..1000usize {
                deaths.retain(|d| *d > round);
                let k = s.due(deaths.len());
                s.spawned += k;
                deaths.extend(std::iter::repeat_n(round + lifetime, k));
                live_series.push(deaths.len());
            }
            let tail = &live_series[600..];
            let mean = tail.iter().sum::<usize>() as f64 / tail.len() as f64;
            assert!(
                (mean - 400.0).abs() < 20.0,
                "guess {guess}: mean live {mean}"
            );
        }
    }

    #[test]
    fn total_and_max_per_round_are_respected() {
        let mut s = spawner(Config {
            total: Some(7),
            max_per_round: 3,
            ..cfg(400, 1)
        });
        let k = s.due(0);
        assert_eq!(k, 3);
        s.spawned += k;
        s.spawned += s.due(0);
        s.spawned += s.due(0);
        assert_eq!(s.spawned, 7);
        assert_eq!(s.due(0), 0);
    }

    #[test]
    fn a_mix_naming_an_undefined_persona_is_rejected() {
        let personas = BTreeMap::new();
        let err = Spawner::new(
            &[1u8; 32],
            cfg(1, 1),
            personas,
            String::new(),
            AgentTuning {
                reject_backoff: std::time::Duration::ZERO,
                failure_cap: 1,
            },
            Terms {
                provider: subbit_core::Hash28::from([0u8; 28]),
                close_period: subbit_core::Duration::from_secs(60),
            },
        );
        assert!(err.is_err());
    }
}
