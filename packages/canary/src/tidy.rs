//! `tidy`: take every channel of a set of consumers to its end, whatever state a previous run
//! left it in. Close it, settle it (signed by the consumer's own key for the `subbed` it
//! already has on chain -- a zero-gain settle, so no wait for the close period), end it. One
//! flush per step, so three flushes at most; there are no consumers and no rounds.

use std::time::Duration;

use anyhow::Context;
use subbit_l1_dto::Stage;
use subbit_tx::step::Want;

use crate::chain::Chain;
use crate::consumer::Identity;

/// Flushes `tidy` makes at most: close, settle, end.
const MAX_FLUSHES: usize = 3;

/// What moves a channel one step towards its end.
#[derive(Debug, PartialEq, Eq)]
enum Step {
    Close,
    /// Signed for the channel's own on-chain `subbed`.
    Settle(u64),
    End,
}

/// Chosen from the stage alone, not from the dashboard's `can`: that is a consumer's own
/// subset and never offers `Settle`.
fn step(stage: &Stage) -> Step {
    match stage {
        Stage::Opened { .. } => Step::Close,
        Stage::Closed { subbed, .. } => Step::Settle(*subbed),
        Stage::Settled => Step::End,
    }
}

/// Refreshes, stages one step for each channel of `identities`, flushes; repeats until no
/// channel is left. Errors if some remain after `MAX_FLUSHES`.
pub(crate) async fn tidy(
    chain: &mut Chain,
    identities: &[&Identity],
    flush_timeout: Duration,
) -> anyhow::Result<()> {
    for flush in 1..=MAX_FLUSHES {
        chain.refresh().await.context("refreshing channels")?;
        let dashboard = chain.dashboard();
        let index = Chain::index(&dashboard);
        let mut staged = 0usize;
        for identity in identities {
            let keytag = identity.keytag();
            for row in index.get(&keytag).map(Vec::as_slice).unwrap_or(&[]) {
                let ok = match step(row.variables.stage()) {
                    Step::Close => chain.want(row.input.clone(), Want::Close),
                    Step::End => chain.want(row.input.clone(), Want::End),
                    Step::Settle(subbed) => chain
                        .stage_settle(&keytag, identity.sign_iou(subbed))
                        .map_err(|e| println!("canary: tidy: settle not staged: {e:#}"))
                        .is_ok(),
                };
                if ok {
                    staged += 1;
                } else {
                    println!(
                        "canary: tidy: a channel's step was not staged ({:?})",
                        row.input
                    );
                }
            }
        }
        if staged == 0 {
            println!("canary: tidy complete -- no recognized channels left");
            return Ok(());
        }
        println!("canary: tidy: flush {flush}/{MAX_FLUSHES}: {staged} step(s)");
        tokio::time::timeout(flush_timeout, chain.flush())
            .await
            .map_err(|_| anyhow::anyhow!("tidy flush timed out after {flush_timeout:?}"))?
            .context("tidy flush")?;
    }
    chain.refresh().await.context("refreshing channels")?;
    let dashboard = chain.dashboard();
    let index = Chain::index(&dashboard);
    let left: usize = identities
        .iter()
        .map(|i| index.get(&i.keytag()).map_or(0, Vec::len))
        .sum();
    anyhow::ensure!(
        left == 0,
        "{left} channel(s) still on chain after {MAX_FLUSHES} flushes; run `tidy` again"
    );
    println!("canary: tidy complete -- no recognized channels left");
    Ok(())
}

#[cfg(test)]
mod tests {
    use subbit_core::Instant;

    use super::*;

    #[test]
    fn each_stage_takes_its_next_step() {
        assert_eq!(step(&Stage::Opened { subbed: 5 }), Step::Close);
        assert_eq!(step(&Stage::Settled), Step::End);
    }

    /// A settle is for the channel's own `subbed`, however long the close period still has
    /// to run.
    #[test]
    fn a_closed_channel_is_settled_for_its_subbed() {
        let closed = Stage::Closed {
            subbed: 1_234,
            elapse_at: Instant::from_millis(u64::MAX / 2),
        };
        assert_eq!(step(&closed), Step::Settle(1_234));
    }
}
