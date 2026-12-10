//! Provider-admin actions (`Sub`/`Settle`/`Claim`), gated at runtime by
//! `Config::provider_mode`.

use cardano_sdk::Input;
use subbit_core::{Iou, Signature};
use subbit_l1_dto::Stage;
use subbit_tx::step::Want;

use crate::{Ctx, Error};

/// `step` is `Want::label()`.
#[derive(Debug, Clone, PartialEq, Eq, serde::Serialize)]
pub struct ClaimOutcome {
    pub keytag: String,
    pub tx_oref: Input,
    pub step: &'static str,
}

/// One channel's result from `claim_rows`/`claim_lines`: what was queued, or why not.
#[derive(Debug, Clone, serde::Serialize)]
pub struct ClaimRow {
    pub keytag: String,
    pub tx_oref: Option<String>,
    pub queued: Option<&'static str>,
    pub error: Option<String>,
}

impl Ctx {
    /// `tx_oref` if given (targets a channel the queue doesn't know yet), else
    /// every queue-known channel matching `keytag`; several is legitimate.
    fn resolve(&self, keytag: &str, tx_oref: Option<Input>) -> Vec<Input> {
        match tx_oref {
            Some(input) => vec![input],
            None => self
                .queue_txos()
                .iter()
                .filter(|(_, channel)| {
                    let found = channel.constants().iou_key().to_string()
                        + &channel.constants().tag().to_string();
                    found == keytag
                })
                .map(|(input, _)| input.clone())
                .collect(),
        }
    }

    /// Stages `want` against exactly one resolved channel; zero or several is
    /// an error (pass `tx_oref` to disambiguate).
    fn stage_one(
        &mut self,
        keytag: &str,
        tx_oref: Option<Input>,
        want: Want,
    ) -> Result<ClaimOutcome, Error> {
        self.require_provider_mode()?;
        let mut matches = self.resolve(keytag, tx_oref);
        let tx_oref = match matches.len() {
            0 => {
                return Err(Error::Queue(format!(
                    "keytag={keytag} isn't a locally-known channel"
                )));
            }
            1 => matches.remove(0),
            n => {
                return Err(Error::Queue(format!(
                    "keytag={keytag} matches {n} locally-known channels -- pass tx_oref directly to disambiguate"
                )));
            }
        };
        let step = want.label();
        self.queue_propose(tx_oref.clone(), want)?;
        Ok(ClaimOutcome {
            keytag: keytag.to_string(),
            tx_oref,
            step,
        })
    }

    /// No stage check beyond `queue_propose`'s.
    pub fn sub(
        &mut self,
        keytag: &str,
        tx_oref: Option<Input>,
        amount: u64,
        signature: Signature,
    ) -> Result<ClaimOutcome, Error> {
        self.editable()?;
        self.stage_one(
            keytag,
            tx_oref,
            Want::Sub {
                iou: Iou::new(amount, signature),
            },
        )
    }

    /// No stage check beyond `queue_propose`'s.
    pub fn settle(
        &mut self,
        keytag: &str,
        tx_oref: Option<Input>,
        amount: u64,
        signature: Signature,
    ) -> Result<ClaimOutcome, Error> {
        self.editable()?;
        self.stage_one(
            keytag,
            tx_oref,
            Want::Settle {
                iou: Iou::new(amount, signature),
            },
        )
    }

    /// Provider mode off fails the whole call; an unclaimable channel is just its row.
    pub fn claim_rows(
        &mut self,
        keytag: &str,
        tx_oref: Option<Input>,
        amount: u64,
        signature: Signature,
    ) -> Result<Vec<ClaimRow>, Error> {
        self.editable()?;
        self.require_provider_mode()?;
        Ok(self
            .claim(keytag, tx_oref, amount, signature)
            .into_iter()
            .map(|r| match r {
                Ok(o) => ClaimRow {
                    keytag: o.keytag,
                    tx_oref: Some(o.tx_oref.to_string()),
                    queued: Some(o.step),
                    error: None,
                },
                Err(e) => ClaimRow {
                    keytag: keytag.to_string(),
                    tx_oref: None,
                    queued: None,
                    error: Some(e.to_string()),
                },
            })
            .collect())
    }

    /// Lines are `keytag,tx_oref,amount,signature`; blank lines skipped, empty
    /// `tx_oref` resolved from the keytag. A malformed line fails the whole
    /// call before anything is queued.
    pub fn claim_lines(&mut self, text: &str) -> Result<Vec<ClaimRow>, Error> {
        self.editable()?;
        let mut rows = Vec::new();
        for (n, line) in text
            .lines()
            .enumerate()
            .filter(|(_, l)| !l.trim().is_empty())
        {
            let bad = || {
                Error::Queue(format!(
                    "line {}: expected `keytag,tx_oref,amount,signature`",
                    n + 1
                ))
            };
            let [keytag, tx_oref, amount, signature] =
                line.trim().split(',').map(str::trim).collect::<Vec<_>>()[..]
            else {
                return Err(bad());
            };
            let tx_oref = (!tx_oref.is_empty())
                .then(|| tx_oref.parse::<Input>())
                .transpose()
                .map_err(|_| bad())?;
            let amount = amount.parse().map_err(|_| bad())?;
            let signature = signature.parse().map_err(|_| bad())?;
            rows.extend(self.claim_rows(keytag, tx_oref, amount, signature)?);
        }
        Ok(rows)
    }

    /// Per matching channel: `Opened` gets `Sub`, `Closed` gets `Settle`,
    /// `Settled` is skipped. Like `subbit_claim::decide` minus its economic
    /// thresholds and line-safety check: an admin forcing it through.
    pub fn claim(
        &mut self,
        keytag: &str,
        tx_oref: Option<Input>,
        amount: u64,
        signature: Signature,
    ) -> Vec<Result<ClaimOutcome, Error>> {
        if let Err(e) = self.require_provider_mode() {
            return vec![Err(e)];
        }
        let matches = self.resolve(keytag, tx_oref);
        if matches.is_empty() {
            return vec![Err(Error::Queue(format!(
                "keytag={keytag} isn't a locally-known channel"
            )))];
        }
        matches
            .into_iter()
            .map(|input| {
                let stage = self
                    .queue_txos()
                    .get(&input)
                    .map(|channel| channel.variables().stage().clone());
                let want = match stage {
                    Some(Stage::Opened { .. }) => Want::Sub {
                        iou: Iou::new(amount, signature),
                    },
                    Some(Stage::Closed { .. }) => Want::Settle {
                        iou: Iou::new(amount, signature),
                    },
                    Some(Stage::Settled) => {
                        return Err(Error::Queue(format!(
                            "tx_oref={input} is already Settled -- nothing to claim"
                        )));
                    }
                    None => {
                        return Err(Error::Queue(format!(
                            "tx_oref={input} vanished from the queue mid-claim"
                        )));
                    }
                };
                let step = want.label();
                self.queue_propose(input.clone(), want)?;
                Ok(ClaimOutcome {
                    keytag: keytag.to_string(),
                    tx_oref: input,
                    step,
                })
            })
            .collect()
    }
}

#[cfg(test)]
pub(crate) mod tests {
    use super::*;
    use cardano_sdk::{Address, Hash, NetworkId, Output, address::kind};
    use std::collections::BTreeMap;
    use subbit_core::{Duration, Hash28, Tag, TagTbs, VerifyingKey};
    use subbit_l1_dto::Asset;
    use subbit_tx::{
        Channel, NetworkParameters, Variables,
        queue::{BuildConfig, Queue},
    };

    fn network_id() -> NetworkId {
        NetworkParameters::for_network("preprod")
            .unwrap()
            .network_id
    }

    /// Every test channel's `iou_key`; real Ed25519, so `try_verify` passes.
    fn iou_keypair() -> ([u8; 64], VerifyingKey) {
        let (sk, pk) = cryptoxide::ed25519::keypair(&[7u8; 32]);
        (sk, VerifyingKey::from(pk))
    }

    fn sign(tag_byte: u8, amount: u64) -> Signature {
        let (sk, _) = iou_keypair();
        let tbs = TagTbs::new(Tag::from(vec![tag_byte]), amount).to_vec();
        Signature::new(cryptoxide::ed25519::signature(&tbs, &sk))
    }

    fn constants(tag_byte: u8) -> subbit_l1_dto::Constants {
        subbit_l1_dto::Constants::new(
            Tag::from(vec![tag_byte]),
            Asset::Lovelace,
            iou_keypair().1,
            Hash28::from([2u8; 28]),
            Hash28::from([3u8; 28]),
            Duration::from_secs(900),
        )
    }

    /// Shaped as a real channel utxo: datum round-tripped into `PlutusData`.
    fn output_for(channel: &Channel) -> Output {
        let address: Address<kind::Any> = subbit_tx::validator::address(network_id(), None).into();
        let bytes = minicbor::to_vec(channel.datum()).expect("encode datum");
        let data: cardano_sdk::PlutusData =
            minicbor_old::decode(&bytes).expect("datum round-trips into PlutusData");
        Output::new(address, channel.buffered_value()).with_datum(data)
    }

    fn queue_from_outputs(utxos: BTreeMap<Input, Output>) -> Queue {
        let mut queue = Queue::new(
            NetworkParameters::for_network("preprod").unwrap(),
            BuildConfig::default(),
        );
        queue
            .add_utxos(utxos)
            .expect("test utxos always parse as channels");
        queue
    }

    pub(crate) fn ctx_with_channels(channels: Vec<(u8, Variables)>) -> Ctx {
        let utxos: BTreeMap<Input, Output> = channels
            .into_iter()
            .enumerate()
            .map(|(i, (tag_byte, variables))| {
                let channel = Channel::new(constants(tag_byte), variables);
                let input = Input::new(Hash::<32>::from([i as u8; 32]), 0);
                (input, output_for(&channel))
            })
            .collect();
        Ctx::test_with_queue(queue_from_outputs(utxos))
    }

    pub(crate) fn keytag(tag_byte: u8) -> String {
        constants(tag_byte).iou_key().to_string() + &constants(tag_byte).tag().to_string()
    }

    pub(crate) fn opened(amount: u64) -> Variables {
        Variables::new(amount, Stage::Opened { subbed: 0 })
    }

    fn closed(amount: u64) -> Variables {
        Variables::new(
            amount,
            Stage::Closed {
                subbed: 0,
                elapse_at: subbit_core::Instant::from_secs(0),
            },
        )
    }

    #[test]
    fn queue_view_lists_close_and_add_even_though_close_has_no_will_yet() {
        let mut ctx = ctx_with_channels(vec![(1, opened(5_000_000)), (2, opened(1))]);
        ctx.queue_propose_by_id(keytag(1), Want::Close).unwrap();
        ctx.queue_propose_by_id(keytag(2), Want::Add { amount: 2_000_000 })
            .unwrap();

        assert!(
            ctx.queue_wills().len() < 2,
            "wills() can't resolve the Close"
        );
        let actions = ctx.tx_view(0).queue.actions;
        assert_eq!(actions.len(), 2);
        let close = actions.iter().find(|a| a.action == "Close").unwrap();
        assert_eq!(
            (
                close.channel.as_str(),
                close.amount_text.as_deref(),
                close.live
            ),
            (keytag(1).as_str(), None, true)
        );
        let add = actions.iter().find(|a| a.action == "Add").unwrap();
        assert_eq!(add.amount_text.as_deref(), Some("2 ₳"));
    }

    #[test]
    fn a_second_action_on_a_channel_replaces_the_first_and_says_so() {
        let mut ctx = ctx_with_channels(vec![(1, opened(5_000_000))]);
        assert_eq!(
            ctx.queue_want(&keytag(1), Want::Add { amount: 1 }).unwrap(),
            None
        );
        assert_eq!(
            ctx.queue_want(&keytag(1), Want::Close).unwrap(),
            Some("Add")
        );
        let actions = ctx.tx_view(0).queue.actions;
        assert_eq!((actions.len(), actions[0].action), (1, "Close"));
    }

    #[test]
    fn queue_drop_action_removes_only_that_channels_actions() {
        let mut ctx = ctx_with_channels(vec![(1, opened(5_000_000)), (2, opened(1))]);
        ctx.queue_propose_by_id(keytag(1), Want::Close).unwrap();
        ctx.queue_propose_by_id(keytag(2), Want::Add { amount: 1 })
            .unwrap();
        assert_eq!(ctx.queue_drop_action(&keytag(1)), 1);
        assert_eq!(ctx.queue_drop_action(&keytag(1)), 0);
        let left = ctx.tx_view(0).queue.actions;
        assert_eq!((left.len(), left[0].action), (1, "Add"));
    }

    #[test]
    fn claim_lines_parses_batches_and_names_a_bad_line() {
        let mut ctx = ctx_with_channels(vec![(1, opened(5_000_000)), (2, opened(5_000_000))]);
        let sig = |n| sign(n, 1_000).to_string();
        let text = format!(
            "{},,1000,{}\n\n{},,1000,{}\n",
            keytag(1),
            sig(1),
            keytag(2),
            sig(2)
        );
        let rows = ctx.claim_lines(&text).unwrap();
        assert_eq!(rows.len(), 2);
        assert!(
            rows.iter()
                .all(|r| r.queued == Some("Sub") && r.error.is_none())
        );

        let err = ctx
            .claim_lines("only,three,fields")
            .unwrap_err()
            .to_string();
        assert!(err.contains("line 1"), "{err}");
        let unknown = ctx.claim_lines(&format!("nope,,1,{}", sig(1))).unwrap();
        assert!(unknown[0].error.is_some() && unknown[0].queued.is_none());
    }

    #[test]
    fn claim_picks_sub_for_an_opened_channel() {
        let mut ctx = ctx_with_channels(vec![(1, opened(5_000_000))]);
        let results = ctx.claim(&keytag(1), None, 1_000, sign(1, 1_000));
        assert_eq!(results.len(), 1);
        let outcome = results[0].as_ref().expect("should stage");
        assert_eq!(outcome.step, "Sub");
    }

    #[test]
    fn claim_picks_settle_for_a_closed_channel() {
        let mut ctx = ctx_with_channels(vec![(1, closed(5_000_000))]);
        let results = ctx.claim(&keytag(1), None, 1_000, sign(1, 1_000));
        assert_eq!(results.len(), 1);
        let outcome = results[0].as_ref().expect("should stage");
        assert_eq!(outcome.step, "Settle");
    }

    #[test]
    fn claim_stages_every_match_in_the_same_queue() {
        // Two channels sharing a keytag (reopened lineage): both staged, each
        // with its own step.
        let ctx_input = |i: u8| Input::new(Hash::<32>::from([i; 32]), 0);
        let utxos = BTreeMap::from([
            (
                ctx_input(1),
                output_for(&Channel::new(constants(1), opened(1_000_000))),
            ),
            (
                ctx_input(2),
                output_for(&Channel::new(constants(1), closed(2_000_000))),
            ),
        ]);
        let mut ctx = Ctx::test_with_queue(queue_from_outputs(utxos));

        let results = ctx.claim(&keytag(1), None, 1_000, sign(1, 1_000));
        assert_eq!(results.len(), 2, "both matches must be staged");
        let mut steps: Vec<&str> = results
            .iter()
            .map(|r| r.as_ref().expect("should stage").step)
            .collect();
        steps.sort();
        assert_eq!(steps, ["Settle", "Sub"]);
        assert_eq!(
            ctx.queue_wills().len(),
            2,
            "both wills land in the same queue/tx"
        );
    }

    #[test]
    fn claim_reports_an_unknown_keytag() {
        let mut ctx = Ctx::default();
        let results = ctx.claim("no-such-keytag", None, 1_000, sign(1, 1_000));
        assert_eq!(results.len(), 1);
        assert!(results[0].is_err());
    }

    #[test]
    fn sub_and_settle_never_pick_a_stage_for_you() {
        // Unlike `claim`, `settle` doesn't inspect stage; the queue rejects it.
        let mut ctx = ctx_with_channels(vec![(1, opened(5_000_000))]);
        let err = ctx
            .settle(&keytag(1), None, 1_000, sign(1, 1_000))
            .expect_err("Settle on an Opened channel must be rejected");
        assert!(err.to_string().contains("Settle"));
    }

    #[test]
    fn sub_and_settle_require_an_unambiguous_match() {
        let ctx_input = |i: u8| Input::new(Hash::<32>::from([i; 32]), 0);
        let utxos = BTreeMap::from([
            (
                ctx_input(1),
                output_for(&Channel::new(constants(1), opened(1_000_000))),
            ),
            (
                ctx_input(2),
                output_for(&Channel::new(constants(1), opened(2_000_000))),
            ),
        ]);
        let mut ctx = Ctx::test_with_queue(queue_from_outputs(utxos));

        let err = ctx
            .sub(&keytag(1), None, 1_000, sign(1, 1_000))
            .expect_err("ambiguous keytag must be rejected without tx_oref");
        assert!(err.to_string().contains("matches 2"));
    }
}
