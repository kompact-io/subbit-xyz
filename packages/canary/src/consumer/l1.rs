//! One consumer's on-chain `Add`/`Close` decisions. `want` is a pure function of what the
//! chain shows and what its L2 loop has spent: no clock, no memory.
//!
//! `Add`s are need-driven: the budget (`add_amounts`) is drawn one `Add` at a time, only when
//! the effective balance (`amount + subbed` less L2's spend) falls to `add_below`. Budget used
//! is read off the chain as `funded - deposit`; once used up and low again, it heads for
//! `Close`.

use subbit_tx::step::{Can, Want};

#[derive(Debug, Clone, Copy)]
pub(super) struct Seen<'a> {
    pub can: &'a [Can],
    pub funded: u64,
}

#[derive(Debug, Clone, Copy)]
pub(super) struct Spend {
    /// Exactly what has been served so far.
    pub spent: u64,
    /// Nothing more will be spent.
    pub stopped: bool,
}

pub(super) struct L1 {
    deposit: u64,
    add_amounts: Vec<u64>,
    add_below: u64,
}

impl L1 {
    pub(super) fn new(deposit: u64, add_amounts: Vec<u64>, add_below: u64) -> Self {
        Self {
            deposit,
            add_amounts,
            add_below,
        }
    }

    pub(super) fn want(&self, seen: Seen<'_>, spend: Spend) -> Option<Want> {
        if seen.can.contains(&Can::End) {
            return Some(Want::End);
        }
        if !seen.can.contains(&Can::Add) || spend.stopped {
            // Not `Opened`, or nothing more to spend: the way out is all that is left.
            return Self::exit_want(seen.can);
        }
        let balance = seen.funded.saturating_sub(spend.spent);
        if balance > self.add_below {
            return None;
        }
        match self.add_amounts.get(self.landed_adds(seen.funded)) {
            Some(&amount) => Some(Want::Add { amount }),
            None => Self::exit_want(seen.can),
        }
    }

    /// How many of `add_amounts` the channel's `funded` already includes.
    fn landed_adds(&self, funded: u64) -> usize {
        let mut paid = self.deposit;
        self.add_amounts
            .iter()
            .take_while(|&&a| {
                paid = paid.saturating_add(a);
                paid <= funded
            })
            .count()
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

    const OPENED: &[Can] = &[Can::Add, Can::Sub { available: 0 }, Can::Close];

    fn seen(funded: u64) -> Seen<'static> {
        Seen {
            can: OPENED,
            funded,
        }
    }

    fn spent(spent: u64) -> Spend {
        Spend {
            spent,
            stopped: false,
        }
    }

    /// Deposit 100, budget [50, 60], add below 10.
    fn l1() -> L1 {
        L1::new(100, vec![50, 60], 10)
    }

    #[test]
    fn end_wins() {
        let can = [Can::End];
        let s = Seen {
            can: &can,
            funded: 0,
        };
        assert_eq!(l1().want(s, spent(0)), Some(Want::End));
    }

    #[test]
    fn a_healthy_balance_wants_nothing() {
        assert_eq!(l1().want(seen(100), spent(89)), None);
    }

    #[test]
    fn a_low_balance_wants_the_next_add() {
        assert_eq!(
            l1().want(seen(100), spent(90)),
            Some(Want::Add { amount: 50 })
        );
    }

    /// Nothing is remembered: asked again with the `Add` not on chain, it asks again.
    #[test]
    fn an_add_not_on_chain_is_asked_for_again() {
        let l1 = l1();
        assert!(l1.want(seen(100), spent(95)).is_some());
        assert_eq!(
            l1.want(seen(100), spent(96)),
            Some(Want::Add { amount: 50 })
        );
    }

    #[test]
    fn the_budget_used_is_read_off_funded() {
        let l1 = l1();
        // First `Add` on chain: healthy again.
        assert_eq!(l1.want(seen(150), spent(99)), None);
        // Low again: the second.
        assert_eq!(
            l1.want(seen(150), spent(145)),
            Some(Want::Add { amount: 60 })
        );
        // Both on chain and low: out.
        assert_eq!(l1.want(seen(210), spent(205)), Some(Want::Close));
    }

    #[test]
    fn an_empty_budget_and_a_low_balance_closes() {
        let l1 = L1::new(100, vec![], 10);
        assert_eq!(l1.want(seen(100), spent(50)), None);
        assert_eq!(l1.want(seen(100), spent(90)), Some(Want::Close));
    }

    #[test]
    fn a_stopped_loop_closes_whatever_the_balance() {
        let stopped = Spend {
            spent: 0,
            stopped: true,
        };
        assert_eq!(l1().want(seen(100), stopped), Some(Want::Close));
    }

    #[test]
    fn exit_elapses_when_offered() {
        let after = subbit_core::Instant::from_millis(0);
        let can = [Can::Elapse { after }];
        let s = Seen {
            can: &can,
            funded: 0,
        };
        assert_eq!(l1().want(s, spent(0)), Some(Want::Elapse));
    }
}
