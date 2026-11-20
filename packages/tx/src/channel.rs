use cardano_sdk::{Hash, Output, Value, cbor::ToCbor};
use minicbor::{Decode, Encode};
use subbit_core::{Hash28, Iou};
use subbit_l1_dto::{Asset, Constants, Datum, Stage};

use crate::{
    Bounds, MIN_ADA_BUFFER, VALIDATOR, Variables, iou,
    step::{self, Want, Will, WillCont, WillEol},
    variables,
};

/// Data obtained from parsing a channel
#[derive(Debug, Clone, PartialEq, Encode, Decode)]
#[cfg_attr(feature = "serde", derive(serde::Serialize, serde::Deserialize))]
pub struct Channel {
    #[n(0)]
    constants: Constants,
    #[n(1)]
    variables: Variables,
}

/// A channel paired with the error produced while trying to step it.
/// `try_step` and `try_will` always hand `self` back unchanged on failure,
/// so callers can inspect the channel that rejected the transition.
type Failed<T = Channel> = Box<(T, step::Error)>;

#[derive(Debug, Clone, thiserror::Error)]
pub enum FromOutputError {
    #[error("Expect Shelley Address")]
    ShelleyAddress,
    #[error("Expect Script Payment Credential")]
    ScriptCredential,
    #[error("Expect Konduit Payment Credential")]
    KonduitCredential,
    #[error("Expect datum")]
    Datum,
    #[error("Expect Inline datum")]
    Inline,
    #[error("Failed to parse datum: {0}")]
    ParseDatum(String),
    #[error("Own hash is wrong")]
    OwnHash,
}

impl TryFrom<&Output> for Channel {
    type Error = FromOutputError;

    fn try_from(output: &Output) -> Result<Self, Self::Error> {
        let Some(address) = output.address().as_shelley() else {
            return Err(FromOutputError::ShelleyAddress);
        };
        let Some(hash) = address.payment().as_script() else {
            return Err(FromOutputError::ScriptCredential);
        };
        if hash != VALIDATOR.hash {
            return Err(FromOutputError::KonduitCredential);
        }
        let Some(datum) = output.datum() else {
            return Err(FromOutputError::Datum);
        };
        let cardano_sdk::Datum::Inline(data) = datum else {
            return Err(FromOutputError::Inline);
        };
        let Datum {
            own_hash,
            constants,
            stage,
        } = minicbor::decode(&data.to_cbor())
            .map_err(|err| FromOutputError::ParseDatum(err.to_string()))?;
        if <[u8; 28]>::from(own_hash) != <[u8; 28]>::from(VALIDATOR.hash) {
            return Err(FromOutputError::OwnHash);
        }
        let value = output.value();
        let amount = match constants.asset() {
            Asset::Lovelace => value.lovelace().saturating_sub(MIN_ADA_BUFFER),
            Asset::Native { hash, name } => value
                .assets()
                .get(&Hash::<28>::from(<[u8; 28]>::from(*hash)))
                .and_then(|t| t.get(name))
                .copied()
                .unwrap_or(0),
        };
        let variables = Variables::new(amount, stage);
        Ok(Self {
            constants,
            variables,
        })
    }
}

impl Channel {
    pub fn new(constants: Constants, variables: Variables) -> Self {
        Self {
            constants,
            variables,
        }
    }

    pub fn constants(&self) -> &Constants {
        &self.constants
    }

    /// Shorthand for `self.constants().keytag()`.
    pub fn keytag(&self) -> String {
        self.constants.keytag()
    }

    pub fn variables(&self) -> &Variables {
        &self.variables
    }

    /// The buffered amount, expressed as a `Value` in this channel's currency.
    ///
    /// Uses `saturating_add` to mirror the `saturating_sub` used when this
    /// amount was originally derived in `TryFrom<&Output>`, avoiding a
    /// debug-mode panic / release-mode wraparound in the (unlikely) case
    /// `amount` is near `u64::MAX`.
    pub fn buffered_value(&self) -> Value<u64> {
        let amount = self.variables().amount();
        if let Asset::Native { hash, name } = self.constants().asset() {
            Value::new(MIN_ADA_BUFFER).with_assets([(
                Hash::<28>::from(<[u8; 28]>::from(*hash)),
                [(name.clone(), amount)],
            )])
        } else {
            Value::new(amount.saturating_add(MIN_ADA_BUFFER))
        }
    }

    pub fn datum(&self) -> Datum {
        Datum {
            own_hash: Hash28::from(<[u8; 28]>::from(VALIDATOR.hash)),
            constants: self.constants.clone(),
            stage: self.variables.stage().clone(),
        }
    }

    /// Estimated CBOR-encoded byte size of this channel's own output
    /// (address + value + inline datum) as it would actually appear
    /// in a transaction -- measured by building the real shape and
    /// encoding it (network doesn't affect byte length, only the
    /// address header's network nibble, so any network works here),
    /// not a hand-picked guess. A native-asset channel's own
    /// `Constants`/`Value` cost measurably more than lovelace's --
    /// that's read off directly here, not special-cased.
    pub fn size_estimate(&self) -> usize {
        let address = crate::validator::address(
            cardano_sdk::NetworkId::from(cardano_sdk::Network::Preprod),
            None,
        );
        let output = Output::new(address.into(), self.buffered_value())
            .with_datum(crate::to_plutus_data(self.datum()));
        output.to_cbor().len()
    }

    pub fn can(&self) -> Vec<crate::step::Can> {
        use crate::step::Can;
        match self.variables.stage() {
            Stage::Opened { .. } => {
                let available = self.variables.amount();
                vec![Can::Add, Can::Sub { available }, Can::Close]
            }
            Stage::Closed { elapse_at, .. } => {
                let available = self.variables.amount();
                vec![
                    Can::Settle {
                        before: *elapse_at,
                        available,
                    },
                    Can::Elapse { after: *elapse_at },
                ]
            }
            Stage::Settled => vec![Can::End],
        }
    }

    /// Runs `f` against current state; on success, replaces `variables` in
    /// place and returns whatever extra value `f` produced. On failure,
    /// `self` is handed back unchanged.
    fn try_step<F, T>(mut self, f: F) -> Result<(Self, T), Failed>
    where
        F: FnOnce(&Self) -> Result<(Variables, T), step::Error>,
    {
        match f(&self) {
            Ok((variables, extra)) => {
                self.variables = variables;
                Ok((self, extra))
            }
            Err(err) => Err(self.fail(err)),
        }
    }

    fn try_verify(&self, iou: &Iou) -> Result<(), iou::Error> {
        if subbit_core::crypto::verify_iou(self.constants.iou_key(), self.constants.tag(), iou) {
            Ok(())
        } else {
            Err(iou::Error)
        }
    }

    /// Boxes `self` up with `err`, converting `err` into `step::Error`
    fn fail<E: Into<step::Error>>(self, err: E) -> Failed {
        Box::new((self, err.into()))
    }

    /// `bounds` is the single window the resulting tx would be valid in --
    /// only `Close`/`Elapse` ever look at it (see `Will::needs_upper`/`needs_lower`).
    /// Neither `Want` carries its own time any more: a `Close`'s `upper`
    /// (and the `elapse_at` it commits the channel to) and an `Elapse`'s
    /// `lower` are always *this* `bounds`, verbatim -- there's exactly one
    /// validity interval per tx, so there's nothing else they could be.
    ///
    /// Called with no real `bounds` yet (`propose_ref`/`evict_invalid`,
    /// staging/cheaply re-checking a want before a `bounds` is even in the
    /// picture), a `Close`/`Elapse` whose stage otherwise matches comes back
    /// `Err(step::Error::Bound)` rather than a resolved `Will` -- callers in
    /// that position treat `Bound` as "not yet decidable", never as
    /// "invalid". Only `pick_at`, with the caller's real `bounds`, resolves
    /// these for real: a `Close` always succeeds once an `upper` is given (it
    /// has no feasibility of its own to fail); an `Elapse` still may not --
    /// `Variables::elapse` rejects a `lower` that hasn't passed the
    /// channel's own `elapse_at`. Either way, a `bounds` missing the side a
    /// picked want needed means that want was never eligible to pick in the
    /// first place.
    pub fn try_will(self, want: Want, bounds: &Bounds) -> Result<Will, Failed> {
        match want {
            Want::Add { amount } => self
                .try_step(|c| Ok((c.variables.add(amount)?, ())))
                .map(|(channel, ())| Will::cont(channel, WillCont::add(amount))),

            Want::Sub { iou } => {
                self.try_verify(&iou)
                    .map_err(|err| self.clone().fail(err))?;
                self.try_step(|c| c.variables.sub(iou.amount()).map_err(step::Error::from))
                    .map(|(channel, gain)| Will::cont(channel, WillCont::sub(iou, gain)))
            }

            Want::Close => {
                let Some(upper) = bounds.upper else {
                    return if self.variables.stage().is_opened() {
                        Err(self.fail(step::Error::Bound {
                            reason: "Close needs an upper bound",
                        }))
                    } else {
                        let err = variables::Error::pair(self.variables.stage().label(), "Close");
                        Err(self.fail(err))
                    };
                };
                self.try_step(|c| Ok((c.variables.close(&upper, c.constants.close_period())?, ())))
                    .map(|(channel, ())| Will::cont(channel, WillCont::close()))
            }

            Want::Settle { iou } => {
                self.try_verify(&iou)
                    .map_err(|err| self.clone().fail(err))?;
                self.try_step(|c| c.variables.settle(iou.amount()).map_err(step::Error::from))
                    .map(|(channel, gain)| Will::cont(channel, WillCont::settle(iou, gain)))
            }

            Want::Elapse => {
                let Some(lower) = bounds.lower else {
                    return if matches!(self.variables.stage(), Stage::Closed { .. }) {
                        Err(self.fail(step::Error::Bound {
                            reason: "Elapse needs a lower bound",
                        }))
                    } else {
                        let err = variables::Error::pair(self.variables.stage().label(), "Elapse");
                        Err(self.fail(err))
                    };
                };
                self.variables
                    .elapse(&lower)
                    .map_err(|err| self.fail(err))?;
                Ok(Will::eol(WillEol::elapse()))
            }

            Want::End => {
                self.variables.end().map_err(|err| self.fail(err))?;
                Ok(Will::eol(WillEol::end()))
            }
        }
    }
}
