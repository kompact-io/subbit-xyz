/// TODO :: Rationalize this file
/// It is a mixture of cardano/ floe/ subbit logic (but not all of it)
use std::collections::{BTreeMap, BTreeSet};

use floe_dto_http::query::{ChainPoint, ReadTxRequest, Utxo};
use subbit_core::Hash28;
use subbit_index_dto_http::{
    Channel, Channels, ConstantsExt, Item, Line, OutputReference, Point, Stagish,
};
use subbit_l1_dto::{Constants, Stage};

use subbit_floe::{ChannelSpec, parse_channel};

/// A single TxO's lineage-relevant fields, plus whatever spent it (if
/// anything).
#[derive(Debug, Clone)]
pub(crate) struct Parsed {
    pub(crate) txo_ref: OutputReference,
    pub(crate) created_at: Point,
    pub(crate) spent_by: Option<[u8; 32]>,
    pub(crate) constants: Constants,
    pub(crate) stake_hash: Option<Hash28>,
    pub(crate) stage: Stage,
    pub(crate) amount: u64,
}

pub(crate) fn chain_point_to_point(p: &ChainPoint) -> Point {
    let hash: [u8; 32] = p.hash.clone().try_into().unwrap_or([0; 32]);
    Point {
        slot: p.slot,
        hash: hash.into(),
        height: p.height,
    }
}

/// `None` for a `Utxo` that isn't a well-formed channel -- dropped
/// here, same as the README's "violating item... dropped from the
/// line": it never enters any partition, so it can't start or extend
/// one.
pub(crate) fn parse(utxo: &Utxo, spec: &ChannelSpec) -> Option<Parsed> {
    let parsed = parse_channel(utxo, spec).ok()?;
    Some(Parsed {
        txo_ref: OutputReference {
            tx_hash: utxo.txo_ref.hash.into(),
            index: utxo.txo_ref.index as u64,
        },
        created_at: chain_point_to_point(&utxo.block_ref),
        spent_by: utxo.spent_by,
        constants: parsed.constants,
        stake_hash: parsed.stake_hash.map(Hash28::from),
        stage: parsed.stage,
        amount: parsed.amount,
    })
}

fn to_stagish(stage: &Stage, amount: u64) -> Stagish {
    match stage {
        Stage::Opened { subbed } => Stagish::Opened {
            amount,
            subbed: *subbed,
        },
        Stage::Closed { subbed, elapse_at } => Stagish::Closed {
            amount,
            subbed: *subbed,
            elapse_at: elapse_at.as_millis() as u64,
        },
        Stage::Settled => Stagish::Settled,
    }
}

/// Parsed items keyed by their `(constants, stake_hash)` partition.
type Partitions = BTreeMap<(Constants, Option<Hash28>), Vec<Parsed>>;

fn partition(utxos: &[Utxo], spec: &ChannelSpec) -> Partitions {
    let mut by_key: Partitions = BTreeMap::new();
    for parsed in utxos.iter().filter_map(|u| parse(u, spec)) {
        by_key
            .entry((parsed.constants.clone(), parsed.stake_hash))
            .or_default()
            .push(parsed);
    }
    by_key
}

/// Links each TxO to its continuing output via `spent_by`: child
/// candidates are the other items created by the tx that spent it,
/// tie-broken by lowest output index (the "ordering" the README's
/// Process section calls for). Returns `(child, is_child)`.
fn link(
    by_ref: &BTreeMap<OutputReference, Parsed>,
) -> (
    BTreeMap<OutputReference, OutputReference>,
    BTreeSet<OutputReference>,
) {
    let mut outputs_of_tx: BTreeMap<[u8; 32], Vec<OutputReference>> = BTreeMap::new();
    for r in by_ref.keys() {
        outputs_of_tx
            .entry(r.tx_hash.to_bytes())
            .or_default()
            .push(*r);
    }

    let mut child: BTreeMap<OutputReference, OutputReference> = BTreeMap::new();
    let mut is_child: BTreeSet<OutputReference> = BTreeSet::new();
    for (r, item) in by_ref {
        let Some(spent_by) = item.spent_by else {
            continue;
        };
        let Some(candidates) = outputs_of_tx.get(&spent_by) else {
            continue;
        };
        if let Some(&best) = candidates.iter().min_by_key(|c| c.index) {
            child.insert(*r, best);
            is_child.insert(best);
        }
    }
    (child, is_child)
}

pub(crate) fn index_by_ref(items: Vec<Parsed>) -> BTreeMap<OutputReference, Parsed> {
    items.into_iter().map(|p| (p.txo_ref, p)).collect()
}

/// The spending tx hashes of every well-formed item that is spent but
/// has no continuing child in its partition -- exactly the spends that
/// need an end-marker, and so exactly the ones whose block the caller
/// must resolve and pass to `reconstruct`.
pub fn spends_to_resolve(utxos: &[Utxo], spec: &ChannelSpec) -> BTreeSet<[u8; 32]> {
    partition(utxos, spec)
        .into_values()
        .flat_map(|items| marker_spends(&index_by_ref(items)))
        .collect()
}

/// Spending tx hashes of items in one partition that are spent with no
/// continuing child (shared linking logic with `build_lines`).
pub(crate) fn marker_spends(by_ref: &BTreeMap<OutputReference, Parsed>) -> BTreeSet<[u8; 32]> {
    let (child, _) = link(by_ref);
    by_ref
        .iter()
        .filter(|(r, _)| !child.contains_key(*r))
        .filter_map(|(_, item)| item.spent_by)
        .collect()
}

/// Builds every `Line` found among `items`, which must already share
/// one `(constants, stake_hash)` partition key.
///
/// Links via `link`; a chain's root is any item that isn't itself a
/// child.
///
/// Every change to a line is an item at a block, so nothing is
/// discarded. A chain whose tip is unspent is returned as-is. A chain
/// whose tip is spent with no continuing child gets an end-marker
/// appended: `Item { created_at: <block of the spending tx>, txo_ref:
/// <the spent tip>, stage }`, where `stage` is `Terminated` if the tip
/// was `Opened` (an anomaly, most likely a mutual spend), `Ended` if it
/// was `Closed`/`Settled` (a legitimate end).
///
/// `spends` maps spending tx hash -> block. A missing entry falls
/// back to `ledger_tip`. That is safe but imprecise: the spend happened
/// at or before the tip, so an overestimated block can, for a client
/// that truncates items after a rollback point, only cause the marker
/// to be dropped (and re-sent), never an orphaned marker kept.
pub(crate) fn build_lines(
    items: Vec<Parsed>,
    spends: &BTreeMap<[u8; 32], Point>,
    ledger_tip: Point,
) -> Vec<Line> {
    let by_ref = index_by_ref(items);
    let (child, is_child) = link(&by_ref);

    let roots: Vec<OutputReference> = by_ref
        .keys()
        .filter(|r| !is_child.contains(r))
        .copied()
        .collect();

    roots
        .into_iter()
        .map(|root| {
            let mut chain = vec![root];
            while let Some(&next) = child.get(chain.last().expect("just pushed")) {
                chain.push(next);
            }
            let tip_ref = *chain.last().expect("root always pushed");
            let tip = &by_ref[&tip_ref];

            let mut line: Vec<Item> = chain
                .into_iter()
                .map(|r| {
                    let item = &by_ref[&r];
                    Item {
                        created_at: item.created_at,
                        txo_ref: r,
                        stage: to_stagish(&item.stage, item.amount),
                    }
                })
                .collect();

            if let Some(spent_by) = tip.spent_by {
                let stage = match tip.stage {
                    Stage::Opened { .. } => Stagish::Terminated,
                    Stage::Closed { .. } | Stage::Settled => Stagish::Ended,
                };
                line.push(Item {
                    created_at: spends.get(&spent_by).copied().unwrap_or(ledger_tip),
                    txo_ref: tip_ref,
                    stage,
                });
            }
            Line(line)
        })
        .collect()
}

/// Reconstructs every channel's lineage from an already-fetched batch
/// of `Utxo`s (live or spent -- see `subbit_floe::search_history`'s own
/// doc) plus the ledger tip observed alongside them. Pure and
/// synchronous: no I/O, no `floe_client::Backend`, nothing wasm-unsafe
/// -- this is deliberately the reusable half of `build_channels` below,
/// so a consumer that already has `Utxo`/`ChainPoint` data by some
/// other means (e.g. `subbit-console`'s wasm build, handed JSON from
/// `floe-client`'s *separately built* wasm bundle over plain JS -- see
/// this crate's `[features]` doc on why that bundle is never a Cargo
/// dependency edge from in here) gets the exact same reconstruction
/// `build_channels` uses natively, without needing a live `Backend` at
/// all.
///
/// `spends` maps spending tx hash -> block, for the hashes
/// `spends_to_resolve` returns; see `build_lines` for the fallback when
/// an entry is missing.
pub fn reconstruct(
    utxos: Vec<Utxo>,
    spends: &BTreeMap<[u8; 32], Point>,
    ledger_tip: ChainPoint,
    spec: &ChannelSpec,
) -> Channels {
    let tip = chain_point_to_point(&ledger_tip);
    let channels = partition(&utxos, spec)
        .into_iter()
        .map(|((constants, delegation), items)| Channel {
            constants_ext: ConstantsExt {
                constants,
                delegation,
            },
            lines: build_lines(items, spends, tip),
        })
        .collect();

    Channels { tip, channels }
}

/// Fetches and reconstructs every channel at the subbit validator,
/// from any provider -- provider/asset/close_period filtering is the
/// server's job, not this one (`subbit_gate::index_output`'s own
/// doc), since this `Channels` may genuinely be provider-agnostic: more
/// than one provider's server can consume the same lineage report.
///
/// Resolves the block of every end-marker's spending tx with
/// `read_tx`; one that can't be found is left out (the ledger-tip
/// fallback applies) with a warning.
///
/// Generic over `impl floe_client::Backend`, not tied to `grpc::Client`
/// -- reusable against any transport. (Not reusable from `subbit-console`'s
/// wasm build specifically, though -- see `reconstruct`'s own doc for
/// why, and use that instead there.)
pub async fn build_channels(
    client: &mut impl floe_client::Backend,
    spec: &ChannelSpec,
) -> floe_client::Result<Channels> {
    let (utxos, ledger_tip) =
        subbit_floe::search_history(client, spec.validator_hash, None).await?;
    let mut spends = BTreeMap::new();
    for hash in spends_to_resolve(&utxos, spec) {
        match client.read_tx(ReadTxRequest { hash }).await? {
            Some(resp) => {
                spends.insert(hash, chain_point_to_point(&resp.tx.block_ref));
            }
            None => tracing::warn!(
                tx = %hex::encode(hash),
                "spending tx not found; end-marker falls back to the ledger tip"
            ),
        }
    }
    Ok(reconstruct(utxos, &spends, ledger_tip, spec))
}

#[cfg(test)]
mod tests {
    use subbit_core::{Duration, Hash32, Instant, Tag, VerifyingKey};
    use subbit_l1_dto::Asset;

    use super::*;

    fn dummy_constants() -> Constants {
        Constants::new(
            Tag::from(b"t".as_slice()),
            Asset::Lovelace,
            VerifyingKey::from([0u8; 32]),
            Hash28::from([0u8; 28]),
            Hash28::from([0u8; 28]),
            Duration::from_millis(0),
        )
    }

    fn hash32(b: u8) -> Hash32 {
        let mut h = [0u8; 32];
        h[0] = b;
        h.into()
    }

    fn txo(tx: u8, index: u64) -> OutputReference {
        OutputReference {
            tx_hash: hash32(tx),
            index,
        }
    }

    fn item(tx: u8, index: u64, spent_by: Option<u8>, stage: Stage, amount: u64) -> Parsed {
        Parsed {
            txo_ref: txo(tx, index),
            created_at: Point {
                slot: tx as u64,
                hash: hash32(0),
                height: tx as u64,
            },
            spent_by: spent_by.map(|b| hash32(b).to_bytes()),
            constants: dummy_constants(),
            stake_hash: None,
            stage,
            amount,
        }
    }

    #[test]
    fn single_open_line_stays_open() {
        let lines = build(
            vec![item(1, 0, None, Stage::Opened { subbed: 0 }, 500)],
            &BTreeMap::new(),
        );
        assert_eq!(lines.len(), 1);
        assert_eq!(lines[0].0.len(), 1);
        assert_eq!(
            lines[0].0[0].stage,
            Stagish::Opened {
                amount: 500,
                subbed: 0
            }
        );
    }

    #[test]
    fn continuation_via_spent_by_extends_the_line() {
        let items = vec![
            item(1, 0, Some(2), Stage::Opened { subbed: 0 }, 100),
            item(2, 0, None, Stage::Opened { subbed: 50 }, 150),
        ];
        let lines = build(items, &BTreeMap::new());
        assert_eq!(lines.len(), 1);
        assert_eq!(lines[0].0.len(), 2);
        assert_eq!(lines[0].0[0].txo_ref, txo(1, 0));
        assert_eq!(lines[0].0[1].txo_ref, txo(2, 0));
        assert_eq!(
            lines[0].0[1].stage,
            Stagish::Opened {
                amount: 150,
                subbed: 50
            }
        );
    }

    fn ledger_tip() -> Point {
        block(1000)
    }

    fn build(items: Vec<Parsed>, spends: &BTreeMap<[u8; 32], Point>) -> Vec<Line> {
        build_lines(items, spends, ledger_tip())
    }

    fn closed() -> Stage {
        Stage::Closed {
            subbed: 0,
            elapse_at: Instant::from_millis(0),
        }
    }

    fn block(n: u64) -> Point {
        Point {
            slot: n,
            hash: hash32(0xee),
            height: n,
        }
    }

    fn spends_at(tx: u8, n: u64) -> BTreeMap<[u8; 32], Point> {
        BTreeMap::from([(hash32(tx).to_bytes(), block(n))])
    }

    #[test]
    fn spend_with_no_continuation_from_opened_appends_terminated_marker() {
        // tx 2 spent the channel but created no recognizable continuing output.
        let items = vec![
            item(1, 0, Some(3), Stage::Opened { subbed: 0 }, 100),
            item(3, 0, Some(2), Stage::Opened { subbed: 5 }, 100),
        ];
        let lines = build(items, &spends_at(2, 77));
        assert_eq!(lines.len(), 1);
        let l = &lines[0].0;
        assert_eq!(l.len(), 3, "history is kept");
        assert_eq!(l[0].txo_ref, txo(1, 0));
        assert_eq!(l[1].txo_ref, txo(3, 0));
        assert_eq!(l[2].txo_ref, txo(3, 0));
        assert_eq!(l[2].stage, Stagish::Terminated);
        assert_eq!(l[2].created_at, block(77));
    }

    #[test]
    fn spent_closed_tip_gets_ended_marker() {
        let items = vec![
            item(1, 0, Some(2), Stage::Opened { subbed: 0 }, 100),
            item(2, 0, Some(9), closed(), 100),
        ];
        let lines = build(items, &spends_at(9, 42));
        let l = &lines[0].0;
        assert_eq!(l.len(), 3);
        assert!(matches!(l[1].stage, Stagish::Closed { .. }));
        assert_eq!(l[2].stage, Stagish::Ended);
        assert_eq!(l[2].txo_ref, txo(2, 0));
        assert_eq!(l[2].created_at, block(42));
    }

    #[test]
    fn spent_settled_tip_gets_ended_marker() {
        let items = vec![item(1, 0, Some(2), Stage::Settled, 100)];
        let lines = build(items, &spends_at(2, 50));
        let l = &lines[0].0;
        assert_eq!(l.len(), 2);
        assert_eq!(l[0].stage, Stagish::Settled);
        assert_eq!(l[1].stage, Stagish::Ended);
        assert_eq!(l[1].created_at, block(50));
    }

    #[test]
    fn unspent_closed_tip_has_no_marker() {
        let lines = build(vec![item(1, 0, None, closed(), 100)], &BTreeMap::new());
        assert_eq!(lines[0].0.len(), 1);
        assert!(matches!(lines[0].0[0].stage, Stagish::Closed { .. }));
    }

    #[test]
    fn missing_spend_entry_falls_back_to_ledger_tip() {
        let items = vec![item(1, 0, Some(2), Stage::Settled, 100)];
        let lines = build(items, &BTreeMap::new());
        let l = &lines[0].0;
        assert_eq!(l[1].stage, Stagish::Ended);
        assert_eq!(l[1].created_at, ledger_tip());
    }

    #[test]
    fn marker_spends_are_only_unlinked_spent_items() {
        let by_ref = index_by_ref(vec![
            // linked: spent by tx 2, which created a child
            item(1, 0, Some(2), Stage::Opened { subbed: 0 }, 100),
            // spent, no child: needs a marker (tx 9)
            item(2, 0, Some(9), closed(), 100),
            // unspent: no marker
            item(5, 0, None, Stage::Opened { subbed: 0 }, 100),
            // spent, no child (tx 8)
            item(6, 0, Some(8), Stage::Settled, 100),
        ]);
        assert_eq!(
            marker_spends(&by_ref),
            BTreeSet::from([hash32(9).to_bytes(), hash32(8).to_bytes()])
        );
    }

    #[test]
    fn mimic_tie_break_picks_the_lowest_output_index() {
        let items = vec![
            item(1, 0, Some(2), Stage::Opened { subbed: 0 }, 100),
            // Two outputs of tx 2 both match this partition -- the mimic
            // case. Lowest index wins as the genuine continuation; the
            // other starts its own, independent line.
            item(2, 1, None, Stage::Opened { subbed: 0 }, 999),
            item(2, 0, None, Stage::Opened { subbed: 10 }, 200),
        ];
        let lines = build(items, &BTreeMap::new());
        assert_eq!(lines.len(), 2);
        let genuine = lines
            .iter()
            .find(|l| l.0.len() == 2)
            .expect("the continued line");
        assert_eq!(genuine.0[1].txo_ref, txo(2, 0));
        let mimic = lines
            .iter()
            .find(|l| l.0.len() == 1)
            .expect("the mimic's own line");
        assert_eq!(mimic.0[0].txo_ref, txo(2, 1));
    }
}
