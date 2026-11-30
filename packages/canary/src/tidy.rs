//! `tidy`: take every channel of a set of consumers with one provider to its end, whatever
//! state a previous run left it in, with consumer steps only. Close it; once closed, wait
//! for the provider's claim service to settle it, or for its close period (plus the elapse
//! margin) to pass; then end or elapse it. There are no consumers and no rounds.

use std::time::Instant as StdInstant;

use anyhow::Context;
use subbit_core::{Duration, Hash28, Instant};
use subbit_l1_dto::Stage;
use subbit_tx::step::Want;

use crate::chain::Chain;
use crate::consumer::Identity;
use crate::orchestrator::Limits;

/// What moves a channel one step towards its end now, if anything does.
fn step(stage: &Stage, now: Instant, elapse_margin: Duration) -> Option<Want> {
    match stage {
        Stage::Opened { .. } => Some(Want::Close),
        Stage::Closed { elapse_at, .. } if now > *elapse_at + elapse_margin => Some(Want::Elapse),
        Stage::Closed { .. } => None,
        Stage::Settled => Some(Want::End),
    }
}

/// Refreshes, stages one step for each channel of `identities` with `provider` that can
/// take one, flushes, and repeats until none is left; waits a round when nothing can be
/// staged yet. Errors past `limits.max_loop_time`.
pub(crate) async fn tidy(
    chain: &mut Chain,
    identities: &[&Identity],
    provider: Hash28,
    limits: &Limits,
) -> anyhow::Result<()> {
    let start = StdInstant::now();
    loop {
        chain.refresh().await.context("refreshing channels")?;
        let dashboard = chain.dashboard();
        let index = Chain::index(&dashboard);
        let now = crate::time::now();
        let (mut staged, mut waiting) = (0usize, 0usize);
        for identity in identities {
            let rows = index
                .get(&identity.keytag())
                .map(Vec::as_slice)
                .unwrap_or(&[]);
            for row in rows.iter().filter(|r| *r.constants.provider() == provider) {
                let accepted = step(row.variables.stage(), now, limits.elapse_margin)
                    .is_some_and(|want| chain.want(row.input.clone(), want));
                if accepted {
                    staged += 1;
                } else {
                    waiting += 1;
                }
            }
        }
        if staged == 0 && waiting == 0 {
            println!("canary: tidy complete -- no recognized channels left");
            return Ok(());
        }
        anyhow::ensure!(
            start.elapsed() < limits.max_loop_time,
            "tidy: {} channel(s) still on chain after {:?}",
            staged + waiting,
            limits.max_loop_time
        );
        if staged == 0 {
            println!("canary: tidy: {waiting} channel(s) waiting on their close period");
            tokio::time::sleep(limits.round).await;
            continue;
        }
        println!("canary: tidy: flush: {staged} step(s), {waiting} channel(s) waiting");
        tokio::time::timeout(limits.chain_step_timeout, chain.flush())
            .await
            .map_err(|_| {
                anyhow::anyhow!("tidy flush timed out after {:?}", limits.chain_step_timeout)
            })?
            .context("tidy flush")?;
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn margin() -> Duration {
        Duration::from_secs(120)
    }

    #[test]
    fn opened_closes_and_settled_ends() {
        let now = Instant::from_millis(1_000_000);
        assert_eq!(
            step(&Stage::Opened { subbed: 5 }, now, margin()),
            Some(Want::Close)
        );
        assert_eq!(step(&Stage::Settled, now, margin()), Some(Want::End));
    }

    /// A closed channel elapses only once its close period and the margin have passed.
    #[test]
    fn a_closed_channel_waits_out_its_close_period() {
        let elapse_at = Instant::from_millis(1_000_000);
        let closed = Stage::Closed {
            subbed: 1_234,
            elapse_at,
        };
        assert_eq!(step(&closed, elapse_at, margin()), None);
        assert_eq!(step(&closed, elapse_at + margin(), margin()), None);
        let later = elapse_at + margin() + Duration::from_secs(1);
        assert_eq!(step(&closed, later, margin()), Some(Want::Elapse));
    }
}
