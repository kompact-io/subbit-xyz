//! The Channels list as one query: scope, search, grouping and order are all
//! decided here (`docs/design/console.md` "Channel list"); CLI and web only
//! bind. `LineageView::list` is pure; `Ctx::channel_list` supplies the clock
//! and the queue's view.

use std::cmp::{Ordering, Reverse};
use std::collections::BTreeMap;

use cardano_sdk::Hash;
use subbit_core::Hash28;
use subbit_index_dto_http::Stagish;
use subbit_tx::queue::Ref;

use crate::channels::lineage::{ChannelRow, ConstantsLines, LineageView, state_name};
use crate::{Display, Error};

/// mine ⊂ known ⊂ all.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, serde::Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum Scope {
    #[default]
    Mine,
    Known,
    All,
}

/// Each has a natural direction, which `reverse` flips.
#[derive(Debug, Clone, Copy, PartialEq, Eq, serde::Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum Column {
    Consumer,
    Provider,
    Tag,
    State,
    /// Newest activity first.
    Recent,
}

impl Column {
    fn cmp(self, a: &ChannelRow, b: &ChannelRow) -> Ordering {
        match self {
            Column::Consumer => a.consumer.cmp(&b.consumer),
            Column::Provider => a.provider.cmp(&b.provider),
            Column::Tag => a.tag_text.cmp(&b.tag_text),
            Column::State => state_name(&a.state).cmp(state_name(&b.state)),
            Column::Recent => tip(b).cmp(&tip(a)),
        }
    }
}

fn tip(r: &ChannelRow) -> u64 {
    r.lines.first().map_or(0, |l| l.tip_height)
}

/// Every field defaults: `{}` is the default view.
#[derive(Debug, Clone, Default, serde::Deserialize)]
#[serde(default)]
pub struct ChannelQuery {
    pub scope: Scope,
    /// Case-insensitive substring over tag (text and hex), provider (label
    /// and key) and keytag; empty is all.
    pub search: String,
    /// `None`: the default order.
    pub sort: Option<Column>,
    pub reverse: bool,
    /// Done rows are counted always, serialized only when set.
    pub expand_done: bool,
    /// 0: all. Counts rows returned, across groups in order.
    pub limit: usize,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, serde::Serialize)]
#[serde(rename_all = "snake_case")]
pub enum GroupKind {
    NeedsAction,
    InFlight,
    Open,
    Done,
}

impl GroupKind {
    const ORDER: [GroupKind; 4] = [
        GroupKind::NeedsAction,
        GroupKind::InFlight,
        GroupKind::Open,
        GroupKind::Done,
    ];

    /// The heading words, for the CLI and web alike.
    pub fn label(self) -> &'static str {
        match self {
            GroupKind::NeedsAction => "needs action",
            GroupKind::InFlight => "in flight",
            GroupKind::Open => "open",
            GroupKind::Done => "done",
        }
    }
}

#[derive(Debug, Clone, serde::Serialize)]
pub struct ChannelList {
    pub tip_height: u64,
    /// Always all four, in order.
    pub groups: Vec<Group>,
    pub hidden: Hidden,
    /// Some listed row is ours but we hold no key to act on it.
    pub mine_unsignable: bool,
}

#[derive(Debug, Clone, serde::Serialize)]
pub struct Group {
    pub kind: GroupKind,
    pub count: usize,
    pub rows: Vec<ListRow>,
}

/// What hides channels, for an empty (or short) list.
#[derive(Debug, Clone, Default, PartialEq, Eq, serde::Serialize)]
pub struct Hidden {
    /// In scope, excluded by the search.
    pub by_search: usize,
    /// Matching the search, outside the scope, shown by `Scope::Known`; 0 once
    /// the scope is known or all.
    pub in_known: usize,
    /// As `in_known`, for `Scope::All`; 0 once the scope is all.
    pub in_all: usize,
}

#[derive(Debug, Clone, serde::Serialize)]
pub struct ListRow {
    #[serde(flatten)]
    pub row: ChannelRow,
    pub group: GroupKind,
    /// Iff `NeedsAction`.
    pub need: Option<Need>,
    /// Iff `InFlight`.
    pub in_flight: Option<InFlight>,
    /// A Closed channel in `Open` (consumer side, still in its period): when
    /// elapse opens.
    pub elapse_from: Option<String>,
}

#[derive(Debug, Clone, PartialEq, Eq, serde::Serialize)]
pub struct Need {
    /// `"elapse"`, `"end"` or `"settle"`.
    pub action: &'static str,
    /// Settle: the deadline, formatted.
    pub by: Option<String>,
}

#[derive(Debug, Clone, Default, PartialEq, Eq, serde::Serialize)]
pub struct InFlight {
    /// A tx id carrying a step for the channel.
    pub tx: Option<String>,
    /// A step is staged, not yet picked.
    pub queued: bool,
}

/// Everything `LineageView::list` reads besides the view: no clock inside.
pub struct ListCtx<'a> {
    pub now_ms: u64,
    pub tz_offset_min: i32,
    pub provider_mode: bool,
    pub display: &'a Display,
    /// Keytag to what the queue holds for it (`Ctx::channel_list`).
    pub in_flight: &'a BTreeMap<String, InFlight>,
}

/// One channel with the decisions that don't depend on the query.
struct Classified {
    row: ChannelRow,
    mine: bool,
    known: bool,
    group: GroupKind,
    need: Option<Need>,
    in_flight: Option<InFlight>,
    elapse_from: Option<String>,
}

impl Classified {
    fn in_scope(&self, scope: Scope) -> bool {
        match scope {
            Scope::Mine => self.mine,
            Scope::Known => self.known,
            Scope::All => true,
        }
    }
}

fn matches(c: &ConstantsLines, r: &ChannelRow, needle: &str) -> bool {
    // The text form of the tag whichever way it is displayed.
    let text = crate::tag_text(c.constants.tag(), true);
    needle.is_empty()
        || [
            &r.tag_text,
            &text,
            &r.tag,
            &r.provider,
            &r.provider_key,
            &r.keytag,
        ]
        .into_iter()
        .chain(c.brief.provider_matches.iter().map(|m| &m.label))
        .any(|s| s.to_lowercase().contains(needle))
}

impl LineageView {
    pub fn list(&self, q: &ChannelQuery, cx: &ListCtx) -> ChannelList {
        let needle = q.search.to_lowercase();
        let mut hidden = Hidden::default();
        let mut shown: Vec<Classified> = Vec::new();
        for c in &self.channels {
            let row = c.row();
            let found = matches(c, &row, &needle);
            let k = classify(c, row, cx);
            if k.in_scope(q.scope) {
                if found {
                    shown.push(k);
                } else {
                    hidden.by_search += 1;
                }
            } else if found {
                hidden.in_all += 1;
                hidden.in_known += (q.scope == Scope::Mine && k.known) as usize;
            }
        }
        // Default order: most recent activity; stable, so ties keep the view's.
        shown.sort_by_key(|k| Reverse(tip(&k.row)));
        let mine_unsignable = shown.iter().any(|k| k.row.mine && !k.row.can_sign);
        let mut groups: Vec<Group> = GroupKind::ORDER
            .map(|kind| Group {
                kind,
                count: 0,
                rows: Vec::new(),
            })
            .into();
        for k in shown {
            let g = &mut groups[k.group as usize];
            g.count += 1;
            if k.group != GroupKind::Done || q.expand_done {
                g.rows.push(ListRow {
                    row: k.row,
                    group: k.group,
                    need: k.need,
                    in_flight: k.in_flight,
                    elapse_from: k.elapse_from,
                });
            }
        }
        let mut left = if q.limit == 0 { usize::MAX } else { q.limit };
        for g in &mut groups {
            if let Some(col) = q.sort {
                // Stable: ties keep the default order, whichever way round.
                g.rows.sort_by(|a, b| {
                    let o = col.cmp(&a.row, &b.row);
                    if q.reverse { o.reverse() } else { o }
                });
            } else if q.reverse {
                g.rows.reverse();
            }
            g.rows.truncate(left);
            left -= g.rows.len();
        }
        ChannelList {
            tip_height: self.tip_height,
            groups,
            hidden,
            mine_unsignable,
        }
    }
}

/// Group, first match wins: in flight, needs action, done, open. The stage is
/// the headline line's current item; `Ended`/`Terminated` markers only say the
/// line is over (never an action).
fn classify(c: &ConstantsLines, row: ChannelRow, cx: &ListCtx) -> Classified {
    let provider_mine = cx.provider_mode && c.brief.provider_mine;
    let mine = c.brief.mine || provider_mine;
    let known = c.brief.known() || mine;
    let stage = c
        .ordered_lines()
        .first()
        .and_then(|l| l.current.as_ref())
        .map(|i| &i.stage);
    let ended = matches!(
        stage,
        None | Some(Stagish::Ended) | Some(Stagish::Terminated)
    );
    let when = |ms| crate::fmt::when(ms, cx.now_ms, cx.display.time, cx.tz_offset_min);
    let consumer_side = c.brief.mine && c.brief.can_sign;
    let mut need = None;
    let mut elapse_from = None;
    match stage {
        Some(Stagish::Closed { elapse_at, .. }) => {
            if consumer_side && *elapse_at <= cx.now_ms {
                need = Some(Need {
                    action: "elapse",
                    by: None,
                });
            } else if provider_mine && cx.now_ms < *elapse_at {
                need = Some(Need {
                    action: "settle",
                    by: Some(when(*elapse_at)),
                });
            }
            if c.brief.mine && cx.now_ms < *elapse_at {
                elapse_from = Some(when(*elapse_at));
            }
        }
        Some(Stagish::Settled) if consumer_side => {
            need = Some(Need {
                action: "end",
                by: None,
            });
        }
        _ => {}
    }
    let in_flight = cx.in_flight.get(&c.keytag).cloned();
    let group = if in_flight.is_some() {
        GroupKind::InFlight
    } else if need.is_some() {
        GroupKind::NeedsAction
    } else if ended {
        GroupKind::Done
    } else {
        GroupKind::Open
    };
    // Each is meaningful in its own group only.
    Classified {
        row,
        mine,
        known,
        group,
        need: need.filter(|_| group == GroupKind::NeedsAction),
        in_flight,
        elapse_from: elapse_from.filter(|_| group == GroupKind::Open),
    }
}

impl crate::Ctx {
    /// The list for the current lineage, at the wall clock.
    pub fn channel_list(
        &self,
        query: &ChannelQuery,
        default_confirmation_depth: u32,
        active_signer: Option<Hash28>,
        tz_offset_min: i32,
    ) -> Result<ChannelList, Error> {
        let view = self.lineage(default_confirmation_depth, active_signer)?;
        let in_flight = self.in_flight_by_keytag();
        let cx = ListCtx {
            now_ms: crate::time::now().as_millis() as u64,
            tz_offset_min,
            provider_mode: self.config().provider_mode,
            display: &self.config().display,
            in_flight: &in_flight,
        };
        Ok(view.list(query, &cx))
    }

    /// Staged wants and the batches in flight, by channel keytag. Opens have
    /// no channel yet; a `ByInput` the queue no longer tracks has no keytag.
    pub(crate) fn in_flight_by_keytag(&self) -> BTreeMap<String, InFlight> {
        let queue = self.lifecycle().queue();
        let keytag = |r: &Ref| match r {
            Ref::ById(k) => Some(k.clone()),
            Ref::ByInput(i) => queue.channels().get(i).map(|c| c.constants().keytag()),
        };
        let mut out: BTreeMap<String, InFlight> = BTreeMap::new();
        for r in queue.wants().keys() {
            if let Some(k) = keytag(r) {
                out.entry(k).or_default().queued = true;
            }
        }
        for id in queue.in_flight_ids() {
            let Some(batch) = queue.in_flight_batch(&id) else {
                continue;
            };
            for k in batch.wants().keys().filter_map(keytag) {
                out.entry(k).or_default().tx = Some(Hash::<32>::to_string(&id));
            }
        }
        out
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::channels::brief::{Brief, ProviderMatch};
    use crate::channels::lineage::{LineView, StateCells};
    use subbit_core::{Asset, Duration, Tag, VerifyingKey};
    use subbit_index_dto_http::{Item, OutputReference, Point};
    use subbit_l1_dto::Constants;

    const NOW: u64 = 1_000_000;

    fn brief(mine: bool, can_sign: bool, provider_mine: bool) -> Brief {
        Brief {
            consumer_label: mine.then(|| "me".to_string()),
            iou_key_label: None,
            mine,
            can_sign,
            provider_mine,
            provider_matches: Vec::new(),
        }
    }

    fn channel(tag: &str, stage: Stagish, height: u64, brief: Brief) -> ConstantsLines {
        let constants = Constants::new(
            Tag::from(tag.as_bytes().to_vec()),
            Asset::Lovelace,
            VerifyingKey::from([1u8; 32]),
            Hash28::from([2u8; 28]),
            Hash28::from([3u8; 28]),
            Duration::from_secs(900),
        );
        let item = Item {
            created_at: Point {
                slot: height,
                hash: subbit_core::Hash32::from([0u8; 32]),
                height,
            },
            txo_ref: OutputReference {
                tx_hash: subbit_core::Hash32::from([0u8; 32]),
                index: 0,
            },
            stage,
        };
        ConstantsLines {
            keytag: constants.keytag(),
            tag_text: tag.to_string(),
            is_tag_unicode: true,
            tag_overridden: false,
            delegation: None,
            confirmation_depth: 3,
            constants,
            brief,
            lines: vec![LineView {
                current: Some(item.clone()),
                finalized: None,
                items: vec![item],
                can: None,
                label: "x".into(),
                state_text: "x".into(),
                cells: StateCells::default(),
                actions: Vec::new(),
                tone: "pending",
                finality: "final".into(),
            }],
        }
    }

    fn opened() -> Stagish {
        Stagish::Opened {
            amount: 1,
            subbed: 0,
        }
    }

    fn closed(elapse_at: u64) -> Stagish {
        Stagish::Closed {
            amount: 1,
            subbed: 0,
            elapse_at,
        }
    }

    fn view(channels: Vec<ConstantsLines>) -> LineageView {
        LineageView {
            tip_height: 100,
            channels,
        }
    }

    struct Fx {
        display: Display,
        in_flight: BTreeMap<String, InFlight>,
        provider_mode: bool,
        now_ms: u64,
    }

    impl Fx {
        fn new() -> Self {
            Self {
                display: Display::default(),
                in_flight: BTreeMap::new(),
                provider_mode: false,
                now_ms: NOW,
            }
        }

        fn list(&self, v: &LineageView, q: &ChannelQuery) -> ChannelList {
            v.list(
                q,
                &ListCtx {
                    now_ms: self.now_ms,
                    tz_offset_min: 0,
                    provider_mode: self.provider_mode,
                    display: &self.display,
                    in_flight: &self.in_flight,
                },
            )
        }
    }

    fn tags(l: &ChannelList, kind: GroupKind) -> Vec<String> {
        l.groups[kind as usize]
            .rows
            .iter()
            .map(|r| r.row.tag_text.clone())
            .collect()
    }

    fn counts(l: &ChannelList) -> Vec<usize> {
        l.groups.iter().map(|g| g.count).collect()
    }

    #[test]
    fn default_scope_hides_unknown_and_known_not_mine() {
        let mut known = brief(false, false, false);
        known.provider_matches.push(ProviderMatch {
            label: "acme".into(),
            base_url: "u".into(),
            has_terms: true,
            divergences: vec![],
        });
        let v = view(vec![
            channel("mine", opened(), 10, brief(true, true, false)),
            channel("known", opened(), 20, known),
            channel("other", opened(), 30, brief(false, false, false)),
        ]);
        let fx = Fx::new();
        let l = fx.list(&v, &ChannelQuery::default());
        assert_eq!(tags(&l, GroupKind::Open), ["mine"]);
        assert_eq!(l.hidden.in_known, 1);
        assert_eq!(l.hidden.in_all, 2);
        assert_eq!(l.hidden.by_search, 0);

        let l = fx.list(
            &v,
            &ChannelQuery {
                scope: Scope::Known,
                ..Default::default()
            },
        );
        // Most recent first.
        assert_eq!(tags(&l, GroupKind::Open), ["known", "mine"]);
        assert_eq!((l.hidden.in_known, l.hidden.in_all), (0, 1));

        let l = fx.list(
            &v,
            &ChannelQuery {
                scope: Scope::All,
                ..Default::default()
            },
        );
        assert_eq!(l.groups[2].count, 3);
        assert_eq!(l.hidden, Hidden::default());
    }

    #[test]
    fn elapse_is_due_only_after_the_close_period() {
        let v = view(vec![channel(
            "c",
            closed(NOW + 60_000),
            10,
            brief(true, true, false),
        )]);
        let mut fx = Fx::new();
        let l = fx.list(&v, &ChannelQuery::default());
        assert_eq!(counts(&l), [0, 0, 1, 0]);
        let r = &l.groups[2].rows[0];
        assert!(r.need.is_none());
        assert_eq!(
            r.elapse_from.as_deref(),
            Some(crate::fmt::when(NOW + 60_000, NOW, fx.display.time, 0).as_str())
        );

        fx.now_ms = NOW + 60_000;
        let l = fx.list(&v, &ChannelQuery::default());
        assert_eq!(counts(&l), [1, 0, 0, 0]);
        let r = &l.groups[0].rows[0];
        assert_eq!(
            r.need,
            Some(Need {
                action: "elapse",
                by: None
            })
        );
        assert!(r.elapse_from.is_none());
    }

    #[test]
    fn settled_needs_end() {
        let v = view(vec![channel(
            "c",
            Stagish::Settled,
            10,
            brief(true, true, false),
        )]);
        let l = Fx::new().list(&v, &ChannelQuery::default());
        assert_eq!(l.groups[0].rows[0].need.as_ref().unwrap().action, "end");
    }

    #[test]
    fn consumer_mine_without_a_key_needs_nothing() {
        let v = view(vec![
            channel("a", Stagish::Settled, 10, brief(true, false, false)),
            channel("b", closed(0), 20, brief(true, false, false)),
        ]);
        let l = Fx::new().list(&v, &ChannelQuery::default());
        assert_eq!(counts(&l), [0, 0, 2, 0]);
        assert!(l.mine_unsignable);
    }

    #[test]
    fn provider_settle_needs_provider_mode() {
        let v = view(vec![channel(
            "c",
            closed(NOW + 60_000),
            10,
            brief(false, false, true),
        )]);
        let mut fx = Fx::new();
        let l = fx.list(&v, &ChannelQuery::default());
        assert_eq!(counts(&l), [0; 4], "not mine without provider mode");
        assert_eq!(l.hidden.in_all, 1);

        fx.provider_mode = true;
        let l = fx.list(&v, &ChannelQuery::default());
        let need = l.groups[0].rows[0].need.clone().unwrap();
        assert_eq!(need.action, "settle");
        assert_eq!(
            need.by.as_deref(),
            Some(crate::fmt::when(NOW + 60_000, NOW, fx.display.time, 0).as_str())
        );
        // Once the period is over it is the consumer's to elapse: open for us.
        fx.now_ms = NOW + 60_000;
        let l = fx.list(&v, &ChannelQuery::default());
        assert_eq!(counts(&l), [0, 0, 1, 0]);
        assert!(l.groups[2].rows[0].elapse_from.is_none());
    }

    #[test]
    fn in_flight_beats_needs_action() {
        let c = channel("c", Stagish::Settled, 10, brief(true, true, false));
        let mut fx = Fx::new();
        fx.in_flight.insert(
            c.keytag.clone(),
            InFlight {
                tx: None,
                queued: true,
            },
        );
        let l = fx.list(&view(vec![c]), &ChannelQuery::default());
        assert_eq!(counts(&l), [0, 1, 0, 0]);
        let r = &l.groups[1].rows[0];
        assert!(r.in_flight.as_ref().unwrap().queued);
        assert!(r.need.is_none());
    }

    #[test]
    fn ended_is_done_counted_and_collapsed() {
        let v = view(vec![
            channel("live", opened(), 10, brief(true, true, false)),
            channel("gone", Stagish::Ended, 20, brief(true, true, false)),
            channel("dead", Stagish::Terminated, 30, brief(true, true, false)),
        ]);
        let fx = Fx::new();
        let l = fx.list(&v, &ChannelQuery::default());
        assert_eq!(counts(&l), [0, 0, 1, 2]);
        assert!(l.groups[3].rows.is_empty());
        let l = fx.list(
            &v,
            &ChannelQuery {
                expand_done: true,
                ..Default::default()
            },
        );
        assert_eq!(tags(&l, GroupKind::Done), ["dead", "gone"]);
    }

    #[test]
    fn search_narrows_and_counts_what_it_hid() {
        let v = view(vec![
            channel("Alpha", opened(), 10, brief(true, true, false)),
            channel("beta", opened(), 20, brief(true, true, false)),
            channel("alps", opened(), 30, brief(false, false, false)),
        ]);
        let l = Fx::new().list(
            &v,
            &ChannelQuery {
                search: "ALP".into(),
                ..Default::default()
            },
        );
        assert_eq!(tags(&l, GroupKind::Open), ["Alpha"]);
        assert_eq!(l.hidden.by_search, 1);
        assert_eq!((l.hidden.in_known, l.hidden.in_all), (0, 1));
    }

    #[test]
    fn search_finds_a_tag_by_its_text_even_when_shown_as_hex() {
        let mut c = channel("Alpha", opened(), 10, brief(true, true, false));
        c.tag_text = c.constants.tag().to_string(); // hex display
        let l = Fx::new().list(
            &view(vec![c]),
            &ChannelQuery {
                search: "alph".into(),
                ..Default::default()
            },
        );
        assert_eq!(l.groups[2].count, 1);
    }

    #[test]
    fn sort_orders_within_groups_never_across_them() {
        let v = view(vec![
            channel("b", opened(), 10, brief(true, true, false)),
            channel("a", opened(), 20, brief(true, true, false)),
            channel("z", Stagish::Settled, 30, brief(true, true, false)),
            channel("y", Stagish::Settled, 5, brief(true, true, false)),
        ]);
        let fx = Fx::new();
        let q = |reverse| ChannelQuery {
            sort: Some(Column::Tag),
            reverse,
            ..Default::default()
        };
        let l = fx.list(&v, &q(false));
        assert_eq!(tags(&l, GroupKind::NeedsAction), ["y", "z"]);
        assert_eq!(tags(&l, GroupKind::Open), ["a", "b"]);
        let l = fx.list(&v, &q(true));
        assert_eq!(tags(&l, GroupKind::NeedsAction), ["z", "y"]);
        assert_eq!(tags(&l, GroupKind::Open), ["b", "a"]);
        assert_eq!(
            l.groups.iter().map(|g| g.kind).collect::<Vec<_>>(),
            GroupKind::ORDER
        );
        let l = fx.list(
            &v,
            &ChannelQuery {
                limit: 3,
                ..Default::default()
            },
        );
        assert_eq!(tags(&l, GroupKind::NeedsAction), ["z", "y"]);
        assert_eq!(tags(&l, GroupKind::Open), ["a"]);
        assert_eq!(l.groups[2].count, 2);
    }
}
