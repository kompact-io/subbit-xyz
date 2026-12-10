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
    /// Usually transient: the only big-enough utxo is locked by an in-flight tx and comes
    /// back as change when it lands.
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
    /// ExUnits overrun: next budget is `attempt_max * shrink_factor / 256`. (Size overruns
    /// use [`back_off`].) 0 turns both off: an overrun is an error.
    pub shrink_factor: u8,
    pub retries: u8,
    /// Fuel utxos (plain, `>= fuel_lovelace`) kept at `Settings::fuel_address`: how many
    /// txs can be in flight, since each locks its fuel until it lands.
    ///
    /// When short, a tx tops up from what its channel inputs release (`Sub` gain, `Settle`
    /// payout), one `fuel_lovelace` each; never from fuel, so `Open`/`Add` pay nothing.
    /// Still short once the tx's own fuel inputs are gone: change goes to the fuel wallet,
    /// not the change address. In-flight fuel isn't counted, so the wallet can end up a
    /// few over. 0: never.
    #[cfg_attr(feature = "serde", serde(default))]
    pub fuel_utxos: usize,
}

/// Protocol `maxTxSize` (preprod and mainnet). Hard ceiling; see `default_max_tx_size`.
pub const MAX_TX_SIZE: usize = 16_384;

/// Slack for what `accounting` leaves out (collateral input, change output, CBOR int-width
/// rounding). Deliberately generous: a live claim batch came in 4 bytes over with none.
const EXTRA_MARGIN: usize = 150;

/// Reserved for the change output on top of `fee_buffer` (ada-only min-UTxO ~0.98 ADA):
/// a saturated script batch's ~2 ADA fee otherwise leaves change under the minimum.
const MIN_CHANGE: Lovelace = 1_000_000;

/// Size once signed: one vkey witness per required signer. The wallet's own is reserved by
/// [`default_max_tx_size`]. Checking unsigned size let oversize txs through.
fn signed_size(tx: &Transaction<ReadyForSigning>, signers: usize) -> usize {
    tx.to_cbor().len() + signers * step::vkey_witness_bytes()
}

/// The one size back-off, for both the local check in [`Queue::build_within`] and a node's
/// size rejection: shrink `attempt` by the overrun ratio less 5%, by at least one byte,
/// never below 1.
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
    /// Covers `produced - spent + fee_buffer + MIN_CHANGE`.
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

    /// Enough to be collateral, or to cover a fee and change when spent as fuel.
    pub fn fuel_lovelace(&self) -> Lovelace {
        self.min_collateral_value.max(self.fee_buffer + MIN_CHANGE)
    }

    /// Shortfall against `fuel_utxos`, capped by what `released` (channel inputs net of
    /// channel outputs) funds beyond the fee reserve.
    fn fuel_top_up(&self, fuel: &Utxos, released: Lovelace) -> usize {
        let piece = self.fuel_lovelace();
        let have = self.fuel_pieces(fuel).count();
        let affordable = released.saturating_sub(self.fee_buffer + MIN_CHANGE) / piece;
        self.fuel_utxos
            .saturating_sub(have)
            .min(affordable as usize)
    }

    /// Fewer than `fuel_utxos` pieces left once this tx spends `fuel_inputs` and pays
    /// the top-up pieces among `outputs`: its change goes back to the fuel wallet, since
    /// that is the spent fuel's own money. Else a tx with no top-up to fund (small
    /// `Settle`, `Add`) would drain one piece to `change_address` for good.
    fn fuel_short_after(&self, fuel: &Utxos, fuel_inputs: &[Input], top_up: usize) -> bool {
        let kept = self
            .fuel_pieces(fuel)
            .filter(|input| !fuel_inputs.contains(input))
            .count();
        kept + top_up < self.fuel_utxos
    }

    /// Plain utxos big enough to be fuel or collateral.
    fn fuel_pieces<'a>(&self, fuel: &'a Utxos) -> impl Iterator<Item = &'a Input> {
        let piece = self.fuel_lovelace();
        fuel.iter()
            .filter(move |(_, output)| {
                is_collateral_candidate(output) && output.value().lovelace() >= piece
            })
            .map(|(input, _)| input)
    }

    /// `[]` when no script runs (a pure `Open` batch).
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

/// The slow-changing part of a `Queue`.
#[derive(Debug, Clone)]
#[cfg_attr(feature = "serde", derive(serde::Serialize, serde::Deserialize))]
pub struct Settings {
    network_parameters: NetworkParameters,
    build_config: BuildConfig,
    reference_utxo: Option<(Input, Output)>,
    change_address: Option<Address<kind::Any>>,
    /// Kept topped up per `BuildConfig::fuel_utxos`. Only needed when change goes elsewhere
    /// (`subbit-claim` sends it to the provider's main wallet). Unset: no top-ups.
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
    /// A keytag (`Constants::keytag`): whichever utxo backs the channel, re-resolved at
    /// every pick.
    ById(String),
    /// Pinned to this exact utxo.
    ByInput(Input),
}

#[derive(Debug, Clone, Default, PartialEq)]
pub struct Forgotten {
    pub channels: usize,
    /// `Ref::ByInput` wants pinned to those utxos.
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

/// What `pick` selected, with the `Bounds` and the `Will`s derived under them.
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

    /// Value of the channel utxos the `wills` spend.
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

    /// How a refresh reaches a long-lived queue: replaces only the chain view. Staged,
    /// in-flight and settings stay; a picked batch is unpicked. A want whose utxo is gone
    /// stays staged: `pick` skips it, `evict_invalid` removes it.
    ///
    /// All or nothing: if an output is not a channel, the previous view is kept.
    pub fn replace_utxos(&mut self, utxos: BTreeMap<Input, Output>) -> Result<(), Error> {
        let channels = channels_of(&utxos)?;
        self.unpick();
        self.channels = channels;
        self.utxos = utxos;
        Ok(())
    }

    /// Also drops staged wants against them, resolved before removal so `ById` ones are
    /// caught too.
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

    /// Excludes staged `Close`/`Elapse`: no `Will` until `pick` gives real bounds.
    pub fn wills(&self) -> BTreeMap<Input, Will> {
        wills_for(&self.batch.wants, &self.channels, &Bounds::default())
    }

    /// Unlike `wills`, includes `Close`/`Elapse`.
    pub fn wants(&self) -> &BTreeMap<Ref, Want> {
        &self.batch.wants
    }

    /// Unlike `wills().is_empty()`, counts a staged `Close`/`Elapse`.
    pub fn has_staged(&self) -> bool {
        !self.batch.is_empty()
    }

    /// Channels with work staged, picked or in flight. A step leaves only by landing
    /// (`finalize`) or being dropped as stale. An untracked `ByInput` want has no keytag.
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

    pub fn propose(&mut self, input: Input, want: Want) -> Result<(), Error> {
        self.propose_ref(Ref::ByInput(input), want)
    }

    pub fn propose_by_id(&mut self, keytag: impl Into<String>, want: Want) -> Result<(), Error> {
        self.propose_ref(Ref::ById(keytag.into()), want)
    }

    pub fn propose_ref(&mut self, r: Ref, want: Want) -> Result<(), Error> {
        let (_, channel) = resolve_ref(&r, &self.channels).ok_or(Error::MissingInput)?;
        // No bounds yet: `Bound` is "not yet decidable", not a refusal.
        if let Err(boxed) = channel.clone().try_will(want.clone(), &Bounds::default())
            && !matches!(boxed.1, step::Error::Bound { .. })
        {
            return Err(boxed.1.into());
        }
        self.batch.wants.insert(r, want);
        Ok(())
    }

    /// Whether staged `ByInput` or `ById`.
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

    pub fn drop_want(&mut self, r: &Ref) -> Option<Want> {
        self.batch.wants.remove(r)
    }

    /// `inputs` were spent by someone else's tx: they leave the view now, not at the next
    /// refresh. `ByInput` wants go too and are returned. `ById` wants stay staged,
    /// unresolved until a refresh shows the successor (`evict_invalid` then judges them).
    /// Non-channel inputs are ignored.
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

    /// Drops staged wants that no longer validate, including `ById` ones whose channel is
    /// gone entirely.
    pub fn evict_invalid(&mut self) -> BTreeMap<Ref, Want> {
        let dead: Vec<Ref> = self
            .batch
            .wants
            .iter()
            .filter(|(r, want)| match resolve_ref(r, &self.channels) {
                None => true,
                // As in `propose_ref`: `Bound` is not invalid.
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

    /// Drains staged work in strict priority order (`will_priority`, every `Open` last)
    /// against the `max_tx_size` byte budget. The first candidate that doesn't fit stops
    /// the drain; nothing smaller is looked for.
    pub fn pick(&mut self, bounds: Bounds) -> Result<(), BuildError> {
        let max_size = self.settings.build_config().max_tx_size;
        self.pick_within(bounds, max_size, &BTreeSet::new())
    }

    /// `exclude`: channel utxos a sent tx spends; they wait for its outcome.
    pub fn pick_within(
        &mut self,
        bounds: Bounds,
        max_size: usize,
        exclude: &BTreeSet<Input>,
    ) -> Result<(), BuildError> {
        self.pick_at(bounds, max_size, exclude.clone())
    }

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
            // The staged `Ref` and the `Input` it resolves to now.
            Will(Ref, Input, Will),
            Open(String),
        }

        // Below every `Will`: new business never outranks an existing channel.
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
                // A `Close`/`Elapse` missing its bound stays staged for a later pick.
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
                        // The budget caps how many `Sub`s fit: most valuable first.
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
        // So a Close-only batch carries no unused lower, and vice versa.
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

    /// Idempotent. Only bare `Want`s go back; wills and bounds are dropped, so the next
    /// `pick` resolves afresh.
    pub fn unpick(&mut self) {
        let picked = std::mem::take(&mut self.picked);
        self.batch.wants.extend(picked.batch.wants);
        self.batch.opens.extend(picked.batch.opens);
    }

    /// One attempt; `build_within` loops around it.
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

        // amaru rejects spending a utxo the tx also references, and `usable_fuel` allows
        // script-bearing utxos.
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
        // See `BuildConfig::fuel_utxos`.
        let mut top_up = 0;
        if let Some(fuel_address) = self.settings.fuel_address() {
            let released = spent.lovelace().saturating_sub(channel_lovelace);
            top_up = build_config.fuel_top_up(fuel, released);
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
        let change_address = match self.settings.fuel_address() {
            Some(fuel_address) if build_config.fuel_short_after(fuel, &fuel_inputs, top_up) => {
                fuel_address.clone()
            }
            _ => change_address,
        };

        let inputs: Vec<_> = self
            .tx_inputs()
            .into_iter()
            .map(|(input, data)| (input, Some(data)))
            .chain(fuel_inputs.iter().map(|i| (i.clone(), None)))
            .collect();
        let specified_signatories = self.tx_signers();
        let (lower_bound, upper_bound) = self.validity_interval();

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
                // A script failure happens inside `Transaction::build`, leaving no tx to
                // dump. Replaying the `with_*` calls gives a stand-in with the same
                // inputs/outputs/redeemers, enough for `aiken tx simulate`.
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

    /// Checks the real `signed_size` (not `accounting`'s estimate) against the limit:
    /// the first point an overrun is caught before the chain's `MaxTxSizeUTxO`.
    ///
    /// On an overrun (size, or ExUnits), while `shrink_factor > 0` and `retries` remain:
    /// unpick, shrink the budget, re-pick from scratch so priority order still decides.
    /// Otherwise `Oversized`. On success the pick moves to `in_flight` under the tx id.
    pub fn build(&mut self, fuel: &Utxos) -> Result<Transaction<ReadyForSigning>, BuildError> {
        let limit = self.settings.build_config().max_tx_size;
        self.build_within(fuel, limit)
    }

    /// `limit`: the caller's [`back_off`] after a node size rejection.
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
                // ExUnits overrun (`uplc`'s `OutOfExError`): `accounting` ignores ExUnits,
                // so a size-feasible batch can still pick too much.
                Err(BuildError::Balancing(msg))
                    if msg.contains("OutOfExError")
                        && build_config.shrink_factor > 0
                        && retries_left > 0 =>
                {
                    retries_left -= 1;
                    let next_max = attempt_max * build_config.shrink_factor as usize / 256;
                    tracing::warn!(attempt_max, next_max, retries_left, "build_over_ex_units");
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
                        "build_oversized"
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

    /// Done: its work leaves the queue and is handed back to report.
    pub fn finalize(&mut self, id: Hash<32>) -> Option<Batch> {
        self.in_flight.remove(&id)
    }

    /// Back to staged. Anything staged since for the same `Ref` or keytag is newer and wins.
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

    pub fn in_flight_batch(&self, id: &Hash<32>) -> Option<&Batch> {
        self.in_flight.get(id)
    }

    /// Without restaging: refused work, handed back to report.
    pub fn drop_in_flight(&mut self, id: Hash<32>) -> Option<Batch> {
        self.in_flight.remove(&id)
    }

    pub fn resolve(&self, r: &Ref) -> Option<Input> {
        resolve_ref(r, &self.channels).map(|(input, _)| input)
    }

    /// Continuing outputs, then opens.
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
        let to_slot = |d: Instant| {
            protocol_parameters.posix_to_slot(cardano_sdk::PosixMilliseconds::new(u64::from(d)))
        };
        let lower = self
            .picked
            .bounds
            .lower
            .map_or(SlotBound::None, |d| SlotBound::Inclusive(to_slot(d).into()));
        let upper = self
            .picked
            .bounds
            .upper
            .map_or(SlotBound::None, |d| SlotBound::Exclusive(to_slot(d).into()));
        (lower, upper)
    }
}

/// Unset or empty: no dumps.
pub const TX_DUMP_DIR_VAR: &str = "SUBBIT_TX_DUMP_DIR";

/// Writes `tx-dump-<id><tag>-{tx,inputs,outputs}.txt` in the hex-CBOR shape
/// `aiken tx simulate` takes, to replay a rejected or failed (`tag` `"-failed"`) tx.
/// Gated on [`TX_DUMP_DIR_VAR`], not a log filter: file I/O needs its own switch.
fn dump_for_simulate<State: IsTransactionBodyState>(
    tx: &Transaction<State>,
    resolved_inputs: &BTreeMap<Input, Output>,
    tag: &str,
) {
    static DIR: std::sync::OnceLock<Option<std::path::PathBuf>> = std::sync::OnceLock::new();
    let Some(dir) = DIR.get_or_init(|| {
        std::env::var_os(TX_DUMP_DIR_VAR)
            .filter(|d| !d.is_empty())
            .map(Into::into)
    }) else {
        return;
    };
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
        let path = dir.join(format!("tx-dump-{id}-{suffix}.txt"));
        if let Err(e) = std::fs::write(&path, hex::encode(bytes)) {
            tracing::warn!(path = %path.display(), error = %e, "tx_dump_failed");
        }
    }
    tracing::debug!(tx_id = %tx.id(), tag, dir = %dir.display(), "tx_dumped");
}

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

fn channels_of(utxos: &BTreeMap<Input, Output>) -> Result<BTreeMap<Input, Channel>, Error> {
    Ok(utxos
        .iter()
        .map(|(input, output)| Ok((input.clone(), Channel::try_from(output)?)))
        .collect::<Result<_, FromOutputError>>()?)
}

/// `ById`: first match wins (a keytag is unique per provider in practice).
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

/// Excludes datum-hash utxos (spending one needs datum bytes we never track) and reference
/// scripts (the validator's usually sits in this very wallet; spending it loses it).
fn usable_fuel(fuel: &Utxos) -> Utxos {
    fuel.iter()
        .filter(|(_, output)| {
            output.script().is_none()
                && !matches!(output.datum(), Some(cardano_sdk::Datum::Hash(_)))
        })
        .map(|(i, o)| (i.clone(), o.clone()))
        .collect()
}

/// Collateral candidates: no datum, no script, no native assets.
fn collateral_candidates(fuel: &Utxos) -> Utxos {
    fuel.iter()
        .filter(|(_, output)| is_collateral_candidate(output))
        .map(|(i, o)| (i.clone(), o.clone()))
        .collect()
}

fn is_collateral_candidate(output: &Output) -> bool {
    output.datum().is_none() && output.script().is_none() && output.value().assets().is_empty()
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

    #[test]
    fn validity_bounds_preserve_posix_milliseconds() {
        let params = &network_parameters().protocol_parameters;
        let instant = Instant::from_millis(1_655_769_600_123);
        let slot = params.posix_to_slot(cardano_sdk::PosixMilliseconds::new(u64::from(instant)));
        assert_eq!(u64::from(slot), 86_400);
        assert_eq!(
            u64::from(params.slot_to_posix(slot)),
            1_655_769_600_000,
            "slot conversion keeps sub-second input in milliseconds"
        );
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

    fn point(t: Instant) -> Bounds {
        Bounds {
            lower: Some(t),
            upper: Some(t),
        }
    }

    #[test]
    fn pick_and_build_caps_opens_and_leaves_the_rest_pending() {
        // Measured off a real 2-Open build: `size_estimate` alone underestimates
        // (no fuel/change/fee) and would trigger a shrink instead.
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

    /// Fits the marginal estimate but not the real tx: with shrinking off, `build` fails.
    #[test]
    fn build_errors_oversized_when_backoff_is_disabled() {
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

    /// As above with retries: shrinks, re-picks, and restages what it dropped.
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
        assert!(queue.finalize(built.id()).is_some());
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
    fn reference_script_fuel_is_never_selected() {
        let mut queue = Queue::new(network_parameters(), BuildConfig::default());
        queue.settings_mut().set_change_address(change_address());
        queue.add_open(Open::new(
            Channel::new(
                constants(1),
                Variables::new(5_000_000, Stage::Opened { subbed: 0 }),
            ),
            None,
        ));

        let script_input = Input::new(Hash::<32>::from([7u8; 32]), 0);
        let script_output = Output::new(change_address(), Value::new(90_000_000))
            .with_plutus_script(crate::VALIDATOR.script.clone());
        let fuel = BTreeMap::from([(script_input, script_output)]);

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

        // An `Elapse` also needs `lower` past `elapse_at`: 100 isn't past 200.
        queue.pick(point(Instant::from_secs(100))).unwrap();
        assert_eq!(queue.picked.batch.wants.len(), 1);
        assert_eq!(
            queue.batch.wants.len(),
            1,
            "the not-yet-legal Elapse stays staged"
        );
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
        // `lower` must be strictly past `elapse_at`.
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

        assert!(matches!(
            queue.pick(point(lower - Duration::from_secs(1))),
            Err(BuildError::Empty)
        ));
        assert_eq!(queue.batch.wants.len(), 1);

        queue.pick(point(lower)).unwrap();
        assert_eq!(queue.picked.batch.wants.len(), 1);
        assert_eq!(queue.batch.wants.len(), 0);
        assert_eq!(queue.picked.bounds.lower, Some(lower));
        assert_eq!(
            queue.picked.bounds.upper, None,
            "an Elapse-only tx shouldn't carry an upper bound it has no use for"
        );
    }

    /// A `Close` skipped for lack of `upper` stays a bare `Want`, resolved afresh later.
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
        // Something else staged, so the pick isn't `Empty`.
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

    /// One vs two Opens: the real CBOR delta is exactly `size_estimate`.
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

    /// Same for `Will`s (same consumer, so no new signer): bounded by `size_estimate`
    /// plus one `redeemer_witness_overhead`.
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

        // Upper bound only: the overhead is worst case, this build's ex-units a placeholder.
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
    /// A tx that locks funds (an `Add`) never pays for fuel. A tx that spends a piece and
    /// can't afford a top-up returns its change to the fuel wallet: the 2026-12-09 preprod
    /// smoke drained all four pieces to the change address in four small `Settle`s.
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
        // (top-up pieces, change went to the fuel wallet). Change is the last output.
        let topped_up = |channel: Channel, want: Want, fuel: &Utxos| -> (Vec<u64>, bool) {
            let mut queue = base.clone();
            let output = Output::new(validator_address.clone(), channel.buffered_value())
                .with_datum(to_plutus_data(channel.datum()));
            queue
                .add_utxos(BTreeMap::from([(input.clone(), output)]))
                .unwrap();
            queue.propose(input.clone(), want).unwrap();
            queue.pick(Bounds::default()).unwrap();
            let tx = queue.build(fuel).unwrap();
            let mut outputs: Vec<_> = tx.outputs().collect();
            let change = outputs.pop().unwrap();
            let pieces = outputs
                .iter()
                .filter(|o| *o.address() == fuel_address)
                .map(|o| o.value().lovelace())
                .collect();
            (pieces, *change.address() == fuel_address)
        };
        // An `End` releases the whole channel: 50 ADA, plenty for three pieces.
        let settled = Channel::new(constants(1), Variables::new(50_000_000, Stage::Settled));

        // One fuel utxo (plus dust that can't be collateral): three more.
        let short: Utxos = [fuel_utxo(0, 20_000_000), fuel_utxo(1, 2_500_000)]
            .into_iter()
            .collect();
        assert_eq!(
            topped_up(settled.clone(), Want::End, &short),
            (vec![piece; 3], false)
        );

        // Already four: nothing for the fuel wallet.
        let enough: Utxos = (0..4).map(|n| fuel_utxo(n, 20_000_000)).collect();
        assert_eq!(topped_up(settled, Want::End, &enough), (vec![], false));

        // An `Add` releases nothing, so it never pays for fuel; the fuel it spends returns.
        assert_eq!(
            topped_up(opened_channel(1), Want::Add { amount: 1_000_000 }, &short),
            (vec![], true)
        );

        // Exactly four pieces, and an `End` releasing 3 ADA: too little for a top-up, so
        // it spends a piece. Its change replaces that piece.
        let pieces: Utxos = (0..4).map(|n| fuel_utxo(n, piece)).collect();
        let small = Channel::new(constants(1), Variables::new(1_000_000, Stage::Settled));
        assert_eq!(topped_up(small, Want::End, &pieces), (vec![], true));
    }

    /// Fuel covers `fee_buffer` and the change output's min-UTxO.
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

    /// No big-enough plain utxo: the typed `NoCollateral`, not an opaque balancing error.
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

    /// The size check counts the consumer witnesses added after build.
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

    /// A `ById` want survives its channel's utxo moving (e.g. a concurrent claim);
    /// a `ByInput` one does not.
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
        // `wills()` would show one: both resolve to the same `Input`.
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

    /// A refresh leaves in-flight batches alone, so a later verdict still finds them.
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

    /// A staged `Close` (absent from `wills()`) is still droppable by its input.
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

    /// `drop_intent` finds a `ById` want by the input it currently resolves to.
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
