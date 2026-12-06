//! The index hands over lineage; the gate decides. Filters to this
//! provider's channels (the index is provider-agnostic), then picks each
//! channel's `Backing` and the TxO refs safe to settle.

use std::collections::BTreeMap;

use subbit_core::{Asset, Duration, Hash28};
use subbit_index_dto_http::{Channel as IndexChannel, Item, Line, OutputReference, Stagish};
use subbit_l1_dto::Constants;

use crate::{Backing, Keytag};

pub struct Decision {
    pub backing: Option<Backing>,
    /// Tips of lines ending `Closed`. `Terminated` is excluded on purpose:
    /// something unexpected happened on-chain and needs a human.
    pub safe_to_settle: Vec<OutputReference>,
}

pub struct ProviderFilter {
    pub provider: Hash28,
    pub asset: Asset,
    /// A floor, not an exact match.
    pub close_period: Duration,
}

impl ProviderFilter {
    pub fn matches(&self, constants: &Constants) -> bool {
        constants.provider() == &self.provider
            && constants.asset() == &self.asset
            && constants.close_period() >= &self.close_period
    }
}

fn matches_provider(constants: &Constants, filter: &ProviderFilter) -> bool {
    filter.matches(constants)
}

pub fn keytag_of(constants: &Constants) -> Keytag {
    Keytag::new(*constants.iou_key(), constants.tag().clone())
}

/// Tip `Opened`: backing candidate. `Closed`: safe to settle. `Settled`,
/// `Ended`, `Terminated` and an empty line: nothing.
fn tip_stagish(line: &Line) -> Option<&Stagish> {
    line.0.last().map(|item| &item.stage)
}

/// The newest item at least `finality_depth` below `tip_height`. Stages
/// only move forward, so under an `Opened` tip every item is `Opened`.
fn candidate(line: &Line, tip_height: u64, finality_depth: u64) -> Option<&Item> {
    line.0
        .iter()
        .rev()
        .find(|item| tip_height.saturating_sub(item.created_at.height) >= finality_depth)
}

/// The validator's `Sub`/`Settle` gain formula: neither `Sub` (moves
/// `amount` into `subbed` one-for-one) nor `Add` can move it against the
/// provider.
fn claimable(amount: u64, subbed: u64, cumulative_owed: u64) -> u64 {
    amount.min(cumulative_owed.saturating_sub(subbed))
}

/// The candidate with the greatest `claimable`, as raw `(amount, subbed)`.
fn best_opened<'a>(
    lines: impl IntoIterator<Item = &'a Line>,
    tip_height: u64,
    finality_depth: u64,
    cumulative_owed: Option<u64>,
) -> Option<Backing> {
    let cumulative_owed = cumulative_owed.unwrap_or(0);
    lines
        .into_iter()
        .filter(|line| matches!(tip_stagish(line), Some(Stagish::Opened { .. })))
        .filter_map(|line| candidate(line, tip_height, finality_depth))
        .filter_map(|item| match item.stage {
            Stagish::Opened { amount, subbed } => Some((amount, subbed)),
            // Unreachable: see `candidate`.
            _ => None,
        })
        .max_by_key(|&(amount, subbed)| claimable(amount, subbed, cumulative_owed))
        .map(|(amount, subbed)| Backing::new(amount, subbed))
}

/// `channels` share one `Keytag` (see `choose_backings`); their lines are
/// pooled for both decisions.
pub fn choose_for_keytag(
    channels: &[&IndexChannel],
    tip_height: u64,
    finality_depth: u64,
    cumulative_owed: Option<u64>,
) -> Decision {
    let lines = || channels.iter().flat_map(|c| &c.lines);
    let safe_to_settle = lines()
        .filter(|line| matches!(tip_stagish(line), Some(Stagish::Closed { .. })))
        .filter_map(|line| line.0.last())
        .map(|item| item.txo_ref)
        .collect();
    let backing = best_opened(lines(), tip_height, finality_depth, cumulative_owed);
    // A regressed tip (`tip_height < item height`) never clears depth and
    // otherwise looks like "not deep enough yet".
    if backing.is_none() {
        for line in lines().filter(|line| matches!(tip_stagish(line), Some(Stagish::Opened { .. })))
        {
            let heights: Vec<u64> = line.0.iter().map(|item| item.created_at.height).collect();
            tracing::debug!(
                tip_height,
                finality_depth,
                item_heights = %serde_json::json!(heights),
                "choose_for_keytag: opened line has no candidate clearing depth"
            );
        }
    }
    Decision {
        backing,
        safe_to_settle,
    }
}

/// `Keytag` is `(iou_key, tag)`, coarser than lineage's partition, so
/// several `IndexChannel`s (e.g. a mimic) can share one; they are chosen
/// among together, never overwriting each other.
pub fn choose_backings(
    channels: &[IndexChannel],
    tip_height: u64,
    filter: &ProviderFilter,
    finality_depth: u64,
    cumulative_owed: &BTreeMap<Keytag, u64>,
) -> BTreeMap<Keytag, Decision> {
    let mut by_keytag: BTreeMap<Keytag, Vec<&IndexChannel>> = BTreeMap::new();
    for channel in channels {
        if matches_provider(&channel.constants_ext.constants, filter) {
            by_keytag
                .entry(keytag_of(&channel.constants_ext.constants))
                .or_default()
                .push(channel);
        }
    }
    by_keytag
        .into_iter()
        .map(|(keytag, channels)| {
            let owed = cumulative_owed.get(&keytag).copied();
            let decision = choose_for_keytag(&channels, tip_height, finality_depth, owed);
            (keytag, decision)
        })
        .collect()
}

#[cfg(test)]
mod tests {
    use subbit_core::{Duration, Hash28, Hash32, Tag, VerifyingKey};
    use subbit_index_dto_http::{ConstantsExt, Item, Point};
    use subbit_l1_dto::Asset;

    use super::*;

    fn constants() -> Constants {
        Constants::new(
            Tag::from(b"t".as_slice()),
            Asset::Lovelace,
            VerifyingKey::from([0u8; 32]),
            Hash28::from([0u8; 28]),
            Hash28::from([0u8; 28]),
            Duration::from_millis(0),
        )
    }

    fn point(height: u64) -> Point {
        Point {
            slot: height,
            hash: Hash32::from([0u8; 32]),
            height,
        }
    }

    fn txo(index: u64) -> OutputReference {
        OutputReference {
            tx_hash: Hash32::from([0u8; 32]),
            index,
        }
    }

    fn opened_item(index: u64, height: u64, amount: u64, subbed: u64) -> Item {
        Item {
            created_at: point(height),
            txo_ref: txo(index),
            stage: Stagish::Opened { amount, subbed },
        }
    }

    fn channel(lines: Vec<Line>) -> IndexChannel {
        IndexChannel {
            constants_ext: ConstantsExt {
                constants: constants(),
                delegation: None,
            },
            lines,
        }
    }

    #[test]
    fn single_line_uses_its_newest_finalized_item() {
        // Height 95 is within depth 10 of tip 100; height 50 clears it.
        let line = Line(vec![opened_item(0, 50, 500, 0), opened_item(1, 95, 900, 0)]);
        let decision = choose_for_keytag(&[&channel(vec![line])], 100, 10, Some(10_000));
        assert_eq!(decision.backing, Some(Backing::new(500, 0)));
        assert!(decision.safe_to_settle.is_empty());
    }

    #[test]
    fn no_item_clears_depth_means_no_backing() {
        let line = Line(vec![opened_item(0, 95, 500, 0)]);
        let decision = choose_for_keytag(&[&channel(vec![line])], 100, 10, Some(10_000));
        assert_eq!(decision.backing, None);
    }

    #[test]
    fn across_lines_picks_the_greatest_claimable_funds() {
        // a: min(600, 700-0) = 600. b: min(500, 700-400) = 300.
        let a = Line(vec![opened_item(0, 50, 600, 0)]);
        let b = Line(vec![opened_item(1, 50, 500, 400)]);
        let decision = choose_for_keytag(&[&channel(vec![a, b])], 100, 10, Some(700));
        assert_eq!(decision.backing, Some(Backing::new(600, 0)));
    }

    #[test]
    fn claimable_is_capped_by_what_remains_in_the_channel() {
        let line = Line(vec![opened_item(0, 50, 500, 0)]);
        let decision = choose_for_keytag(&[&channel(vec![line])], 100, 10, Some(1_000));
        assert_eq!(decision.backing, Some(Backing::new(500, 0)));
    }

    #[test]
    fn closed_line_is_recorded_safe_to_settle_not_backing() {
        let line = Line(vec![
            opened_item(0, 50, 500, 0),
            Item {
                created_at: point(60),
                txo_ref: txo(1),
                stage: Stagish::Closed {
                    amount: 0,
                    subbed: 0,
                    elapse_at: 0,
                },
            },
        ]);
        let decision = choose_for_keytag(&[&channel(vec![line])], 100, 10, Some(10_000));
        assert_eq!(decision.backing, None);
        assert_eq!(decision.safe_to_settle, vec![txo(1)]);
    }

    #[test]
    fn settled_line_is_neither_backing_nor_safe_to_settle() {
        let line = Line(vec![
            opened_item(0, 50, 500, 0),
            Item {
                created_at: point(60),
                txo_ref: txo(1),
                stage: Stagish::Settled,
            },
        ]);
        let decision = choose_for_keytag(&[&channel(vec![line])], 100, 10, Some(10_000));
        assert_eq!(decision.backing, None);
        assert!(decision.safe_to_settle.is_empty());
    }

    #[test]
    fn terminated_line_is_neither_backing_nor_safe_to_settle() {
        let line = Line(vec![Item {
            created_at: point(50),
            txo_ref: txo(0),
            stage: Stagish::Terminated,
        }]);
        let decision = choose_for_keytag(&[&channel(vec![line])], 100, 10, Some(10_000));
        assert_eq!(decision.backing, None);
        assert!(decision.safe_to_settle.is_empty());
    }

    #[test]
    fn ended_marker_after_closed_is_neither_backing_nor_safe_to_settle() {
        let line = Line(vec![
            opened_item(0, 50, 500, 0),
            Item {
                created_at: point(60),
                txo_ref: txo(1),
                stage: Stagish::Closed {
                    amount: 0,
                    subbed: 0,
                    elapse_at: 0,
                },
            },
            Item {
                created_at: point(70),
                txo_ref: txo(1),
                stage: Stagish::Ended,
            },
        ]);
        let decision = choose_for_keytag(&[&channel(vec![line])], 100, 10, Some(10_000));
        assert_eq!(decision.backing, None);
        assert!(decision.safe_to_settle.is_empty());
    }

    #[test]
    fn terminated_marker_after_opened_history_is_neither_backing_nor_safe_to_settle() {
        let line = Line(vec![
            opened_item(0, 50, 500, 0),
            opened_item(1, 60, 500, 10),
            Item {
                created_at: point(70),
                txo_ref: txo(1),
                stage: Stagish::Terminated,
            },
        ]);
        let decision = choose_for_keytag(&[&channel(vec![line])], 100, 10, Some(10_000));
        assert_eq!(decision.backing, None);
        assert!(decision.safe_to_settle.is_empty());
    }

    #[test]
    fn channel_with_no_lines_is_treated_as_terminated() {
        let decision = choose_for_keytag(&[&channel(vec![])], 100, 10, Some(10_000));
        assert_eq!(decision.backing, None);
        assert!(decision.safe_to_settle.is_empty());
    }

    #[test]
    fn no_iou_yet_still_backs_from_the_sole_candidate() {
        let line = Line(vec![opened_item(0, 50, 500, 0)]);
        let decision = choose_for_keytag(&[&channel(vec![line])], 100, 10, None);
        assert_eq!(decision.backing, Some(Backing::new(500, 0)));
    }

    #[test]
    fn item_with_unknown_creation_point_is_deep_enough() {
        // Floe pruned the block, so the index serves the zero point.
        let zero = opened_item(0, 0, 500, 0);
        assert_eq!(zero.created_at, point(0), "the zero point");
        let line = Line(vec![zero.clone(), opened_item(1, 95, 900, 0)]);
        let decision = choose_for_keytag(&[&channel(vec![line])], 100, 10, Some(10_000));
        assert_eq!(decision.backing, Some(Backing::new(500, 0)));
        let decision = choose_for_keytag(&[&channel(vec![Line(vec![zero])])], 100, 10, None);
        assert_eq!(decision.backing, Some(Backing::new(500, 0)));
    }

    fn our_filter() -> ProviderFilter {
        ProviderFilter {
            provider: Hash28::from([0u8; 28]),
            asset: subbit_l2_dto::Asset::Lovelace,
            close_period: Duration::from_millis(0),
        }
    }

    fn output(channels: Vec<IndexChannel>) -> Vec<IndexChannel> {
        channels
    }

    #[test]
    fn choose_backings_keeps_a_channel_matching_our_provider() {
        let line = Line(vec![opened_item(0, 50, 500, 0)]);
        let out = output(vec![channel(vec![line])]);
        let decisions = choose_backings(&out, 100, &our_filter(), 10, &BTreeMap::new());
        assert_eq!(decisions.len(), 1);
        let keytag = keytag_of(&constants());
        assert_eq!(
            decisions.get(&keytag).unwrap().backing,
            Some(Backing::new(500, 0))
        );
    }

    #[test]
    fn choose_backings_drops_a_channel_for_a_different_provider() {
        let other_provider = Constants::new(
            Tag::from(b"t".as_slice()),
            Asset::Lovelace,
            VerifyingKey::from([0u8; 32]),
            Hash28::from([0u8; 28]),
            Hash28::from([9u8; 28]), // not our_filter()'s provider
            Duration::from_millis(0),
        );
        let line = Line(vec![opened_item(0, 50, 500, 0)]);
        let other_channel = IndexChannel {
            constants_ext: ConstantsExt {
                constants: other_provider,
                delegation: None,
            },
            lines: vec![line],
        };
        let out = output(vec![other_channel]);
        let decisions = choose_backings(&out, 100, &our_filter(), 10, &BTreeMap::new());
        assert!(decisions.is_empty());
    }

    #[test]
    fn choose_backings_drops_a_channel_whose_close_period_is_too_short() {
        let short_close_period = Constants::new(
            Tag::from(b"t".as_slice()),
            Asset::Lovelace,
            VerifyingKey::from([0u8; 32]),
            Hash28::from([0u8; 28]),
            Hash28::from([0u8; 28]),
            Duration::from_millis(0),
        );
        let mut filter = our_filter();
        filter.close_period = Duration::from_millis(1); // stricter than the channel's 0
        let line = Line(vec![opened_item(0, 50, 500, 0)]);
        let too_short_channel = IndexChannel {
            constants_ext: ConstantsExt {
                constants: short_close_period,
                delegation: None,
            },
            lines: vec![line],
        };
        let out = output(vec![too_short_channel]);
        let decisions = choose_backings(&out, 100, &filter, 10, &BTreeMap::new());
        assert!(decisions.is_empty());
    }

    #[test]
    fn two_channels_sharing_a_keytag_are_pooled_not_overwritten() {
        // Same Keytag, different consumer: two `IndexChannel`s. The smaller
        // must not win by being last into a map.
        let mimic = Constants::new(
            Tag::from(b"t".as_slice()),
            Asset::Lovelace,
            VerifyingKey::from([0u8; 32]),
            Hash28::from([7u8; 28]), // different consumer
            Hash28::from([0u8; 28]),
            Duration::from_millis(0),
        );
        let real = IndexChannel {
            constants_ext: ConstantsExt {
                constants: constants(),
                delegation: None,
            },
            lines: vec![Line(vec![opened_item(0, 50, 900, 0)])],
        };
        let mimic_channel = IndexChannel {
            constants_ext: ConstantsExt {
                constants: mimic,
                delegation: None,
            },
            lines: vec![Line(vec![opened_item(1, 50, 100, 0)])],
        };
        let keytag = keytag_of(&constants());
        let owed = BTreeMap::from([(keytag.clone(), 10_000)]);

        for out in [
            output(vec![real.clone(), mimic_channel.clone()]),
            output(vec![mimic_channel, real]),
        ] {
            let decisions = choose_backings(&out, 100, &our_filter(), 10, &owed);
            assert_eq!(decisions.len(), 1);
            assert_eq!(
                decisions.get(&keytag).unwrap().backing,
                Some(Backing::new(900, 0))
            );
        }
    }
}
