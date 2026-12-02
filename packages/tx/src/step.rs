use minicbor::{Decode, Encode};
use subbit_core::{Hash28, Instant, Iou};
use subbit_l1_dto::{Constants, Cont, Eol, Step};

use crate::{channel::Channel, iou, variables};

// Can: advisory, derived from channel state, shown to user.

#[derive(Debug, Clone, PartialEq, Eq, Encode, Decode)]
#[cfg_attr(feature = "serde", derive(serde::Serialize, serde::Deserialize))]
pub enum Can {
    #[n(0)]
    Add,
    #[n(1)]
    Sub {
        #[n(0)]
        available: u64,
    },
    #[n(2)]
    Close,
    #[n(3)]
    Settle {
        #[n(0)]
        before: Instant,
        #[n(1)]
        available: u64,
    },
    #[n(4)]
    End,
    #[n(5)]
    Elapse {
        #[n(0)]
        after: Instant,
    },
}

// Want: user expression, flat, unconstrained.

#[derive(Debug, Clone, PartialEq, Encode, Decode)]
#[cfg_attr(feature = "serde", derive(serde::Serialize, serde::Deserialize))]
pub enum Want {
    #[n(0)]
    Add {
        #[n(0)]
        amount: u64,
    },
    #[n(1)]
    Sub {
        #[n(0)]
        iou: Iou,
    },
    #[n(2)]
    Close,
    #[n(3)]
    Settle {
        #[n(0)]
        iou: Iou,
    },
    #[n(4)]
    End,
    #[n(5)]
    Elapse,
}

impl Want {
    pub fn label(&self) -> &'static str {
        match self {
            Want::Add { .. } => "Add",
            Want::Sub { .. } => "Sub",
            Want::Close => "Close",
            Want::Settle { .. } => "Settle",
            Want::End => "End",
            Want::Elapse => "Elapse",
        }
    }
}

// Will: validated step; Cont produces a utxo, Eol does not.

#[derive(Debug, Clone, PartialEq, Encode, Decode)]
#[cfg_attr(feature = "serde", derive(serde::Serialize, serde::Deserialize))]
pub enum Will {
    #[n(0)]
    Cont {
        #[n(0)]
        output: Box<Channel>,
        #[n(1)]
        step: WillCont,
    },
    #[n(1)]
    Eol {
        #[n(0)]
        step: WillEol,
    },
}

impl Will {
    pub fn cont(output: Channel, step: WillCont) -> Self {
        Self::Cont {
            output: Box::new(output),
            step,
        }
    }

    pub fn eol(step: WillEol) -> Self {
        Self::Eol { step }
    }

    /// Only `Close` (validator: `expect Finite(upper_bound)`).
    pub fn needs_upper(&self) -> bool {
        matches!(
            self,
            Will::Cont {
                step: WillCont::Close,
                ..
            }
        )
    }

    /// Only `Elapse` (validator checks `lower` against `elapse_at`).
    pub fn needs_lower(&self) -> bool {
        matches!(
            self,
            Will::Eol {
                step: WillEol::Elapse
            }
        )
    }

    pub fn to_step(&self) -> Step {
        match self {
            Will::Cont { step, .. } => Step::Cont(step.to_step()),
            Will::Eol { step } => Step::Eol(step.to_step()),
        }
    }

    pub fn is_provider(&self) -> bool {
        match self {
            Will::Cont { step, .. } => step.is_provider(),
            _ => false,
        }
    }

    pub fn signer(&self, constants: &Constants) -> Hash28 {
        if self.is_provider() {
            *constants.provider()
        } else {
            *constants.consumer()
        }
    }

    /// Marginal CBOR bytes: input ref, step entry, and any new output.
    /// Excludes [`redeemer_witness_overhead`] and signer costs; see `accounting`.
    pub fn size_estimate(&self) -> usize {
        use cardano_sdk::{Hash, Input, cbor::ToCbor};
        // Every input ref encodes to the same length.
        let input_ref_bytes = Input::new(Hash::<32>::from([0u8; 32]), 0).to_cbor().len();
        let step_bytes = minicbor::to_vec(self.to_step()).expect("encode").len();
        let output_bytes = match self {
            Will::Cont { output, .. } => output.size_estimate(),
            Will::Eol { .. } => 0,
        };
        input_ref_bytes + step_bytes + output_bytes
    }
}

/// `maxTxExecutionUnits` (same on preprod and mainnet). Only sizes the
/// worst-case `ExecutionUnits` encoding; `ProtocolParameters` lacks it.
const MAX_EXECUTION_UNITS: (u64, u64) = (14_000_000, 10_000_000_000);

/// More inputs than this can't fit the 16KB tx cap.
const MAX_PLAUSIBLE_REDEEMER_INDEX: u32 = u16::MAX as u32;

/// Worst-case redeemer-map entry (pointer + ex-units) per spent script input,
/// on top of the step data `Will::size_estimate` counts: 5 + 15 = 20 bytes.
pub fn redeemer_witness_overhead() -> usize {
    use cardano_sdk::{ExecutionUnits, RedeemerPointer, cbor::ToCbor};
    let ptr_bytes = RedeemerPointer::from_spend(MAX_PLAUSIBLE_REDEEMER_INDEX)
        .to_cbor()
        .len();
    let (mem, steps) = MAX_EXECUTION_UNITS;
    let ex_units_bytes = ExecutionUnits::new(mem, steps).to_cbor().len();
    ptr_bytes + ex_units_bytes
}

/// One more `required_signers` entry. The set header is batch-level, not counted.
pub fn signer_bytes() -> usize {
    use cardano_sdk::{Hash, cbor::ToCbor};
    Hash::<28>::from([0u8; 28]).to_cbor().len()
}

/// The vkey witness matching a `signer_bytes` entry. Replicates
/// `pallas::VKeyWitness` (a plain 2-array), which `cardano_sdk` doesn't re-export.
pub fn vkey_witness_bytes() -> usize {
    let mut buf = Vec::new();
    let mut e = minicbor::Encoder::new(&mut buf);
    e.array(2).expect("encode");
    e.bytes(&[0u8; 32]).expect("encode"); // vkey
    e.bytes(&[0u8; 64]).expect("encode"); // signature
    buf.len()
}

#[cfg(test)]
mod tests {
    use super::*;
    use subbit_core::{Duration, Signature, Tag, VerifyingKey};
    use subbit_l1_dto::{Asset, Constants as L1Constants, Stage};

    use crate::Variables;

    fn constants() -> L1Constants {
        L1Constants::new(
            Tag::from(b"t".to_vec()),
            Asset::Lovelace,
            VerifyingKey::from([1u8; 32]),
            Hash28::from([2u8; 28]),
            Hash28::from([3u8; 28]),
            Duration::from_secs(900),
        )
    }

    fn channel(stage: Stage) -> Channel {
        Channel::new(constants(), Variables::new(5_000_000, stage))
    }

    /// How many `Sub`s fit in one tx: lovelace vs native asset, below/above the
    /// 2^32 5-vs-9-byte CBOR int boundary.
    #[test]
    fn sub_capacity_per_tx_lovelace_vs_native_asset() {
        fn lovelace_channel(amount: u64, subbed: u64) -> Channel {
            Channel::new(
                constants(),
                Variables::new(amount, Stage::Opened { subbed }),
            )
        }
        fn native_constants() -> L1Constants {
            L1Constants::new(
                Tag::from(b"t".to_vec()),
                Asset::Native {
                    hash: Hash28::from([7u8; 28]),
                    name: b"TOKEN".to_vec(),
                },
                VerifyingKey::from([1u8; 32]),
                Hash28::from([2u8; 28]),
                Hash28::from([3u8; 28]),
                Duration::from_secs(900),
            )
        }
        fn native_channel(amount: u64, subbed: u64) -> Channel {
            Channel::new(
                native_constants(),
                Variables::new(amount, Stage::Opened { subbed }),
            )
        }
        fn sub_will(channel: Channel, iou_amount: u64, gain: u64) -> Will {
            Will::cont(
                channel,
                WillCont::sub(
                    subbit_core::Iou::new(iou_amount, Signature::new([0u8; 64])),
                    gain,
                ),
            )
        }
        let budget = crate::queue::default_max_tx_size() - (signer_bytes() + vkey_witness_bytes());
        let overhead = redeemer_witness_overhead();
        let fits = |will: Will| budget / (will.size_estimate() + overhead);

        let lovelace_small = fits(sub_will(
            lovelace_channel(5_000_000, 1_000_000),
            1_000_000,
            100,
        ));
        let lovelace_large = fits(sub_will(
            lovelace_channel(10_000_000_000, 6_000_000_000),
            6_000_000_000,
            100,
        ));
        let native_small = fits(sub_will(
            native_channel(5_000_000, 1_000_000),
            1_000_000,
            100,
        ));
        let native_large = fits(sub_will(
            native_channel(10_000_000_000, 6_000_000_000),
            6_000_000_000,
            100,
        ));
        println!(
            "Subs per tx -- lovelace: {lovelace_small} (<2^32) / {lovelace_large} (>=2^32); \
             native asset: {native_small} (<2^32) / {native_large} (>=2^32)"
        );
        assert_eq!((lovelace_small, lovelace_large), (48, 47));
        assert_eq!((native_small, native_large), (39, 38));
    }

    /// Preprod CBOR: ~44B for `End`, ~116B + output for `Settle`.
    #[test]
    fn settle_costs_more_than_end() {
        let end = Will::eol(WillEol::end());
        let settle = Will::cont(
            channel(Stage::Settled),
            WillCont::settle(subbit_core::Iou::new(0, Signature::new([0u8; 64])), 0),
        );
        assert!(
            settle.size_estimate() > end.size_estimate() + 100,
            "end={} settle={}",
            end.size_estimate(),
            settle.size_estimate()
        );
    }

    #[test]
    fn end_has_no_output_contribution() {
        let end = Will::eol(WillEol::end());
        assert!(end.size_estimate() < 50, "end={}", end.size_estimate());
    }

    /// Pinned so a CBOR-library change shows here, not as `MaxTxSizeUTxO`.
    #[test]
    fn redeemer_witness_overhead_matches_measured_cbor() {
        assert_eq!(redeemer_witness_overhead(), 20);
    }

    #[test]
    fn signer_bytes_matches_measured_cbor() {
        // 2-byte header + 28.
        assert_eq!(signer_bytes(), 30);
    }

    #[test]
    fn vkey_witness_bytes_matches_measured_cbor() {
        // 1 + (2 + 32) + (2 + 64).
        assert_eq!(vkey_witness_bytes(), 101);
    }
}

#[derive(Debug, Clone, PartialEq, Encode, Decode)]
#[cfg_attr(feature = "serde", derive(serde::Serialize, serde::Deserialize))]
pub enum WillCont {
    #[n(0)]
    Add {
        #[n(0)]
        amount: u64,
    },
    #[n(1)]
    Sub {
        #[n(0)]
        iou: Iou,
        #[n(1)]
        gain: u64,
    },
    #[n(2)]
    Close,
    #[n(3)]
    Settle {
        #[n(0)]
        iou: Iou,
        #[n(1)]
        gain: u64,
    },
}

impl WillCont {
    pub fn add(amount: u64) -> Self {
        Self::Add { amount }
    }
    pub fn sub(iou: Iou, gain: u64) -> Self {
        Self::Sub { iou, gain }
    }
    pub fn close() -> Self {
        Self::Close
    }
    pub fn settle(iou: Iou, gain: u64) -> Self {
        Self::Settle { iou, gain }
    }

    pub fn to_step(&self) -> Cont {
        match self {
            WillCont::Add { .. } => Cont::Add,
            WillCont::Sub { iou, .. } => Cont::Sub {
                n: iou.amount(),
                sig: *iou.signature(),
            },
            WillCont::Close => Cont::Close,
            WillCont::Settle { iou, .. } => Cont::Settle {
                n: iou.amount(),
                sig: *iou.signature(),
            },
        }
    }

    fn is_provider(&self) -> bool {
        matches!(self, WillCont::Sub { .. } | WillCont::Settle { .. })
    }
}

#[derive(Debug, Clone, PartialEq, Encode, Decode)]
#[cfg_attr(feature = "serde", derive(serde::Serialize, serde::Deserialize))]
pub enum WillEol {
    #[n(0)]
    End,
    #[n(1)]
    Elapse,
}

impl WillEol {
    pub fn end() -> Self {
        Self::End
    }
    pub fn elapse() -> Self {
        Self::Elapse
    }

    pub fn to_step(&self) -> Eol {
        match self {
            WillEol::End => Eol::End,
            WillEol::Elapse => Eol::Elapse,
        }
    }
}

/// Per-channel: Want is invalid for this Channel.
#[derive(Debug, Clone, thiserror::Error)]
pub enum Error {
    #[error(transparent)]
    Variables(#[from] variables::Error),
    #[error("IOU failed verification")]
    Iou(#[from] iou::Error),
    #[error("time bound infeasible: {reason}")]
    Bound { reason: &'static str },
}
