//! Builds consumers from a `--persona` roster: the initial seats, and any spawned later.

use rand::rngs::StdRng;
use rand::{RngExt, SeedableRng};
use subbit_core::Tag;

use crate::identity::{self, Identity};

use super::persona::{self, Persona};
use super::{AgentConfig, AgentTuning, Consumer, Terms};

/// Consumer `i`'s identity material.
pub(crate) fn identity_for(l2_seed: &[u8; 32], i: usize) -> (Identity, [u8; 32], Tag) {
    let seed = identity::consumer_seed(l2_seed, i);
    let tag = identity::tag_for(l2_seed, i);
    (Identity::from_seed(seed), seed, tag)
}

/// Seeds an `StdRng` for `label`, so `L2_SEED_HEX` reproduces it.
fn rng_from_seed(l2_seed: &[u8; 32], label: &str) -> StdRng {
    let derived = identity::derive_seed(l2_seed, label);
    StdRng::seed_from_u64(u64::from_le_bytes(derived[..8].try_into().unwrap()))
}

/// Endless consumer source. Seat `i` takes persona `i % roster_len`, so the first
/// `initial()` consumers are the roster as written and later ones repeat it.
pub(crate) struct Roster {
    l2_seed: [u8; 32],
    personas: Vec<Persona>,
    /// Samples behaviors; independent of `start_rng` so a window never changes a persona.
    rng: StdRng,
    start_rng: StdRng,
    next: usize,
    burst_target_lovelace: Option<u64>,
    /// Each consumer starts uniformly in `[round, round + window)`; 0 means `round`.
    window: u64,
    provider_base_url: String,
    tuning: AgentTuning,
    terms: Terms,
}

impl Roster {
    #[allow(clippy::too_many_arguments)]
    pub(crate) fn new(
        l2_seed: &[u8; 32],
        specs: &[String],
        burst_target_lovelace: Option<u64>,
        window: u64,
        provider_base_url: String,
        tuning: AgentTuning,
        terms: Terms,
    ) -> anyhow::Result<Self> {
        let personas: Vec<Persona> = persona::parse_roster(specs)?
            .into_iter()
            .flat_map(|e| std::iter::repeat_n(e.persona, e.count))
            .collect();
        anyhow::ensure!(
            !personas.is_empty(),
            "persona roster has zero total consumers"
        );
        Ok(Self {
            l2_seed: *l2_seed,
            personas,
            rng: rng_from_seed(l2_seed, "persona-rng"),
            start_rng: rng_from_seed(l2_seed, "start-rng"),
            next: 0,
            burst_target_lovelace,
            window,
            provider_base_url,
            tuning,
            terms,
        })
    }

    /// Seats in the roster as written.
    pub(crate) fn initial(&self) -> usize {
        self.personas.len()
    }

    /// Builds the next consumer, due to start at or after `round`. The caller registers
    /// the returned identity's signing key with the chain.
    pub(crate) async fn next(&mut self, round: u64) -> anyhow::Result<(Consumer, Identity)> {
        let i = self.next;
        self.next += 1;
        let persona = &self.personas[i % self.personas.len()];
        let (identity, seed, tag) = identity_for(&self.l2_seed, i);
        let mut behavior = persona.generate(&mut self.rng);
        if let (Some(target), Some(cutoff)) =
            (self.burst_target_lovelace, behavior.amount_cutoff.as_mut())
        {
            *cutoff = target;
        }
        let delay = match self.window {
            0 => 0,
            w => self.start_rng.random_range(0..w),
        };
        let start = round + delay;
        println!(
            "canary: [{i}] {} -- start={start} dialect={:?} level={:?} deposit={} adds={:?} \
             pace={:?} amount_cutoff={:?}",
            persona.name,
            behavior.dialect,
            behavior.level,
            behavior.deposit,
            behavior.add_amounts,
            behavior.pace,
            behavior.amount_cutoff,
        );
        let config = AgentConfig {
            provider_base_url: self.provider_base_url.clone(),
            behavior,
            tuning: self.tuning,
        };
        let consumer = Consumer::init(i, seed, tag, start, Some(config), self.terms).await?;
        Ok((consumer, identity))
    }
}
