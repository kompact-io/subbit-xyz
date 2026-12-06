use minicbor::{Decode, Encode};
use redb::{TypeName, Value as RedbValue};
use serde::{Deserialize, Serialize};
use subbit_core::Iou;
use subbit_index_dto_http::OutputReference;

use crate::{Aux, Bucket};

#[derive(Debug, thiserror::Error)]
pub enum Error {
    #[error("other")]
    Other,
    #[error("not active")]
    Inactive,
    #[error("iou is old")]
    OldIou,
    #[error("iou invalid")]
    InvalidIou,
    /// The wire's `NoChannel`.
    #[error("no backing")]
    NoBacking,
    #[error("insufficient funds")]
    InsufficientFunds,
}

#[derive(Debug, Clone, Serialize, Deserialize, Encode, Decode, PartialEq)]
pub struct Backing {
    #[n(0)]
    amount: u64,
    #[n(1)]
    subbed: u64,
}

/// `<amount>-<subbed>`.
impl std::fmt::Display for Backing {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        write!(f, "{}-{}", self.amount, self.subbed)
    }
}

impl Backing {
    pub fn new(amount: u64, subbed: u64) -> Self {
        Self { amount, subbed }
    }

    /// `committed` is cumulative, so the `subbed` part is discounted.
    pub fn backs(&self, committed: u64) -> bool {
        committed.saturating_sub(self.subbed) < self.amount
    }
}

/// Stored under its `Keytag`, which it does not hold. Signature checks are
/// the caller's job.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize, Encode, Decode)]
pub struct Channel {
    #[n(0)]
    backing: Option<Backing>,

    #[n(1)]
    iou: Option<Iou>,

    #[n(2)]
    spent: u64,

    #[n(3)]
    bucket: Bucket,

    #[n(4)]
    aux: Aux,

    /// From `index_output`. `None`: no `Output` has covered this channel
    /// yet; `Some(vec![])`: one has, and nothing is safe right now.
    #[n(5)]
    safe_to_settle: Option<Vec<OutputReference>>,
}

impl Channel {
    pub fn new(
        backing: Option<Backing>,
        iou: Option<Iou>,
        spent: u64,
        bucket: Bucket,
        aux: Aux,
        safe_to_settle: Option<Vec<OutputReference>>,
    ) -> Self {
        Self {
            backing,
            iou,
            spent,
            bucket,
            aux,
            safe_to_settle,
        }
    }

    pub fn iou(&self) -> Option<&Iou> {
        self.iou.as_ref()
    }

    pub fn bucket(&self) -> &Bucket {
        &self.bucket
    }

    pub fn backing(&self) -> Option<&Backing> {
        self.backing.as_ref()
    }

    pub fn safe_to_settle(&self) -> Option<&[OutputReference]> {
        self.safe_to_settle.as_deref()
    }

    pub fn spent(&self) -> u64 {
        self.spent
    }

    pub fn aux(&self) -> &Aux {
        &self.aux
    }

    pub fn committed(&self) -> Option<u64> {
        self.iou().map(|x| x.amount())
    }

    pub fn subbed(&self) -> Option<u64> {
        self.backing().map(|x| x.subbed)
    }

    pub fn uncommitted(&self) -> Option<u64> {
        if let Some(backing) = self.backing()
            && let Some(committed) = self.committed()
        {
            Some(
                backing
                    .amount
                    .saturating_sub(committed.saturating_sub(backing.subbed)),
            )
        } else {
            None
        }
    }

    pub fn try_active(&self) -> Result<(), Error> {
        if self.aux().is_active() {
            Ok(())
        } else {
            Err(Error::Inactive)
        }
    }

    pub fn spendable(&self) -> Option<u64> {
        if self.aux().is_active() {
            self.committed().map(|x| x.saturating_sub(self.spent()))
        } else {
            None
        }
    }

    pub fn can_spend(&self, cost: u64) -> bool {
        self.spendable().is_some_and(|spendable| spendable >= cost)
    }

    pub fn apply_backing(&mut self, backing: Option<Backing>) {
        self.backing = backing;
    }

    pub fn apply_safe_to_settle(&mut self, safe_to_settle: Option<Vec<OutputReference>>) {
        self.safe_to_settle = safe_to_settle;
    }

    /// Caller must `verify_iou` first. Returns the increase.
    pub fn apply_iou(&mut self, iou: Iou) -> Result<u64, Error> {
        self.try_active()?;
        let curr = self.iou().map_or(0, |x| x.amount());
        let delta = iou.amount().saturating_sub(curr);
        if delta == 0 {
            return Err(Error::OldIou);
        }
        let Some(backing) = self.backing() else {
            return Err(Error::NoBacking);
        };
        if !backing.backs(iou.amount()) {
            return Err(Error::InsufficientFunds);
        }
        self.iou = Some(iou);
        Ok(delta)
    }

    pub fn apply_spend(&mut self, cost: u64) -> Result<(), Error> {
        self.try_active()?;
        if !self.can_spend(cost) {
            return Err(Error::InsufficientFunds);
        }
        self.spent += cost;
        Ok(())
    }

    pub fn apply_refund(&mut self, amount: u64) {
        self.spent = self.spent.saturating_sub(amount);
    }

    pub fn summary(&self) -> ChannelSummary {
        ChannelSummary {
            is_active: self.aux().is_active(),
            iou: self.iou().cloned(),
            safe_to_settle: self.safe_to_settle().map(<[_]>::to_vec).unwrap_or_default(),
            backing: self.backing().cloned(),
        }
    }
}

/// What an external actor (e.g. a provider tx service) needs to decide on
/// `Sub`/`Settle`.
#[derive(Debug, Clone, Serialize, Deserialize, Encode, Decode, PartialEq)]
pub struct ChannelSummary {
    #[n(0)]
    pub is_active: bool,
    #[n(1)]
    pub iou: Option<Iou>,
    /// Flattened: `None` and empty mean the same to an external reader.
    #[n(2)]
    pub safe_to_settle: Vec<OutputReference>,
    /// `None`: no open line backs the channel, so a `Closed` UTxO is
    /// uncontested and as safe to settle as if listed in `safe_to_settle`
    /// (see `subbit_claim::decide`).
    #[n(3)]
    pub backing: Option<Backing>,
}

impl RedbValue for Channel {
    type SelfType<'a> = Channel;
    type AsBytes<'a> = Vec<u8>;
    fn fixed_width() -> Option<usize> {
        None
    }
    fn from_bytes<'a>(data: &'a [u8]) -> Self::SelfType<'a>
    where
        Self: 'a,
    {
        // redb's trait is infallible.
        postcard::from_bytes(data).expect("server::channel: invalid postcard for Channel")
    }
    fn as_bytes<'a, 'b: 'a>(value: &'a Self::SelfType<'b>) -> Self::AsBytes<'a>
    where
        Self: 'a,
        Self: 'b,
    {
        postcard::to_allocvec(value).expect("server::channel: postcard encode failed")
    }
    fn type_name() -> TypeName {
        TypeName::new("server::Channel")
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn iou(amount: u64) -> Iou {
        Iou::new(amount, subbit_core::Signature::from([0u8; 64]))
    }

    fn channel(backing: Option<Backing>) -> Channel {
        Channel::new(
            backing,
            None,
            0,
            Default::default(),
            Default::default(),
            None,
        )
    }

    #[test]
    fn apply_iou_rejects_without_a_backing() {
        let mut channel = channel(None);
        assert!(matches!(channel.apply_iou(iou(1)), Err(Error::NoBacking)));
        assert!(channel.iou().is_none());
    }

    #[test]
    fn apply_iou_accepts_up_to_the_backed_amount_and_no_further() {
        // 1_000 on chain of which 200 already subbed: an iou may commit
        // strictly less than 1_200 cumulative (`Backing::backs`).
        let mut channel = channel(Some(Backing::new(1_000, 200)));
        assert_eq!(channel.apply_iou(iou(1_199)).unwrap(), 1_199);
        assert!(matches!(
            channel.apply_iou(iou(1_200)),
            Err(Error::InsufficientFunds)
        ));
        assert_eq!(channel.iou().map(|x| x.amount()), Some(1_199));
    }

    #[test]
    fn apply_iou_still_rejects_a_non_increasing_amount_first() {
        let mut channel = channel(Some(Backing::new(1_000, 0)));
        channel.apply_iou(iou(500)).unwrap();
        assert!(matches!(channel.apply_iou(iou(500)), Err(Error::OldIou)));
    }
}
