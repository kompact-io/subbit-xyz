//! Pipelining: tickets, resync under reordering, IOU gating, recovery.
//!
//! The simulated server below does what gate does for one channel: it holds the newest
//! IOU, rejects one that is not strictly newer (`OldIou`), and charges a spend only if
//! the runway covers it. Requests are processed, and their replies delivered, in an
//! order the test chooses.

use std::collections::BTreeMap;

use ed25519_dalek::SigningKey;
use subbit_core::{Duration, Tag};
use subbit_l2_dto::{ChannelStatus, Commit, Error as CoreError, Request, Response, Status};

use crate::stamp::{StampError, Ticket, Wait};
use crate::{Cache, Config, Id, Stamp, id};

fn id() -> Id {
    Id::new(SigningKey::from_bytes(&[1; 32]), Tag::from(b"t".to_vec()))
}

fn config() -> Config {
    Config::new(
        id::Config {
            signing_key: [1; 32],
            tag: Tag::from(b"t".to_vec()),
        },
        Duration::from_secs(60),
    )
}

fn stamp(window: usize) -> Stamp {
    Stamp::new(id(), Duration::from_secs(60))
        .with_max_in_flight(window)
        .unwrap()
}

#[derive(Default)]
struct Server {
    held: u64,
    spent: u64,
    old_ious: usize,
}

impl Server {
    fn status(&self) -> Option<ChannelStatus> {
        (self.held > 0).then(|| ChannelStatus {
            iou: id().iou(self.held),
            spendable: Some(self.held - self.spent),
            uncommitted: None,
        })
    }

    fn reply(&self, error: Option<CoreError>) -> Response {
        Response {
            success: error.is_none(),
            error,
            status: Status {
                channel: self.status(),
                mac: None,
            },
        }
    }

    fn process(&mut self, request: &Request, cost: u64) -> Response {
        if let Request::ById {
            commit: Commit::Iou(iou),
            ..
        } = request
        {
            if iou.amount() > self.held {
                self.held = iou.amount();
            } else {
                self.old_ious += 1;
                return self.reply(Some(CoreError::OldIou));
            }
        }
        if self.held - self.spent >= cost {
            self.spent += cost;
            self.reply(None)
        } else {
            self.reply(Some(CoreError::InsufficientFunds))
        }
    }
}

struct Rng(u64);

impl Rng {
    fn next(&mut self) -> u64 {
        self.0 ^= self.0 << 13;
        self.0 ^= self.0 >> 7;
        self.0 ^= self.0 << 17;
        self.0
    }
    fn below(&mut self, n: usize) -> usize {
        (self.next() % n as u64) as usize
    }
}

struct Sent {
    ticket: Ticket,
    cost: u64,
    request: Request,
    reply: Option<Response>,
}

fn ious_in_flight(stamp: &Stamp) -> usize {
    stamp
        .cache()
        .in_flight()
        .values()
        .filter(|f| f.carries_iou)
        .count()
}

/// Random interleavings of sending, server processing, reply delivery and lost replies
/// or requests, over several windows.
fn simulate(seed: u64, window: usize, steps: usize) {
    let mut rng = Rng(seed.wrapping_mul(0x9E37_79B9_7F4A_7C15) | 1);
    let mut stamp = stamp(window);
    let mut server = Server::default();
    let mut sent: Vec<Sent> = Vec::new();
    for _ in 0..steps {
        match rng.below(6) {
            0 | 1 => {
                let cost = 1 + rng.below(10) as u64;
                match stamp.try_request(cost) {
                    Ok((ticket, request)) => sent.push(Sent {
                        ticket,
                        cost,
                        request,
                        reply: None,
                    }),
                    Err(_) => assert!(
                        stamp.in_flight() > 0,
                        "waits only with something to wait for"
                    ),
                }
            }
            2 | 3 => {
                let pending: Vec<usize> = (0..sent.len())
                    .filter(|&i| sent[i].reply.is_none())
                    .collect();
                if !pending.is_empty() {
                    let i = pending[rng.below(pending.len())];
                    sent[i].reply = Some(server.process(&sent[i].request, sent[i].cost));
                }
            }
            4 => {
                let ready: Vec<usize> = (0..sent.len())
                    .filter(|&i| sent[i].reply.is_some())
                    .collect();
                if !ready.is_empty() {
                    let s = sent.remove(ready[rng.below(ready.len())]);
                    let _ = stamp.apply_reply_for(Some(s.ticket), s.reply.unwrap());
                }
            }
            _ => {
                // The reply is lost, or the request never arrives: no protocol reply
                // either way. (A request that arrives after its ticket settled as unknown
                // is outside the bound, see `Stamp::settle_unknown`.)
                if !sent.is_empty() {
                    let s = sent.remove(rng.below(sent.len()));
                    stamp.settle_unknown(s.ticket);
                }
            }
        }
        assert!(ious_in_flight(&stamp) <= 1, "two IOUs outstanding");
        assert!(stamp.in_flight() <= window);
        assert!(
            stamp.spent() >= server.spent,
            "local spent {} fell below server spent {} (seed {seed}, window {window})",
            stamp.spent(),
            server.spent
        );
    }
    assert_eq!(server.old_ious, 0, "an IOU arrived out of order");
    // Drain: deliver everything still out, in a random order.
    while !sent.is_empty() {
        let s = sent.remove(rng.below(sent.len()));
        let reply = s
            .reply
            .unwrap_or_else(|| server.process(&s.request, s.cost));
        let _ = stamp.apply_reply_for(Some(s.ticket), reply);
        assert!(stamp.spent() >= server.spent);
    }
    assert_eq!(stamp.in_flight(), 0);
    // And the stamp makes progress: one more round trip on its own resyncs exactly.
    let (ticket, request) = stamp
        .try_request(1)
        .expect("nothing in flight, nothing to wait for");
    let reply = server.process(&request, 1);
    let _ = stamp.apply_reply_for(Some(ticket), reply);
    assert_eq!(stamp.spent(), server.spent, "seed {seed}, window {window}");
    assert!(!stamp.needs_resync());
}

#[test]
fn the_resync_bound_holds_under_arbitrary_reordering_and_loss() {
    for window in [1, 2, 4, 8] {
        for seed in 1..=8 {
            simulate(seed, window, 100);
        }
    }
}

/// Four requests settle in every order; the result does not depend on it.
#[test]
fn tickets_settle_independently_in_any_order() {
    fn permutations(items: &[usize]) -> Vec<Vec<usize>> {
        if items.len() <= 1 {
            return vec![items.to_vec()];
        }
        let mut out = Vec::new();
        for i in 0..items.len() {
            let mut rest = items.to_vec();
            let head = rest.remove(i);
            for mut p in permutations(&rest) {
                p.insert(0, head);
                out.push(p);
            }
        }
        out
    }
    let mut finals = Vec::new();
    for order in permutations(&[0, 1, 2, 3]) {
        let mut stamp = stamp(4);
        stamp.set_committed(1_000);
        let mut server = Server {
            held: 1_000,
            ..Server::default()
        };
        let mut sent = Vec::new();
        for _ in 0..4 {
            let (ticket, request) = stamp.try_request(10).unwrap();
            let reply = server.process(&request, 10);
            sent.push((ticket, reply));
        }
        assert_eq!(stamp.in_flight(), 4);
        for i in order {
            let (ticket, reply) = sent[i].clone();
            stamp.apply_reply_for(Some(ticket), reply).unwrap();
            assert!(stamp.spent() >= server.spent);
        }
        assert_eq!(stamp.in_flight(), 0);
        assert!(!stamp.cache().in_flight().values().any(|f| f.carries_iou));
        assert_eq!(server.spent, 40);
        finals.push(stamp.spent());
    }
    // Replies carried statuses from different moments: the stamp only ever errs high,
    // and by no more than the other requests' costs.
    assert!(finals.iter().all(|&s| (40..=40 + 30).contains(&s)));
}

/// A refusal hands back its own cost and no one else's, in any order.
#[test]
fn a_refusal_hands_back_only_its_own_cost() {
    let mut stamp = stamp(3);
    stamp.set_committed(1_000);
    let (a, _) = stamp.try_request(10).unwrap();
    let (b, _) = stamp.try_request(20).unwrap();
    let (c, _) = stamp.try_request(40).unwrap();
    assert_eq!(stamp.spent(), 70);
    let refused = |e| Response {
        success: false,
        error: Some(e),
        status: Status {
            channel: None,
            mac: None,
        },
    };
    let _ = stamp.apply_reply_for(Some(b), refused(CoreError::InsufficientFunds));
    assert_eq!(stamp.spent(), 50);
    let _ = stamp.apply_reply_for(Some(c), refused(CoreError::InsufficientFunds));
    assert_eq!(stamp.spent(), 10);
    let _ = stamp.apply_reply_for(Some(a), refused(CoreError::InsufficientFunds));
    assert_eq!(stamp.spent(), 0);
    assert_eq!(stamp.in_flight(), 0);
}

#[test]
fn at_most_one_iou_is_outstanding_whatever_the_window() {
    for window in [2, 4, 8] {
        let mut stamp = stamp(window);
        let mut server = Server::default();
        let (mut requests, mut ious) = (0, 0);
        for _round in 0..20 {
            // Fill the window until the stamp says wait; then the server answers all.
            let mut sent = Vec::new();
            while let Ok((ticket, request)) = stamp.try_request(10) {
                assert!(ious_in_flight(&stamp) <= 1);
                requests += 1;
                ious += matches!(request, Request::ById { .. }) as usize;
                sent.push((ticket, request));
            }
            assert!(!sent.is_empty(), "makes progress");
            assert!(sent.len() <= window, "the window bounds what is sent");
            for (ticket, request) in sent {
                let reply = server.process(&request, 10);
                stamp.apply_reply_for(Some(ticket), reply).unwrap();
            }
        }
        assert_eq!(server.old_ious, 0);
        // Never below the server, and above it by at most what overlapped: a status written
        // after other requests were served is read as not yet showing them.
        let slack = (window as u64 - 1) * 10;
        assert!((server.spent..=server.spent + slack).contains(&stamp.spent()));
        // One IOU serves several requests: the pipeline is not ById in disguise.
        assert!(
            ious * 2 < requests,
            "window {window}: {ious} IOUs for {requests} requests"
        );
    }
}

#[test]
fn a_top_up_waits_for_the_iou_in_flight_when_the_runway_is_short() {
    let mut stamp = stamp(3);
    let mut server = Server::default();
    // The first request mints an IOU for the window: spent 10, committed 10 * (1 + 6).
    let (first, first_request) = stamp.try_request(10).unwrap();
    assert!(matches!(first_request, Request::ById { .. }));
    assert_eq!((stamp.spent(), stamp.committed()), (10, Some(70)));
    // Nothing is confirmed yet, and a bare request could overtake the IOU: wait.
    assert_eq!(stamp.try_request(10).unwrap_err(), Wait::IouInFlight);
    let reply = server.process(&first_request, 10);
    stamp.apply_reply_for(Some(first), reply).unwrap();

    // A big request makes a top-up due; it mints, since no IOU is in flight.
    let (big, big_request) = stamp.try_request(50).unwrap();
    match &big_request {
        Request::ById {
            commit: Commit::Iou(iou),
            ..
        } => assert_eq!(iou.amount(), 10 + 50 * 7),
        other => panic!("expected an IOU, got {other:?}"),
    }
    // While it is in flight, the confirmed runway (70 - 60 = 10) still serves a small
    // request, auth-only...
    let (_, small) = stamp.try_request(5).unwrap();
    assert!(matches!(small, Request::ByPopMac { commit: None, .. }));
    // ... but not a larger one, which must wait rather than send a second IOU.
    assert_eq!(stamp.try_request(20).unwrap_err(), Wait::IouInFlight);
    assert_eq!(ious_in_flight(&stamp), 1);

    // The IOU's reply lands: the gate opens.
    let reply = server.process(&big_request, 50);
    stamp.apply_reply_for(Some(big), reply).unwrap();
    assert!(stamp.try_request(20).is_ok());
}

#[test]
fn a_full_window_waits() {
    let mut stamp = stamp(2);
    stamp.set_committed(1_000);
    stamp.try_request(1).unwrap();
    stamp.try_request(1).unwrap();
    assert_eq!(stamp.try_request(1).unwrap_err(), Wait::Capacity);
}

#[test]
fn a_top_up_is_due_when_less_than_a_window_of_runway_is_left() {
    // Plenty: bare.
    let mut stamp = stamp(4);
    stamp.set_committed(100);
    let (_, r) = stamp.try_request(10).unwrap(); // 100 >= 0 + 4 * 10
    assert!(matches!(r, Request::ByPopMac { .. }));

    // 45 covers the first (45 >= 0 + 40); after it, 45 < 10 + 40 and the next mints,
    // sized to leave runway beyond the window: 10 + 10 * (1 + 3 * 3).
    let mut stamp = stamp_with_window_4();
    stamp.set_committed(45);
    let (_, r) = stamp.try_request(10).unwrap();
    assert!(matches!(r, Request::ByPopMac { .. }));
    let (_, r) = stamp.try_request(10).unwrap();
    match r {
        Request::ById {
            commit: Commit::Iou(iou),
            ..
        } => assert_eq!(iou.amount(), 10 + 10 * 10),
        other => panic!("expected an IOU, got {other:?}"),
    }
}

fn stamp_with_window_4() -> Stamp {
    stamp(4)
}

#[test]
fn a_transport_error_leaves_spent_and_frees_the_iou_gate() {
    let mut stamp = stamp(4);
    let (ticket, _) = stamp.try_request(10).unwrap();
    assert!(stamp.iou_in_flight());
    assert!(stamp.try_request(100).is_err());
    stamp.settle_unknown(ticket);
    assert!(!stamp.iou_in_flight());
    assert_eq!(stamp.spent(), 10, "the server may have charged it");
    assert!(stamp.needs_resync());
    // Settling again, or a ticket that was never issued, is harmless.
    stamp.settle_unknown(ticket);
    stamp.settle_unknown(Ticket::default_for_test());
    assert_eq!(stamp.spent(), 10);
    // Until a status resyncs it the stamp goes one at a time...
    let (t2, req) = stamp.try_request(10).unwrap();
    assert!(
        matches!(req, Request::ById { .. }),
        "the IOU gate is open again"
    );
    assert_eq!(stamp.try_request(10).unwrap_err(), Wait::Capacity);
    // ... and a reply with the server's status resyncs it: it saw nothing.
    let mut server = Server::default();
    let reply = server.process(&req, 10);
    stamp.apply_reply_for(Some(t2), reply).unwrap();
    assert!(!stamp.needs_resync());
    assert!(stamp.spent() >= server.spent);
    assert!(stamp.try_request(10).is_ok());
}

#[test]
fn an_old_iou_on_the_iou_in_flight_does_not_wedge_the_gate() {
    let mut stamp = stamp(4);
    let (ticket, _) = stamp.try_request(10).unwrap();
    assert!(stamp.iou_in_flight());
    // The server already holds a newer IOU than ours.
    let reply = Response {
        success: false,
        error: Some(CoreError::OldIou),
        status: Status {
            channel: Some(ChannelStatus {
                iou: id().iou(500),
                spendable: Some(400),
                uncommitted: None,
            }),
            mac: None,
        },
    };
    stamp.apply_reply_for(Some(ticket), reply).unwrap_err();
    assert!(!stamp.iou_in_flight());
    assert_eq!(stamp.committed(), Some(500));
    assert_eq!(stamp.spent(), 100);
    // The next request is sized from the server's truth, and rides its runway.
    let (_, req) = stamp.try_request(10).unwrap();
    assert!(matches!(req, Request::ByPopMac { commit: None, .. }));
}

#[test]
fn a_crash_with_requests_outstanding_recovers() {
    let mut stamp = stamp(4);
    stamp.set_committed(1_000);
    for _ in 0..3 {
        stamp.try_request(10).unwrap();
    }
    assert_eq!(stamp.in_flight(), 3);
    let bytes = minicbor::to_vec(stamp.cache()).unwrap();
    drop(stamp);

    // A fresh process, loading what the dead one wrote.
    let cache: Cache = minicbor::decode(&bytes).unwrap();
    assert_eq!(cache.in_flight().len(), 3);
    let mut stamp = Stamp::from_parts(config(), cache)
        .with_max_in_flight(4)
        .unwrap();
    assert_eq!(stamp.in_flight(), 0);
    assert!(!stamp.iou_in_flight());
    assert!(stamp.needs_resync());
    assert_eq!(
        stamp.spent(),
        30,
        "nothing is handed back: the server may have charged it"
    );
    // It makes progress, and a reply resyncs it: the server saw none of the three.
    let (t, req) = stamp.try_request(10).unwrap();
    let mut server = Server {
        held: 1_000,
        ..Server::default()
    };
    let reply = server.process(&req, 10);
    stamp.apply_reply_for(Some(t), reply).unwrap();
    assert!(!stamp.needs_resync());
    assert_eq!(stamp.spent(), server.spent);
    // The ticket counter did not restart.
    assert!(t.id() >= 3);
}

/// An IOU that was in flight when the process died does not hold the gate shut.
#[test]
fn a_crash_with_an_iou_outstanding_releases_the_iou_gate() {
    let mut stamp = stamp(4);
    stamp.try_request(10).unwrap();
    assert!(stamp.iou_in_flight());
    let cache: Cache = minicbor::decode(&minicbor::to_vec(stamp.cache()).unwrap()).unwrap();
    let mut stamp = Stamp::from_parts(config(), cache)
        .with_max_in_flight(4)
        .unwrap();
    assert!(!stamp.iou_in_flight());
    let (_, request) = stamp.try_request(10).unwrap();
    assert!(matches!(request, Request::ById { .. }));
}

#[test]
fn resume_keeps_outstanding_tickets_for_a_two_process_driver() {
    let mut stamp = stamp(1);
    let (ticket, _) = stamp.try_request(10).unwrap();
    let bytes = minicbor::to_vec(stamp.cache()).unwrap();
    let cache: Cache = minicbor::decode(&bytes).unwrap();
    let resumed = Stamp::resume(config(), cache);
    assert_eq!(resumed.oldest_ticket(), Some(ticket));
    assert!(!resumed.needs_resync());
}

#[test]
fn by_id_cannot_pipeline() {
    assert_eq!(
        Stamp::new(id(), Duration::from_secs(60))
            .by_id()
            .with_max_in_flight(2)
            .err(),
        Some(StampError::ByIdCannotPipeline(2))
    );
    assert_eq!(
        stamp(2).try_by_id().err(),
        Some(StampError::ByIdCannotPipeline(2))
    );
    assert_eq!(
        Stamp::new(id(), Duration::from_secs(60))
            .with_max_in_flight(0)
            .err(),
        Some(StampError::ZeroWindow)
    );
    // At 1 it is fine, and strictly one at a time.
    let mut by_id = stamp(1).try_by_id().unwrap();
    by_id.try_request(10).unwrap();
    assert_eq!(by_id.try_request(10).unwrap_err(), Wait::Capacity);
}

#[test]
fn a_window_of_one_is_strictly_one_at_a_time() {
    let mut stamp = stamp(1);
    stamp.set_committed(1_000);
    let (t, _) = stamp.try_request(10).unwrap();
    assert_eq!(stamp.try_request(10).unwrap_err(), Wait::Capacity);
    stamp.settle_unknown(t);
    assert!(stamp.try_request(10).is_ok());
}

#[cfg(feature = "vanilla")]
#[test]
fn a_reply_that_does_not_decode_settles_the_ticket_as_unknown() {
    use crate::dialect::vanilla;
    let mut stamp = stamp(2);
    let (ticket, _) = vanilla::try_request(&mut stamp, 10).unwrap();
    let err = vanilla::response_failure_for(&mut stamp, Some(ticket), 502, b"bad gateway");
    assert!(matches!(err, Err(vanilla::Error::Decode)));
    assert_eq!(stamp.in_flight(), 0);
    assert!(stamp.needs_resync());
    assert_eq!(stamp.spent(), 10);
}

#[test]
fn statuses_are_not_mixed_up_between_ids() {
    // Sanity for the helpers: the simulated server's statuses verify.
    let mut server = Server::default();
    let mut stamp = stamp(1);
    let (t, req) = stamp.try_request(5).unwrap();
    let reply = server.process(&req, 5);
    stamp.apply_reply_for(Some(t), reply).unwrap();
    assert_eq!(BTreeMap::len(stamp.cache().in_flight()), 0);
}
