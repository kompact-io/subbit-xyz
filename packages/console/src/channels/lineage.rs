//! Reshapes a reconstructed lineage (`subbit_index_dto::Output`) into
//! what the Channels tab actually renders. The grouping is
//! `index-dto`'s own, kept as-is: one entry per `Output::channels`
//! item, i.e. one per distinct `(Constants, delegation)` partition --
//! *not* re-grouped by keytag (`iou_key`+`tag`) first. A keytag
//! recurring under a different Constants is an anomaly (reuse, or a
//! mistake), not the common shape to design the primary grouping
//! around; when it happens, it now just shows up as two separate
//! `ConstantsLines` entries, each correct on its own, rather than
//! being folded into one group that has to explain itself.
//!
//! Each Constants typically has exactly one `Line` under it -- the
//! `Vec` is there to *accommodate* the unusual case (parallel lines
//! from distinct delegation/`stake_hash` partitions), not because
//! multiple lines are the common shape. Same reasoning one level down:
//! a `LineView` surfaces at most one `finalized` item and exactly one
//! `current` item directly (very often the same Txo), rather than
//! making every caller re-derive "which item actually matters" from a
//! flat `items` list + a boundary index. `items` (full history) is
//! still here for the unusual case where there's more than those one
//! or two items worth showing.

use std::collections::BTreeMap;

use cardano_sdk::{Hash, Input};
use subbit_index_dto::{Channel, Channels, Item, Line, OutputReference};
use subbit_l1_dto::Constants;
use subbit_tx::step::Can;

use crate::channels::brief::Brief;
use crate::channels::status::consumer_can;

#[derive(Debug, Clone, serde::Serialize)]
pub struct LineageView {
    pub tip_height: u64,
    pub channels: Vec<ConstantsLines>,
}

/// One line of a channel, as a table cell group: its state now and how
/// far along it is.
#[derive(Debug, Clone, serde::Serialize)]
pub struct LineRow {
    pub state: String,
    pub tone: &'static str,
    pub finality: String,
    /// What can be staged on this line now (`can` names), empty once done.
    pub actions: Vec<&'static str>,
    /// Number of txos in the line's history.
    pub items: usize,
    /// Height of the line's tip (its most recent txo); 0 for an empty line.
    pub tip_height: u64,
}

/// One *channel* for a table -- the same rows in the CLI and the web app.
/// A channel is one `ConstantsLines` (a distinct `Constants`): the same
/// keys, tag, provider and close period, however many times it has been
/// opened, closed and settled since. Each of those is a *line*; `lines`
/// has them all, newest first, and the channel's own `state`/`actions`/
/// `finality` are those of the line that matters now -- the live one if
/// there is one (actions apply to it: a keytag acts on its live txo), else
/// the most recent. Keys/providers are labels where known, else raw (a UI
/// shortens hashes itself, `fmt::short`).
#[derive(Debug, Clone, serde::Serialize)]
pub struct ChannelRow {
    /// Identifies this channel among the rows (a keytag alone is not
    /// unique: the same keytag can recur under a different consumer or
    /// provider -- see the module doc).
    pub id: String,
    pub keytag: String,
    pub consumer: String,
    pub provider: String,
    pub tag: String,
    pub asset: subbit_core::Asset,
    /// `tag` as the user chose to see it (text or hex).
    pub tag_text: String,
    pub is_tag_unicode: bool,
    /// The headline line's state, tone, finality and actions.
    pub state: String,
    pub tone: &'static str,
    pub finality: String,
    pub actions: Vec<&'static str>,
    /// Every line, newest first; the first is the headline line.
    pub lines: Vec<LineRow>,
    pub mine: bool,
    /// Whether any participant (consumer, iou key or provider) matches
    /// something this console knows by label.
    pub known: bool,
    /// Whether staging is possible here (`Brief::can_sign`).
    pub can_sign: bool,
}

impl LineView {
    fn row(&self) -> LineRow {
        LineRow {
            state: self.label.clone(),
            tone: self.tone,
            finality: self.finality.clone(),
            actions: self.actions.clone(),
            items: self.items.len(),
            tip_height: self.current.as_ref().map_or(0, |i| i.created_at.height),
        }
    }
}

impl ConstantsLines {
    /// Lines newest first (by tip height; a stable sort, so equal heights
    /// keep `index-dto`'s order), with the headline line first: the live
    /// one if any (newest live, in the anomalous case of several), else
    /// simply the newest.
    fn line_rows(&self) -> Vec<LineRow> {
        let mut lines: Vec<LineRow> = self.lines.iter().map(LineView::row).collect();
        lines.sort_by_key(|l| std::cmp::Reverse(l.tip_height));
        if let Some(live) = lines.iter().position(|l| !l.actions.is_empty()) {
            lines[..=live].rotate_right(1);
        }
        lines
    }

    fn row(&self) -> ChannelRow {
        let lines = self.line_rows();
        let (state, tone, finality, actions) = match lines.first() {
            Some(l) => (
                l.state.clone(),
                l.tone,
                l.finality.clone(),
                l.actions.clone(),
            ),
            None => (
                "(no lines)".to_string(),
                "terminal",
                "pending".to_string(),
                vec![],
            ),
        };
        let c = &self.constants;
        ChannelRow {
            id: format!(
                "{}/{}/{}/{}",
                self.keytag,
                c.consumer(),
                c.provider(),
                c.close_period().as_secs()
            ),
            keytag: self.keytag.clone(),
            consumer: self
                .brief
                .consumer_label
                .clone()
                .unwrap_or_else(|| c.consumer().to_string()),
            provider: self
                .brief
                .provider_matches
                .first()
                .map(|m| m.label.clone())
                .unwrap_or_else(|| c.provider().to_string()),
            tag: c.tag().to_string(),
            tag_text: self.tag_text.clone(),
            is_tag_unicode: self.is_tag_unicode,
            asset: c.asset().clone(),
            state,
            tone,
            finality,
            actions,
            lines,
            mine: self.brief.mine,
            known: self.brief.known(),
            can_sign: self.brief.can_sign,
        }
    }
}

impl LineageView {
    /// One row per channel -- never one per line -- ordered for reading:
    /// channels with something to act on first, then by how recently
    /// anything happened.
    pub fn rows(&self) -> Vec<ChannelRow> {
        let mut rows: Vec<ChannelRow> = self.channels.iter().map(ConstantsLines::row).collect();
        rows.sort_by(|a, b| {
            let key = |r: &ChannelRow| {
                (
                    !r.actions.is_empty(),
                    r.lines.first().map_or(0, |l| l.tip_height),
                )
            };
            key(b).cmp(&key(a))
        });
        rows
    }
}

#[derive(Debug, Clone, serde::Serialize)]
pub struct ConstantsLines {
    pub constants: Constants,
    /// `iou_key`+`tag`: stable across refreshes, what `Want`s stage against.
    pub keytag: String,
    /// The tag as the user chose to see it (text or hex); see `ChannelMeta`.
    pub tag_text: String,
    pub is_tag_unicode: bool,
    /// Keys/provider resolved to labels where known -- the "at a
    /// glance" widget this entry renders as.
    pub brief: Brief,
    /// Typically exactly one. See module doc.
    pub lines: Vec<LineView>,
}

#[derive(Debug, Clone, serde::Serialize)]
pub struct LineView {
    /// The line's tip -- its most recent item. `None` only for a
    /// literally empty `Line` (see `Line`'s own doc); every line
    /// `subbit_index::lineage::reconstruct` actually produces has at
    /// least one item.
    pub current: Option<Item>,
    /// The most recent item confirmed final per `is_final`, if any --
    /// very often `current` itself (same Txo: nothing's happened to
    /// the line since it became final), and never anything later than
    /// it (finality is monotonic along a line, so there's exactly one
    /// frontier to report, not one flag per item).
    pub finalized: Option<Item>,
    /// Full history, oldest-first (including `current`/`finalized`
    /// themselves) -- only consulted to render the unusual case where
    /// a line has more than those one or two items of interest.
    pub items: Vec<Item>,
    /// `current`'s own live actions -- `channels::status::consumer_can`'s
    /// exact same decision (the consumer-relevant subset of
    /// `Channel::can()`), looked up against `live` by `current`'s own
    /// txo. `None` whenever `current` isn't live any more (spent, or no
    /// items at all) -- a frontend renders this directly rather than
    /// re-deriving "is this still actionable" from `current.stage`
    /// itself (which, `Stagish` being history-only, can't say).
    pub can: Option<Vec<Can>>,
    /// One-line state of `current`, e.g. "Closed -- awaiting elapse".
    pub label: String,
    /// Names of `can`, e.g. `["Add", "Close"]` -- empty once done.
    pub actions: Vec<&'static str>,
    /// `"pending"` while awaiting an action, `"terminal"` once done.
    pub tone: &'static str,
    /// `"final"`, `"final up to height N"` or `"pending"`.
    pub finality: String,
}

fn input_of(txo_ref: OutputReference) -> Input {
    Input::new(Hash::<32>::from(txo_ref.tx_hash.to_bytes()), txo_ref.index)
}

/// `confirmation_depth_of` resolves each distinct `Constants`'
/// confirmation depth (typically a provider-`Terms` lookup, e.g.
/// `Ctx::channels_lineage`'s own caller falling back to a UI-chosen
/// default when no provider match exists); `brief_of` resolves the
/// same Constants' keys/provider into labels (`crate::channels::brief`
/// -- needs `Consumers`/`IouKeys`/`Keyring`/`Providers`). Both are
/// caller-supplied functions rather than this module reaching into
/// those stores itself, so this stays pure and independently
/// testable.
pub fn group(
    output: Channels,
    confirmation_depth_of: impl Fn(&Constants) -> u32,
    brief_of: impl Fn(&Constants) -> Brief,
    amount_text: impl Fn(&Constants, u64) -> String,
    live: &BTreeMap<Input, subbit_tx::Channel>,
) -> LineageView {
    let tip_height = output.tip.height;
    let channels = output
        .channels
        .into_iter()
        .map(
            |Channel {
                 constants_ext,
                 lines,
             }| {
                let constants = constants_ext.constants;
                let depth = confirmation_depth_of(&constants);
                let brief = brief_of(&constants);
                let amount_text = |n| amount_text(&constants, n);
                let lines: Vec<LineView> = lines
                    .into_iter()
                    .map(|line| annotate(line, tip_height, depth, live, &amount_text))
                    .collect();
                ConstantsLines {
                    keytag: constants.keytag(),
                    tag_text: constants.tag().to_string(),
                    is_tag_unicode: false,
                    constants,
                    brief,
                    lines,
                }
            },
        )
        .collect();

    LineageView {
        tip_height,
        channels,
    }
}

fn annotate(
    line: Line,
    tip_height: u64,
    confirmation_depth: u32,
    live: &BTreeMap<Input, subbit_tx::Channel>,
    amount_text: &impl Fn(u64) -> String,
) -> LineView {
    let items = line.0;
    // Exploits the monotonic structure directly: a binary search for
    // the first non-final item, rather than an independent `is_final`
    // check per item from the caller's side.
    let split = items.partition_point(|item| {
        crate::channels::is_final(tip_height, item.created_at.height, confirmation_depth)
    });
    let finalized = (split > 0).then(|| items[split - 1].clone());
    let current = items.last().cloned();
    let can = current
        .as_ref()
        .and_then(|item| live.get(&input_of(item.txo_ref)))
        .map(consumer_can);
    let actions = can.iter().flatten().map(can_name).collect();
    let (label, tone) = describe(current.as_ref(), can.as_deref(), amount_text);
    let finality = match (&finalized, &current) {
        (None, _) => "pending".to_string(),
        (Some(f), Some(c)) if f.txo_ref == c.txo_ref => "final".to_string(),
        (Some(f), _) => format!("final up to height {}", f.created_at.height),
    };
    LineView {
        current,
        finalized,
        items,
        can,
        actions,
        label,
        tone,
        finality,
    }
}

fn can_name(c: &Can) -> &'static str {
    match c {
        Can::Add => "Add",
        Can::Sub { .. } => "Sub",
        Can::Close => "Close",
        Can::Settle { .. } => "Settle",
        Can::End => "End",
        Can::Elapse { .. } => "Elapse",
    }
}

/// `Stagish` is history-only: whether the tip is still awaiting an action
/// or already spent is exactly `can` being `Some`/`None`.
fn describe(
    current: Option<&Item>,
    can: Option<&[Can]>,
    amount_text: &impl Fn(u64) -> String,
) -> (String, &'static str) {
    use subbit_index_dto::Stagish;
    let Some(item) = current else {
        return ("(no items)".into(), "terminal");
    };
    let live = can.is_some();
    let tone = if live { "pending" } else { "terminal" };
    match item.stage {
        Stagish::Terminated => ("Terminated".into(), "terminal"),
        Stagish::Opened { amount, subbed } => (
            format!(
                "Opened -- {} funded, {} subbed",
                amount_text(amount),
                amount_text(subbed)
            ),
            "pending",
        ),
        Stagish::Settled if live => ("Settled -- ready to end".into(), tone),
        Stagish::Settled => ("Settled".into(), tone),
        Stagish::Closed if !live => ("Closed".into(), tone),
        Stagish::Closed
            if can.is_some_and(|c| c.iter().any(|c| matches!(c, Can::Elapse { .. }))) =>
        {
            ("Closed -- awaiting elapse".into(), tone)
        }
        Stagish::Closed => ("Closed".into(), tone),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    use subbit_core::{Duration, Hash28, Tag, VerifyingKey};
    use subbit_index_dto::{OutputReference, Point, Stagish};
    use subbit_l1_dto::{Asset, Stage};

    fn constants(tag: &[u8], provider: u8) -> Constants {
        Constants::new(
            Tag::from(tag.to_vec()),
            Asset::Lovelace,
            VerifyingKey::from([1u8; 32]),
            Hash28::from([2u8; 28]),
            Hash28::from([provider; 28]),
            Duration::from_secs(900),
        )
    }

    fn item(height: u64) -> Item {
        Item {
            created_at: Point {
                slot: height,
                hash: subbit_core::Hash32::from([0u8; 32]),
                height,
            },
            txo_ref: OutputReference {
                tx_hash: subbit_core::Hash32::from([0u8; 32]),
                index: 0,
            },
            stage: Stagish::Opened {
                amount: 1,
                subbed: 0,
            },
        }
    }

    #[test]
    fn describe_reads_stage_and_liveness() {
        let mut closed = item(5);
        closed.stage = Stagish::Closed;
        assert_eq!(
            describe(Some(&closed), None, &|n| n.to_string()).0,
            "Closed"
        );
        assert_eq!(
            describe(Some(&closed), None, &|n| n.to_string()).1,
            "terminal"
        );
        let elapse = [Can::Elapse {
            after: subbit_core::Instant::from_millis(0),
        }];
        assert_eq!(
            describe(Some(&closed), Some(&elapse), &|n| n.to_string()).0,
            "Closed -- awaiting elapse"
        );
        assert_eq!(describe(None, None, &|n| n.to_string()).0, "(no items)");
    }

    fn output(channels: Vec<Channel>, tip_height: u64) -> Channels {
        Channels {
            tip: Point {
                slot: tip_height,
                hash: subbit_core::Hash32::from([0u8; 32]),
                height: tip_height,
            },
            channels,
        }
    }

    fn empty_brief(_: &Constants) -> Brief {
        Brief {
            consumer_label: None,
            iou_key_label: None,
            mine: false,
            can_sign: false,
            provider_matches: Vec::new(),
        }
    }

    fn no_live() -> BTreeMap<Input, subbit_tx::Channel> {
        BTreeMap::new()
    }

    #[test]
    fn tips_live_channel_attaches_can() {
        let line = Line(vec![item(50)]);
        let mut live = BTreeMap::new();
        live.insert(
            input_of(item(50).txo_ref),
            subbit_tx::Channel::new(
                constants(b"a", 1),
                subbit_tx::Variables::new(500, Stage::Opened { subbed: 0 }),
            ),
        );
        let view = annotate(line, 100, 10, &live, &|n| n.to_string());
        assert_eq!(view.can, Some(vec![Can::Add, Can::Close]));
    }

    #[test]
    fn annotate_fills_display_fields_and_actions() {
        let mut live = BTreeMap::new();
        live.insert(
            input_of(item(50).txo_ref),
            subbit_tx::Channel::new(
                constants(b"a", 1),
                subbit_tx::Variables::new(500, Stage::Opened { subbed: 0 }),
            ),
        );
        let view = annotate(Line(vec![item(50)]), 100, 10, &live, &|n| format!("{n}!"));
        assert_eq!(view.actions, vec!["Add", "Close"]);
        assert_eq!(view.label, "Opened -- 1! funded, 0! subbed");
        assert_eq!((view.tone, view.finality.as_str()), ("pending", "final"));
    }

    #[test]
    fn tip_not_live_has_no_can() {
        let line = Line(vec![item(50)]);
        let view = annotate(line, 100, 10, &no_live(), &|n| n.to_string());
        assert_eq!(view.can, None);
    }

    #[test]
    fn same_keytag_under_distinct_constants_stays_two_separate_entries() {
        let c1 = constants(b"a", 9);
        let c2 = constants(b"a", 8); // same iou_key+tag, different provider -- reuse
        assert_eq!(
            (c1.iou_key(), c1.tag()),
            (c2.iou_key(), c2.tag()),
            "sanity: these really do share a keytag"
        );

        let out = output(
            vec![
                Channel {
                    constants_ext: subbit_index_dto::ConstantsExt {
                        constants: c1,
                        delegation: None,
                    },
                    lines: vec![],
                },
                Channel {
                    constants_ext: subbit_index_dto::ConstantsExt {
                        constants: c2,
                        delegation: None,
                    },
                    lines: vec![],
                },
            ],
            100,
        );

        let view = group(out, |_| 10, empty_brief, |_, n| n.to_string(), &no_live());
        assert_eq!(
            view.channels.len(),
            2,
            "no re-grouping by keytag -- index-dto's own per-Constants organization is kept as-is"
        );
    }

    #[test]
    fn finalized_is_the_frontier_item_not_every_final_one() {
        // tip=100, depth=10 -> final when tip - height >= 10, i.e. height <= 90.
        let line = Line(vec![item(50), item(80), item(95)]);
        let view = annotate(line, 100, 10, &no_live(), &|n| n.to_string());
        assert_eq!(
            view.finalized,
            Some(item(80)),
            "the most recent final item, not item(50) too"
        );
        assert_eq!(
            view.current,
            Some(item(95)),
            "current is always the tip, final or not"
        );
    }

    #[test]
    fn no_final_items_is_none() {
        let line = Line(vec![item(95), item(99)]);
        let view = annotate(line, 100, 10, &no_live(), &|n| n.to_string());
        assert_eq!(view.finalized, None);
        assert_eq!(view.current, Some(item(99)));
    }

    #[test]
    fn every_item_final_means_current_and_finalized_coincide() {
        let line = Line(vec![item(10), item(20)]);
        let view = annotate(line, 100, 10, &no_live(), &|n| n.to_string());
        assert_eq!(view.finalized, Some(item(20)));
        assert_eq!(view.current, Some(item(20)));
    }

    /// A line whose tip is at `height`, with the given last stage.
    fn line_at(height: u64, stage: Stagish, ref_byte: u8) -> Line {
        let mut it = item(height);
        it.stage = stage;
        it.txo_ref.tx_hash = subbit_core::Hash32::from([ref_byte; 32]);
        Line(vec![it])
    }

    #[test]
    fn rows_are_per_channel_with_all_lines_and_the_live_one_as_headline() {
        // One channel (one Constants) reopened over time: two old settled
        // lines, a newer closed one, and a live (newest-but-one) opened line.
        let c = constants(b"a", 1);
        let live_ref = input_of(line_at(70, Stagish::Settled, 3).0[0].txo_ref);
        let mut live = BTreeMap::new();
        live.insert(
            live_ref,
            subbit_tx::Channel::new(
                constants(b"a", 1),
                subbit_tx::Variables::new(500, Stage::Opened { subbed: 0 }),
            ),
        );
        let out = output(
            vec![
                Channel {
                    constants_ext: subbit_index_dto::ConstantsExt {
                        constants: c,
                        delegation: None,
                    },
                    lines: vec![
                        line_at(10, Stagish::Settled, 1),
                        line_at(
                            70,
                            Stagish::Opened {
                                amount: 5,
                                subbed: 0,
                            },
                            3,
                        ),
                        line_at(30, Stagish::Settled, 2),
                        line_at(90, Stagish::Closed, 4),
                    ],
                },
                // A different, quiet channel: settled long ago.
                Channel {
                    constants_ext: subbit_index_dto::ConstantsExt {
                        constants: constants(b"b", 1),
                        delegation: None,
                    },
                    lines: vec![line_at(5, Stagish::Settled, 9)],
                },
            ],
            100,
        );
        let view = group(out, |_| 10, empty_brief, |_, n| n.to_string(), &live);
        assert_eq!(view.channels.len(), 2);

        let rows = view.rows();
        assert_eq!(rows.len(), 2, "one row per channel, not per line");

        // The channel with something to act on sorts first.
        let first = &rows[0];
        assert!(
            first.state.starts_with("Opened"),
            "headline is the live line, not the newest: {}",
            first.state
        );
        assert_eq!(first.actions, vec!["Add", "Close"]);
        let heights: Vec<u64> = first.lines.iter().map(|l| l.tip_height).collect();
        assert_eq!(
            heights,
            vec![70, 90, 30, 10],
            "live line first, then newest-first"
        );

        // The quiet one has no actions and sorts after.
        assert_eq!(rows[1].lines.len(), 1);
        assert!(rows[1].actions.is_empty());
        assert_ne!(rows[0].id, rows[1].id);
    }

    #[test]
    fn same_keytag_under_distinct_constants_gets_distinct_row_ids() {
        let out = output(
            vec![
                Channel {
                    constants_ext: subbit_index_dto::ConstantsExt {
                        constants: constants(b"a", 9),
                        delegation: None,
                    },
                    lines: vec![line_at(10, Stagish::Settled, 1)],
                },
                Channel {
                    constants_ext: subbit_index_dto::ConstantsExt {
                        constants: constants(b"a", 8),
                        delegation: None,
                    },
                    lines: vec![line_at(10, Stagish::Settled, 2)],
                },
            ],
            100,
        );
        let rows = group(out, |_| 10, empty_brief, |_, n| n.to_string(), &no_live()).rows();
        assert_eq!(rows[0].keytag, rows[1].keytag);
        assert_ne!(
            rows[0].id, rows[1].id,
            "a keytag alone is not a row identity"
        );
    }
}
