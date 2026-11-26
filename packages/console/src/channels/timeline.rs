//! A channel's history as a process: the steps that moved it from stage to
//! stage, newest first, each saying only what changed (`+ 12.3222`,
//! `- 0.003`) and when. Hashes, heights and slots are kept per step for a
//! view to show on demand; they are not the point.
//!
//! The steps are deduced from consecutive txos of a line: the index only
//! records what each txo *is* (its stage and amounts), so `Add` is "more
//! funds, same subbed", `Sub` is "more subbed", `Close` is "now Closed", and
//! so on. A line whose oldest txo we have is not an `Opened` one was first
//! seen mid-way: what came before is unknown.

use subbit_index_dto_http::{Item, Stagish};

use crate::channels::lineage::{ConstantsLines, LineView, LineageView};

/// What a step was, with the symbol a view shows for it.
#[derive(Debug, Clone, Copy, PartialEq, Eq, serde::Serialize)]
#[serde(rename_all = "snake_case")]
pub enum Step {
    Open,
    Add,
    Sub,
    Close,
    Settle,
    Elapse,
    End,
    Terminate,
    /// The oldest txo we have is not an `Open`: first seen here.
    Seen,
    /// Something else changed between two txos (e.g. funds and subbed at once).
    Change,
}

impl Step {
    pub fn symbol(self) -> &'static str {
        match self {
            Step::Open => "●",
            Step::Add => "+",
            Step::Sub => "−",
            Step::Close => "○",
            Step::Settle => "⊘",
            Step::Elapse => "↩",
            Step::End => "×",
            Step::Terminate => "†",
            Step::Seen => "…",
            Step::Change => "~",
        }
    }

    /// The steps a line is mostly made of, shown prominently and folded when
    /// they repeat; the rest are milestones.
    pub fn is_flow(self) -> bool {
        matches!(self, Step::Add | Step::Sub)
    }
}

/// How a timeline is rendered: number and time formatting from the display
/// settings (`config::Display`), and the chain's clock.
pub struct Render<'a> {
    /// An amount of the channel's asset, no symbol (`fmt::number`).
    pub number: &'a dyn Fn(&subbit_core::Asset, u64) -> String,
    /// A change between two amounts (`fmt::delta`).
    pub delta: &'a dyn Fn(&subbit_core::Asset, u64, u64) -> String,
    /// A moment (unix ms) per the time style (`fmt::when`).
    pub when: &'a dyn Fn(u64) -> String,
    /// A moment (unix ms) as an absolute date and time (`fmt::datetime`).
    pub datetime: &'a dyn Fn(u64) -> String,
    /// A slot's start, unix ms.
    pub slot_ms: &'a dyn Fn(u64) -> u64,
    /// The explorer page of a transaction (hex), if one is chosen.
    pub tx_url: &'a dyn Fn(&str) -> Option<String>,
    /// Fold runs of the same flow step into one entry.
    pub group_repeats: bool,
}

/// One step of a line.
#[derive(Debug, Clone, serde::Serialize)]
pub struct StepView {
    pub step: Step,
    pub symbol: &'static str,
    /// Set when this step moved the line to another stage (`"Closed"`, ...):
    /// a view draws a stage boundary here.
    pub stage: Option<&'static str>,
    /// `+ 12.3222` / `- 0.003`, when funds moved.
    pub delta: Option<String>,
    /// Funds and subbed after the step, where the txo says (`Opened`/`Closed`).
    pub amount: Option<String>,
    pub subbed: Option<String>,
    /// When, per the time style, and always absolute.
    /// `None` when the txo's place on chain is unknown (Floe could not
    /// place it: height and slot 0); a view says "unknown".
    pub time: Option<String>,
    pub time_abs: Option<String>,
    /// `k/n` confirmations while not yet final; absent once final.
    pub pending: Option<String>,
    /// A `Close` that is the line's latest step: when the consumer may
    /// `Elapse` (per the time style).
    pub elapse: Option<String>,
    // -- the details, on demand --
    pub txo: String,
    /// The txo's transaction in the chosen explorer.
    pub tx_url: Option<String>,
    pub height: Option<u64>,
    pub slot: Option<u64>,
    pub block: Option<String>,
    /// Funds before and after, base units, for folding runs.
    #[serde(skip)]
    funds: Option<(u64, u64)>,
}

/// A step, or a run of the same flow step folded together.
#[derive(Debug, Clone, serde::Serialize)]
#[serde(tag = "kind", rename_all = "snake_case")]
pub enum Entry {
    Step(Box<StepView>),
    Run {
        step: Step,
        symbol: &'static str,
        count: usize,
        /// The run's net change, first to last.
        delta: Option<String>,
        /// When the newest step of the run happened.
        time: Option<String>,
        /// Some step of the run is not final yet: the newest's `k/n`.
        pending: Option<String>,
        /// The steps, newest first.
        steps: Vec<StepView>,
    },
}

/// One line: a life of the channel from `Open` to its end.
#[derive(Debug, Clone, serde::Serialize)]
pub struct Timeline {
    /// 1 for the oldest line we have.
    pub number: usize,
    /// The stage the line is in now.
    pub stage: &'static str,
    /// The line's `Open` is among what we have (else earlier history is unknown).
    pub open_seen: bool,
    /// Newest first.
    pub entries: Vec<Entry>,
}

/// A channel for a details view: who, what, and every line's timeline.
#[derive(Debug, Clone, serde::Serialize)]
pub struct ChannelDetail {
    /// `ChannelRow::id`.
    pub id: String,
    /// Label where known, else the key; `*_key` always the key.
    pub consumer: String,
    pub consumer_key: String,
    pub provider: String,
    pub provider_key: String,
    pub iou_key: String,
    pub iou_key_raw: String,
    /// The tag as text, best effort (`tag::display`), and exactly, in hex.
    pub tag_utf8: String,
    pub tag_hex: String,
    /// The asset as a person reads it.
    pub asset_text: String,
    /// Exact, every unit (`fmt::duration_exact`).
    pub close_period: String,
    /// The stake key the channel delegates to, if any.
    pub delegation: Option<String>,
    /// What can be staged on the current line now (`Can` names).
    pub can: Vec<&'static str>,
    pub mine: bool,
    pub can_sign: bool,
    pub confirmation_depth: u32,
    /// Newest line first.
    pub lines: Vec<Timeline>,
}

/// The stage as a timeline symbol: the symbol of the step that enters it.
pub(crate) fn stage_symbol(s: &Stagish) -> &'static str {
    match s {
        Stagish::Opened { .. } => Step::Open.symbol(),
        Stagish::Closed { .. } => Step::Close.symbol(),
        Stagish::Settled => Step::Settle.symbol(),
        Stagish::Ended => Step::End.symbol(),
        Stagish::Terminated => Step::Terminate.symbol(),
    }
}

/// A line that ended from `Closed`: the consumer elapsed (took the funds
/// back unsettled) rather than ending a settled channel.
pub(crate) fn elapsed(items: &[Item]) -> bool {
    matches!(
        items,
        [
            ..,
            Item {
                stage: Stagish::Closed { .. },
                ..
            },
            Item {
                stage: Stagish::Ended,
                ..
            }
        ]
    )
}

/// The stage a line is in (name, symbol), telling an elapsed end from a
/// settled one.
pub(crate) fn line_stage(items: &[Item]) -> (&'static str, &'static str) {
    match items.last() {
        None => ("(empty)", ""),
        Some(_) if elapsed(items) => ("Elapsed", Step::Elapse.symbol()),
        Some(i) => (stage_name(&i.stage), stage_symbol(&i.stage)),
    }
}

pub(crate) fn stage_name(s: &Stagish) -> &'static str {
    match s {
        Stagish::Opened { .. } => "Opened",
        Stagish::Closed { .. } => "Closed",
        Stagish::Settled => "Settled",
        Stagish::Ended => "Ended",
        Stagish::Terminated => "Terminated",
    }
}

/// Funds and subbed, where the txo says.
pub(crate) fn amounts(s: &Stagish) -> Option<(u64, u64)> {
    match *s {
        Stagish::Opened { amount, subbed } | Stagish::Closed { amount, subbed, .. } => {
            Some((amount, subbed))
        }
        _ => None,
    }
}

/// The step that made `item`, given the txo before it in the line.
fn step_of(prev: Option<&Item>, item: &Item) -> Step {
    let Some(prev) = prev else {
        // An open has nothing subbed yet; anything else was first seen later.
        return match item.stage {
            Stagish::Opened { subbed: 0, .. } => Step::Open,
            _ => Step::Seen,
        };
    };
    match (&prev.stage, &item.stage) {
        (
            Stagish::Opened {
                amount: a0,
                subbed: s0,
            },
            Stagish::Opened {
                amount: a1,
                subbed: s1,
            },
        ) => {
            if s1 > s0 && a1 <= a0 {
                Step::Sub
            } else if a1 > a0 && s1 == s0 {
                Step::Add
            } else {
                Step::Change
            }
        }
        (_, Stagish::Closed { .. }) => Step::Close,
        (_, Stagish::Settled) => Step::Settle,
        (Stagish::Closed { .. }, Stagish::Ended) => Step::Elapse,
        (_, Stagish::Ended) => Step::End,
        (_, Stagish::Terminated) => Step::Terminate,
        _ => Step::Change,
    }
}

impl LineView {
    fn timeline(
        &self,
        number: usize,
        cl: &ConstantsLines,
        tip_height: u64,
        r: &Render,
    ) -> Timeline {
        let asset = cl.constants.asset();
        let depth = cl.confirmation_depth;
        let mut steps: Vec<StepView> = Vec::with_capacity(self.items.len());
        let mut prev: Option<&Item> = None;
        for item in &self.items {
            let step = step_of(prev, item);
            let now = amounts(&item.stage);
            let before = prev.and_then(|p| amounts(&p.stage));
            let delta = match (step, before, now) {
                (Step::Open, _, Some((a, _))) => Some((r.delta)(asset, 0, a)),
                (_, Some((a0, _)), Some((a1, _))) if a0 != a1 => Some((r.delta)(asset, a0, a1)),
                _ => None,
            };
            let stage_changed =
                prev.is_none_or(|p| stage_name(&p.stage) != stage_name(&item.stage));
            let stage_label = if step == Step::Elapse {
                "Elapsed"
            } else {
                stage_name(&item.stage)
            };
            let h = item.created_at.height;
            let ms = (r.slot_ms)(item.created_at.slot);
            // Floe could not place it (pruned history): height and slot 0.
            let placed = !(item.created_at.height == 0 && item.created_at.slot == 0);
            steps.push(StepView {
                step,
                symbol: step.symbol(),
                stage: stage_changed.then_some(stage_label),
                delta,
                amount: now.map(|(a, _)| (r.number)(asset, a)),
                subbed: now.map(|(_, s)| (r.number)(asset, s)),
                time: placed.then(|| (r.when)(ms)),
                time_abs: placed.then(|| (r.datetime)(ms)),
                pending: (!crate::channels::is_final(tip_height, h, depth)).then(|| {
                    format!(
                        "{}/{depth}",
                        tip_height.saturating_sub(h).min(u64::from(depth))
                    )
                }),
                elapse: match item.stage {
                    Stagish::Closed { elapse_at, .. } => Some((r.when)(elapse_at)),
                    _ => None,
                },
                txo: format!("{}#{}", item.txo_ref.tx_hash, item.txo_ref.index),
                tx_url: (r.tx_url)(&item.txo_ref.tx_hash.to_string()),
                height: placed.then_some(h),
                slot: placed.then_some(item.created_at.slot),
                block: placed.then(|| item.created_at.hash.to_string()),
                funds: match (before, now) {
                    (Some((a0, _)), Some((a1, _))) => Some((a0, a1)),
                    (None, Some((a1, _))) if step == Step::Open => Some((0, a1)),
                    _ => None,
                },
            });
            prev = Some(item);
        }
        let open_seen = steps.first().is_some_and(|s| s.step == Step::Open);
        // When the consumer may elapse only matters while the close is the
        // latest step: once settled or ended, it is moot.
        let latest = steps.len().saturating_sub(1);
        for s in &mut steps[..latest] {
            s.elapse = None;
        }
        steps.reverse();
        Timeline {
            number,
            stage: line_stage(&self.items).0,
            open_seen,
            entries: fold(steps, asset, r),
        }
    }
}

/// Folds runs (2 or more) of the same flow step, newest first, into `Run`s.
fn fold(steps: Vec<StepView>, asset: &subbit_core::Asset, r: &Render) -> Vec<Entry> {
    if !r.group_repeats {
        return steps
            .into_iter()
            .map(|s| Entry::Step(Box::new(s)))
            .collect();
    }
    let mut out = Vec::new();
    let mut run: Vec<StepView> = Vec::new();
    let flush = |run: &mut Vec<StepView>, out: &mut Vec<Entry>| match run.len() {
        0 => {}
        1 => out.push(Entry::Step(Box::new(run.pop().expect("one")))),
        n => {
            let steps = std::mem::take(run);
            // Newest first: the run's net change is from just before its
            // oldest step to after its newest.
            let delta = match (steps.last().and_then(|s| s.funds), steps[0].funds) {
                (Some((from, _)), Some((_, to))) if from != to => Some((r.delta)(asset, from, to)),
                _ => None,
            };
            out.push(Entry::Run {
                step: steps[0].step,
                symbol: steps[0].symbol,
                count: n,
                delta,
                time: steps[0].time.clone(),
                pending: steps.iter().find_map(|s| s.pending.clone()),
                steps,
            });
        }
    };
    for s in steps {
        if !(s.step.is_flow()
            && run
                .last()
                .is_none_or(|l| l.step == s.step && l.stage.is_none()))
        {
            flush(&mut run, &mut out);
        }
        if s.step.is_flow() {
            run.push(s);
        } else {
            out.push(Entry::Step(Box::new(s)));
        }
    }
    flush(&mut run, &mut out);
    out
}

impl LineageView {
    /// The channel whose row id is `id`, as timelines (`Render` says how to
    /// write numbers and times).
    pub fn timeline_detail(&self, id: &str, r: &Render) -> Option<ChannelDetail> {
        let cl = self.channels.iter().find(|c| c.id() == id)?;
        let c = &cl.constants;
        let ordered = cl.ordered_lines();
        let n = ordered.len();
        let lines = ordered
            .iter()
            .enumerate()
            .map(|(i, l)| l.timeline(n - i, cl, self.tip_height, r))
            .collect();
        let b = &cl.brief;
        Some(ChannelDetail {
            id: cl.id(),
            consumer: b
                .consumer_label
                .clone()
                .unwrap_or_else(|| c.consumer().to_string()),
            consumer_key: c.consumer().to_string(),
            provider: b
                .provider_matches
                .first()
                .map(|m| m.label.clone())
                .unwrap_or_else(|| c.provider().to_string()),
            provider_key: c.provider().to_string(),
            iou_key: b
                .iou_key_label
                .clone()
                .unwrap_or_else(|| c.iou_key().to_string()),
            iou_key_raw: c.iou_key().to_string(),
            tag_utf8: crate::tag_text(c.tag(), true),
            tag_hex: c.tag().to_string(),
            asset_text: String::new(),
            close_period: crate::fmt::duration_exact(c.close_period().as_millis() as u64),
            delegation: cl.delegation.map(|h| h.to_string()),
            can: ordered
                .first()
                .map(|l| l.actions.clone())
                .unwrap_or_default(),
            mine: b.mine,
            can_sign: b.can_sign,
            confirmation_depth: cl.confirmation_depth,
            lines,
        })
    }
}

#[cfg(test)]
mod tests {
    use std::collections::BTreeMap;

    use subbit_core::{Duration, Hash28, Hash32, Tag, VerifyingKey};
    use subbit_index_dto_http::{Channel, ConstantsExt, Line, OutputReference, Point};
    use subbit_l1_dto::{Asset, Constants};

    use super::*;
    use crate::channels::brief::Brief;
    use crate::channels::lineage::group;

    fn txo(height: u64, stage: Stagish, b: u8) -> Item {
        Item {
            created_at: Point {
                slot: height,
                hash: Hash32::from([0u8; 32]),
                height,
            },
            txo_ref: OutputReference {
                tx_hash: Hash32::from([b; 32]),
                index: 0,
            },
            stage,
        }
    }
    fn opened(amount: u64, subbed: u64) -> Stagish {
        Stagish::Opened { amount, subbed }
    }

    fn render(group_repeats: bool) -> Render<'static> {
        Render {
            number: &|_, n| n.to_string(),
            delta: &|_, a, b| {
                if b >= a {
                    format!("+ {}", b - a)
                } else {
                    format!("- {}", a - b)
                }
            },
            when: &|ms| format!("t{ms}"),
            datetime: &|ms| format!("d{ms}"),
            slot_ms: &|slot| slot * 1000,
            tx_url: &|tx| Some(format!("x/{tx}")),
            group_repeats,
        }
    }

    fn detail(lines: Vec<Line>, tip: u64, group_repeats: bool) -> ChannelDetail {
        let constants = Constants::new(
            Tag::from(b"my tag".to_vec()),
            Asset::Lovelace,
            VerifyingKey::from([1u8; 32]),
            Hash28::from([2u8; 28]),
            Hash28::from([3u8; 28]),
            Duration::from_secs(900),
        );
        let channels = vec![Channel {
            constants_ext: ConstantsExt {
                constants,
                delegation: None,
            },
            lines,
        }];
        let brief = |_: &Constants| Brief {
            consumer_label: Some("alice".into()),
            iou_key_label: None,
            mine: true,
            can_sign: false,
            provider_matches: Vec::new(),
        };
        let view = group(
            tip,
            &channels,
            |_| 10,
            brief,
            |_, n| n.to_string(),
            &BTreeMap::new(),
        );
        let id = view.rows()[0].id.clone();
        view.timeline_detail(&id, &render(group_repeats)).unwrap()
    }

    fn steps(e: &[Entry]) -> Vec<Step> {
        e.iter()
            .map(|e| match e {
                Entry::Step(s) => s.step,
                Entry::Run { step, .. } => *step,
            })
            .collect()
    }

    #[test]
    fn steps_are_deduced_with_deltas_newest_first() {
        let line = Line(vec![
            txo(10, opened(5, 0), 1),
            txo(20, opened(17, 0), 2), // add 12
            txo(30, opened(14, 3), 3), // sub 3
            txo(
                40,
                Stagish::Closed {
                    amount: 14,
                    subbed: 3,
                    elapse_at: 99_000,
                },
                4,
            ),
            txo(50, Stagish::Settled, 5),
            txo(60, Stagish::Ended, 5),
        ]);
        let d = detail(vec![line], 100, false);
        assert_eq!(
            (d.consumer.as_str(), d.tag_utf8.as_str()),
            ("alice", "my tag")
        );
        let t = &d.lines[0];
        assert!(t.open_seen);
        assert_eq!(t.stage, "Ended");
        assert_eq!(
            steps(&t.entries),
            vec![
                Step::End,
                Step::Settle,
                Step::Close,
                Step::Sub,
                Step::Add,
                Step::Open
            ]
        );
        let s = |i: usize| match &t.entries[i] {
            Entry::Step(s) => s.clone(),
            _ => unreachable!(),
        };
        assert_eq!(s(4).delta.as_deref(), Some("+ 12"));
        assert_eq!(s(3).delta.as_deref(), Some("- 3"));
        assert_eq!(
            (s(3).amount.as_deref(), s(3).subbed.as_deref()),
            (Some("14"), Some("3"))
        );
        assert_eq!(
            s(5).delta.as_deref(),
            Some("+ 5"),
            "the open brings the deposit"
        );
        assert_eq!(s(2).elapse, None, "settled since: the elapse time is moot");
        assert_eq!(s(2).stage, Some("Closed"));
        assert_eq!(s(3).stage, None, "a sub stays Opened: no stage boundary");
        assert_eq!(s(4).time.as_deref(), Some("t20000"), "slot time");
        assert_eq!(s(0).pending.as_deref(), None, "final: nothing said");
        assert_eq!(s(4).symbol, "+");
        assert_eq!(
            s(4).tx_url,
            Some(format!("x/{}", Hash32::from([2u8; 32]))),
            "links its tx"
        );
    }

    #[test]
    fn pending_is_k_of_n_and_elapse_from_a_closed_line() {
        let line = Line(vec![
            txo(90, opened(5, 0), 1),
            txo(
                95,
                Stagish::Closed {
                    amount: 5,
                    subbed: 0,
                    elapse_at: 1,
                },
                2,
            ),
            txo(97, Stagish::Ended, 2),
        ]);
        let d = detail(vec![line], 100, false);
        let Entry::Step(end) = &d.lines[0].entries[0] else {
            unreachable!()
        };
        let closed = Line(vec![
            txo(90, opened(5, 0), 1),
            txo(
                95,
                Stagish::Closed {
                    amount: 5,
                    subbed: 0,
                    elapse_at: 99_000,
                },
                2,
            ),
        ]);
        let c = detail(vec![closed], 100, false);
        let Entry::Step(close) = &c.lines[0].entries[0] else {
            unreachable!()
        };
        assert_eq!(
            close.elapse.as_deref(),
            Some("t99000"),
            "a latest close says when it elapses"
        );
        assert_eq!(
            end.step,
            Step::Elapse,
            "Closed then ended: the consumer elapsed"
        );
        assert_eq!(end.pending.as_deref(), Some("3/10"));
        assert_eq!(d.lines[0].stage, "Elapsed", "the line reads as elapsed");
    }

    #[test]
    fn runs_fold_when_asked_and_a_line_seen_midway_says_so() {
        let line = Line(vec![
            txo(10, opened(20, 1), 1), // already subbed: first seen mid-way
            txo(11, opened(18, 3), 2),
            txo(12, opened(15, 6), 3),
            txo(13, opened(11, 10), 4),
            txo(14, opened(16, 10), 5),
        ]);
        let d = detail(vec![line.clone()], 100, true);
        let t = &d.lines[0];
        assert!(!t.open_seen);
        assert_eq!(steps(&t.entries), vec![Step::Add, Step::Sub, Step::Seen]);
        let Entry::Run {
            count,
            steps: inner,
            delta,
            ..
        } = &t.entries[1]
        else {
            panic!("subs fold: {:?}", t.entries[1])
        };
        assert_eq!((*count, inner.len()), (3, 3));
        assert_eq!(
            delta.as_deref(),
            Some("- 9"),
            "the run's net change, 20 to 11"
        );
        let flat = detail(vec![line], 100, false);
        assert_eq!(flat.lines[0].entries.len(), 5, "not folded when off");
    }

    #[test]
    fn a_txo_floe_could_not_place_has_no_height_slot_or_time() {
        // Height and slot 0: Floe filed it at origin (pruned history).
        let d = detail(
            vec![Line(vec![
                txo(0, opened(5, 0), 1),
                txo(20, opened(7, 0), 2),
            ])],
            100,
            false,
        );
        let step = |i: usize| match &d.lines[0].entries[i] {
            Entry::Step(s) => s.clone(),
            _ => unreachable!(),
        };
        let (old, new) = (step(1), step(0));
        assert_eq!(
            (old.height, old.slot, old.block.as_ref(), old.time.as_ref()),
            (None, None, None, None)
        );
        assert_eq!((new.height, new.slot), (Some(20), Some(20)));
        assert!(new.time.is_some());
        let json = serde_json::to_value(&d).unwrap();
        assert!(
            json["lines"][0]["entries"][1]["height"].is_null(),
            "null, not 0, for the view"
        );
    }

    #[test]
    fn serializes_for_the_web_view() {
        let d = detail(vec![Line(vec![txo(10, opened(5, 0), 1)])], 100, true);
        let json = serde_json::to_value(&d).unwrap();
        assert_eq!(json["lines"][0]["entries"][0]["kind"], "step");
        assert_eq!(json["lines"][0]["entries"][0]["step"], "open");
        assert!(json["lines"][0]["entries"][0].get("funds").is_none());
    }
}
