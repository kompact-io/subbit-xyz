use super::*;
use crate::testutil::*;
use subbit_index_dto_http::{Item, Stagish};

fn heights(req: &SearchChannelsRequest) -> Vec<u64> {
    req.points.iter().map(|p| p.height).collect()
}

/// Follower holding every point 0..=n, retained_depth `depth`.
fn with_points(n: u64, depth: u64) -> Follower {
    let mut f = Follower::new();
    for h in 0..=n {
        let i = (h > 0).then(|| point(h - 1));
        f.apply(resp(i, vec![], h, h, depth, false));
    }
    f
}

#[test]
fn empty_follower_requests_from_origin() {
    let r = Follower::new().request(Some(5));
    assert!(r.points.is_empty());
    assert_eq!(r.max_items, Some(5));
}

#[test]
fn points_dense_near_tip_and_exponentially_spaced() {
    let f = with_points(100, 64);
    assert_eq!(
        heights(&f.request(None)),
        vec![100, 99, 98, 96, 92, 84, 68, 36]
    );
}

#[test]
fn points_dedupe_when_sparse() {
    let mut f = Follower::new();
    f.apply(resp(None, vec![], 0, 0, 128, false));
    f.apply(resp(Some(point(0)), vec![], 50, 50, 128, false));
    f.apply(resp(Some(point(50)), vec![], 100, 100, 128, false));
    assert_eq!(heights(&f.request(None)), vec![100, 50, 0]);
}

#[test]
fn single_point_requests_just_it() {
    let mut f = Follower::new();
    f.apply(resp(None, vec![], 7, 7, 64, false));
    assert_eq!(heights(&f.request(None)), vec![7]);
}

#[test]
fn zero_retained_depth_sends_newest_only() {
    let f = with_points(5, 0);
    assert_eq!(heights(&f.request(None)), vec![5]);
}

#[test]
fn prunes_below_retained_window_keeps_newest() {
    let mut f = Follower::new();
    f.apply(resp(None, vec![], 0, 10, 3, false));
    for h in 1..=10 {
        f.apply(resp(Some(point(h - 1)), vec![], h, 10, 3, false));
    }
    let hs: Vec<u64> = f.points().iter().map(|p| p.height).collect();
    assert_eq!(hs, vec![7, 8, 9, 10]);

    let mut g = Follower::new();
    g.apply(resp(None, vec![], 0, 100, 3, false));
    assert_eq!(g.points(), &[point(0)]);
    assert_eq!(g.ledger_tip(), Some(&point(100)));
    assert_eq!(g.retained_depth(), 3);
}

#[test]
fn apply_replaces_channels_and_reports_keys() {
    let mut f = Follower::new();
    let a1 = channel(1, vec![vec![opened(1)]]);
    let b1 = channel(2, vec![vec![opened(1)]]);
    let a = f.apply(resp(None, vec![a1, b1.clone()], 1, 1, 64, false));
    assert!(!a.truncated);
    assert_eq!(a.changed, [key(1), key(2)].into());

    let a2 = channel(
        1,
        vec![vec![
            opened(1),
            item(
                2,
                Stagish::Closed {
                    amount: 0,
                    subbed: 0,
                    elapse_at: 0,
                },
            ),
        ]],
    );
    let a = f.apply(resp(Some(point(1)), vec![a2.clone()], 2, 2, 64, false));
    assert!(!a.truncated);
    assert_eq!(a.changed, [key(1)].into());
    assert_eq!(f.view()[&key(1)], a2);
    assert_eq!(f.view()[&key(2)], b1);
}

#[test]
fn intersect_equal_to_newest_is_not_truncation() {
    let mut f = Follower::new();
    f.apply(resp(
        None,
        vec![channel(1, vec![vec![opened(5)]])],
        5,
        5,
        64,
        false,
    ));
    let a = f.apply(resp(Some(point(5)), vec![], 6, 6, 64, false));
    assert!(!a.truncated);
    assert!(a.changed.is_empty());
    assert_eq!(f.view().len(), 1);
}

#[test]
fn intersect_none_with_points_restarts_from_origin() {
    let mut f = Follower::new();
    f.apply(resp(
        None,
        vec![channel(1, vec![vec![opened(5)]])],
        5,
        5,
        64,
        false,
    ));
    let fresh = channel(2, vec![vec![opened(1)]]);
    let a = f.apply(resp(None, vec![fresh.clone()], 3, 9, 64, true));
    assert!(a.truncated);
    assert_eq!(a.changed, [key(1), key(2)].into());
    assert_eq!(f.view().len(), 1);
    assert_eq!(f.view()[&key(2)], fresh);
    assert_eq!(f.points(), &[point(3)]);
}

#[test]
fn intersect_none_without_points_is_plain_first_page() {
    let mut f = Follower::new();
    let a = f.apply(resp(None, vec![], 1, 1, 64, false));
    assert!(!a.truncated);
}

/// Items of the history as (channel, line, item); the independent
/// oracle builds the expected view up to a height from these.
fn history() -> Vec<(u8, usize, Item)> {
    vec![
        (1, 0, opened(1)),
        (1, 0, opened(2)),
        (2, 0, opened(2)),
        (
            1,
            0,
            item(
                3,
                Stagish::Closed {
                    amount: 0,
                    subbed: 0,
                    elapse_at: 0,
                },
            ),
        ),
        (1, 1, opened(4)),               // a second line that starts after P
        (2, 0, item(3, Stagish::Ended)), // end-marker at P
        (2, 1, opened(4)),
        (3, 0, opened(5)),                 // channel existing only after P
        (1, 0, item(5, Stagish::Settled)), // a line gaining items after P
    ]
}

fn view_up_to(h: u64) -> BTreeMap<ConstantsExt, Channel> {
    let mut out: BTreeMap<u8, Vec<Vec<Item>>> = BTreeMap::new();
    for (c, l, it) in history() {
        if it.created_at.height > h {
            continue;
        }
        let lines = out.entry(c).or_default();
        while lines.len() <= l {
            lines.push(vec![]);
        }
        lines[l].push(it);
    }
    out.into_iter()
        .map(|(c, lines)| (key(c), channel(c, lines)))
        .collect()
}

#[test]
fn truncation_equals_view_built_from_history_up_to_point() {
    for p in 1..=4u64 {
        let mut f = Follower::new();
        // P is a stored point, then the full history arrives.
        f.apply(resp(None, vec![], p, p, 64, false));
        let full: Vec<Channel> = view_up_to(5).into_values().collect();
        f.apply(resp(Some(point(p)), full, 5, 5, 64, false));
        assert_eq!(f.view(), &view_up_to(5));

        // Rollback to P, nothing re-sent.
        let a = f.apply(resp(Some(point(p)), vec![], p, 5, 64, false));
        assert!(a.truncated, "p={p}");
        assert_eq!(f.view(), &view_up_to(p), "p={p}");
        assert_eq!(f.points().last(), Some(&point(p)));
        // Every key that differs from the pre-truncation view is reported.
        for k in view_up_to(5).keys() {
            if view_up_to(5)[k]
                != view_up_to(p)
                    .get(k)
                    .cloned()
                    .unwrap_or_else(|| channel(0, vec![]))
            {
                assert!(a.changed.contains(k), "p={p} key missing");
            }
        }
    }
}

#[test]
fn truncation_drops_later_points() {
    let mut f = Follower::new();
    f.apply(resp(None, vec![], 1, 1, 64, false));
    f.apply(resp(Some(point(1)), vec![], 2, 2, 64, false));
    f.apply(resp(Some(point(2)), vec![], 3, 3, 64, false));
    f.apply(resp(Some(point(1)), vec![], 2, 3, 64, false));
    let hs: Vec<u64> = f.points().iter().map(|p| p.height).collect();
    assert_eq!(hs, vec![1, 2]);
}

#[test]
fn reset_clears_everything() {
    let mut f = Follower::new();
    f.apply(resp(
        None,
        vec![channel(1, vec![vec![opened(1)]])],
        1,
        1,
        64,
        false,
    ));
    let keys = f.reset();
    assert_eq!(keys, [key(1)].into());
    assert!(f.view().is_empty());
    assert!(f.points().is_empty());
    assert!(f.ledger_tip().is_none());
    assert!(f.request(None).points.is_empty());
}

#[test]
fn export_import_round_trips() {
    let mut f = Follower::new();
    f.apply(resp(
        None,
        vec![
            channel(1, vec![vec![opened(1), opened(2)]]),
            channel(2, vec![vec![opened(3)]]),
        ],
        3,
        5,
        64,
        false,
    ));
    let back = Follower::import(&f.export()).expect("import");
    assert_eq!(back.view(), f.view());
    assert_eq!(back.points(), f.points());
    assert_eq!(back.ledger_tip(), f.ledger_tip());
    assert_eq!(back.retained_depth(), 64);
    // It resumes: the next request names the saved point, not origin.
    assert_eq!(back.request(None), f.request(None));
    assert!(!back.request(None).points.is_empty());
}

#[test]
fn import_rejects_garbage_and_other_versions() {
    assert!(Follower::import(&[]).is_err());
    assert!(Follower::import(&[0xff, 0x00]).is_err());
    let mut bytes = Follower::new().export();
    bytes[1] = 99; // the version byte, right after the array header
    assert!(Follower::import(&bytes).is_err());
}

/// A mirror fed `delta`s page by page (through CBOR, split small) ends with
/// the same view and tip as the follower, across a rollback too.
#[test]
fn a_mirror_fed_deltas_matches_the_follower() {
    let mut f = Follower::new();
    let mut mirror = Follower::new();
    let feed = |f: &Follower, applied: &Applied, mirror: &mut Follower| {
        for d in f.delta(&applied.changed).split(1) {
            let bytes = minicbor::to_vec(&d).unwrap();
            mirror.merge(minicbor::decode(&bytes).unwrap());
        }
    };
    let a = f.apply(resp(
        None,
        vec![
            channel(1, vec![vec![opened(1)]]),
            channel(2, vec![vec![opened(2)]]),
        ],
        2,
        5,
        100,
        true,
    ));
    feed(&f, &a, &mut mirror);
    let a = f.apply(resp(
        Some(point(2)),
        vec![channel(3, vec![vec![opened(4)]])],
        4,
        5,
        100,
        false,
    ));
    feed(&f, &a, &mut mirror);
    assert_eq!(mirror.view(), f.view());
    assert_eq!(mirror.ledger_tip(), f.ledger_tip());
    // A mirror is not a cursor.
    assert!(mirror.points().is_empty());

    // Rollback to 1: channel 2 and 3 go, the mirror follows.
    let a = f.apply(resp(Some(point(1)), vec![], 1, 6, 100, false));
    assert!(a.truncated);
    feed(&f, &a, &mut mirror);
    assert_eq!(mirror.view(), f.view());
    assert_eq!(mirror.view().len(), 1);
}

#[test]
fn diff_and_full_rebuild_a_mirror() {
    let mut old = Follower::new();
    old.apply(resp(
        None,
        vec![
            channel(1, vec![vec![opened(1)]]),
            channel(2, vec![vec![opened(2)]]),
        ],
        2,
        5,
        100,
        false,
    ));
    let mut mirror = Follower::new();
    mirror.merge(old.full());
    assert_eq!(mirror.view(), old.view());

    let mut new = Follower::new();
    new.apply(resp(
        None,
        vec![
            channel(1, vec![vec![opened(1), opened(3)]]),
            channel(4, vec![vec![opened(4)]]),
        ],
        4,
        6,
        100,
        false,
    ));
    let d = new.diff(&old);
    assert_eq!(d.upsert.len(), 2);
    assert_eq!(d.remove, vec![key(2)]);
    mirror.merge(d);
    assert_eq!(mirror.view(), new.view());
    assert!(new.diff(&new).is_empty());
}
