//! The claiming decision, a pure function.

use std::collections::BTreeMap;

use cardano_sdk::Input;
use subbit_core::{Duration, Instant};
use subbit_index_dto_http::OutputReference;
use subbit_l1_dto::Stage;
use subbit_tx::Channel;
use subbit_tx::step::Want;

use crate::client::ChannelSummary;
use crate::keytag::Keytag;

fn output_ref(input: &Input) -> OutputReference {
    OutputReference {
        tx_hash: <[u8; 32]>::from(input.transaction_id()).into(),
        index: input.output_index(),
    }
}

pub struct DecisionConfig {
    /// Minimum summed `Sub` delta per tick, else no `Sub` at all.
    pub min_total: u64,
    /// Minimum `Sub` delta per channel.
    pub min_single: u64,
    /// See [`decide`].
    pub panic_settle: Duration,
}

/// `channels` must already be filtered with `keytag::is_ours`.
///
/// Settling a `Closed` channel early risks colliding with the UTxO the index treats as
/// live backing. It is settled once confirmed safe (`backing: None`, or this input is
/// in `safe_to_settle`), or else once `is_active` is false or less than `panic_settle`
/// remains before `elapse_at`: settled before the consumer can `Elapse`, at the cost of
/// possibly missing a last-moment spend.
///
/// Never `Want::End`: the consumer signs it (see `WillCont::is_provider` in
/// `packages/tx/src/step.rs`).
///
/// The thresholds gate `Sub` only. A `Settle` is the last chance before `Elapse`, so it
/// bypasses them whatever its size.
pub fn decide(
    channels: &BTreeMap<Input, Channel>,
    summaries: &BTreeMap<Keytag, ChannelSummary>,
    cfg: &DecisionConfig,
    now: Instant,
) -> Vec<(Input, Want)> {
    // `economic`: thresholded `Sub`s. `mandatory`: every eligible `Settle`.
    let mut economic: Vec<(Input, Want, u64)> = Vec::new();
    let mut mandatory: Vec<(Input, Want)> = Vec::new();

    for (input, channel) in channels {
        let keytag = Keytag::of(channel.constants());
        let Some(summary) = summaries.get(&keytag) else {
            continue;
        };
        let Some(iou) = &summary.iou else {
            continue;
        };

        match channel.variables().stage() {
            Stage::Opened { subbed } => {
                let delta = iou.amount().saturating_sub(*subbed);
                if delta >= cfg.min_single {
                    economic.push((input.clone(), Want::Sub { iou: iou.clone() }, delta));
                }
            }
            Stage::Closed { elapse_at, .. } => {
                let confirmed_safe = summary.backing.is_none()
                    || summary.safe_to_settle.contains(&output_ref(input));
                let past_panic = elapse_at.saturating_sub(now) <= cfg.panic_settle;
                let eligible = confirmed_safe || !summary.is_active || past_panic;
                if eligible {
                    mandatory.push((input.clone(), Want::Settle { iou: iou.clone() }));
                }
            }
            Stage::Settled => {}
        }
    }

    let total: u64 = economic.iter().map(|(_, _, delta)| *delta).sum();
    if total >= cfg.min_total {
        mandatory
            .into_iter()
            .chain(economic.into_iter().map(|(i, w, _)| (i, w)))
            .collect()
    } else {
        mandatory
    }
}

#[cfg(test)]
mod tests {
    use cardano_sdk::Hash;
    use subbit_core::{Duration, Instant, Iou, Signature, Tag, VerifyingKey};
    use subbit_l1_dto::{Asset, Constants};
    use subbit_tx::Variables;

    use super::*;

    fn input(seed: u8) -> Input {
        Input::new(Hash::<32>::from([seed; 32]), 0)
    }

    fn iou(amount: u64) -> Iou {
        Iou::new(amount, Signature::from([0u8; 64]))
    }

    fn channel(stage: Stage) -> Channel {
        let constants = Constants::new(
            Tag::from(b"t".to_vec()),
            Asset::Lovelace,
            VerifyingKey::from([0u8; 32]),
            subbit_core::Hash28::from([1u8; 28]),
            subbit_core::Hash28::from([2u8; 28]),
            Duration::from_secs(900),
        );
        Channel::new(constants, Variables::new(10_000_000, stage))
    }

    /// Not confirmed safe (some backing, empty `safe_to_settle`), so only the
    /// `is_active`/`panic_settle` fallback applies.
    fn summary(is_active: bool, amount: u64) -> ChannelSummary {
        ChannelSummary {
            is_active,
            iou: Some(iou(amount)),
            safe_to_settle: Vec::new(),
            backing: Some(crate::client::Backing {
                amount: 0,
                subbed: 0,
            }),
        }
    }

    fn cfg(min_total: u64, min_single: u64, panic_settle_secs: u64) -> DecisionConfig {
        DecisionConfig {
            min_total,
            min_single,
            panic_settle: Duration::from_secs(panic_settle_secs),
        }
    }

    fn channels_summaries(
        channel: Channel,
        summary: ChannelSummary,
    ) -> (BTreeMap<Input, Channel>, BTreeMap<Keytag, ChannelSummary>) {
        let keytag = Keytag::of(channel.constants());
        let inp = input(9);
        (
            BTreeMap::from([(inp, channel)]),
            BTreeMap::from([(keytag, summary)]),
        )
    }

    #[test]
    fn opened_below_min_single_is_dropped() {
        let (channels, summaries) =
            channels_summaries(channel(Stage::Opened { subbed: 0 }), summary(true, 100));
        let wants = decide(
            &channels,
            &summaries,
            &cfg(0, 1_000, 0),
            Instant::from_secs(0),
        );
        assert!(wants.is_empty());
    }

    #[test]
    fn below_min_total_drops_everything() {
        let (channels, summaries) =
            channels_summaries(channel(Stage::Opened { subbed: 0 }), summary(true, 1_000));
        let wants = decide(
            &channels,
            &summaries,
            &cfg(1_000_000, 1, 0),
            Instant::from_secs(0),
        );
        assert!(wants.is_empty());
    }

    #[test]
    fn settled_channels_are_never_claimed() {
        let (channels, summaries) = channels_summaries(channel(Stage::Settled), summary(true, 0));
        let wants = decide(&channels, &summaries, &cfg(0, 1, 0), Instant::from_secs(0));
        assert!(wants.is_empty());
    }

    #[test]
    fn closed_active_with_time_left_waits() {
        let elapse_at = Instant::from_secs(1_000);
        let (channels, summaries) = channels_summaries(
            channel(Stage::Closed {
                subbed: 0,
                elapse_at,
            }),
            summary(true, 1_000),
        );
        let wants = decide(&channels, &summaries, &cfg(0, 1, 60), Instant::from_secs(0));
        assert!(wants.is_empty());
    }

    #[test]
    fn closed_active_inside_panic_window_settles_anyway() {
        let elapse_at = Instant::from_secs(30);
        let (channels, summaries) = channels_summaries(
            channel(Stage::Closed {
                subbed: 0,
                elapse_at,
            }),
            summary(true, 1_000),
        );
        let wants = decide(&channels, &summaries, &cfg(0, 1, 60), Instant::from_secs(0));
        assert_eq!(wants.len(), 1);
        assert!(matches!(wants[0].1, Want::Settle { .. }));
    }

    #[test]
    fn closed_inactive_settles_regardless_of_time_left() {
        let elapse_at = Instant::from_secs(1_000);
        let (channels, summaries) = channels_summaries(
            channel(Stage::Closed {
                subbed: 0,
                elapse_at,
            }),
            summary(false, 1_000),
        );
        let wants = decide(&channels, &summaries, &cfg(0, 1, 60), Instant::from_secs(0));
        assert_eq!(wants.len(), 1);
        assert!(matches!(wants[0].1, Want::Settle { .. }));
    }

    #[test]
    fn confirmed_safe_from_no_backing_settles_a_closed_channel_immediately() {
        // Would otherwise wait (see `closed_active_with_time_left_waits`).
        let elapse_at = Instant::from_secs(1_000);
        let (channels, mut summaries) = channels_summaries(
            channel(Stage::Closed {
                subbed: 0,
                elapse_at,
            }),
            summary(true, 1_000),
        );
        for summary in summaries.values_mut() {
            summary.backing = None;
        }
        let wants = decide(&channels, &summaries, &cfg(0, 1, 60), Instant::from_secs(0));
        assert_eq!(wants.len(), 1);
        assert!(matches!(wants[0].1, Want::Settle { .. }));
    }

    #[test]
    fn closed_zero_delta_still_settles_to_step_the_stage() {
        // Zero delta: the settle is still needed for the Closed -> Settled step.
        let elapse_at = Instant::from_secs(1_000);
        let (channels, mut summaries) = channels_summaries(
            channel(Stage::Closed {
                subbed: 1_000,
                elapse_at,
            }),
            summary(true, 1_000),
        );
        for summary in summaries.values_mut() {
            summary.backing = None;
        }
        let wants = decide(
            &channels,
            &summaries,
            &cfg(1_000_000, 1_000, 60),
            Instant::from_secs(0),
        );
        assert_eq!(wants.len(), 1);
        assert!(matches!(wants[0].1, Want::Settle { .. }));
    }

    #[test]
    fn confirmed_safe_from_safe_to_settle_settles_a_closed_channel_immediately() {
        // Backing exists elsewhere; this input being in `safe_to_settle` suffices.
        let elapse_at = Instant::from_secs(1_000);
        let (channels, mut summaries) = channels_summaries(
            channel(Stage::Closed {
                subbed: 0,
                elapse_at,
            }),
            summary(true, 1_000),
        );
        for summary in summaries.values_mut() {
            summary.safe_to_settle = vec![output_ref(&input(9))];
        }
        let wants = decide(&channels, &summaries, &cfg(0, 1, 60), Instant::from_secs(0));
        assert_eq!(wants.len(), 1);
        assert!(matches!(wants[0].1, Want::Settle { .. }));
    }

    #[test]
    fn a_settle_ignores_min_total_and_min_single_entirely() {
        let elapse_at = Instant::from_secs(1_000);
        let (channels, mut summaries) = channels_summaries(
            channel(Stage::Closed {
                subbed: 0,
                elapse_at,
            }),
            summary(true, 10_000_000),
        );
        for summary in summaries.values_mut() {
            summary.backing = None;
        }
        let wants = decide(
            &channels,
            &summaries,
            &cfg(5_000_000, 500_000, 60),
            Instant::from_secs(0),
        );
        assert_eq!(wants.len(), 1);
        assert!(matches!(wants[0].1, Want::Settle { .. }));
    }
}
