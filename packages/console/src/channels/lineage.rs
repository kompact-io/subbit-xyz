//! Reshapes a lineage pulled from the index (`subbit_index_dto_http::Channels`) into
//! what the Channels tab actually renders. The grouping is
//! `subbit-index-dto-http`'s own, kept as-is: one entry per `Channels::channels`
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
use subbit_index_dto_http::{Channel, Item, Line, OutputReference, Stagish};
use subbit_l1_dto::Constants;
use subbit_tx::step::Can;

use crate::channels::brief::Brief;
use crate::channels::status::consumer_can;

#[derive(Debug, Clone, serde::Serialize)]
pub struct LineageView {
    pub tip_height: u64,
    pub channels: Vec<ConstantsLines>,
}

/// A line's state split into the parts a view lays out in columns, each
/// formatted per `config::Display` (absent when the settings hide it or the
/// stage has none). The unit is said once, not after every number.
#[derive(Debug, Clone, Default, PartialEq, serde::Serialize)]
pub struct StateCells {
    /// The stage: its symbol (short) or name (long).
    pub stage: String,
    pub funds: Option<String>,
    pub subbed: Option<String>,
    /// The currency symbol for `funds` and `subbed`.
    pub unit: Option<String>,
    /// While a close is live: when the consumer may elapse.
    pub elapse: Option<String>,
}

impl StateCells {
    /// The parts on one line, e.g. `Opened 9.7659 · 0.2346 ₳`.
    pub fn text(&self) -> String {
        let mut out = self.stage.clone();
        let nums: Vec<&str> = [&self.funds, &self.subbed]
            .into_iter()
            .flatten()
            .map(String::as_str)
            .collect();
        if !nums.is_empty() {
            out.push(' ');
            out.push_str(&nums.join(" · "));
            if let Some(u) = &self.unit {
                out.push(' ');
                out.push_str(u);
            }
        }
        if let Some(e) = &self.elapse {
            out.push_str(" ↩ ");
            out.push_str(e);
        }
        out
    }
}

/// One line of a channel, as a table cell group: its state now and how
/// far along it is.
#[derive(Debug, Clone, serde::Serialize)]
pub struct LineRow {
    pub state: String,
    /// `state` as the display settings say to show it (`LineView::state_text`).
    pub state_text: String,
    /// The same, in parts (`LineView::cells`).
    pub cells: StateCells,
    pub tone: &'static str,
    pub finality: String,
    /// Not yet final (`finality` is anything but `"final"`). A UI shows
    /// only this, and leaves "final" implicit.
    pub pending: bool,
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
    /// Label where known, else the key; `*_key` always the key (what a
    /// click on the label copies).
    pub consumer: String,
    pub consumer_key: String,
    pub provider: String,
    pub provider_key: String,
    pub tag: String,
    pub asset: subbit_core::Asset,
    /// `tag` as the user chose to see it (text, best effort, or hex).
    pub tag_text: String,
    /// Shown as text (else hex): the channel's own choice or the default.
    pub is_tag_unicode: bool,
    /// The channel overrides the global default (`config::Display::tags_as_text`).
    pub tag_overridden: bool,
    /// The headline line's state, tone, finality and actions.
    pub state: String,
    /// `state` as the display settings say to show it.
    pub state_text: String,
    /// The same, in parts.
    pub cells: StateCells,
    pub tone: &'static str,
    pub finality: String,
    /// The headline line is not yet final (see `LineRow::pending`).
    pub pending: bool,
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
            state_text: self.state_text.clone(),
            cells: self.cells.clone(),
            tone: self.tone,
            finality: self.finality.clone(),
            pending: self.finality != "final",
            actions: self.actions.clone(),
            items: self.items.len(),
            tip_height: self.tip_height(),
        }
    }

    /// Height of the line's tip (its most recent txo); 0 for an empty line.
    fn tip_height(&self) -> u64 {
        self.current.as_ref().map_or(0, |i| i.created_at.height)
    }
}

impl ConstantsLines {
    /// Lines newest first (by tip height; a stable sort, so equal heights
    /// keep `subbit-index-dto-http`'s order), with the headline line first: the live
    /// one if any (newest live, in the anomalous case of several), else
    /// simply the newest.
    pub(crate) fn ordered_lines(&self) -> Vec<&LineView> {
        let mut lines: Vec<&LineView> = self.lines.iter().collect();
        lines.sort_by_key(|l| std::cmp::Reverse(l.tip_height()));
        if let Some(live) = lines.iter().position(|l| !l.actions.is_empty()) {
            lines[..=live].rotate_right(1);
        }
        lines
    }

    fn line_rows(&self) -> Vec<LineRow> {
        self.ordered_lines()
            .into_iter()
            .map(LineView::row)
            .collect()
    }

    /// The row identity (`ChannelRow::id`).
    pub(crate) fn id(&self) -> String {
        let c = &self.constants;
        format!(
            "{}/{}/{}/{}",
            self.keytag,
            c.consumer(),
            c.provider(),
            c.close_period().as_secs()
        )
    }

    fn row(&self) -> ChannelRow {
        let lines = self.line_rows();
        let (state, state_text, cells, tone, finality, actions) = match lines.first() {
            Some(l) => (
                l.state.clone(),
                l.state_text.clone(),
                l.cells.clone(),
                l.tone,
                l.finality.clone(),
                l.actions.clone(),
            ),
            None => (
                "(no lines)".to_string(),
                "(no lines)".to_string(),
                StateCells {
                    stage: "(no lines)".to_string(),
                    ..StateCells::default()
                },
                "terminal",
                "pending".to_string(),
                vec![],
            ),
        };
        let c = &self.constants;
        ChannelRow {
            id: self.id(),
            keytag: self.keytag.clone(),
            consumer: self
                .brief
                .consumer_label
                .clone()
                .unwrap_or_else(|| c.consumer().to_string()),
            consumer_key: c.consumer().to_string(),
            provider: self
                .brief
                .provider_matches
                .first()
                .map(|m| m.label.clone())
                .unwrap_or_else(|| c.provider().to_string()),
            provider_key: c.provider().to_string(),
            tag: c.tag().to_string(),
            tag_text: self.tag_text.clone(),
            is_tag_unicode: self.is_tag_unicode,
            tag_overridden: self.tag_overridden,
            asset: c.asset().clone(),
            state,
            state_text,
            cells,
            tone,
            pending: finality != "final",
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

/// Which rows a table wants (`LineageView::page`). Every field defaults, so
/// `{}` is "the first page of known channels".
#[derive(Debug, Clone, Default, serde::Deserialize)]
#[serde(default)]
pub struct RowsQuery {
    /// Include channels where nobody is known (else counted in `hidden`).
    pub show_unknown: bool,
    /// Only rows in this state (`RowsPage::tally`'s names); empty for all.
    pub state: String,
    pub mine_only: bool,
    /// `"pending"` or `"final"` for only those rows; empty for all.
    pub finality: String,
    /// Row order; see `RowSort`.
    pub sort: RowSort,
    /// Reverse `sort`'s natural order.
    pub reverse: bool,
    /// How many rows to return (0: all).
    pub limit: usize,
}

/// How a table orders its rows. Each has a natural direction, which
/// `RowsQuery::reverse` flips; ties keep the `Activity` order.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, serde::Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum RowSort {
    /// Something to act on first, then most recent (`LineageView::rows`).
    #[default]
    Activity,
    /// Most recent tip first.
    Recent,
    /// By state name (A-Z), pending before final within a state.
    State,
    /// Not-yet-final first, then most recent.
    Finality,
    /// Consumer label or key, A-Z.
    Consumer,
    /// Provider label or key, A-Z.
    Provider,
    /// Tag as shown, A-Z.
    Tag,
}

impl RowSort {
    fn cmp(self, a: &ChannelRow, b: &ChannelRow) -> std::cmp::Ordering {
        let tip = |r: &ChannelRow| r.lines.first().map_or(0, |l| l.tip_height);
        match self {
            RowSort::Activity => std::cmp::Ordering::Equal,
            RowSort::Recent => tip(b).cmp(&tip(a)),
            RowSort::State => state_name(&a.state)
                .cmp(state_name(&b.state))
                .then(b.pending.cmp(&a.pending)),
            RowSort::Finality => b.pending.cmp(&a.pending).then(tip(b).cmp(&tip(a))),
            RowSort::Consumer => a.consumer.cmp(&b.consumer),
            RowSort::Provider => a.provider.cmp(&b.provider),
            RowSort::Tag => a.tag_text.cmp(&b.tag_text),
        }
    }
}

/// One page of the table, with the counts its filters show.
#[derive(Debug, Clone, serde::Serialize)]
pub struct RowsPage {
    pub tip_height: u64,
    /// Rows the `show_unknown` filter lets through.
    pub shown: usize,
    /// Rows hidden for having no known participant (when not shown).
    pub hidden: usize,
    /// Rows per state name, among `shown`, first-seen order.
    pub tally: Vec<(String, usize)>,
    /// Rows not yet final, among `shown`.
    pub pending: usize,
    /// Rows matching every filter; `rows` is the first `limit` of them.
    pub matching: usize,
    pub rows: Vec<ChannelRow>,
    /// Some matching row is ours but we hold no key to act on it.
    pub mine_unsignable: bool,
}

/// `"Opened -- 5 ada funded"` -> `"Opened"`.
fn state_name(state: &str) -> &str {
    state.split(" -- ").next().unwrap_or(state)
}

impl LineageView {
    /// `rows`, filtered and cut to a page: only the page is serialized,
    /// however many channels the view holds.
    pub fn page(&self, q: &RowsQuery) -> RowsPage {
        let mut all = self.rows();
        if q.sort != RowSort::Activity || q.reverse {
            // Stable: ties keep the activity order, whichever way round.
            all.sort_by(|a, b| {
                let o = q.sort.cmp(a, b);
                if q.reverse { o.reverse() } else { o }
            });
        }
        let total = all.len();
        let shown: Vec<ChannelRow> = all
            .into_iter()
            .filter(|r| q.show_unknown || r.known)
            .collect();
        let mut tally: Vec<(String, usize)> = Vec::new();
        for r in &shown {
            let name = state_name(&r.state);
            match tally.iter_mut().find(|(n, _)| n == name) {
                Some((_, n)) => *n += 1,
                None => tally.push((name.to_string(), 1)),
            }
        }
        let matching: Vec<ChannelRow> = shown
            .iter()
            .filter(|r| {
                (q.state.is_empty() || state_name(&r.state) == q.state)
                    && (!q.mine_only || r.mine)
                    && match q.finality.as_str() {
                        "pending" => r.pending,
                        "final" => !r.pending,
                        _ => true,
                    }
            })
            .cloned()
            .collect();
        let limit = if q.limit == 0 { usize::MAX } else { q.limit };
        RowsPage {
            tip_height: self.tip_height,
            shown: shown.len(),
            hidden: total - shown.len(),
            pending: shown.iter().filter(|r| r.pending).count(),
            tally,
            matching: matching.len(),
            mine_unsignable: matching.iter().any(|r| r.mine && !r.can_sign),
            rows: matching.into_iter().take(limit).collect(),
        }
    }
}

#[derive(Debug, Clone, serde::Serialize)]
pub struct ConstantsLines {
    pub constants: Constants,
    /// The stake key the channel delegates to, if any.
    pub delegation: Option<subbit_core::Hash28>,
    /// `iou_key`+`tag`: stable across refreshes, what `Want`s stage against.
    pub keytag: String,
    /// The tag as the user chose to see it (text or hex); see `ChannelMeta`.
    pub tag_text: String,
    pub is_tag_unicode: bool,
    /// See `ChannelRow::tag_overridden`.
    pub tag_overridden: bool,
    /// Confirmations before a txo of this channel counts as final.
    pub confirmation_depth: u32,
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
    /// the index actually serves has at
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
    /// One-line state of `current`, e.g. "Opened -- 5 ₳ funded, 0 ₳ subbed".
    pub label: String,
    /// The state as the display settings say to show it (`Ctx::lineage`
    /// fills it in; `label` until then).
    pub state_text: String,
    /// The same, in parts (`Ctx::lineage` fills it in).
    pub cells: StateCells,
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
pub fn group<'a>(
    tip_height: u64,
    channels: impl IntoIterator<Item = &'a Channel>,
    confirmation_depth_of: impl Fn(&Constants) -> u32,
    brief_of: impl Fn(&Constants) -> Brief,
    amount_text: impl Fn(&Constants, u64) -> String,
    live: &BTreeMap<Input, subbit_tx::Channel>,
) -> LineageView {
    let channels = channels
        .into_iter()
        .map(
            |Channel {
                 constants_ext,
                 lines,
             }| {
                let constants = constants_ext.constants.clone();
                let depth = confirmation_depth_of(&constants);
                let brief = brief_of(&constants);
                let amount_text = |n| amount_text(&constants, n);
                let lines: Vec<LineView> = lines
                    .iter()
                    .map(|line| annotate(line, tip_height, depth, live, &amount_text))
                    .collect();
                ConstantsLines {
                    delegation: constants_ext.delegation,
                    keytag: constants.keytag(),
                    tag_text: constants.tag().to_string(),
                    is_tag_unicode: false,
                    tag_overridden: false,
                    confirmation_depth: depth,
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
    line: &Line,
    tip_height: u64,
    confirmation_depth: u32,
    live: &BTreeMap<Input, subbit_tx::Channel>,
    amount_text: &impl Fn(u64) -> String,
) -> LineView {
    let items = line.0.clone();
    // Exploits the monotonic structure directly: a binary search for
    // the first non-final item, rather than an independent `is_final`
    // check per item from the caller's side.
    let split = items.partition_point(|item| {
        crate::channels::is_final(tip_height, item.created_at.height, confirmation_depth)
    });
    let finalized = (split > 0).then(|| items[split - 1].clone());
    let current = items.last().cloned();
    // An Ended/Terminated marker repeats the txo it ends, which is spent:
    // never actionable, even if a live set fetched a moment earlier still
    // lists that txo.
    let can = current
        .as_ref()
        .filter(|item| !matches!(item.stage, Stagish::Ended | Stagish::Terminated))
        .and_then(|item| live.get(&input_of(item.txo_ref)))
        .map(consumer_can);
    let actions = can.iter().flatten().map(can_name).collect();
    let (mut label, tone) = describe(current.as_ref(), can.as_deref(), amount_text);
    if crate::channels::timeline::elapsed(&items) {
        label = "Elapsed".into();
    }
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
        state_text: label.clone(),
        cells: StateCells {
            stage: label.clone(),
            ..StateCells::default()
        },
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
    use subbit_index_dto_http::Stagish;
    let Some(item) = current else {
        return ("(no items)".into(), "terminal");
    };
    let live = can.is_some();
    let tone = if live { "pending" } else { "terminal" };
    match item.stage {
        Stagish::Terminated => ("Terminated".into(), "terminal"),
        Stagish::Ended => ("Ended".into(), "terminal"),
        Stagish::Opened { amount, subbed } => (
            format!(
                "Opened -- {} funded, {} subbed",
                amount_text(amount),
                amount_text(subbed)
            ),
            "pending",
        ),
        // What can be done next is the row's actions, not part of the label.
        Stagish::Settled => ("Settled".into(), tone),
        Stagish::Closed { .. } => ("Closed".into(), tone),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    use subbit_core::{Duration, Hash28, Tag, VerifyingKey};
    use subbit_index_dto_http::{Channels, OutputReference, Point, Stagish};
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
        closed.stage = Stagish::Closed {
            amount: 0,
            subbed: 0,
            elapse_at: 0,
        };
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
            "Closed",
            "the next step is an action, not part of the label"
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
    fn an_end_marker_is_never_actionable_even_if_listed_live() {
        // Closed, then ended: the marker repeats the closed txo. A live set
        // fetched a moment earlier may still list that txo.
        let mut closed = item(50);
        closed.stage = Stagish::Closed {
            amount: 5,
            subbed: 0,
            elapse_at: 0,
        };
        let mut ended = closed.clone();
        ended.stage = Stagish::Ended;
        ended.created_at.height = 60;
        let mut live = BTreeMap::new();
        live.insert(
            input_of(closed.txo_ref),
            subbit_tx::Channel::new(
                constants(b"a", 1),
                subbit_tx::Variables::new(
                    5,
                    Stage::Closed {
                        subbed: 0,
                        elapse_at: subbit_core::Instant::from_millis(0),
                    },
                ),
            ),
        );
        let lv = annotate(&Line(vec![closed, ended]), 100, 10, &live, &|n| {
            n.to_string()
        });
        assert!(
            lv.can.is_none() && lv.actions.is_empty(),
            "{:?}",
            lv.actions
        );
        assert_eq!(lv.label, "Elapsed");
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
        let view = annotate(&line, 100, 10, &live, &|n| n.to_string());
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
        let view = annotate(&Line(vec![item(50)]), 100, 10, &live, &|n| format!("{n}!"));
        assert_eq!(view.actions, vec!["Add", "Close"]);
        assert_eq!(view.label, "Opened -- 1! funded, 0! subbed");
        assert_eq!((view.tone, view.finality.as_str()), ("pending", "final"));
    }

    #[test]
    fn tip_not_live_has_no_can() {
        let line = Line(vec![item(50)]);
        let view = annotate(&line, 100, 10, &no_live(), &|n| n.to_string());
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
                    constants_ext: subbit_index_dto_http::ConstantsExt {
                        constants: c1,
                        delegation: None,
                    },
                    lines: vec![],
                },
                Channel {
                    constants_ext: subbit_index_dto_http::ConstantsExt {
                        constants: c2,
                        delegation: None,
                    },
                    lines: vec![],
                },
            ],
            100,
        );

        let view = group(
            out.tip.height,
            &out.channels,
            |_| 10,
            empty_brief,
            |_, n| n.to_string(),
            &no_live(),
        );
        assert_eq!(
            view.channels.len(),
            2,
            "no re-grouping by keytag -- subbit-index-dto-http's own per-Constants organization is kept as-is"
        );
    }

    #[test]
    fn finalized_is_the_frontier_item_not_every_final_one() {
        // tip=100, depth=10 -> final when tip - height >= 10, i.e. height <= 90.
        let line = Line(vec![item(50), item(80), item(95)]);
        let view = annotate(&line, 100, 10, &no_live(), &|n| n.to_string());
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
        let view = annotate(&line, 100, 10, &no_live(), &|n| n.to_string());
        assert_eq!(view.finalized, None);
        assert_eq!(view.current, Some(item(99)));
    }

    #[test]
    fn every_item_final_means_current_and_finalized_coincide() {
        let line = Line(vec![item(10), item(20)]);
        let view = annotate(&line, 100, 10, &no_live(), &|n| n.to_string());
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
                    constants_ext: subbit_index_dto_http::ConstantsExt {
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
                        line_at(
                            90,
                            Stagish::Closed {
                                amount: 0,
                                subbed: 0,
                                elapse_at: 0,
                            },
                            4,
                        ),
                    ],
                },
                // A different, quiet channel: settled long ago.
                Channel {
                    constants_ext: subbit_index_dto_http::ConstantsExt {
                        constants: constants(b"b", 1),
                        delegation: None,
                    },
                    lines: vec![line_at(5, Stagish::Settled, 9)],
                },
            ],
            100,
        );
        let view = group(
            out.tip.height,
            &out.channels,
            |_| 10,
            empty_brief,
            |_, n| n.to_string(),
            &live,
        );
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
                    constants_ext: subbit_index_dto_http::ConstantsExt {
                        constants: constants(b"a", 9),
                        delegation: None,
                    },
                    lines: vec![line_at(10, Stagish::Settled, 1)],
                },
                Channel {
                    constants_ext: subbit_index_dto_http::ConstantsExt {
                        constants: constants(b"a", 8),
                        delegation: None,
                    },
                    lines: vec![line_at(10, Stagish::Settled, 2)],
                },
            ],
            100,
        );
        let rows = group(
            out.tip.height,
            &out.channels,
            |_| 10,
            empty_brief,
            |_, n| n.to_string(),
            &no_live(),
        )
        .rows();
        assert_eq!(rows[0].keytag, rows[1].keytag);
        assert_ne!(
            rows[0].id, rows[1].id,
            "a keytag alone is not a row identity"
        );
    }

    #[test]
    fn page_filters_tallies_and_cuts() {
        let channel = |tag: &[u8], provider: u8, stage: Stagish, height: u64| Channel {
            constants_ext: subbit_index_dto_http::ConstantsExt {
                constants: constants(tag, provider),
                delegation: None,
            },
            lines: vec![line_at(height, stage, provider)],
        };
        let out = output(
            vec![
                channel(b"a", 1, Stagish::Settled, 10),
                channel(
                    b"b",
                    2,
                    Stagish::Closed {
                        amount: 0,
                        subbed: 0,
                        elapse_at: 0,
                    },
                    20,
                ),
                channel(b"c", 3, Stagish::Settled, 30),
            ],
            100,
        );
        // Provider 3 is "known" and "mine".
        let brief = |c: &Constants| Brief {
            mine: c.provider() == &Hash28::from([3u8; 28]),
            iou_key_label: (c.provider() != &Hash28::from([2u8; 28])).then(|| "k".to_string()),
            ..empty_brief(c)
        };
        let view = group(
            100,
            &out.channels,
            |_| 10,
            brief,
            |_, n| n.to_string(),
            &no_live(),
        );

        let p = view.page(&RowsQuery::default());
        assert_eq!((p.shown, p.hidden, p.matching, p.rows.len()), (2, 1, 2, 2));
        assert_eq!(p.tally, vec![("Settled".to_string(), 2)]);

        let p = view.page(&RowsQuery {
            show_unknown: true,
            limit: 1,
            ..RowsQuery::default()
        });
        assert_eq!((p.shown, p.hidden, p.matching, p.rows.len()), (3, 0, 3, 1));
        assert_eq!(p.tally.len(), 2);

        let p = view.page(&RowsQuery {
            show_unknown: true,
            state: "Closed".into(),
            ..RowsQuery::default()
        });
        assert_eq!(p.matching, 1);
        let p = view.page(&RowsQuery {
            mine_only: true,
            ..RowsQuery::default()
        });
        assert_eq!(p.matching, 1);
        assert!(p.mine_unsignable);

        // Sorting reorders before the cut; reverse flips it; finality filters.
        let all = |sort, reverse| {
            view.page(&RowsQuery {
                show_unknown: true,
                sort,
                reverse,
                ..RowsQuery::default()
            })
            .rows
            .into_iter()
            .map(|r| r.state)
            .collect::<Vec<_>>()
        };
        let by_state = all(RowSort::State, false);
        let mut sorted = by_state.clone();
        sorted.sort_by(|a, b| state_name(a).cmp(state_name(b)));
        assert_eq!(by_state, sorted);
        let mut rev = all(RowSort::State, true);
        rev.reverse();
        assert_eq!(
            rev.iter().map(|s| state_name(s)).collect::<Vec<_>>(),
            by_state.iter().map(|s| state_name(s)).collect::<Vec<_>>()
        );
        let p = view.page(&RowsQuery {
            show_unknown: true,
            ..RowsQuery::default()
        });
        let pending = view.page(&RowsQuery {
            show_unknown: true,
            finality: "pending".into(),
            ..RowsQuery::default()
        });
        let fin = view.page(&RowsQuery {
            show_unknown: true,
            finality: "final".into(),
            ..RowsQuery::default()
        });
        assert_eq!(pending.matching, p.pending);
        assert_eq!(pending.matching + fin.matching, p.matching);
        assert!(
            pending
                .rows
                .iter()
                .all(|r| r.pending && r.finality != "final")
        );
    }
}
