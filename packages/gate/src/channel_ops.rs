use super::{Backing, Channel, channel::Error};

use subbit_core::Iou;
use subbit_index_dto_http::OutputReference;

/// `iou` must be verified. Exposure is the increase over the previous
/// commitment; use with `Db::update_exposed`.
pub fn apply_iou(iou: Iou) -> impl FnOnce(Channel) -> Result<(Channel, u64), Error> {
    move |mut channel| {
        let delta = channel.apply_iou(iou)?;
        Ok((channel, delta))
    }
}

/// One write: `index_output` decides both from the same `Output`.
/// Use with `Db::update`.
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

/// `cost` is the exposure (a lost spend that was already served).
/// Use with `Db::update_exposed`.
pub fn apply_spend(cost: u64) -> impl FnOnce(Channel) -> Result<(Channel, u64), Error> {
    move |mut channel| {
        channel.apply_spend(cost)?;
        Ok((channel, cost))
    }
}

#[derive(Debug)]
pub struct IouSpend {
    /// 0 when no IOU was sent.
    pub delta: u64,
    /// Err with `delta > 0`: the IOU was stored but did not cover `cost`.
    pub spend: Result<(), Error>,
}

/// Apply a verified `iou`, then charge `cost`, in one merge, so a concurrent
/// request can't use up the runway in between.
///
/// A newer IOU is stored even if `cost` doesn't fit (`report.spend` holds
/// the failure). When nothing would change, the merge fails. Exposure is
/// delta plus `cost` if charged; use with `Db::update_exposed`.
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

/// Use with `Db::update`.
pub fn apply_refund(amount: u64) -> impl FnOnce(Channel) -> Result<Channel, Error> {
    move |mut channel| {
        channel.apply_refund(amount);
        Ok(channel)
    }
}
