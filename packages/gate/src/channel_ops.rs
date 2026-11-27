use super::{Backing, Channel, channel::Error};

use subbit_core::Iou;
use subbit_index_dto_http::OutputReference;

/// Apply an already-verified `Iou`. Amount returned is the increase
/// over the previous commitment. Exposed, use with
/// `Db::update_exposed`.
pub fn apply_iou(iou: Iou) -> impl FnOnce(Channel) -> Result<(Channel, u64), Error> {
    move |mut channel| {
        let delta = channel.apply_iou(iou)?;
        Ok((channel, delta))
    }
}

/// Replace/top-up the channel's backing. No exposure, use with
/// `Db::update`.
pub fn apply_backing(backing: Option<Backing>) -> impl FnOnce(Channel) -> Result<Channel, Error> {
    move |mut channel| {
        channel.apply_backing(backing);
        Ok(channel)
    }
}

/// Replace both the channel's backing and its `safe_to_settle` set in
/// one write -- the index service's lineage report (`index_output`)
/// always decides both together, from the same `Output`. No exposure,
/// use with `Db::update`.
pub fn apply_index_decision(
    backing: Option<Backing>,
    safe_to_settle: Vec<OutputReference>,
) -> impl FnOnce(Channel) -> Result<Channel, Error> {
    move |mut channel| {
        channel.apply_backing(backing);
        channel.apply_safe_to_settle(Some(safe_to_settle));
        Ok(channel)
    }
}

/// Checked spend, fails if `cost` exceeds what's spendable. `cost`
/// itself is the exposure: a lost spend that already triggered
/// external delivery/settlement is the same failure mode
/// `update_exposed` exists to bound. Use with `Db::update_exposed`.
pub fn apply_spend(cost: u64) -> impl FnOnce(Channel) -> Result<(Channel, u64), Error> {
    move |mut channel| {
        channel.apply_spend(cost)?;
        Ok((channel, cost))
    }
}

/// What [`apply_iou_and_spend`] did, for the caller's metrics and
/// response.
#[derive(Debug)]
pub struct IouSpend {
    /// The IOU's increase over the previous commitment; 0 when no IOU
    /// was sent.
    pub delta: u64,
    /// Whether `cost` was charged. A failure here with `delta > 0` means
    /// the IOU was stored but did not cover the request.
    pub spend: Result<(), Error>,
}

/// Apply an already-verified `iou` (if any), then charge `cost`, all in
/// one merge. A concurrent request on the same channel can't use up the
/// runway between the IOU landing and its own request being charged.
///
/// When the IOU lands but `cost` still doesn't fit, the channel is
/// written with the IOU stored and `report.spend` holds the failure:
/// a valid, newer IOU is kept even if it is too small for the request.
/// When nothing would change, the merge fails and nothing is written.
///
/// Exposure is the IOU's delta plus `cost` if charged, the same total
/// the two separate merges used to report. Use with
/// `Db::update_exposed`.
pub fn apply_iou_and_spend(
    iou: Option<Iou>,
    cost: u64,
    report: &mut Option<IouSpend>,
) -> impl FnOnce(Channel) -> Result<(Channel, u64), Error> + '_ {
    move |mut channel| {
        let delta = match iou {
            Some(iou) => channel.apply_iou(iou)?,
            None => 0,
        };
        let spend = channel.apply_spend(cost);
        let charged = if spend.is_ok() { cost } else { 0 };
        if delta == 0
            && let Err(e) = spend
        {
            return Err(e);
        }
        *report = Some(IouSpend { delta, spend });
        Ok((channel, delta + charged))
    }
}

/// Refund `amount` off the running spent total. No exposure, use
/// with `Db::update`.
pub fn apply_refund(amount: u64) -> impl FnOnce(Channel) -> Result<Channel, Error> {
    move |mut channel| {
        channel.apply_refund(amount);
        Ok(channel)
    }
}
