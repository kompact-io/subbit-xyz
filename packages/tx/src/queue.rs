use std::cmp;
use std::collections::{BTreeMap, BTreeSet};

use cardano_sdk::{
    Address, ChangeStrategy, Hash, Input, IsTransactionBodyState, Output, PlutusData, SlotBound,
    Transaction, Value, address::kind, cbor::ToCbor, transaction::state,
    transaction::state::ReadyForSigning,
};

use subbit_core::{Hash28, Instant};
use subbit_l1_dto::{Redeemer, Step};

use crate::{Bounds, Open, accounting, to_plutus_data, validator};
use crate::{
    Channel, FEE_BUFFER, Lovelace, NetworkParameters, Utxos,
    channel::FromOutputError,
    fuel,
    step::{self, Want, Will, WillCont, WillEol},
};

#[derive(Debug, Clone, thiserror::Error)]
pub enum Error {
    #[error("no channel utxo for this input")]
    MissingInput,
    #[error("output does not carry the subbit validator's own reference script")]
    NotReferenceScript,
    #[error(transparent)]
    Channel(#[from] FromOutputError),
    #[error(transparent)]
    Step(#[from] crate::step::Error),
}

#[derive(Debug, Clone, thiserror::Error)]
pub enum BuildError {
    #[error("reference script required when stepping channels")]
    MissingReference,
    #[error("change address required -- call set_change_address first")]
    MissingChangeAddress,
    #[error(transparent)]
    Fuel(#[from] fuel::SelectError),
    #[error("cannot balance tx: {0}")]
    Balancing(String),
    /// The batch runs a script but no plain utxo of at least `min` lovelace is free to back
    /// it. Usually transient: the wallet's only big-enough utxo is locked by one of its own
    /// in-flight txs and comes back (as change) once that tx lands.
    #[error("no collateral: no free plain utxo of at least {min} lovelace")]
    NoCollateral { min: u64 },
    #[error("nothing eligible to pick")]
    Empty,
    #[error("a pick is already pending -- build or unpick it first")]
    AlreadyPicked,
    #[error(
        "built tx ({actual}B) still exceeds max_tx_size ({limit}B) after exhausting backoff retries"
    )]
    Oversized { actual: usize, limit: usize },
}

#[derive(Debug, Clone)]
#[cfg_attr(feature = "serde", derive(serde::Serialize, serde::Deserialize))]
pub struct BuildConfig {
    pub max_tx_size: usize,
    pub min_collateral_value: u64,
    pub fee_buffer: Lovelace,
    /// If the scripts exceed the ExUnits budget, the next attempt's budget is
    /// `attempt_max * shrink_factor / 256`. (A size overrun shrinks by the overrun itself, see
    /// [`back_off`].) 0 turns both shrinks off: an overrun is an error.
    pub shrink_factor: u8,
    /// How many times `build` will shrink-and-retry (via `backoff`)
    pub retries: u8,
    /// How many fuel utxos the wallet at `Settings::fuel_address` keeps. A fuel utxo is
    /// a plain one of at least `fuel_lovelace`: enough to fuel a build and be its
    /// collateral. Each tx in flight locks the fuel it spends until it lands, so this is
    /// how many txs that wallet can have in flight at once.
    ///
    /// While the fuel passed to `build` holds fewer, the tx pays the wallet new ones out
    /// of what its channel inputs release (a `Sub`'s gain, a `Settle`'s payout), one
    /// `fuel_lovelace` each. Once it holds enough, it stops: everything else goes to the
    /// change address. A tx never spends fuel to make fuel, and one that releases nothing
    /// (an `Open`, an `Add`) pays nothing. 0 (the default) never tops up.
    ///
    /// The fuel passed to `build` leaves out what is in flight, so while txs are in
    /// flight the wallet can end up a few over.
    #[cfg_attr(feature = "serde", serde(default))]
    pub fuel_utxos: usize,
}

/// Cardano's protocol-wide `maxTxSize` -- unchanged since Alonzo,
/// identical on preprod and mainnet. The real, hard ceiling -- not a
/// usable default on its own; see `default_max_tx_size`.
pub const MAX_TX_SIZE: usize = 16_384;

/// Fixed slack on top of the one wallet witness `default_max_tx_size` already reserves,
/// covering the other costs `Accounting` deliberately has no opinion on (its own doc:
/// "no opinion on fuel, collateral, or change") -- one collateral input and one change
/// output, always present whenever any Will is in the batch, plus a few bytes of CBOR
/// integer-width rounding (e.g. the fee field crossing a byte-width boundary). Measured
/// live: a real claim batch still came in 4 bytes over with zero slack here; this is
/// deliberately generous rather than exact, same spirit as the witness margin itself.
const EXTRA_MARGIN: usize = 150;

/// Lovelace fuel selection reserves for the change output on top of `fee_buffer`. Every
/// build has one change output, and an ada-only output's min-UTxO is about 0.98 ADA, so
/// `fee_buffer` alone is not enough once the real fee approaches it: a saturated script
/// batch (near the ExUnits ceiling) cost about 2.02 ADA live (canary stage 4) and left
/// 977,980 lovelace of change against a 978,370 minimum, failing the build.
const MIN_CHANGE: Lovelace = 1_000_000;

/// The size `tx` will have once signed: what is built carries no key witnesses, and each
/// required signer adds one (canary: one per consumer whose Close or Add is in the batch).
/// The wallet's own witness is not counted here: [`default_max_tx_size`] reserves it.
/// Measured unsigned, a batch of 48 Opens and 16 consumer Wills passed this check and the
/// node refused it as over 16,384 bytes (endurance, 27 Nov).
fn signed_size(tx: &Transaction<ReadyForSigning>, signers: usize) -> usize {
    tx.to_cbor().len() + signers * step::vkey_witness_bytes()
}

/// The one size back-off: `attempt` shrunk by how far `supplied` overran `limit`, less 5% for
/// safety, and always by at least one byte. Both the local check in [`Queue::build_within`]
/// (the measured signed size) and a node's size rejection (the size it measured) use it:
/// every retry shrinks by the gap, never by a byte at a time. Never below 1.
pub fn back_off(attempt: usize, supplied: usize, limit: usize) -> usize {
    let scaled = attempt as u128 * limit as u128 * 95 / (supplied.max(1) as u128 * 100);
    (scaled as usize).clamp(1, attempt.saturating_sub(1).max(1))
}

pub fn default_max_tx_size() -> usize {
    MAX_TX_SIZE - step::vkey_witness_bytes() - EXTRA_MARGIN
}

impl Default for BuildConfig {
    fn default() -> Self {
        Self {
            max_tx_size: default_max_tx_size(),
            min_collateral_value: 4_000_000,
            fee_buffer: FEE_BUFFER,
            shrink_factor: 244,
            retries: 10,
            fuel_utxos: 0,
        }
    }
}

impl BuildConfig {
    /// Selects fuel inputs to cover whatever `produced` needs beyond
    /// `spent`, plus `fee_buffer`, plus `MIN_CHANGE` for the change output.
    fn select_fuel(
        &self,
        fuel: &Utxos,
        spent: &Value<u64>,
        produced: &Value<u64>,
    ) -> Result<Vec<Input>, BuildError> {
        let usable = usable_fuel(fuel);
        let mut required = produced.clone();
        required.with_lovelace(required.lovelace() + self.fee_buffer + MIN_CHANGE);
        let target = fuel::saturating_sub_value(&required, spent);
        Ok(fuel::select(&usable, &target)?)
    }

    /// One fuel utxo's worth: enough to be collateral, and to cover a fee and the change
    /// output when it is spent as fuel.
    pub fn fuel_lovelace(&self) -> Lovelace {
        self.min_collateral_value.max(self.fee_buffer + MIN_CHANGE)
    }

    /// How many fuel utxos a tx should pay the fuel wallet: what `fuel` is short of
    /// `fuel_utxos`, capped by what `released` (the lovelace the channel inputs give up,
    /// net of the channel outputs) can fund beyond the fee reserve.
    fn fuel_top_up(&self, fuel: &Utxos, released: Lovelace) -> usize {
        let piece = self.fuel_lovelace();
        let have = collateral_candidates(fuel)
            .values()
            .filter(|output| output.value().lovelace() >= piece)
            .count();
        let affordable = released.saturating_sub(self.fee_buffer + MIN_CHANGE) / piece;
        self.fuel_utxos
            .saturating_sub(have)
            .min(affordable as usize)
    }

    /// One plain utxo of at least `min_collateral_value` -- `[]` when
    /// no script runs at all (a pure `Open` batch), `NoCollateral` when
    /// a script runs and nothing qualifies.
    fn select_collateral(&self, has_wills: bool, fuel: &Utxos) -> Result<Vec<Input>, BuildError> {
        if !has_wills {
            return Ok(Vec::new());
        }
        collateral_candidates(fuel)
            .into_iter()
            .find(|(_, output)| output.value().lovelace() >= self.min_collateral_value)
            .map(|(input, _)| vec![input])
            .ok_or(BuildError::NoCollateral {
                min: self.min_collateral_value,
            })
    }
}

/// The slow-changing part of a `Queue`: network, policy, reference
/// script, change address. A `Queue` lives as long as its owner: only what the chain
/// showed (`utxos`/`channels`) is ever replaced, by `Queue::replace_utxos`. The staged and
/// in-flight batches are the queue's own record of what has been asked and sent.
#[derive(Debug, Clone)]
#[cfg_attr(feature = "serde", derive(serde::Serialize, serde::Deserialize))]
pub struct Settings {
    network_parameters: NetworkParameters,
    build_config: BuildConfig,
    reference_utxo: Option<(Input, Output)>,
    change_address: Option<Address<kind::Any>>,
    /// The paying wallet's own address, which `BuildConfig::fuel_utxos` keeps topped up
    /// with fuel utxos. Only needed when the change goes somewhere else (`subbit-claim`
    /// sends its change, proceeds included, to the provider's main wallet). Unset, no tx
    /// tops anything up.
    #[cfg_attr(feature = "serde", serde(default))]
    fuel_address: Option<Address<kind::Any>>,
}

impl Settings {
    pub fn new(network_parameters: NetworkParameters, build_config: BuildConfig) -> Self {
        Self {
            network_parameters,
            build_config,
            reference_utxo: None,
            change_address: None,
            fuel_address: None,
        }
    }

    pub fn network_parameters(&self) -> &NetworkParameters {
        &self.network_parameters
    }

    pub fn set_network_parameters(&mut self, network_parameters: NetworkParameters) {
        self.network_parameters = network_parameters;
    }

    pub fn build_config(&self) -> &BuildConfig {
        &self.build_config
    }

    pub fn set_build_config(&mut self, build_config: BuildConfig) {
        self.build_config = build_config;
    }

    pub fn set_reference_utxo(&mut self, input: Input, output: Output) -> Result<(), Error> {
        if output.script() != Some(&crate::VALIDATOR.script) {
            return Err(Error::NotReferenceScript);
        }
        self.reference_utxo = Some((input, output));
        Ok(())
    }

    pub fn reference_utxo(&self) -> Option<&(Input, Output)> {
        self.reference_utxo.as_ref()
    }

    pub fn clear_reference_utxo(&mut self) {
        self.reference_utxo = None;
    }

    pub fn set_change_address(&mut self, change_address: Address<kind::Any>) {
        self.change_address = Some(change_address);
    }

    pub fn change_address(&self) -> Option<&Address<kind::Any>> {
        self.change_address.as_ref()
    }

    pub fn clear_change_address(&mut self) {
        self.change_address = None;
    }

    pub fn set_fuel_address(&mut self, fuel_address: Address<kind::Any>) {
        self.fuel_address = Some(fuel_address);
    }

    pub fn fuel_address(&self) -> Option<&Address<kind::Any>> {
        self.fuel_address.as_ref()
    }
}

impl Default for Settings {
    fn default() -> Self {
        Self::new(
            NetworkParameters::for_network("preprod").expect("preprod always parses"),
            BuildConfig::default(),
        )
    }
}

#[derive(Debug, Clone, PartialEq, Eq, PartialOrd, Ord)]
#[cfg_attr(feature = "serde", derive(serde::Serialize, serde::Deserialize))]
pub enum Ref {
    ById(String),
    ByInput(Input),
}

/// What `Queue::forget_spent` did.
#[derive(Debug, Clone, Default, PartialEq)]
pub struct Forgotten {
    /// Channel utxos taken out of the view.
    pub channels: usize,
    /// Wants pinned to those utxos (`Ref::ByInput`), dropped with them.
    pub dropped: BTreeMap<Ref, Want>,
}

#[derive(Debug, Clone, Default, PartialEq)]
#[cfg_attr(feature = "serde", derive(serde::Serialize, serde::Deserialize))]
pub struct Batch {
    #[cfg_attr(feature = "serde", serde(with = "as_pairs"))]
    wants: BTreeMap<Ref, Want>,
    opens: BTreeMap<String, Open>,
}

impl Batch {
    fn is_empty(&self) -> bool {
        self.wants.is_empty() && self.opens.is_empty()
    }

    pub fn wants(&self) -> &BTreeMap<Ref, Want> {
        &self.wants
    }

    pub fn opens(&self) -> &BTreeMap<String, Open> {
        &self.opens
    }
}

/// What `pick` selected, plus the `Bounds` it was selected against and
/// the `Will`s derived for `batch.wants` at that moment -- all three
/// always set together, so they live together. `wills` is computed
/// once, here, not re-derived by every assembly step that needs it.
#[derive(Debug, Clone, Default)]
#[cfg_attr(feature = "serde", derive(serde::Serialize, serde::Deserialize))]
struct Picked {
    bounds: Bounds,
    /// Channel inputs `pick_within` was told to leave alone, kept for `build`'s re-picks.
    #[cfg_attr(feature = "serde", serde(default))]
    exclude: BTreeSet<Input>,
    #[cfg_attr(feature = "serde", serde(with = "as_pairs"))]
    wills: BTreeMap<Input, Will>,
    batch: Batch,
}

impl Picked {
    fn is_empty(&self) -> bool {
        self.batch.is_empty()
    }

    /// Total value of `wills`' own existing channel utxos, looked up
    /// in `utxos` (the caller's -- `Picked` doesn't own that map).
    fn spent(&self, utxos: &BTreeMap<Input, Output>) -> Value<u64> {
        self.wills.keys().filter_map(|input| utxos.get(input)).fold(
            Value::new(0),
            |mut acc, output| {
                acc.add(output.value());
                acc
            },
        )
    }
}

#[derive(Debug, Clone, Default)]
#[cfg_attr(feature = "serde", derive(serde::Serialize, serde::Deserialize))]
pub struct Queue {
    settings: Settings,
    #[cfg_attr(feature = "serde", serde(with = "as_pairs"))]
    utxos: BTreeMap<Input, Output>,
    #[cfg_attr(feature = "serde", serde(with = "as_pairs"))]
    channels: BTreeMap<Input, Channel>,
    batch: Batch,
    picked: Picked,
    #[cfg_attr(feature = "serde", serde(with = "as_pairs"))]
    in_flight: BTreeMap<Hash<32>, Batch>,
}

impl Queue {
    pub fn new(network_parameters: NetworkParameters, build_config: BuildConfig) -> Self {
        Self::from_settings(Settings::new(network_parameters, build_config))
    }

    pub fn from_settings(settings: Settings) -> Self {
        Self {
            settings,
            utxos: BTreeMap::new(),
            channels: BTreeMap::new(),
            batch: Batch::default(),
            picked: Picked::default(),
            in_flight: BTreeMap::new(),
        }
    }

    pub fn settings(&self) -> &Settings {
        &self.settings
    }

    pub fn settings_mut(&mut self) -> &mut Settings {
        &mut self.settings
    }

    pub fn add_utxos(&mut self, utxos: BTreeMap<Input, Output>) -> Result<(), Error> {
        let channels = channels_of(&utxos)?;
        self.channels.extend(channels);
        self.utxos.extend(utxos);
        Ok(())
    }

    /// Replaces what the chain showed: the utxo set, and the channels derived from it. This
    /// is how a refresh reaches a long-lived queue. Everything the queue holds on its own
    /// account is left alone: staged `Open`s and wants, what is in flight, the settings. A
    /// want whose utxo is gone stays staged: `pick` skips it and `evict_invalid` removes it.
    /// Anything picked but not yet built goes back to staged first.
    ///
    /// All or nothing: if an output is not a channel, the previous view is kept.
    pub fn replace_utxos(&mut self, utxos: BTreeMap<Input, Output>) -> Result<(), Error> {
        let channels = channels_of(&utxos)?;
        self.unpick();
        self.channels = channels;
        self.utxos = utxos;
        Ok(())
    }

    /// Drops every tracked channel for which `pred` returns false,
    /// along with any staged want against it -- resolved *before* the
    /// channel's removed, so a `Ref::ById` want currently backed by a
    /// dropped channel is caught too, not just a frozen `ByInput` one.
    pub fn keep_if(&mut self, pred: impl Fn(&Channel) -> bool) {
        let drop: Vec<Input> = self
            .channels
            .iter()
            .filter(|(_, c)| !pred(c))
            .map(|(i, _)| i.clone())
            .collect();
        let drop_set: std::collections::BTreeSet<&Input> = drop.iter().collect();
        let dead_refs: Vec<Ref> = self
            .batch
            .wants
            .keys()
            .filter(|r| {
                resolve_ref(r, &self.channels).is_some_and(|(input, _)| drop_set.contains(&input))
            })
            .cloned()
            .collect();

        for input in &drop {
            self.channels.remove(input);
            self.utxos.remove(input);
        }
        for r in dead_refs {
            self.batch.wants.remove(&r);
        }
    }

    pub fn channels(&self) -> &BTreeMap<Input, Channel> {
        &self.channels
    }

    /// A `Close`/`Elapse` staged want never resolves here (no real `bounds`
    /// is available before `pick`) -- it's still staged (see `has_staged`),
    /// just not representable as a concrete `Will` yet.
    pub fn wills(&self) -> BTreeMap<Input, Will> {
        wills_for(&self.batch.wants, &self.channels, &Bounds::default())
    }

    /// Whether anything is staged at all -- unlike `wills().is_empty()`,
    /// this doesn't go through per-want resolution, so a staged `Close`/
    /// `Elapse` (unresolvable without a real `bounds`, see `wills`'s own
    /// doc) still counts.
    /// Every queued want, by how it was paired (`Ref`) -- unlike `wills`,
    /// this includes a `Close`/`Elapse`, which has no `Will` until `pick`
    /// gives it real bounds.
    pub fn wants(&self) -> &BTreeMap<Ref, Want> {
        &self.batch.wants
    }

    pub fn has_staged(&self) -> bool {
        !self.batch.is_empty()
    }

    /// Keytags of every channel with work still in the queue: staged, picked, or in a
    /// submitted tx not yet finalized. Every failed submit puts its picks back, so a step
    /// leaves this set only by landing (`finalize`) or by being dropped as stale. A
    /// by-input want whose channel is no longer tracked has no keytag and is left out.
    pub fn pending_keytags(&self) -> BTreeSet<String> {
        let batches = [&self.batch, &self.picked.batch]
            .into_iter()
            .chain(self.in_flight.values());
        let mut keytags = BTreeSet::new();
        for batch in batches {
            keytags.extend(batch.opens.keys().cloned());
            keytags.extend(batch.wants.keys().filter_map(|r| match r {
                Ref::ById(keytag) => Some(keytag.clone()),
                Ref::ByInput(input) => self.channels.get(input).map(Channel::keytag),
            }));
        }
        keytags
    }

    /// Pairs `want` to this exact utxo -- see `Ref::ByInput`'s own doc.
    pub fn propose(&mut self, input: Input, want: Want) -> Result<(), Error> {
        self.propose_ref(Ref::ByInput(input), want)
    }

    /// Pairs `want` to whichever utxo currently backs the channel
    /// identified by `keytag` (`iou_key.to_string() + tag.to_string()`,
    /// same convention as `Channel::keytag`) -- re-resolved fresh at
    /// every `pick_at`, not frozen at propose time. See `Ref::ById`'s
    /// own doc.
    pub fn propose_by_id(&mut self, keytag: impl Into<String>, want: Want) -> Result<(), Error> {
        self.propose_ref(Ref::ById(keytag.into()), want)
    }

    /// Shared body of `propose`/`propose_by_id` -- also used directly
    /// by a caller (e.g. `Ctx::queue_refresh_txos`) re-staging wants
    /// it drained from a prior `Queue` against a freshly rebuilt one,
    /// preserving each want's original `Ref` kind rather than
    /// collapsing it to whatever input it last resolved to.
    pub fn propose_ref(&mut self, r: Ref, want: Want) -> Result<(), Error> {
        let (_, channel) = resolve_ref(&r, &self.channels).ok_or(Error::MissingInput)?;
        // No real `bounds` exists yet at propose time -- a `Close`/`Elapse`
        // that's otherwise legal for this channel's stage comes back
        // `Err(step::Error::Bound)` here (see `Channel::try_will`'s own
        // doc), which isn't a reason to refuse staging it; only a genuine
        // mismatch (wrong stage, bad IOU, ...) is.
        if let Err(boxed) = channel.clone().try_will(want.clone(), &Bounds::default())
            && !matches!(boxed.1, step::Error::Bound { .. })
        {
            return Err(boxed.1.into());
        }
        self.batch.wants.insert(r, want);
        Ok(())
    }

    /// Removes whichever staged want currently resolves to `input`,
    /// regardless of whether it was staged `ByInput` or `ById`.
    pub fn drop_intent(&mut self, input: &Input) -> Option<Want> {
        if let Some(want) = self.batch.wants.remove(&Ref::ByInput(input.clone())) {
            return Some(want);
        }
        let matching = self
            .batch
            .wants
            .keys()
            .find(|r| {
                matches!(r, Ref::ById(_))
                    && resolve_ref(r, &self.channels).is_some_and(|(i, _)| &i == input)
            })
            .cloned()?;
        self.batch.wants.remove(&matching)
    }

    /// Removes the want queued under exactly `r`.
    pub fn drop_want(&mut self, r: &Ref) -> Option<Want> {
        self.batch.wants.remove(r)
    }

    /// `inputs` were spent by a tx other than the one this queue built to spend them (a
    /// concurrent `Sub`, say). A spent utxo is gone whoever spent it, so it leaves the
    /// view now rather than at the next refresh. What that means for a want depends on how
    /// it was staged:
    ///
    /// - `Ref::ByInput` is pinned to that exact utxo, so it goes too, and is returned.
    /// - `Ref::ById` is about the channel, not the utxo, and the channel lives on in the
    ///   spender's output. It stays staged, resolving to nothing (so `pick` skips it)
    ///   until a refresh shows that successor, and is then built against it. Whether it
    ///   still applies to the channel's new state is `evict_invalid`'s call, as for any
    ///   want after a refresh.
    ///
    /// Inputs that are not channels (the wallet's fuel) are ignored.
    pub fn forget_spent(&mut self, inputs: &BTreeSet<Input>) -> Forgotten {
        let channels = inputs
            .iter()
            .filter(|input| {
                self.utxos.remove(*input);
                self.channels.remove(*input).is_some()
            })
            .count();
        let dropped = inputs
            .iter()
            .filter_map(|input| {
                let r = Ref::ByInput(input.clone());
                self.batch.wants.remove(&r).map(|want| (r, want))
            })
            .collect();
        Forgotten { channels, dropped }
    }

    pub fn drop_all_intents(&mut self) {
        self.batch.wants.clear();
    }

    /// Drops every staged want that no longer validates against the
    /// latest known channel state -- including a `Ref::ById` want
    /// whose identity no longer matches *any* tracked channel at all
    /// (the channel's genuinely gone), not just one whose exact input
    /// vanished.
    pub fn evict_invalid(&mut self) -> BTreeMap<Ref, Want> {
        let dead: Vec<Ref> = self
            .batch
            .wants
            .iter()
            .filter(|(r, want)| match resolve_ref(r, &self.channels) {
                None => true,
                // Same tolerance as `propose_ref`: a `Close`/`Elapse` only
                // pending on a `bounds` not yet known is not invalid.
                Some((_, channel)) => match channel
                    .clone()
                    .try_will((*want).clone(), &Bounds::default())
                {
                    Ok(_) => false,
                    Err(boxed) => !matches!(boxed.1, step::Error::Bound { .. }),
                },
            })
            .map(|(r, _)| r.clone())
            .collect();
        dead.into_iter()
            .filter_map(|r| self.batch.wants.remove(&r).map(|want| (r, want)))
            .collect()
    }

    pub fn opens(&self) -> &BTreeMap<String, Open> {
        &self.batch.opens
    }

    pub fn picked_wills(&self) -> BTreeMap<Input, Will> {
        self.picked.wills.clone()
    }

    pub fn picked_opens(&self) -> &BTreeMap<String, Open> {
        &self.picked.batch.opens
    }

    pub fn add_open(&mut self, open: Open) {
        let keytag = open.channel().constants().iou_key().to_string()
            + &open.channel().constants().tag().to_string();
        self.batch.opens.insert(keytag, open);
    }

    pub fn drop_open(&mut self, keytag: &str) -> Option<Open> {
        self.batch.opens.remove(keytag)
    }

    pub fn drop_all_opens(&mut self) {
        self.batch.opens.clear();
    }

    /// Drains the queue into `self.picked`, in strict priority order
    /// (`will_priority`, with every `Open` ranked below every `Will`
    /// kind -- new business is never as urgent as rescuing an
    /// existing channel), against `build_config`'s byte budget
    /// (`max_tx_size`, see `accounting::Accounting`) instead of a flat
    /// per-kind headcount: the first candidate that would push the
    /// running `Accounting::size` past that budget stops the drain
    /// right there (the batch is "saturated"), rather than skipping
    /// ahead to look for a smaller one that might still fit. Errors
    /// if a pick is already pending, or if nothing ends up eligible.
    pub fn pick(&mut self, bounds: Bounds) -> Result<(), BuildError> {
        let max_size = self.settings.build_config().max_tx_size;
        self.pick_within(bounds, max_size, &BTreeSet::new())
    }

    /// `pick` against an explicit byte budget, leaving out every want whose channel utxo is
    /// in `exclude` (inputs a tx already sent spends: they wait for its outcome).
    pub fn pick_within(
        &mut self,
        bounds: Bounds,
        max_size: usize,
        exclude: &BTreeSet<Input>,
    ) -> Result<(), BuildError> {
        self.pick_at(bounds, max_size, exclude.clone())
    }

    /// `pick`'s own body, against an explicit `max_size` rather than
    /// always reading `build_config().max_tx_size` -- the seam
    /// `build`'s own backoff loop re-picks through at a shrunk
    /// budget, without needing to mutate `settings` to do it.
    fn pick_at(
        &mut self,
        bounds: Bounds,
        max_size: usize,
        exclude: BTreeSet<Input>,
    ) -> Result<(), BuildError> {
        if !self.picked.is_empty() {
            return Err(BuildError::AlreadyPicked);
        }

        enum Candidate {
            // The `Ref` as originally staged, plus the `Input` it
            // resolves to *right now* -- resolved once here, at the
            // top of `pick_at`, and reused rather than re-resolved
            // (`self.channels` doesn't change within one `pick_at`
            // call).
            Will(Ref, Input, Will),
            Open(String),
        }

        // One rank past `will_priority`'s lowest (`End` = 5): every
        // Open is less urgent than any existing channel's own step.
        const OPEN_PRIORITY: u8 = 6;

        let mut candidates: Vec<(u8, Candidate)> = self
            .batch
            .wants
            .iter()
            .filter_map(|(r, want)| {
                let (input, channel) = resolve_ref(r, &self.channels)?;
                if exclude.contains(&input) {
                    return None;
                }
                // A `Close`/`Elapse` that needs a side of `bounds` the
                // caller didn't give comes back `Err` here (see
                // `Channel::try_will`'s own doc) and is simply never a
                // candidate -- it stays staged for a later `pick` whose
                // caller does supply one.
                let will = channel.clone().try_will(want.clone(), &bounds).ok()?;
                Some((
                    will_priority(&will),
                    Candidate::Will(r.clone(), input, will),
                ))
            })
            .chain(
                self.batch
                    .opens
                    .keys()
                    .map(|keytag| (OPEN_PRIORITY, Candidate::Open(keytag.clone()))),
            )
            .collect();
        candidates.sort_by(|a, b| {
            a.0.cmp(&b.0).then_with(|| match (&a.1, &b.1) {
                (Candidate::Will(_, xi, wa), Candidate::Will(_, yi, wb)) => {
                    match (sub_gain(wa), sub_gain(wb)) {
                        // Within the `Sub` priority tier, the batch's own byte budget
                        // caps how many fit -- so pick the most valuable ones first,
                        // not an arbitrary (if deterministic) Input order.
                        (Some(ga), Some(gb)) => gb.cmp(&ga).then_with(|| xi.cmp(yi)),
                        _ => xi.cmp(yi),
                    }
                }
                (Candidate::Open(x), Candidate::Open(y)) => x.cmp(y),
                (Candidate::Will(..), Candidate::Open(_)) => cmp::Ordering::Less,
                (Candidate::Open(_), Candidate::Will(..)) => cmp::Ordering::Greater,
            })
        });

        let mut accounting = accounting::Accounting::default();
        let mut picked_refs = Vec::new();
        let mut picked_keytags = Vec::new();
        // Tracked separately so a Close-only batch doesn't carry an unused lower (and
        // vice versa) -- see `Will::needs_upper`/`needs_lower`.
        let mut needs_upper = false;
        let mut needs_lower = false;

        for (_, candidate) in candidates {
            let fits = match &candidate {
                Candidate::Will(_, input, will) => {
                    let Some(channel) = self.channels.get(input) else {
                        continue;
                    };
                    let signer = will.signer(channel.constants());
                    accounting.try_add_will(will, signer, max_size)
                }
                Candidate::Open(keytag) => {
                    let Some(open) = self.batch.opens.get(keytag) else {
                        continue;
                    };
                    accounting.try_add_open(open, max_size)
                }
            };
            if !fits {
                break;
            }
            match candidate {
                Candidate::Will(r, _, will) => {
                    needs_upper |= will.needs_upper();
                    needs_lower |= will.needs_lower();
                    picked_refs.push(r);
                }
                Candidate::Open(keytag) => picked_keytags.push(keytag),
            }
        }

        // Evicted from `batch` straight into `picked` -- no window
        // where a want sits duplicated in both.
        let picked_wants: BTreeMap<Ref, Want> = picked_refs
            .into_iter()
            .filter_map(|r| self.batch.wants.remove(&r).map(|want| (r, want)))
            .collect();
        let picked_opens: BTreeMap<String, Open> = picked_keytags
            .into_iter()
            .filter_map(|keytag| self.batch.opens.remove(&keytag).map(|open| (keytag, open)))
            .collect();

        if picked_wants.is_empty() && picked_opens.is_empty() {
            return Err(BuildError::Empty);
        }

        let wills = wills_for(&picked_wants, &self.channels, &bounds);
        let picked_bounds = Bounds {
            lower: needs_lower.then_some(bounds.lower).flatten(),
            upper: needs_upper.then_some(bounds.upper).flatten(),
        };
        self.picked = Picked {
            bounds: picked_bounds,
            exclude,
            wills,
            batch: Batch {
                wants: picked_wants,
                opens: picked_opens,
            },
        };
        Ok(())
    }

    /// Undoes a pending `pick`, merging it back into the staged
    /// batch. Idempotent. Nothing here can go stale across the
    /// undo: `self.picked.batch` only ever holds the original bare
    /// `Want`s (never a resolved `Will`, and never a copy of the
    /// `bounds` they were resolved against -- those live only in
    /// `self.picked.wills`/`self.picked.bounds`, both dropped here
    /// along with the rest of `self.picked`). A re-staged `Close`/
    /// `Elapse` is exactly the value it was before picking; the next
    /// `pick` resolves it fresh, against whatever `bounds` that call
    /// supplies, not whatever was used last time.
    pub fn unpick(&mut self) {
        let picked = std::mem::take(&mut self.picked);
        self.batch.wants.extend(picked.batch.wants);
        self.batch.opens.extend(picked.batch.opens);
    }

    /// Assembles `self.picked` into one transaction, using
    /// `picked_bounds` as the tx's own validity interval verbatim,
    /// retrying against a shrunk budget (`BuildConfig::backoff`/
    /// `retries`) if the real, measured result is oversized -- see
    /// `build`'s own doc for why this exists as a loop around this.
    fn assemble(&self, fuel: &Utxos) -> Result<Transaction<ReadyForSigning>, BuildError> {
        if self.picked.is_empty() {
            return Err(BuildError::Empty);
        }
        let change_address = self
            .settings
            .change_address()
            .cloned()
            .ok_or(BuildError::MissingChangeAddress)?;

        let reference_utxo = self.settings.reference_utxo().cloned();
        let reference_inputs: Vec<Input> = reference_utxo.iter().map(|x| x.0.clone()).collect();
        if !self.picked.wills.is_empty() && reference_inputs.is_empty() {
            return Err(BuildError::MissingReference);
        }

        // `usable_fuel` deliberately allows a script-bearing utxo as fuel -- but the
        // reference-script utxo itself is already going in as a reference input above, and
        // amaru rejects a tx that spends the very utxo it also references. Only relevant
        // when the wallet paying fuel is the same one hosting the reference script.
        let fuel: Utxos = match &reference_utxo {
            Some((ref_input, _)) => fuel
                .iter()
                .filter(|(input, _)| *input != ref_input)
                .map(|(i, o)| (i.clone(), o.clone()))
                .collect(),
            None => fuel.clone(),
        };
        let fuel = &fuel;
        let build_config = self.settings.build_config();

        let mut outputs = self.tx_outputs();
        let spent = self.picked.spent(&self.utxos);
        let channel_lovelace: Lovelace = outputs.iter().map(|o| o.value().lovelace()).sum();
        // Fuel for later builds, paid out of what the channel inputs release (see
        // `BuildConfig::fuel_utxos`); the rest of that goes to the change address.
        if let Some(fuel_address) = self.settings.fuel_address() {
            let released = spent.lovelace().saturating_sub(channel_lovelace);
            let top_up = build_config.fuel_top_up(fuel, released);
            outputs.extend((0..top_up).map(|_| {
                Output::new(
                    fuel_address.clone(),
                    Value::new(build_config.fuel_lovelace()),
                )
            }));
        }
        let produced = outputs.iter().fold(Value::new(0), |mut acc, output| {
            acc.add(output.value());
            acc
        });
        let fuel_inputs = build_config.select_fuel(fuel, &spent, &produced)?;
        let collaterals = build_config.select_collateral(!self.picked.wills.is_empty(), fuel)?;

        let inputs: Vec<_> = self
            .tx_inputs()
            .into_iter()
            .map(|(input, data)| (input, Some(data)))
            .chain(fuel_inputs.iter().map(|i| (i.clone(), None)))
            .collect();
        let specified_signatories = self.tx_signers();
        let (lower_bound, upper_bound) = self.validity_interval();

        // Only inputs actually used in this tx get resolved -- never
        // a full scan of `self.utxos`/`fuel`.
        let mut resolved_inputs: BTreeMap<Input, Output> = BTreeMap::new();
        for input in self.picked.wills.keys() {
            if let Some(output) = self.utxos.get(input) {
                resolved_inputs.insert(input.clone(), output.clone());
            }
        }
        for input in fuel_inputs.iter().chain(collaterals.iter()) {
            if let Some(output) = fuel.get(input) {
                resolved_inputs
                    .entry(input.clone())
                    .or_insert_with(|| output.clone());
            }
        }
        if let Some((input, output)) = &reference_utxo {
            resolved_inputs.insert(input.clone(), output.clone());
        }

        let build_result = Transaction::build(
            &self.settings.network_parameters().protocol_parameters,
            &resolved_inputs,
            |transaction| {
                transaction
                    .with_inputs(inputs.clone())
                    .with_collaterals(collaterals.clone())
                    .with_reference_inputs(reference_inputs.clone())
                    .with_outputs(outputs.clone())
                    .with_specified_signatories(specified_signatories.clone())
                    .with_validity_interval(lower_bound, upper_bound)
                    .with_change_strategy(ChangeStrategy::as_last_output(change_address.clone()))
                    .ok()
            },
        );

        let tx = match build_result {
            Ok(tx) => tx,
            Err(err) => {
                // `Transaction::build` evaluates every script itself (to measure real
                // execution units for fee estimation) -- a Plutus failure happens *inside*
                // that call, before it ever hands back a `Transaction` to dump. Replaying
                // the same `with_*` calls directly (skipping `build`'s own fee/change-
                // finalization loop) gets a stand-in tx that still carries the exact same
                // inputs/outputs/redeemers the real attempt did, which is all `aiken tx
                // simulate` needs to reproduce the failure.
                let mut attempt = Transaction::<state::InConstruction>::default();
                attempt
                    .with_inputs(inputs.clone())
                    .with_collaterals(collaterals.clone())
                    .with_reference_inputs(reference_inputs.clone())
                    .with_outputs(outputs.clone())
                    .with_specified_signatories(specified_signatories.clone())
                    .with_validity_interval(lower_bound, upper_bound);
                dump_for_simulate(&attempt, &resolved_inputs, "-failed");
                return Err(BuildError::Balancing(format!("{err:#}")));
            }
        };

        dump_for_simulate(&tx, &resolved_inputs, "");
        Ok(tx)
    }

    /// `assemble`'s own result is measured against `max_tx_size`
    /// directly -- the *real* CBOR length plus one key witness per
    /// required signer ([`signed_size`]), not `pick`'s own
    /// `accounting::Accounting` estimate (which deliberately never
    /// accounted for fuel/collateral/change/fee in the first place;
    /// see `accounting.rs`'s module doc) -- so this is the first
    /// point an overrun can actually be caught, offline, before ever
    /// reaching a chain's own `MaxTxSizeUTxO` rejection.
    ///
    /// On an overrun, with `backoff` nonzero and retries remaining:
    /// `unpick`s everything back to `batch`, shrinks the budget to
    /// `attempt_max * backoff / 256`, and re-`pick_at`s + reassembles
    /// from scratch against that smaller budget -- a clean re-
    /// derivation each time, not an incremental trim of the existing
    /// selection, so the same priority order (`pick`'s own doc)
    /// always governs which wills/opens survive a shrink. Exhausting
    /// `retries` (or `backoff == 0`) returns `BuildError::Oversized`
    /// instead of ever submitting something the chain would reject.
    ///
    /// Leaves `self.picked` untouched on failure (final shrink
    /// included -- `assemble`'s own doc); on success, moves it
    /// (already evicted from `batch` by `pick`) into `in_flight`
    /// keyed by the built tx's id.
    pub fn build(&mut self, fuel: &Utxos) -> Result<Transaction<ReadyForSigning>, BuildError> {
        let limit = self.settings.build_config().max_tx_size;
        self.build_within(fuel, limit)
    }

    /// `build` against an explicit size `limit` instead of `BuildConfig::max_tx_size`: the
    /// caller's own back-off after a node size rejection (see [`back_off`]). The local
    /// overrun check shrinks a pick by the same rule.
    pub fn build_within(
        &mut self,
        fuel: &Utxos,
        limit: usize,
    ) -> Result<Transaction<ReadyForSigning>, BuildError> {
        let build_config = self.settings.build_config().clone();
        let bounds = self.picked.bounds.clone();
        let exclude = self.picked.exclude.clone();
        let mut attempt_max = limit;
        let mut retries_left = build_config.retries;

        loop {
            let tx = match self.assemble(fuel) {
                Ok(tx) => tx,
                // A real tx whose script execution cost exceeds the protocol's per-tx
                // ExUnits budget surfaces here as a `Balancing` error (from `uplc`'s own
                // `OutOfExError`, evaluated inside `Transaction::build` itself) rather
                // than as a post-build size overrun below -- `Accounting` has no opinion
                // on ExUnits at all (its own module doc), so a byte-budget-feasible batch
                // can still overrun on CPU/mem alone. Treated the same as an oversized tx:
                // shrink and re-pick, since both mean "picked too much."
                Err(BuildError::Balancing(msg))
                    if msg.contains("OutOfExError")
                        && build_config.shrink_factor > 0
                        && retries_left > 0 =>
                {
                    retries_left -= 1;
                    let next_max = attempt_max * build_config.shrink_factor as usize / 256;
                    tracing::warn!(
                        attempt_max,
                        next_max,
                        retries_left,
                        "build: real tx exceeds its ExUnits budget, shrinking and re-picking"
                    );
                    attempt_max = next_max;
                    self.unpick();
                    self.pick_at(bounds.clone(), attempt_max, exclude.clone())?;
                    continue;
                }
                Err(e) => return Err(e),
            };
            let actual = signed_size(&tx, self.tx_signers().len());
            if actual > limit {
                if build_config.shrink_factor > 0 && retries_left > 0 && attempt_max > 1 {
                    retries_left -= 1;
                    let next_max = back_off(attempt_max, actual, limit);
                    tracing::warn!(
                        actual,
                        limit,
                        attempt_max,
                        next_max,
                        retries_left,
                        "build: real tx exceeds its size limit, shrinking and re-picking"
                    );
                    attempt_max = next_max;
                    self.unpick();
                    self.pick_at(bounds.clone(), attempt_max, exclude.clone())?;
                    continue;
                }
                return Err(BuildError::Oversized { actual, limit });
            }

            let picked = std::mem::take(&mut self.picked);
            self.in_flight.insert(tx.id(), picked.batch);
            return Ok(tx);
        }
    }

    pub fn pick_and_build(
        &mut self,
        bounds: Bounds,
        fuel: &Utxos,
    ) -> Result<Transaction<ReadyForSigning>, BuildError> {
        self.pick(bounds)?;
        self.build(fuel)
    }

    pub fn in_flight(&self) -> bool {
        !self.in_flight.is_empty()
    }

    pub fn in_flight_ids(&self) -> impl Iterator<Item = Hash<32>> + '_ {
        self.in_flight.keys().copied()
    }

    pub fn finalize(&mut self, id: Hash<32>) -> bool {
        self.in_flight.remove(&id).is_some()
    }

    /// Puts a built tx's batch back to staged. Anything staged since for the same `Ref` or
    /// keytag is newer (a fresher IOU, say) and is kept over the rolled-back one.
    pub fn rollback(&mut self, id: Hash<32>) -> bool {
        let Some(batch) = self.in_flight.remove(&id) else {
            return false;
        };
        for (r, want) in batch.wants {
            self.batch.wants.entry(r).or_insert(want);
        }
        for (keytag, open) in batch.opens {
            self.batch.opens.entry(keytag).or_insert(open);
        }
        true
    }

    /// The batch a built tx carries, while it is in flight.
    pub fn in_flight_batch(&self, id: &Hash<32>) -> Option<&Batch> {
        self.in_flight.get(id)
    }

    /// Takes a built tx's batch out of the queue without staging it again: work that will
    /// never be built as asked (refused), handed to the caller to report.
    pub fn drop_in_flight(&mut self, id: Hash<32>) -> Option<Batch> {
        self.in_flight.remove(&id)
    }

    /// The channel input `r` resolves to now, if any.
    pub fn resolve(&self, r: &Ref) -> Option<Input> {
        resolve_ref(r, &self.channels).map(|(input, _)| input)
    }

    /// Continuing outputs (from `self.picked.wills`) followed by
    /// new-channel outputs (from `self.picked.batch.opens`).
    fn tx_outputs(&self) -> Vec<Output> {
        let cont = self
            .picked
            .wills
            .iter()
            .filter_map(|(input, will)| match will {
                Will::Cont {
                    output: channel, ..
                } => {
                    let pre_output = self.utxos.get(input)?;
                    Some(
                        Output::new(pre_output.address().clone(), channel.buffered_value())
                            .with_datum(to_plutus_data(channel.datum())),
                    )
                }
                Will::Eol { .. } => None,
            });
        let network_id = self.settings.network_parameters().network_id;
        let opens = self.picked.batch.opens.values().map(|open| {
            Output::new(
                validator::address(network_id, open.delegation()).into(),
                open.channel().buffered_value(),
            )
            .with_datum(to_plutus_data(open.channel().datum()))
        });
        cont.chain(opens).collect()
    }

    fn tx_inputs(&self) -> Vec<(Input, PlutusData<'static>)> {
        let mut steps = Some(
            self.picked
                .wills
                .values()
                .map(Will::to_step)
                .collect::<Vec<Step>>(),
        );
        self.picked
            .wills
            .keys()
            .enumerate()
            .map(|(i, input)| {
                let redeemer = if i == 0 {
                    Redeemer::Main(steps.take().expect("only index 0 consumes steps"))
                } else {
                    Redeemer::Defer
                };
                (input.clone(), to_plutus_data(redeemer))
            })
            .collect()
    }

    fn tx_signers(&self) -> Vec<Hash<28>> {
        let mut signers: Vec<Hash28> = self
            .picked
            .wills
            .iter()
            .filter_map(|(input, will)| {
                let constants = self.channels.get(input)?.constants();
                Some(will.signer(constants))
            })
            .collect();
        signers.sort();
        signers.dedup();
        signers
            .into_iter()
            .map(|x| Hash::<28>::from(<[u8; 28]>::from(x)))
            .collect()
    }

    fn validity_interval(&self) -> (SlotBound, SlotBound) {
        let protocol_parameters = &self.settings.network_parameters().protocol_parameters;
        let to_slot = |d: Instant| protocol_parameters.posix_to_slot(*d);
        let lower = self
            .picked
            .bounds
            .lower
            .map_or(SlotBound::None, |d| SlotBound::Inclusive(to_slot(d)));
        let upper = self
            .picked
            .bounds
            .upper
            .map_or(SlotBound::None, |d| SlotBound::Exclusive(to_slot(d)));
        (lower, upper)
    }
}

/// Dumps `tx` to `tx-dump-<id><tag>-{tx,inputs,outputs}.txt` in the current directory, in
/// the exact three-file hex-CBOR shape `aiken tx simulate` takes (see
/// `scripts/aiken-simulate.sh`) -- lets a tx the chain later rejects (or one that failed to
/// build locally, via `assemble`'s own stand-in reconstruction -- `tag` is `"-failed"` then)
/// be replayed locally against a trace-enabled validator override, without having to
/// reconstruct it by hand. Opt-in via the `tx_dump` tracing target (`RUST_LOG=tx_dump=info`),
/// not always-on I/O.
fn dump_for_simulate<State: IsTransactionBodyState>(
    tx: &Transaction<State>,
    resolved_inputs: &BTreeMap<Input, Output>,
    tag: &str,
) {
    if !tracing::enabled!(target: "tx_dump", tracing::Level::INFO) {
        return;
    }
    let id = format!("{}{tag}", tx.id());
    let (inputs, outputs): (Vec<Input>, Vec<Output>) = resolved_inputs
        .iter()
        .map(|(input, output)| (input.clone(), output.clone()))
        .unzip();
    for (suffix, bytes) in [
        ("tx", tx.to_cbor()),
        ("inputs", inputs.to_cbor()),
        ("outputs", outputs.to_cbor()),
    ] {
        let path = format!("tx-dump-{id}-{suffix}.txt");
        if let Err(error) = std::fs::write(&path, hex::encode(bytes)) {
            tracing::warn!(target: "tx_dump", %path, %error, "failed to write tx dump file");
        }
    }
    tracing::info!(target: "tx_dump", %id, "dumped tx for `aiken tx simulate`");
}

/// `Some(gain)` for a `Sub`, `None` for every other `Will` kind -- used to break ties
/// within `pick`'s `Sub` priority tier by most-valuable-first instead of Input order.
fn sub_gain(will: &Will) -> Option<u64> {
    match will {
        Will::Cont {
            step: WillCont::Sub { gain, .. },
            ..
        } => Some(*gain),
        _ => None,
    }
}

fn will_priority(will: &Will) -> u8 {
    match will {
        Will::Cont {
            step: WillCont::Settle { .. },
            ..
        } => 0,
        Will::Cont {
            step: WillCont::Close,
            ..
        } => 1,
        Will::Eol {
            step: WillEol::Elapse,
        } => 2,
        Will::Cont {
            step: WillCont::Sub { .. },
            ..
        } => 3,
        Will::Cont {
            step: WillCont::Add { .. },
            ..
        } => 4,
        Will::Eol { step: WillEol::End } => 5,
    }
}

fn wills_for(
    wants: &BTreeMap<Ref, Want>,
    channels: &BTreeMap<Input, Channel>,
    bounds: &Bounds,
) -> BTreeMap<Input, Will> {
    wants
        .iter()
        .filter_map(|(r, want)| {
            let (input, channel) = resolve_ref(r, channels)?;
            let will = channel.clone().try_will(want.clone(), bounds).ok()?;
            Some((input, will))
        })
        .collect()
}

/// Resolves one staged `Ref` against the latest known channel state:
/// `ByInput` is a direct lookup, `ById` searches for whichever channel's
/// own `iou_key`+`tag` identity currently matches -- first match wins,
/// same tolerance `propose_by_id`'s predecessor had (a `keytag` is
/// expected unique per provider in practice).
fn channels_of(utxos: &BTreeMap<Input, Output>) -> Result<BTreeMap<Input, Channel>, Error> {
    Ok(utxos
        .iter()
        .map(|(input, output)| Ok((input.clone(), Channel::try_from(output)?)))
        .collect::<Result<_, FromOutputError>>()?)
}

fn resolve_ref<'a>(
    r: &Ref,
    channels: &'a BTreeMap<Input, Channel>,
) -> Option<(Input, &'a Channel)> {
    match r {
        Ref::ByInput(input) => channels.get(input).map(|c| (input.clone(), c)),
        Ref::ById(id) => channels
            .iter()
            .find(|(_, c)| &c.keytag() == id)
            .map(|(input, c)| (input.clone(), c)),
    }
}

/// A datum-*hash* fuel input isn't accommodated -- spending it would
/// need the matching datum bytes as witness data, which this builder
/// never tracks. An inline datum is already in the output, so it
/// spends fine as plain fuel. Everything else -- including a
/// reference-script-bearing utxo -- is fair game; fuel quality is the
/// caller's call, not this builder's.
fn usable_fuel(fuel: &Utxos) -> Utxos {
    fuel.iter()
        .filter(|(_, output)| !matches!(output.datum(), Some(cardano_sdk::Datum::Hash(_))))
        .map(|(i, o)| (i.clone(), o.clone()))
        .collect()
}

/// Collateral candidates: no datum, no script, no native assets.
fn collateral_candidates(fuel: &Utxos) -> Utxos {
    fuel.iter()
        .filter(|(_, output)| {
            output.datum().is_none()
                && output.script().is_none()
                && output.value().assets().is_empty()
        })
        .map(|(i, o)| (i.clone(), o.clone()))
        .collect()
}

/// serde_json cannot handle non-string map keys.
#[cfg(feature = "serde")]
mod as_pairs {
    use serde::{Deserialize, Deserializer, Serialize, Serializer};
    use std::collections::BTreeMap;

    pub fn serialize<K, V, S>(map: &BTreeMap<K, V>, s: S) -> Result<S::Ok, S::Error>
    where
        K: Serialize + Ord,
        V: Serialize,
        S: Serializer,
    {
        map.iter().collect::<Vec<_>>().serialize(s)
    }

    pub fn deserialize<'de, K, V, D>(d: D) -> Result<BTreeMap<K, V>, D::Error>
    where
        K: Deserialize<'de> + Ord,
        V: Deserialize<'de>,
        D: Deserializer<'de>,
    {
        Ok(Vec::<(K, V)>::deserialize(d)?.into_iter().collect())
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use cardano_sdk::{Credential, Hash, cbor::ToCbor};
    use subbit_core::{Duration, Tag, VerifyingKey};
    use subbit_l1_dto::{Asset, Constants, Stage};

    use crate::Variables;

    /// Pinned so a future change to `step::vkey_witness_bytes`'s own
    /// measured value is caught here too, not just where it's defined.
    #[test]
    fn default_max_tx_size_reserves_one_wallet_witness() {
        assert_eq!(
            default_max_tx_size(),
            MAX_TX_SIZE - step::vkey_witness_bytes() - EXTRA_MARGIN
        );
    }

    fn network_parameters() -> NetworkParameters {
        NetworkParameters::for_network("preprod").unwrap()
    }

    fn change_address() -> Address<kind::Any> {
        cardano_sdk::Address::new(
            network_parameters().network_id,
            Credential::from_key(Hash::<28>::from([9u8; 28])),
        )
        .into()
    }

    fn fuel() -> Utxos {
        let fee_input = Input::new(Hash::<32>::from([4u8; 32]), 0);
        let fee_output = Output::new(change_address(), Value::new(50_000_000));
        BTreeMap::from([(fee_input, fee_output)])
    }

    fn constants(tag_byte: u8) -> Constants {
        Constants::new(
            Tag::from(vec![tag_byte]),
            Asset::Lovelace,
            VerifyingKey::from([1u8; 32]),
            Hash28::from([2u8; 28]),
            Hash28::from([3u8; 28]),
            Duration::from_secs(900),
        )
    }

    /// A degenerate `[t, t]` window -- lets a test exercise `Close`/`Elapse`
    /// resolution against one fixed instant playing both roles at once.
    fn point(t: Instant) -> Bounds {
        Bounds {
            lower: Some(t),
            upper: Some(t),
        }
    }

    #[test]
    fn pick_and_build_caps_opens_and_leaves_the_rest_pending() {
        // `build`'s own real-size check (not just `pick`'s marginal
        // `Accounting` estimate) now has to fit too, so the budget
        // below is measured off a real 2-Open build (fuel/change/fee
        // included), not `Open::size_estimate() * 2` -- that alone
        // was always an underestimate of the real total by design
        // (see `accounting.rs`'s module doc), and would just trigger
        // `backoff` here instead of capping cleanly at 2.
        let two_opens_size = {
            let mut probe = Queue::new(
                network_parameters(),
                BuildConfig {
                    max_tx_size: usize::MAX,
                    ..BuildConfig::default()
                },
            );
            probe.settings_mut().set_change_address(change_address());
            for i in 0..2u8 {
                probe.add_open(Open::new(
                    Channel::new(
                        constants(i),
                        Variables::new(5_000_000, Stage::Opened { subbed: 0 }),
                    ),
                    None,
                ));
            }
            probe
                .pick_and_build(Bounds::default(), &fuel())
                .expect("2 Opens should build with no cap")
                .to_cbor()
                .len()
        };

        // Room for exactly 2 Opens, not a 3rd.
        let config = BuildConfig {
            max_tx_size: two_opens_size,
            ..BuildConfig::default()
        };
        let mut queue = Queue::new(network_parameters(), config);
        queue.settings_mut().set_change_address(change_address());
        for i in 0..5u8 {
            queue.add_open(Open::new(
                Channel::new(
                    constants(i),
                    Variables::new(5_000_000, Stage::Opened { subbed: 0 }),
                ),
                None,
            ));
        }
        assert_eq!(queue.opens().len(), 5);

        let built = queue
            .pick_and_build(Bounds::default(), &fuel())
            .expect("a 2-open batch out of 5 staged should build");
        assert!(!built.to_cbor().is_empty());
        assert_eq!(queue.opens().len(), 3);

        queue.finalize(built.id());

        let built2 = queue
            .pick_and_build(Bounds::default(), &fuel())
            .expect("a second batch should pick up the remaining Opens");
        assert!(!built2.to_cbor().is_empty());
        assert_eq!(queue.opens().len(), 1);
    }

    /// A budget that `pick`'s own marginal `Accounting` estimate says
    /// 2 Opens fit under, but the *real* built tx (fuel/change/fee
    /// included) doesn't -- with `backoff` disabled, `build` must
    /// fail outright rather than silently submit something oversized.
    #[test]
    fn build_errors_oversized_when_backoff_is_disabled() {
        let one_open = Open::new(
            Channel::new(
                constants(0),
                Variables::new(5_000_000, Stage::Opened { subbed: 0 }),
            ),
            None,
        );
        // Comfortably above the marginal estimate for 2 Opens, but
        // (per the previous test's own measurement) well under their
        // real built size once fuel/change/fee are included.
        let max_tx_size = one_open.size_estimate() * 2 + 50;
        let config = BuildConfig {
            max_tx_size,
            shrink_factor: 0,
            ..BuildConfig::default()
        };
        let mut queue = Queue::new(network_parameters(), config);
        queue.settings_mut().set_change_address(change_address());
        for i in 0..2u8 {
            queue.add_open(Open::new(
                Channel::new(
                    constants(i),
                    Variables::new(5_000_000, Stage::Opened { subbed: 0 }),
                ),
                None,
            ));
        }

        queue
            .pick(Bounds::default())
            .expect("2 Opens fit the marginal estimate");
        let result = queue.build(&fuel());
        assert!(
            matches!(result, Err(BuildError::Oversized { limit, .. }) if limit == max_tx_size),
            "{result:?}"
        );
    }

    /// Same setup as `build_errors_oversized_when_backoff_is_disabled`,
    /// but with retries available: `build` must shrink, re-pick, and
    /// succeed with fewer Opens -- restaging whatever it had to drop
    /// back to `batch`, not losing it.
    #[test]
    fn build_shrinks_and_retries_when_backoff_is_enabled() {
        let one_open = Open::new(
            Channel::new(
                constants(0),
                Variables::new(5_000_000, Stage::Opened { subbed: 0 }),
            ),
            None,
        );
        let max_tx_size = one_open.size_estimate() * 2 + 50;
        let config = BuildConfig {
            max_tx_size,
            shrink_factor: 240,
            retries: 3,
            ..BuildConfig::default()
        };
        let mut queue = Queue::new(network_parameters(), config);
        queue.settings_mut().set_change_address(change_address());
        for i in 0..2u8 {
            queue.add_open(Open::new(
                Channel::new(
                    constants(i),
                    Variables::new(5_000_000, Stage::Opened { subbed: 0 }),
                ),
                None,
            ));
        }

        queue
            .pick(Bounds::default())
            .expect("2 Opens fit the marginal estimate");
        let built = queue
            .build(&fuel())
            .expect("build should shrink-and-retry down to a size that actually fits");
        assert!(built.to_cbor().len() <= max_tx_size);
        // The Open bumped by the shrink is back in `batch`, not lost.
        assert_eq!(queue.opens().len(), 1);
    }

    #[test]
    fn a_step_stays_pending_until_it_is_finalized() {
        let mut queue = Queue::new(network_parameters(), BuildConfig::default());
        queue.settings_mut().set_change_address(change_address());
        let open = Open::new(
            Channel::new(
                constants(1),
                Variables::new(5_000_000, Stage::Opened { subbed: 0 }),
            ),
            None,
        );
        let keytag = open.channel().keytag();
        queue.add_open(open);
        // Staged.
        assert!(queue.pending_keytags().contains(&keytag));
        // In flight.
        let built = queue
            .pick_and_build(Bounds::default(), &fuel())
            .expect("a single Open should build");
        assert!(!queue.has_staged());
        assert!(queue.pending_keytags().contains(&keytag));
        // Rolled back: staged again.
        assert!(queue.rollback(built.id()));
        assert!(queue.pending_keytags().contains(&keytag));
        // Landed: gone.
        let built = queue
            .pick_and_build(Bounds::default(), &fuel())
            .expect("a single Open should build");
        assert!(queue.finalize(built.id()));
        assert!(queue.pending_keytags().is_empty());
    }

    #[test]
    fn rollback_restages_a_built_batchs_own_opens() {
        let mut queue = Queue::new(network_parameters(), BuildConfig::default());
        queue.settings_mut().set_change_address(change_address());
        queue.add_open(Open::new(
            Channel::new(
                constants(1),
                Variables::new(5_000_000, Stage::Opened { subbed: 0 }),
            ),
            None,
        ));

        let built = queue
            .pick_and_build(Bounds::default(), &fuel())
            .expect("a single Open should build");
        assert_eq!(queue.opens().len(), 0);

        assert!(queue.rollback(built.id()));
        assert_eq!(queue.opens().len(), 1);
        assert!(!queue.in_flight());
    }

    #[test]
    fn datum_hash_fuel_is_never_selected() {
        let mut queue = Queue::new(network_parameters(), BuildConfig::default());
        queue.settings_mut().set_change_address(change_address());
        queue.add_open(Open::new(
            Channel::new(
                constants(1),
                Variables::new(5_000_000, Stage::Opened { subbed: 0 }),
            ),
            None,
        ));

        let datum_input = Input::new(Hash::<32>::from([7u8; 32]), 0);
        let datum_output = Output::new(change_address(), Value::new(90_000_000))
            .with_datum_hash(Hash::<32>::from([1u8; 32]));
        let fuel = BTreeMap::from([(datum_input, datum_output)]);

        let result = queue.pick_and_build(Bounds::default(), &fuel);
        assert!(matches!(result, Err(BuildError::Fuel(_))));
    }

    #[test]
    fn inline_datum_fuel_is_still_selected() {
        let mut queue = Queue::new(network_parameters(), BuildConfig::default());
        queue.settings_mut().set_change_address(change_address());
        queue.add_open(Open::new(
            Channel::new(
                constants(1),
                Variables::new(5_000_000, Stage::Opened { subbed: 0 }),
            ),
            None,
        ));

        let inline_input = Input::new(Hash::<32>::from([7u8; 32]), 0);
        let inline_output =
            Output::new(change_address(), Value::new(90_000_000)).with_datum(to_plutus_data(42u64));
        let fuel = BTreeMap::from([(inline_input, inline_output)]);

        let result = queue.pick_and_build(Bounds::default(), &fuel);
        assert!(
            result.is_ok(),
            "an inline-datum fuel input is spendable as-is"
        );
    }

    #[test]
    fn pick_always_takes_a_close_but_skips_an_elapse_not_yet_legal() {
        let mut queue = Queue::new(network_parameters(), BuildConfig::default());

        let close_channel = Channel::new(
            constants(1),
            Variables::new(5_000_000, Stage::Opened { subbed: 0 }),
        );
        let elapse_channel = Channel::new(
            constants(2),
            Variables::new(
                5_000_000,
                Stage::Closed {
                    subbed: 0,
                    elapse_at: Instant::from_secs(200),
                },
            ),
        );
        let validator_address: Address<kind::Any> =
            validator::address(network_parameters().network_id, None).into();
        let close_input = Input::new(Hash::<32>::from([1u8; 32]), 0);
        let elapse_input = Input::new(Hash::<32>::from([2u8; 32]), 0);
        queue
            .add_utxos(BTreeMap::from([
                (
                    close_input.clone(),
                    Output::new(validator_address.clone(), close_channel.buffered_value())
                        .with_datum(to_plutus_data(close_channel.datum())),
                ),
                (
                    elapse_input.clone(),
                    Output::new(validator_address.clone(), elapse_channel.buffered_value())
                        .with_datum(to_plutus_data(elapse_channel.datum())),
                ),
            ]))
            .unwrap();
        queue.propose(close_input.clone(), Want::Close).unwrap();
        queue.propose(elapse_input.clone(), Want::Elapse).unwrap();

        // One `pick`, one `bounds` for the whole tx: a `Close` only ever
        // needs an `upper` to exist at all (always legal, given one), but an
        // `Elapse` additionally needs the given `lower` to actually be past
        // the channel's own `elapse_at` -- 100 isn't past 200, so only the
        // `Close` gets picked.
        queue.pick(point(Instant::from_secs(100))).unwrap();
        assert_eq!(queue.picked.batch.wants.len(), 1);
        assert_eq!(
            queue.batch.wants.len(),
            1,
            "the not-yet-legal Elapse stays staged"
        );
        // Only a `Close` got picked -- the tx needs `upper` (what `Close`
        // checks), but there's no `Elapse` in it to need `lower` too.
        assert_eq!(queue.picked.bounds.upper, Some(Instant::from_secs(100)));
        assert_eq!(
            queue.picked.bounds.lower, None,
            "a Close-only tx shouldn't carry a lower bound it has no use for"
        );
    }

    #[test]
    fn pick_leaves_an_elapse_staged_until_now_reaches_its_lower() {
        let mut queue = Queue::new(network_parameters(), BuildConfig::default());
        let elapse_at = Instant::from_secs(200);
        // The channel step itself requires `lower` strictly past the channel's own
        // `elapse_at` -- mirrors `L1::exit_want`'s `after + elapse_margin`, never
        // `elapse_at` verbatim.
        let lower = elapse_at + Duration::from_secs(1);
        let elapse_channel = Channel::new(
            constants(1),
            Variables::new(
                5_000_000,
                Stage::Closed {
                    subbed: 0,
                    elapse_at,
                },
            ),
        );
        let validator_address: Address<kind::Any> =
            validator::address(network_parameters().network_id, None).into();
        let elapse_input = Input::new(Hash::<32>::from([3u8; 32]), 0);
        queue
            .add_utxos(BTreeMap::from([(
                elapse_input.clone(),
                Output::new(validator_address, elapse_channel.buffered_value())
                    .with_datum(to_plutus_data(elapse_channel.datum())),
            )]))
            .unwrap();
        queue.propose(elapse_input, Want::Elapse).unwrap();

        // Before `lower`: nothing eligible at all -- `BuildError::Empty`, want
        // stays staged, not just skipped out of an otherwise-successful pick.
        assert!(matches!(
            queue.pick(point(lower - Duration::from_secs(1))),
            Err(BuildError::Empty)
        ));
        assert_eq!(queue.batch.wants.len(), 1);

        // At `lower`: now legal.
        queue.pick(point(lower)).unwrap();
        assert_eq!(queue.picked.batch.wants.len(), 1);
        assert_eq!(queue.batch.wants.len(), 0);
        // Only an `Elapse` got picked -- the tx needs `lower` (what `Elapse`
        // checks), but there's no `Close` in it to need `upper` too.
        assert_eq!(queue.picked.bounds.lower, Some(lower));
        assert_eq!(
            queue.picked.bounds.upper, None,
            "an Elapse-only tx shouldn't carry an upper bound it has no use for"
        );
    }

    /// A `Close` skipped for lack of an `upper` (stays staged, same as an
    /// `Elapse` not yet legal) must still be a bare, unresolved `Want` once
    /// `unpick` puts it back -- not something carrying a stale `upper` from
    /// the failed attempt -- so a later `pick` with a real `bounds` resolves
    /// it fresh rather than reusing anything left over.
    #[test]
    fn unpick_restages_a_skipped_close_with_no_stale_time() {
        let mut queue = Queue::new(network_parameters(), BuildConfig::default());
        let close_channel = Channel::new(
            constants(1),
            Variables::new(5_000_000, Stage::Opened { subbed: 0 }),
        );
        let validator_address: Address<kind::Any> =
            validator::address(network_parameters().network_id, None).into();
        let close_input = Input::new(Hash::<32>::from([4u8; 32]), 0);
        queue
            .add_utxos(BTreeMap::from([(
                close_input.clone(),
                Output::new(validator_address, close_channel.buffered_value())
                    .with_datum(to_plutus_data(close_channel.datum())),
            )]))
            .unwrap();
        queue.propose(close_input.clone(), Want::Close).unwrap();
        // Something else staged too, so an indefinite `bounds` still picks
        // *something* -- `Err(Empty)` would short-circuit before even
        // reaching the re-stage this test is about.
        queue.add_open(Open::new(opened_channel(1), None));

        queue.pick(Bounds::default()).unwrap();
        assert_eq!(queue.picked_opens().len(), 1);
        assert_eq!(
            queue.batch.wants.len(),
            1,
            "the Close has no upper to resolve against yet, so it's skipped"
        );

        queue.unpick();
        assert_eq!(queue.batch.wants.len(), 1, "back to staged, unresolved");
        assert_eq!(queue.opens().len(), 1);

        // A later pick, with a real bound this time, resolves the exact
        // same staged `Want::Close` fresh -- it was never anything but a
        // bare `Want` in between.
        let upper = Instant::from_secs(100);
        queue
            .pick(Bounds {
                lower: None,
                upper: Some(upper),
            })
            .unwrap();
        assert_eq!(queue.picked.batch.wants.len(), 1);
        assert_eq!(queue.picked.bounds.upper, Some(upper));
        assert_eq!(queue.batch.wants.len(), 0);
    }

    #[test]
    fn pick_errors_if_already_picked() {
        let mut queue = Queue::new(network_parameters(), BuildConfig::default());
        queue.add_open(Open::new(
            Channel::new(
                constants(1),
                Variables::new(5_000_000, Stage::Opened { subbed: 0 }),
            ),
            None,
        ));

        queue.pick(Bounds::default()).unwrap();
        assert!(matches!(
            queue.pick(Bounds::default()),
            Err(BuildError::AlreadyPicked)
        ));

        queue.unpick();
        assert!(queue.pick(Bounds::default()).is_ok());
    }

    #[test]
    fn pick_evicts_from_batch_not_just_copies_into_picked() {
        let mut queue = Queue::new(network_parameters(), BuildConfig::default());
        queue.add_open(Open::new(
            Channel::new(
                constants(1),
                Variables::new(5_000_000, Stage::Opened { subbed: 0 }),
            ),
            None,
        ));

        queue.pick(Bounds::default()).unwrap();
        assert_eq!(
            queue.opens().len(),
            0,
            "a picked Open must be gone from batch, not duplicated in both"
        );
        assert_eq!(queue.picked_opens().len(), 1);

        queue.unpick();
        assert_eq!(queue.opens().len(), 1, "unpick must restore it to batch");
        assert_eq!(queue.picked_opens().len(), 0);
    }

    #[test]
    fn unpick_with_nothing_picked_is_a_noop() {
        let mut queue = Queue::new(network_parameters(), BuildConfig::default());
        queue.add_open(Open::new(
            Channel::new(
                constants(1),
                Variables::new(5_000_000, Stage::Opened { subbed: 0 }),
            ),
            None,
        ));
        queue.unpick();
        assert_eq!(queue.opens().len(), 1);
    }

    #[test]
    fn build_with_nothing_picked_is_empty() {
        let mut queue = Queue::new(network_parameters(), BuildConfig::default());
        let result = queue.build(&fuel());
        assert!(matches!(result, Err(BuildError::Empty)));
    }

    fn opened_channel(tag_byte: u8) -> Channel {
        Channel::new(
            constants(tag_byte),
            Variables::new(5_000_000, Stage::Opened { subbed: 0 }),
        )
    }

    /// Validates `Open::size_estimate` against `cardano-sdk`'s own
    /// builder directly: build real transactions with one and two
    /// Opens, and assert the measured CBOR-length delta is *exactly*
    /// the second Open's own `size_estimate` -- not approximately,
    /// to the byte.
    #[test]
    fn open_cbor_delta_matches_size_estimate_exactly() {
        let mut base = Queue::new(network_parameters(), BuildConfig::default());
        base.settings_mut().set_change_address(change_address());

        let mut one = base.clone();
        one.add_open(Open::new(opened_channel(1), None));
        one.pick(Bounds::default()).unwrap();
        let size_one = one.build(&fuel()).unwrap().to_cbor().len();

        let second_open = Open::new(opened_channel(2), None);
        let mut two = base.clone();
        two.add_open(Open::new(opened_channel(1), None));
        two.add_open(second_open.clone());
        two.pick(Bounds::default()).unwrap();
        let size_two = two.build(&fuel()).unwrap().to_cbor().len();

        assert_eq!(size_two - size_one, second_open.size_estimate());
    }

    /// Same idea, for `Will`s: both channels use the same consumer
    /// key (`constants`'s fixed consumer/provider hashes), so the
    /// second `Add` adds no new `required_signers` entry -- the
    /// measured delta should be exactly `Will::size_estimate` plus
    /// one `redeemer_witness_overhead`.
    #[test]
    fn will_cbor_delta_matches_size_estimate_plus_redeemer_overhead() {
        let mut base = Queue::new(network_parameters(), BuildConfig::default());
        base.settings_mut().set_change_address(change_address());
        base.settings_mut()
            .set_reference_utxo(
                Input::new(Hash::<32>::from([99u8; 32]), 0),
                Output::new(change_address(), Value::new(5_000_000))
                    .with_plutus_script(crate::VALIDATOR.script.clone()),
            )
            .unwrap();

        let validator_address: Address<kind::Any> =
            validator::address(network_parameters().network_id, None).into();
        let channel_output = |tag_byte: u8| {
            let channel = opened_channel(tag_byte);
            Output::new(validator_address.clone(), channel.buffered_value())
                .with_datum(to_plutus_data(channel.datum()))
        };

        let input_1 = Input::new(Hash::<32>::from([1u8; 32]), 0);
        let input_2 = Input::new(Hash::<32>::from([2u8; 32]), 0);
        let add = Want::Add { amount: 1_000_000 };

        let mut one = base.clone();
        one.add_utxos(BTreeMap::from([(input_1.clone(), channel_output(1))]))
            .unwrap();
        one.propose(input_1.clone(), add.clone()).unwrap();
        one.pick(Bounds::default()).unwrap();
        let size_one = one.build(&fuel()).unwrap().to_cbor().len();

        let mut two = base.clone();
        two.add_utxos(BTreeMap::from([
            (input_1.clone(), channel_output(1)),
            (input_2.clone(), channel_output(2)),
        ]))
        .unwrap();
        two.propose(input_1.clone(), add.clone()).unwrap();
        two.propose(input_2.clone(), add.clone()).unwrap();
        two.pick(Bounds::default()).unwrap();
        let size_two = two.build(&fuel()).unwrap().to_cbor().len();

        // Not an exact match: `redeemer_witness_overhead` prices the
        // redeemer-pointer/ex-units entry at the worst case
        // (max index, protocol-max ex-units) on purpose, while this
        // unsigned, not-yet-evaluated build still carries a cheaper
        // placeholder ex-units value (evaluation hasn't run). The
        // real, measured delta must never exceed the upper bound --
        // that's the actual property worth asserting here.
        let second_will = opened_channel(2).try_will(add, &Bounds::default()).unwrap();
        let upper_bound = second_will.size_estimate() + crate::step::redeemer_witness_overhead();
        let measured_delta = size_two - size_one;

        assert!(
            measured_delta <= upper_bound,
            "measured={measured_delta} must not exceed upper_bound={upper_bound}"
        );
    }

    /// A utxo spent by someone else leaves the view. A want pinned to it goes with it; a
    /// want staged against its channel is held, unpickable, until the channel's next utxo
    /// shows up, and is then picked against that one.
    #[test]
    fn a_spent_utxo_drops_pinned_wants_and_holds_channel_wants() {
        let validator_address: Address<kind::Any> =
            validator::address(network_parameters().network_id, None).into();
        let (pinned, held) = (opened_channel(1), opened_channel(2));
        let pinned_input = Input::new(Hash::<32>::from([1u8; 32]), 0);
        let held_input = Input::new(Hash::<32>::from([2u8; 32]), 0);
        let mut queue = Queue::new(network_parameters(), BuildConfig::default());
        queue
            .add_utxos(BTreeMap::from([
                (
                    pinned_input.clone(),
                    channel_output(&validator_address, &pinned),
                ),
                (
                    held_input.clone(),
                    channel_output(&validator_address, &held),
                ),
            ]))
            .unwrap();
        queue.propose(pinned_input.clone(), Want::Close).unwrap();
        queue.propose_by_id(held.keytag(), Want::Close).unwrap();
        let fuel_input = Input::new(Hash::<32>::from([4u8; 32]), 0);

        let forgotten = queue.forget_spent(&BTreeSet::from([
            pinned_input.clone(),
            held_input.clone(),
            fuel_input,
        ]));

        assert_eq!(forgotten.channels, 2);
        assert_eq!(
            forgotten.dropped,
            BTreeMap::from([(Ref::ByInput(pinned_input), Want::Close)])
        );
        assert!(queue.pending_keytags().contains(&held.keytag()));
        assert_eq!(
            queue.pick(Bounds::default()).unwrap_err().to_string(),
            BuildError::Empty.to_string(),
            "nothing to pick until the channel's next utxo is known"
        );

        let successor = Input::new(Hash::<32>::from([3u8; 32]), 0);
        queue
            .replace_utxos(BTreeMap::from([(
                successor.clone(),
                channel_output(&validator_address, &held),
            )]))
            .unwrap();
        queue
            .pick(Bounds {
                lower: None,
                upper: Some(Instant::from_millis(1)),
            })
            .unwrap();
        assert!(queue.picked_wills().contains_key(&successor));
    }

    /// A tx that releases funds tops the fuel wallet up to `fuel_utxos` fuel-sized utxos
    /// and sends the rest to the change address; once the wallet holds enough, it stops.
    /// A tx that locks funds (an `Add`) never pays for fuel.
    #[test]
    fn released_funds_top_up_the_fuel_wallet_then_go_to_change() {
        let fuel_address: Address<kind::Any> = cardano_sdk::Address::new(
            network_parameters().network_id,
            Credential::from_key(Hash::<28>::from([7u8; 28])),
        )
        .into();
        let config = BuildConfig {
            fuel_utxos: 4,
            ..BuildConfig::default()
        };
        let piece = config.fuel_lovelace();
        let mut base = Queue::new(network_parameters(), config);
        base.settings_mut().set_change_address(change_address());
        base.settings_mut().set_fuel_address(fuel_address.clone());
        base.settings_mut()
            .set_reference_utxo(
                Input::new(Hash::<32>::from([99u8; 32]), 0),
                Output::new(change_address(), Value::new(5_000_000))
                    .with_plutus_script(crate::VALIDATOR.script.clone()),
            )
            .unwrap();
        let validator_address: Address<kind::Any> =
            validator::address(network_parameters().network_id, None).into();
        let input = Input::new(Hash::<32>::from([1u8; 32]), 0);
        let fuel_utxo = |n: u64, lovelace: u64| {
            (
                Input::new(Hash::<32>::from([5u8; 32]), n),
                Output::new(fuel_address.clone(), Value::new(lovelace)),
            )
        };
        // Outputs to the fuel wallet, for `want` on `channel` with `fuel` to spend.
        let topped_up = |channel: Channel, want: Want, fuel: &Utxos| -> Vec<u64> {
            let mut queue = base.clone();
            let output = Output::new(validator_address.clone(), channel.buffered_value())
                .with_datum(to_plutus_data(channel.datum()));
            queue
                .add_utxos(BTreeMap::from([(input.clone(), output)]))
                .unwrap();
            queue.propose(input.clone(), want).unwrap();
            queue.pick(Bounds::default()).unwrap();
            queue
                .build(fuel)
                .unwrap()
                .outputs()
                .filter(|o| *o.address() == fuel_address)
                .map(|o| o.value().lovelace())
                .collect()
        };
        // An `End` releases the whole channel: 50 ADA, plenty for three pieces.
        let settled = Channel::new(constants(1), Variables::new(50_000_000, Stage::Settled));

        // One fuel utxo (plus dust that can't be collateral): three more.
        let short: Utxos = [fuel_utxo(0, 20_000_000), fuel_utxo(1, 2_500_000)]
            .into_iter()
            .collect();
        assert_eq!(
            topped_up(settled.clone(), Want::End, &short),
            vec![piece; 3]
        );

        // Already four: nothing for the fuel wallet.
        let enough: Utxos = (0..4).map(|n| fuel_utxo(n, 20_000_000)).collect();
        assert!(topped_up(settled, Want::End, &enough).is_empty());

        // An `Add` releases nothing, so it never pays for fuel.
        assert!(topped_up(opened_channel(1), Want::Add { amount: 1_000_000 }, &short).is_empty());
    }

    /// Fuel covers `fee_buffer` *and* a change output's min-UTxO: a utxo that covers
    /// `produced + fee_buffer` exactly is no longer enough on its own, since a fee near
    /// `fee_buffer` would leave change under min-UTxO.
    #[test]
    fn fuel_selection_reserves_room_for_the_change_output() {
        let config = BuildConfig::default();
        let big = Input::new(Hash::<32>::from([50u8; 32]), 0);
        let small = Input::new(Hash::<32>::from([51u8; 32]), 0);
        let fuel: Utxos = BTreeMap::from([
            (
                big.clone(),
                Output::new(
                    change_address(),
                    Value::new(1_000_000 + FEE_BUFFER + 200_000),
                ),
            ),
            (
                small.clone(),
                Output::new(change_address(), Value::new(2_000_000)),
            ),
        ]);
        let selected = config
            .select_fuel(&fuel, &Value::new(0), &Value::new(1_000_000))
            .unwrap();
        assert!(selected.contains(&big) && selected.contains(&small));
    }

    /// A will batch whose fuel covers the fee but holds no plain utxo of at least
    /// `min_collateral_value` fails with the typed `NoCollateral`, not the builder's opaque
    /// balancing message. This is what `subbit-claim` hit live right after a mid-run sweep
    /// left its wallet one big-enough utxo, locked by its own in-flight batch.
    #[test]
    fn will_batch_without_a_collateral_sized_utxo_is_no_collateral() {
        let mut queue = Queue::new(network_parameters(), BuildConfig::default());
        queue.settings_mut().set_change_address(change_address());
        queue
            .settings_mut()
            .set_reference_utxo(
                Input::new(Hash::<32>::from([99u8; 32]), 0),
                Output::new(change_address(), Value::new(5_000_000))
                    .with_plutus_script(crate::VALIDATOR.script.clone()),
            )
            .unwrap();
        let validator_address: Address<kind::Any> =
            validator::address(network_parameters().network_id, None).into();
        let input = Input::new(Hash::<32>::from([1u8; 32]), 0);
        queue
            .add_utxos(BTreeMap::from([(
                input.clone(),
                channel_output(&validator_address, &opened_channel(1)),
            )]))
            .unwrap();
        queue
            .propose(input, Want::Add { amount: 1_000_000 })
            .unwrap();
        queue.pick(Bounds::default()).unwrap();

        // Plenty of fuel in total, but every utxo is under the 4 ADA collateral floor.
        let small_fuel: Utxos = (0..4u8)
            .map(|i| {
                (
                    Input::new(Hash::<32>::from([40 + i; 32]), 0),
                    Output::new(change_address(), Value::new(3_500_000)),
                )
            })
            .collect();
        assert!(matches!(
            queue.build(&small_fuel),
            Err(BuildError::NoCollateral { min: 4_000_000 })
        ));

        // The same batch builds once one big-enough utxo is free.
        assert!(queue.build(&fuel()).is_ok());
    }

    /// A consumer Will is signed by its consumer after the tx is built. The size check must
    /// count that witness: measured unsigned, a batch can pass it and still be over the
    /// ceiling once signed (endurance, 27 Nov: 48 Opens and 16 consumer Wills, refused by
    /// the node as over 16,384 bytes).
    #[test]
    fn the_size_check_counts_a_witness_for_every_signer() {
        let queue_with = |max_tx_size: usize| {
            let config = BuildConfig {
                max_tx_size,
                shrink_factor: 0,
                ..BuildConfig::default()
            };
            let mut queue = Queue::new(network_parameters(), config);
            queue.settings_mut().set_change_address(change_address());
            queue
                .settings_mut()
                .set_reference_utxo(
                    Input::new(Hash::<32>::from([99u8; 32]), 0),
                    Output::new(change_address(), Value::new(5_000_000))
                        .with_plutus_script(crate::VALIDATOR.script.clone()),
                )
                .unwrap();
            let validator_address: Address<kind::Any> =
                validator::address(network_parameters().network_id, None).into();
            let input = Input::new(Hash::<32>::from([1u8; 32]), 0);
            queue
                .add_utxos(BTreeMap::from([(
                    input.clone(),
                    channel_output(&validator_address, &opened_channel(1)),
                )]))
                .unwrap();
            queue
                .propose(input, Want::Add { amount: 1_000_000 })
                .unwrap();
            queue.pick(Bounds::default()).unwrap();
            queue
        };

        let unsigned = queue_with(BuildConfig::default().max_tx_size)
            .build(&fuel())
            .unwrap()
            .to_cbor()
            .len();

        // The unsigned tx fits; with its consumer's witness it does not.
        let max_tx_size = unsigned + step::vkey_witness_bytes() - 1;
        assert!(matches!(
            queue_with(max_tx_size).build(&fuel()),
            Err(BuildError::Oversized { actual, limit })
                if actual == unsigned + step::vkey_witness_bytes() && limit == max_tx_size
        ));

        // Room for the witness too: it builds.
        assert!(queue_with(max_tx_size + 1).build(&fuel()).is_ok());
    }

    fn channel_output(validator_address: &Address<kind::Any>, channel: &Channel) -> Output {
        Output::new(validator_address.clone(), channel.buffered_value())
            .with_datum(to_plutus_data(channel.datum()))
    }

    /// The headline property `Ref::ById` exists for: a want staged
    /// against a channel's *identity* survives that channel's utxo
    /// moving underneath it (e.g. a concurrent `subbit-claim` Sub/
    /// Settle landing on the same channel between propose and pick),
    /// while a want staged `ByInput` -- pinned to the old utxo -- does
    /// not. Mirrors exactly what `Ctx::queue_refresh_txos` does on a
    /// real utxo-set refresh: drain the old queue's wants and
    /// re-propose each (via `propose_ref`) against a freshly rebuilt
    /// one.
    #[test]
    fn by_id_want_survives_its_channel_moving_to_a_new_utxo_but_by_input_does_not() {
        let validator_address: Address<kind::Any> =
            validator::address(network_parameters().network_id, None).into();
        let channel = opened_channel(1);
        let keytag = channel.keytag();
        let old_input = Input::new(Hash::<32>::from([1u8; 32]), 0);
        let new_input = Input::new(Hash::<32>::from([2u8; 32]), 0);

        let mut queue = Queue::new(network_parameters(), BuildConfig::default());
        queue
            .add_utxos(BTreeMap::from([(
                old_input.clone(),
                channel_output(&validator_address, &channel),
            )]))
            .unwrap();

        let add = Want::Add { amount: 1_000_000 };
        queue.propose_by_id(keytag.clone(), add.clone()).unwrap();
        queue.propose(old_input.clone(), add.clone()).unwrap();
        // Both staged (two distinct `Ref`s); `wills()` itself would
        // only show one, since both currently resolve to the same
        // `Input` and collapse onto one key in that Input-keyed map --
        // not a real conflict, since nothing stages both an `ById` and
        // a `ByInput` want against the same channel in practice.
        assert_eq!(queue.batch.wants.len(), 2, "both wants are staged");

        // The channel's utxo moves: the queue replaces its utxo set in place, as a refresh does.
        queue
            .replace_utxos(BTreeMap::from([(
                new_input.clone(),
                channel_output(&validator_address, &channel),
            )]))
            .unwrap();

        // Both wants are still staged; only the by-id one still resolves to a utxo.
        assert_eq!(queue.batch.wants.len(), 2, "a refresh discards nothing");
        let survivors = queue.wills();
        assert_eq!(survivors.len(), 1, "only the by-id want still resolves");
        assert!(survivors.contains_key(&new_input));
        // The stale one is removed by `evict_invalid`, which says what it removed.
        let evicted = queue.evict_invalid();
        assert_eq!(evicted.len(), 1);
        assert!(evicted.contains_key(&Ref::ByInput(old_input)));
        assert_eq!(queue.batch.wants.len(), 1);
    }

    /// The queue is a long-lived service: a refresh replaces what the chain showed and
    /// nothing it holds on its own account. A batch that is in flight stays in flight, so a
    /// verdict that arrives later still finds it.
    #[test]
    fn replacing_utxos_leaves_staged_picked_and_in_flight_state_alone() {
        let mut queue = Queue::new(network_parameters(), BuildConfig::default());
        queue.settings_mut().set_change_address(change_address());
        let open = |n| {
            Open::new(
                Channel::new(
                    constants(n),
                    Variables::new(5_000_000, Stage::Opened { subbed: 0 }),
                ),
                None,
            )
        };
        queue.add_open(open(1));
        let sent = queue
            .pick_and_build(Bounds::default(), &fuel())
            .expect("a single Open should build");
        queue.add_open(open(2));
        assert!(queue.in_flight());
        assert_eq!(queue.opens().len(), 1);

        queue.replace_utxos(BTreeMap::new()).unwrap();

        assert_eq!(queue.in_flight_ids().collect::<Vec<_>>(), vec![sent.id()]);
        assert_eq!(queue.opens().len(), 1, "the staged Open is untouched");
        assert!(queue.settings().change_address().is_some());
        // A verdict that arrives after the refresh still resolves the batch.
        assert!(queue.rollback(sent.id()));
        assert_eq!(queue.opens().len(), 2);
    }

    #[test]
    fn replacing_utxos_restages_anything_picked_but_not_built() {
        let mut queue = Queue::new(network_parameters(), BuildConfig::default());
        queue.add_open(Open::new(
            Channel::new(
                constants(1),
                Variables::new(5_000_000, Stage::Opened { subbed: 0 }),
            ),
            None,
        ));
        queue.pick(Bounds::default()).unwrap();
        assert_eq!(queue.opens().len(), 0);

        queue.replace_utxos(BTreeMap::new()).unwrap();

        assert_eq!(queue.opens().len(), 1);
        assert!(queue.picked_opens().is_empty());
    }

    #[test]
    fn replacing_utxos_with_a_non_channel_output_keeps_the_previous_view() {
        let validator_address: Address<kind::Any> =
            validator::address(network_parameters().network_id, None).into();
        let channel = opened_channel(1);
        let input = Input::new(Hash::<32>::from([1u8; 32]), 0);
        let mut queue = Queue::new(network_parameters(), BuildConfig::default());
        queue
            .add_utxos(BTreeMap::from([(
                input.clone(),
                channel_output(&validator_address, &channel),
            )]))
            .unwrap();

        let junk = Input::new(Hash::<32>::from([9u8; 32]), 0);
        let not_a_channel = Output::new(validator_address, cardano_sdk::Value::new(2_000_000));
        assert!(
            queue
                .replace_utxos(BTreeMap::from([(junk, not_a_channel)]))
                .is_err()
        );
        assert!(queue.channels().contains_key(&input));
    }

    /// A staged `Close` has no concrete `Will` until `pick` supplies bounds, so `wills()` does
    /// not show it, but it is still an intent against its channel's input and must be
    /// droppable by that input: a dead tx is recovered from by dropping what spent it.
    #[test]
    fn drop_intent_finds_a_close_that_wills_cannot_show() {
        let validator_address: Address<kind::Any> =
            validator::address(network_parameters().network_id, None).into();
        let channel = opened_channel(1);
        let input = Input::new(Hash::<32>::from([1u8; 32]), 0);
        let mut queue = Queue::new(network_parameters(), BuildConfig::default());
        queue
            .add_utxos(BTreeMap::from([(
                input.clone(),
                channel_output(&validator_address, &channel),
            )]))
            .unwrap();
        queue.propose(input.clone(), Want::Close).unwrap();

        assert!(
            queue.wills().is_empty(),
            "a Close has no will before bounds"
        );
        assert!(queue.has_staged());
        assert_eq!(queue.drop_intent(&input), Some(Want::Close));
        assert!(!queue.has_staged());
    }

    /// `drop_intent` (the stale-input recovery path `console::submit`
    /// uses after a `MissingInput`-shaped chain rejection) must find a
    /// `ById` want by whatever input it *currently* resolves to, not
    /// just a `ByInput` one.
    #[test]
    fn drop_intent_finds_a_by_id_want_by_its_current_resolution() {
        let validator_address: Address<kind::Any> =
            validator::address(network_parameters().network_id, None).into();
        let channel = opened_channel(1);
        let keytag = channel.keytag();
        let input = Input::new(Hash::<32>::from([1u8; 32]), 0);

        let mut queue = Queue::new(network_parameters(), BuildConfig::default());
        queue
            .add_utxos(BTreeMap::from([(
                input.clone(),
                channel_output(&validator_address, &channel),
            )]))
            .unwrap();
        queue
            .propose_by_id(keytag, Want::Add { amount: 1_000_000 })
            .unwrap();

        assert!(queue.drop_intent(&input).is_some());
        assert!(queue.wills().is_empty());
    }
}
