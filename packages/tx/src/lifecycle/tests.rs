use std::collections::{BTreeMap, BTreeSet};
use std::time::Duration;

use cardano_sdk::{Address, Credential, Hash, Input, Output, Value, address::kind, cbor::ToCbor};
use floe_client::{Rejection, Seen, Sighting};
use subbit_core::{Hash28, Tag, VerifyingKey};
use subbit_floe::to_txo_ref;
use subbit_l1_dto::{Asset, Constants, Stage};

use super::{Config, Event, Lifecycle, Rejected, Scrap, TxStage};
use crate::queue::{BuildConfig, Queue, Ref};
use crate::step::Want;
use crate::{Bounds, Channel, NetworkParameters, Utxos, Variables, to_plutus_data, validator};

fn network_parameters() -> NetworkParameters {
    NetworkParameters::for_network("preprod").unwrap()
}

fn wallet_address() -> Address<kind::Any> {
    Address::new(
        network_parameters().network_id,
        Credential::from_key(Hash::<28>::from([9u8; 28])),
    )
    .into()
}

fn fuel(n: u8) -> Utxos {
    (0..n)
        .map(|i| {
            (
                Input::new(Hash::<32>::from([4u8; 32]), i as u64),
                Output::new(wallet_address(), Value::new(50_000_000)),
            )
        })
        .collect()
}

fn channel(i: u8) -> Channel {
    Channel::new(
        Constants::new(
            Tag::from(vec![i]),
            Asset::Lovelace,
            VerifyingKey::from([1u8; 32]),
            Hash28::from([2u8; 28]),
            Hash28::from([3u8; 28]),
            subbit_core::Duration::from_secs(900),
        ),
        Variables::new(5_000_000, Stage::Opened { subbed: 0 }),
    )
}

/// Channel `i`'s utxo. `generation` tells a channel's successive utxos apart.
fn input(i: u8, generation: u8) -> Input {
    Input::new(Hash::<32>::from([i; 32]), generation as u64)
}

fn output(i: u8) -> Output {
    let address: Address<kind::Any> =
        validator::address(network_parameters().network_id, None).into();
    Output::new(address, channel(i).buffered_value()).with_datum(to_plutus_data(channel(i).datum()))
}

fn view(channels: impl IntoIterator<Item = (u8, u8)>) -> BTreeMap<Input, Output> {
    channels
        .into_iter()
        .map(|(i, generation)| (input(i, generation), output(i)))
        .collect()
}

fn s(secs: u64) -> Duration {
    Duration::from_secs(secs)
}

fn queue(build_config: BuildConfig, channels: u8) -> Queue {
    let mut queue = Queue::new(network_parameters(), build_config);
    queue.settings_mut().set_change_address(wallet_address());
    queue
        .settings_mut()
        .set_reference_utxo(
            Input::new(Hash::<32>::from([99u8; 32]), 0),
            Output::new(wallet_address(), Value::new(20_000_000))
                .with_plutus_script(crate::VALIDATOR.script.clone()),
        )
        .unwrap();
    queue
        .add_utxos(view((1..=channels).map(|i| (i, 0))))
        .unwrap();
    queue
}

/// A byte budget that fits one `Add` per tx, not two.
fn one_will() -> usize {
    let mut probe = queue(BuildConfig::default(), 1);
    probe.propose(input(1, 0), add(1)).unwrap();
    probe.pick(Bounds::default()).unwrap();
    probe.build(&fuel(1)).unwrap().to_cbor().len() + crate::step::vkey_witness_bytes() + 100
}

fn add(amount: u64) -> Want {
    Want::Add { amount }
}

/// `channels` channels, each with an `Add` of 1 ADA staged, one per tx, and fuel for ten txs.
fn lifecycle(channels: u8, config: Config) -> Lifecycle {
    let build_config = BuildConfig {
        max_tx_size: one_will(),
        ..BuildConfig::default()
    };
    let mut lc = Lifecycle::new(queue(build_config, channels), config);
    lc.edit(|q| {
        for i in 1..=channels {
            q.propose(input(i, 0), add(1_000_000)).unwrap();
        }
    });
    lc.set_fuel(fuel(10));
    lc
}

fn next(lc: &mut Lifecycle, at: Duration) -> Option<Hash<32>> {
    lc.next_due(Bounds::default, at).unwrap().0
}

fn ok() -> Result<(), Rejected> {
    Ok(())
}

fn rejected(rejection: Rejection) -> Result<(), Rejected> {
    Err(Rejected {
        rejection,
        message: "node says no".to_string(),
    })
}

fn steps(lc: &Lifecycle, id: Hash<32>) -> Input {
    let channels = lc.queue().channels();
    lc.tx(&id)
        .unwrap()
        .inputs()
        .find(|i| channels.contains_key(i))
        .unwrap()
}

/// Collateral included.
fn inputs_of(lc: &Lifecycle, id: Hash<32>) -> BTreeSet<Input> {
    let tx = lc.tx(&id).unwrap();
    tx.inputs().chain(tx.collaterals()).collect()
}

/// Floe's answer to `lc.watch()`: everything live and unlanded, then `overrides`.
fn sighting(lc: &Lifecycle, tip: u64, overrides: &[(Input, Seen)]) -> Sighting {
    let mut utxos: BTreeMap<Input, Seen> = lc
        .watch()
        .into_iter()
        .map(|i| (i, Seen::Live { height: 1 }))
        .collect();
    for id in lc.sent_ids() {
        utxos.insert(Input::new(id, 0), Seen::Absent);
    }
    utxos.extend(overrides.iter().cloned());
    Sighting {
        tip,
        utxos: utxos.iter().map(|(i, s)| (to_txo_ref(i), *s)).collect(),
    }
}

/// `id` landed at `height`: its output #0 exists and it spent its inputs.
fn landed(lc: &Lifecycle, id: Hash<32>, height: u64) -> Vec<(Input, Seen)> {
    inputs_of(lc, id)
        .into_iter()
        .map(|i| {
            (
                i,
                Seen::Spent {
                    height: 1,
                    by: id.into(),
                },
            )
        })
        .chain([(Input::new(id, 0), Seen::Live { height })])
        .collect()
}

fn thief() -> Hash<32> {
    Hash::<32>::from([7u8; 32])
}

/// Only once the mempool has taken next in line is the next one built.
#[test]
fn one_tx_at_a_time_into_the_mempool() {
    let mut lc = lifecycle(2, Config::default());
    let a = next(&mut lc, s(0)).expect("built");
    assert_eq!(
        next(&mut lc, s(1)),
        Some(a),
        "not accepted yet: no second build"
    );
    assert_eq!(lc.in_flight(), 1);

    let events = lc.answered(a, ok(), s(1));
    assert_eq!(events, vec![Event::Accepted { id: a }]);
    let b = next(&mut lc, s(1)).expect("built after acceptance");
    assert_ne!(a, b);
    assert_ne!(steps(&lc, a), steps(&lc, b));
}

#[test]
fn max_in_flight_holds_the_next_build() {
    let mut lc = lifecycle(
        2,
        Config {
            max_in_flight: 1,
            ..Config::default()
        },
    );
    let a = next(&mut lc, s(0)).unwrap();
    lc.answered(a, ok(), s(0));
    assert_eq!(
        next(&mut lc, s(1)),
        None,
        "the mempool already holds one of ours"
    );
    assert!(lc.queue().has_staged());
}

/// A full mempool: the same tx waits and goes again, nothing is rebuilt.
#[test]
fn a_busy_mempool_keeps_next_in_line_and_polls() {
    let mut lc = lifecycle(1, Config::default());
    let a = next(&mut lc, s(0)).unwrap();
    let events = lc.answered(a, rejected(Rejection::Busy), s(0));
    assert!(matches!(events[..], [Event::Busy { id, .. }] if id == a));
    assert_eq!(next(&mut lc, s(1)), None, "not due before `retry`");
    assert_eq!(lc.next_wakeup(), Some(Config::default().retry));
    assert_eq!(
        next(&mut lc, Config::default().retry),
        Some(a),
        "the same tx"
    );
}

#[test]
fn new_work_elsewhere_does_not_rebuild_next_in_line() {
    let mut lc = lifecycle(1, Config::default());
    let a = next(&mut lc, s(0)).unwrap();
    let (_, events) = lc.edit(|q| q.add_utxos(view([(2, 0)])).unwrap());
    assert!(events.is_empty());
    let (_, events) = lc.edit(|q| q.propose(input(2, 0), add(5)).unwrap());
    assert!(events.is_empty());
    lc.set_fuel(fuel(12));
    assert_eq!(next(&mut lc, s(0)), Some(a));
}

/// A fresher want for one of next in line's channels scraps it; the rebuild carries it.
#[test]
fn a_fresher_want_for_its_channel_scraps_next_in_line() {
    let mut lc = lifecycle(1, Config::default());
    let a = next(&mut lc, s(0)).unwrap();
    let (_, events) = lc.edit(|q| q.propose(input(1, 0), add(2_000_000)).unwrap());
    assert_eq!(
        events,
        vec![Event::Scrapped {
            id: a,
            why: Scrap::Fresher
        }]
    );
    let b = next(&mut lc, s(0)).unwrap();
    assert_ne!(a, b);
    let batch = lc.queue().in_flight_batch(&b).unwrap();
    assert_eq!(
        batch.wants().get(&Ref::ByInput(input(1, 0))),
        Some(&add(2_000_000)),
        "the staged want beat the rolled-back one"
    );
}

/// Claim stages the same decision every tick: that is not fresher, and must not rebuild (or
/// step the channel twice later).
#[test]
fn the_same_want_again_is_dropped_not_rebuilt() {
    let mut lc = lifecycle(1, Config::default());
    let a = next(&mut lc, s(0)).unwrap();
    let (_, events) = lc.edit(|q| q.propose(input(1, 0), add(1_000_000)).unwrap());
    assert!(events.is_empty());
    assert!(!lc.queue().has_staged(), "the duplicate is gone");
    assert_eq!(next(&mut lc, s(0)), Some(a));

    // Also against a sent tx.
    lc.answered(a, ok(), s(0));
    lc.edit(|q| q.propose(input(1, 0), add(1_000_000)).unwrap());
    assert!(!lc.queue().has_staged());
}

#[test]
fn a_moved_channel_scraps_next_in_line() {
    let mut lc = lifecycle(1, Config::default());
    let a = next(&mut lc, s(0)).unwrap();
    let (_, events) = lc.edit(|q| q.replace_utxos(view([(1, 1)])).unwrap());
    assert_eq!(
        events,
        vec![Event::Scrapped {
            id: a,
            why: Scrap::ChannelMoved
        }]
    );
}

#[test]
fn spent_fuel_scraps_next_in_line() {
    let mut lc = lifecycle(1, Config::default());
    let a = next(&mut lc, s(0)).unwrap();
    let spent: BTreeSet<Input> = inputs_of(&lc, a);
    let left: Utxos = fuel(10)
        .into_iter()
        .filter(|(i, _)| !spent.contains(i))
        .collect();
    let events = lc.set_fuel(left);
    assert_eq!(
        events,
        vec![Event::Scrapped {
            id: a,
            why: Scrap::FuelGone
        }]
    );
}

/// Mempool → block (depth from Floe's tip) → final; the step is done and leaves the queue.
#[test]
fn a_landed_tx_goes_final_at_depth() {
    let mut lc = lifecycle(1, Config::default());
    let a = next(&mut lc, s(0)).unwrap();
    lc.answered(a, ok(), s(0));
    assert!(lc.observe_due(s(5)));
    assert!(lc.watch().contains(&Input::new(a, 0)));

    let seen = sighting(&lc, 100, &landed(&lc, a, 100));
    let events = lc.observed(&seen, s(5));
    assert!(
        matches!(events[..], [Event::InBlock { id, depth: 0, height: 100, .. }] if id == a),
        "{events:?}"
    );
    assert!(
        lc.due_rechecks(s(1000)).is_empty(),
        "a tx in a block is not rechecked"
    );

    let seen = sighting(&lc, 101, &landed(&lc, a, 100));
    let events = lc.observed(&seen, s(10));
    assert!(
        matches!(&events[..], [Event::Final { id, done }] if *id == a && done.wants().len() == 1),
        "{events:?}"
    );
    assert!(lc.is_settled());
    assert!(lc.queue().pending_keytags().is_empty());
    assert!(
        !lc.queue().channels().contains_key(&input(1, 0)),
        "spent: gone from the view"
    );
}

/// A landing reports height and footprint: `Built`'s size (unsigned here), the body's fee,
/// the redeemers' ex-units.
#[test]
fn in_block_carries_height_and_footprint() {
    let mut lc = lifecycle(
        1,
        Config {
            finality_depth: 5,
            ..Config::default()
        },
    );
    let (a, events) = lc.next_due(Bounds::default, s(0)).unwrap();
    let a = a.unwrap();
    let [Event::Built { size, .. }] = events[..] else {
        panic!("{events:?}");
    };
    let fee = lc.tx(&a).unwrap().fee();
    lc.answered(a, ok(), s(0));
    let events = lc.observed(&sighting(&lc, 120, &landed(&lc, a, 117)), s(5));
    let [
        Event::InBlock {
            id,
            height,
            depth,
            footprint,
        },
    ] = events[..]
    else {
        panic!("{events:?}");
    };
    assert_eq!((id, height, depth), (a, 117, 3));
    assert_eq!(footprint.size, size);
    assert_eq!(footprint.fee, fee);
    assert!(footprint.steps > 0 && footprint.mem > 0, "{footprint:?}");
    assert_eq!(lc.tip(), 120);
}

#[test]
fn a_rolled_back_block_puts_the_tx_back_in_the_mempool() {
    let mut lc = lifecycle(1, Config::default());
    let a = next(&mut lc, s(0)).unwrap();
    lc.answered(a, ok(), s(0));
    lc.observed(&sighting(&lc, 100, &landed(&lc, a, 100)), s(5));

    let events = lc.observed(&sighting(&lc, 100, &[]), s(10));
    assert_eq!(events, vec![Event::RolledBack { id: a }]);
    assert_eq!(lc.due_rechecks(s(10)), vec![a], "resubmitted at once");
}

/// Another tx spent a channel input (a claim `Sub`): the work goes back, the utxo leaves the
/// view, and a by-input want goes with it.
#[test]
fn an_input_spent_elsewhere_is_dead() {
    let mut lc = lifecycle(1, Config::default());
    let a = next(&mut lc, s(0)).unwrap();
    lc.answered(a, ok(), s(0));
    let spent = steps(&lc, a);
    let events = lc.observed(
        &sighting(
            &lc,
            100,
            &[(
                spent.clone(),
                Seen::Spent {
                    height: 1,
                    by: thief().into(),
                },
            )],
        ),
        s(5),
    );
    assert!(
        matches!(&events[..], [Event::Dead { id, inputs, .. }] if *id == a && inputs.contains(&spent))
    );
    assert!(lc.is_settled());
    assert!(!lc.queue().channels().contains_key(&spent));
    assert!(
        !lc.queue().has_staged(),
        "pinned to the spent utxo: dropped"
    );
}

/// A by-id want is about the channel: after its tx dies it waits for the channel's next utxo.
#[test]
fn a_by_id_want_outlives_its_dead_tx() {
    let mut lc = lifecycle(0, Config::default());
    lc.edit(|q| {
        q.add_utxos(view([(1, 0)])).unwrap();
        q.propose_by_id(channel(1).keytag(), add(1)).unwrap();
    });
    let a = next(&mut lc, s(0)).unwrap();
    lc.answered(a, ok(), s(0));
    let seen = sighting(
        &lc,
        100,
        &[(
            input(1, 0),
            Seen::Spent {
                height: 1,
                by: thief().into(),
            },
        )],
    );
    lc.observed(&seen, s(5));
    assert!(lc.queue().has_staged());
    assert_eq!(next(&mut lc, s(5)), None, "nothing to build it on yet");
    lc.edit(|q| q.replace_utxos(view([(1, 1)])).unwrap());
    let b = next(&mut lc, s(5)).expect("built on the successor");
    assert_eq!(steps(&lc, b), input(1, 1));
}

#[test]
fn a_recheck_reads_presence_off_the_node() {
    let mut lc = lifecycle(1, Config::default());
    let a = next(&mut lc, s(0)).unwrap();
    lc.answered(a, ok(), s(0));
    let recheck = Config::default().recheck;
    assert!(lc.due_rechecks(recheck - s(1)).is_empty());
    assert_eq!(lc.due_rechecks(recheck), vec![a]);
    assert_eq!(
        lc.answered(a, rejected(Rejection::AlreadyKnown), recheck),
        vec![Event::StillThere { id: a }]
    );
    assert_eq!(
        lc.answered(a, ok(), recheck * 2),
        vec![Event::Rebroadcast { id: a }]
    );
    assert!(lc.due_rechecks(recheck * 2).is_empty());
}

/// Out of the mempool and refused back in: given up only once Floe's tip has moved two
/// blocks past without the tx in it. Its work goes back to staged.
#[test]
fn an_orphan_is_abandoned_once_blocks_pass_without_it() {
    let mut lc = lifecycle(1, Config::default());
    let a = next(&mut lc, s(0)).unwrap();
    lc.answered(a, ok(), s(0));
    let events = lc.answered(a, rejected(Rejection::Refused), s(20));
    assert!(matches!(events[..], [Event::Orphaned { id, .. }] if id == a));
    assert!(lc.due_rechecks(s(1000)).is_empty());

    assert!(lc.observed(&sighting(&lc, 100, &[]), s(25)).is_empty());
    assert!(lc.observed(&sighting(&lc, 101, &[]), s(30)).is_empty());
    assert_eq!(
        lc.observed(&sighting(&lc, 102, &[]), s(35)),
        vec![Event::Abandoned { id: a }]
    );
    assert!(lc.is_settled());
    assert!(lc.queue().has_staged());
}

#[test]
fn an_orphan_that_landed_after_all_goes_final() {
    let mut lc = lifecycle(1, Config::default());
    let a = next(&mut lc, s(0)).unwrap();
    lc.answered(a, ok(), s(0));
    lc.answered(a, rejected(Rejection::Refused), s(20));
    lc.observed(&sighting(&lc, 100, &[]), s(25));
    let events = lc.observed(&sighting(&lc, 103, &landed(&lc, a, 102)), s(30));
    assert!(
        matches!(events[..], [Event::InBlock { id, height: 102, .. }, Event::Final { id: f, .. }] if id == a && f == a),
        "{events:?}"
    );
}

/// Nothing forgets a tx the chain has not settled: forgetting one strands its steps.
#[test]
fn a_slow_tx_is_never_timed_out_or_stranded() {
    let mut lc = lifecycle(1, Config::default());
    let a = next(&mut lc, s(0)).unwrap();
    lc.answered(a, ok(), s(0));
    let hour = s(3600);
    lc.observed(&sighting(&lc, 100, &[]), hour);
    lc.answered(a, rejected(Rejection::AlreadyKnown), hour);
    assert_eq!(lc.sent_ids().collect::<Vec<_>>(), vec![a]);
    assert_eq!(lc.queue().pending_keytags(), [channel(1).keytag()].into());
    let events = lc.observed(&sighting(&lc, 101, &landed(&lc, a, 100)), hour + s(5));
    assert!(
        matches!(events[..], [Event::InBlock { id, .. }, Event::Final { id: f, .. }] if id == a && f == a),
        "{events:?}"
    );
}

/// Every sent tx is read from each sighting, whatever the others did.
#[test]
fn one_sighting_settles_every_tx_it_shows() {
    let mut lc = lifecycle(2, Config::default());
    let a = next(&mut lc, s(0)).unwrap();
    lc.answered(a, ok(), s(0));
    let b = next(&mut lc, s(0)).unwrap();
    lc.answered(b, ok(), s(0));
    let mut overrides = vec![(
        steps(&lc, a),
        Seen::Spent {
            height: 1,
            by: thief().into(),
        },
    )];
    overrides.extend(landed(&lc, b, 98));
    let events = lc.observed(&sighting(&lc, 100, &overrides), s(5));
    assert_eq!(events.len(), 3, "dead a, landed and final b: {events:?}");
    assert!(
        events
            .iter()
            .any(|e| matches!(e, Event::Final { id, .. } if *id == b))
    );
    assert!(lc.is_settled());
}

/// The limit shrinks by the reported gap (not a byte per retry), work is repicked under it,
/// and acceptance restores the configured limit.
#[test]
fn a_node_size_rejection_shrinks_the_limit_by_the_gap() {
    // Room for a few `Add`s per tx under the configured limit.
    let configured = one_will() * 3;
    let mut lc = lifecycle(0, Config::default());
    lc.edit(|q| {
        q.add_utxos(view((1..=12).map(|i| (i, 0)))).unwrap();
        let mut config = q.settings().build_config().clone();
        config.max_tx_size = configured;
        q.settings_mut().set_build_config(config);
        for i in 1..=12 {
            q.propose(input(i, 0), add(1)).unwrap();
        }
    });
    let a = next(&mut lc, s(0)).unwrap();
    let wills_a = lc.queue().in_flight_batch(&a).unwrap().wants().len();
    // The node measured it at twice its ceiling.
    let events = lc.answered(
        a,
        rejected(Rejection::Oversize {
            supplied: Some(2 * configured as u64),
            limit: Some(configured as u64),
        }),
        s(0),
    );
    let [Event::Oversize { limit, .. }] = events[..] else {
        panic!("{events:?}");
    };
    assert!(limit <= configured / 2, "{limit}");

    let b = next(&mut lc, s(0)).unwrap();
    let wills_b = lc.queue().in_flight_batch(&b).unwrap().wants().len();
    assert!(wills_b < wills_a, "{wills_a} -> {wills_b}");
    assert!(lc.tx(&b).unwrap().to_cbor().len() <= limit);

    lc.answered(b, ok(), s(0));
    let c = next(&mut lc, s(0)).unwrap();
    let wills_c = lc.queue().in_flight_batch(&c).unwrap().wants().len();
    assert!(
        wills_c > wills_b,
        "the configured limit is back: {wills_b} -> {wills_c}"
    );
}

/// One step too big can never shrink to fit: it is refused, not retried forever.
#[test]
fn a_single_step_too_big_is_refused() {
    let mut lc = lifecycle(1, Config::default());
    let a = next(&mut lc, s(0)).unwrap();
    let events = lc.answered(
        a,
        rejected(Rejection::Oversize {
            supplied: None,
            limit: None,
        }),
        s(0),
    );
    assert!(
        matches!(&events[..], [Event::Refused { id, dropped, .. }] if *id == a && dropped.wants().len() == 1)
    );
    assert!(!lc.queue().has_staged());
    assert!(lc.is_settled());
}

#[test]
fn a_refusal_drops_and_reports_the_work() {
    let mut lc = lifecycle(1, Config::default());
    let a = next(&mut lc, s(0)).unwrap();
    let events = lc.answered(a, rejected(Rejection::Refused), s(0));
    assert!(
        matches!(&events[..], [Event::Refused { id, message, .. }] if *id == a && message == "node says no")
    );
    assert!(!lc.queue().has_staged());
    assert_eq!(next(&mut lc, s(0)), None);
}

/// The node did not know an input: Floe says it is spent, so next in line is scrapped and the
/// spent utxo leaves the view.
#[test]
fn a_missing_input_spent_elsewhere_scraps_next_in_line() {
    let mut lc = lifecycle(1, Config::default());
    let a = next(&mut lc, s(0)).unwrap();
    lc.answered(
        a,
        rejected(Rejection::MissingInput(floe_dto_http::query::TxoRef {
            hash: [1; 32],
            index: 0,
        })),
        s(0),
    );
    assert_eq!(next(&mut lc, s(1)), None, "held while Floe is asked");
    assert!(lc.observe_due(s(0)));
    let spent = steps(&lc, a);
    assert!(lc.watch().contains(&spent));
    let events = lc.observed(
        &Sighting {
            tip: 100,
            utxos: [(
                to_txo_ref(&spent),
                Seen::Spent {
                    height: 1,
                    by: thief().into(),
                },
            )]
            .into(),
        },
        s(0),
    );
    assert!(
        matches!(&events[..], [Event::Scrapped { id, why: Scrap::InputsSpent(gone) }] if *id == a && gone.contains(&spent))
    );
    assert!(!lc.queue().channels().contains_key(&spent));
}

#[test]
fn a_missing_input_still_live_is_submitted_again() {
    let mut lc = lifecycle(1, Config::default());
    let a = next(&mut lc, s(0)).unwrap();
    lc.answered(
        a,
        rejected(Rejection::MissingInput(floe_dto_http::query::TxoRef {
            hash: [1; 32],
            index: 0,
        })),
        s(0),
    );
    let live = sighting(&lc, 100, &[]);
    assert!(lc.observed(&live, s(1)).is_empty());
    assert_eq!(next(&mut lc, s(1)), Some(a));
}

/// Never build on what a sent tx spends: neither its fuel nor its channel utxo.
#[test]
fn a_sent_tx_locks_its_inputs() {
    let mut lc = lifecycle(1, Config::default());
    let a = next(&mut lc, s(0)).unwrap();
    lc.answered(a, ok(), s(0));
    lc.edit(|q| q.propose(input(1, 0), add(7)).unwrap());
    assert_eq!(next(&mut lc, s(0)), None, "its channel is in flight");

    lc.edit(|q| {
        q.add_utxos(view([(2, 0)])).unwrap();
        q.propose(input(2, 0), add(7)).unwrap();
    });
    let b = next(&mut lc, s(0)).unwrap();
    assert!(inputs_of(&lc, a).is_disjoint(&inputs_of(&lc, b)));
}

#[test]
fn a_lifecycle_survives_a_serde_round_trip() {
    let mut lc = lifecycle(2, Config::default());
    let a = next(&mut lc, s(0)).unwrap();
    lc.answered(a, ok(), s(0));
    let b = next(&mut lc, s(0)).unwrap();
    let json = serde_json::to_string(&lc).unwrap();
    let mut back: Lifecycle = serde_json::from_str(&json).unwrap();
    assert_eq!(back.sent_ids().collect::<Vec<_>>(), vec![a]);
    assert_eq!(back.tx(&b).map(|t| t.id()), Some(b));
    assert_eq!(
        back.due_rechecks(s(0)),
        vec![a],
        "times are not carried: due at once"
    );
    back.set_fuel(fuel(10));
    assert_eq!(next(&mut back, s(0)), Some(b));
}

/// Once next in line is accepted, the next build is due at once, not after a poll: one tx at a
/// time must not mean one tx per poll.
#[test]
fn the_next_build_is_due_as_soon_as_the_last_is_accepted() {
    let mut lc = lifecycle(2, Config::default());
    let a = next(&mut lc, s(0)).unwrap();
    lc.answered(a, ok(), s(0));
    assert_eq!(lc.next_wakeup(), Some(Duration::ZERO));
    let b = next(&mut lc, s(0)).unwrap();
    lc.answered(b, ok(), s(0));
    assert_eq!(next(&mut lc, s(0)), None, "nothing left to build");
    assert_ne!(
        lc.next_wakeup(),
        Some(Duration::ZERO),
        "and no spinning on it"
    );
}

/// `txs()` names each held tx's stage and what it carries.
#[test]
fn txs_report_each_stage() {
    let mut lc = lifecycle(1, Config::default());
    assert!(lc.txs().is_empty());
    let a = next(&mut lc, s(0)).unwrap();
    let held = lc.txs();
    assert_eq!(held.len(), 1);
    assert_eq!(held[0].id, a);
    assert_eq!(held[0].stage, TxStage::NextInLine { signed: false });
    assert_eq!(held[0].batch.wants().len(), 1);
    lc.signed();
    assert_eq!(lc.txs()[0].stage, TxStage::NextInLine { signed: true });

    lc.answered(a, ok(), s(0));
    assert_eq!(lc.txs()[0].stage, TxStage::Mempool);
    assert_eq!(lc.txs()[0].batch.wants().len(), 1);

    lc.observed(&sighting(&lc, 100, &landed(&lc, a, 100)), s(5));
    // Depth 0 of 1: still in a block.
    assert_eq!(lc.txs()[0].stage, TxStage::Block { height: 100 });
}

#[test]
fn txs_report_an_orphan() {
    let mut lc = lifecycle(1, Config::default());
    let a = next(&mut lc, s(0)).unwrap();
    lc.answered(a, ok(), s(0));
    lc.answered(a, rejected(Rejection::Refused), s(20));
    assert_eq!(lc.txs()[0].stage, TxStage::Orphan);
}

#[test]
fn finalize_seen_carries_the_batch() {
    let mut lc = lifecycle(1, Config::default());
    let a = next(&mut lc, s(0)).unwrap();
    lc.answered(a, ok(), s(0));
    let event = lc.finalize_seen(a).unwrap();
    assert!(matches!(&event, Event::Final { id, done } if *id == a && done.wants().len() == 1));
    assert!(lc.txs().is_empty());
}
