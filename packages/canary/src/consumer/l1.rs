//! `L1`: one consumer's on-chain `Add`/`Close` schedule, sampled once at persona time.
//! `want` is a pure function of the `Round` and the `Can` the chain shows: it holds no
//! clock and knows time only as rounds. Anything wall-clock-gated (an `Elapse` not yet
//! legal) is resolved by the orchestrator before the `Can` gets here.

use subbit_tx::step::{Can, Want};

pub(super) struct L1 {
    add_amounts: Vec<u64>,
}

impl L1 {
    pub(super) fn new(add_amounts: Vec<u64>) -> Self {
        Self { add_amounts }
    }

    /// `add_amounts` fires strictly by round index; once exhausted, heads for `Close`, then
    /// on to `Elapse` once that lands.
    pub(super) fn want(&self, round: u64, can: &[Can]) -> Option<Want> {
        if can.contains(&Can::End) {
            return Some(Want::End);
        }
        match self.add_amounts.get(round as usize) {
            Some(&amount) => can.contains(&Can::Add).then_some(Want::Add { amount }),
            None => Self::exit_want(can),
        }
    }

    /// `Close` while `Opened` (whoever picks it resolves its validity window). `Elapse`
    /// whenever offered: the orchestrator only offers it once legal.
    fn exit_want(can: &[Can]) -> Option<Want> {
        can.iter().find_map(|c| match c {
            Can::Close => Some(Want::Close),
            Can::Elapse { .. } => Some(Want::Elapse),
            _ => None,
        })
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn end_wins_regardless_of_round() {
        let l1 = L1::new(vec![10]);
        for round in [0, 5] {
            assert_eq!(l1.want(round, &[Can::End]), Some(Want::End));
        }
    }

    #[test]
    fn active_round_wants_its_own_scheduled_add() {
        let l1 = L1::new(vec![10, 20]);
        assert_eq!(l1.want(1, &[Can::Add]), Some(Want::Add { amount: 20 }));
    }

    #[test]
    fn active_round_wants_nothing_if_chain_cant_add_yet() {
        let l1 = L1::new(vec![10]);
        assert_eq!(l1.want(0, &[Can::Sub { available: 5 }]), None);
    }

    #[test]
    fn exhausting_the_add_schedule_heads_for_close() {
        let l1 = L1::new(vec![10]);
        assert_eq!(l1.want(1, &[Can::Close]), Some(Want::Close));
    }

    #[test]
    fn exit_elapses_when_offered() {
        let l1 = L1::new(vec![]);
        let after = subbit_core::Instant::from_millis(0);
        assert_eq!(l1.want(0, &[Can::Elapse { after }]), Some(Want::Elapse));
    }

    #[test]
    fn no_actionable_can_wants_nothing() {
        let l1 = L1::new(vec![]);
        assert_eq!(l1.want(0, &[Can::Sub { available: 5 }]), None);
    }
}
