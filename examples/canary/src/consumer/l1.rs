//! One consumer's on-chain decisions: canary.md "L1 decisions". `want` is a pure function of
//! what the chain shows and what its L2 loop reports: no clock, no memory.
//!
//! What has been paid in on top of the deposit is read off the chain as `funded - deposit`.
//! A consumer closes only when its loop has stopped, or when the loop has met
//! `InsufficientFunds` with no `Add` left: never on spendable money.

use subbit_tx::step::{Can, Want};

#[derive(Debug, Clone, Copy)]
pub(super) struct Seen<'a> {
    pub can: &'a [Can],
    /// Everything paid in: `amount + subbed`. Only an `Add` raises it.
    pub funded: u64,
}

/// What the L2 loop reports.
#[derive(Debug, Clone, Copy)]
pub(super) struct Spend {
    /// Exactly what has been served so far.
    pub spent: u64,
    /// Nothing more will be spent.
    pub stopped: bool,
    /// The latest outcome was `InsufficientFunds`.
    pub insufficient_funds: bool,
}

/// A persona's `adds`, sampled for one consumer.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum AddPolicy {
    /// One `Add` per round while live, of each amount in turn.
    Simple { amounts: Vec<u64> },
    /// An `Add` when the remaining balance is at most `trigger_at` or on `InsufficientFunds`,
    /// sized up to `up_to`, while less than `budget` has been added.
    Threshold {
        budget: u64,
        trigger_at: u64,
        up_to: u64,
    },
}

impl AddPolicy {
    pub fn kind(&self) -> &'static str {
        match self {
            AddPolicy::Simple { .. } => "simple",
            AddPolicy::Threshold { .. } => "threshold",
        }
    }
}

pub(super) struct L1 {
    deposit: u64,
    adds: Option<AddPolicy>,
}

impl L1 {
    pub(super) fn new(deposit: u64, adds: Option<AddPolicy>) -> Self {
        Self { deposit, adds }
    }

    /// The first rule that matches wins.
    pub(super) fn want(&self, seen: Seen<'_>, spend: Spend) -> Option<Want> {
        let can = |c: &Can| seen.can.contains(c);
        if can(&Can::End) {
            return Some(Want::End);
        }
        if seen.can.iter().any(|c| matches!(c, Can::Elapse { .. })) {
            return Some(Want::Elapse);
        }
        if !can(&Can::Close) {
            return None;
        }
        if spend.stopped {
            return Some(Want::Close);
        }
        let next = self.next_add(seen.funded, spend);
        if let Next::Fires(amount) = next {
            return Some(Want::Add { amount });
        }
        if spend.insufficient_funds && next == Next::NoneLeft {
            return Some(Want::Close);
        }
        None
    }

    fn next_add(&self, funded: u64, spend: Spend) -> Next {
        let added = funded.saturating_sub(self.deposit);
        match &self.adds {
            None => Next::NoneLeft,
            Some(AddPolicy::Simple { amounts }) => {
                // Amounts are drawn up front, so the prefix that sums to `added` is what has
                // landed.
                let mut paid = 0u64;
                let landed = amounts
                    .iter()
                    .take_while(|&&a| {
                        paid = paid.saturating_add(a);
                        paid <= added
                    })
                    .count();
                amounts
                    .get(landed)
                    .map_or(Next::NoneLeft, |&a| Next::Fires(a))
            }
            &Some(AddPolicy::Threshold {
                budget,
                trigger_at,
                up_to,
            }) => {
                if added >= budget {
                    return Next::NoneLeft;
                }
                let remaining = funded.saturating_sub(spend.spent);
                let amount = up_to.saturating_sub(remaining).min(budget - added);
                if (remaining <= trigger_at || spend.insufficient_funds) && amount > 0 {
                    Next::Fires(amount)
                } else {
                    Next::Holds
                }
            }
        }
    }
}

#[derive(Debug, PartialEq, Eq)]
enum Next {
    Fires(u64),
    /// An `Add` is left, but its kind does not fire now.
    Holds,
    NoneLeft,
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
            insufficient_funds: false,
        }
    }

    fn short(spent: u64) -> Spend {
        Spend {
            insufficient_funds: true,
            ..self::spent(spent)
        }
    }

    fn stopped(spent: u64) -> Spend {
        Spend {
            stopped: true,
            ..self::spent(spent)
        }
    }

    /// Deposit 100; simple Adds of 50 then 60.
    fn simple() -> L1 {
        L1::new(
            100,
            Some(AddPolicy::Simple {
                amounts: vec![50, 60],
            }),
        )
    }

    /// Deposit 100; budget 70, Add when 20 or less is left, up to 80.
    fn threshold() -> L1 {
        L1::new(
            100,
            Some(AddPolicy::Threshold {
                budget: 70,
                trigger_at: 20,
                up_to: 80,
            }),
        )
    }

    fn none() -> L1 {
        L1::new(100, None)
    }

    fn every_l1() -> [L1; 3] {
        [simple(), threshold(), none()]
    }

    // Rule 1.
    #[test]
    fn end_comes_first() {
        let can = [Can::End];
        for l1 in every_l1() {
            let s = Seen {
                can: &can,
                funded: 0,
            };
            assert_eq!(l1.want(s, stopped(0)), Some(Want::End));
        }
    }

    // Rule 2.
    #[test]
    fn elapse_is_taken_when_offered() {
        let after = subbit_core::Instant::from_millis(0);
        let can = [Can::Elapse { after }];
        for l1 in every_l1() {
            let s = Seen {
                can: &can,
                funded: 0,
            };
            assert_eq!(l1.want(s, short(0)), Some(Want::Elapse));
        }
    }

    // Rule 3: a closed channel waiting out its period, or one being settled.
    #[test]
    fn nothing_unless_opened() {
        for l1 in every_l1() {
            for spend in [spent(0), stopped(0), short(100)] {
                assert_eq!(
                    l1.want(
                        Seen {
                            can: &[],
                            funded: 100
                        },
                        spend
                    ),
                    None
                );
            }
        }
    }

    // Rule 4: whatever the balance and Adds left.
    #[test]
    fn a_stopped_loop_closes() {
        for l1 in every_l1() {
            assert_eq!(l1.want(seen(100), stopped(0)), Some(Want::Close));
        }
    }

    // Rule 5, simple: one per round from the round it is live, whatever the balance.
    #[test]
    fn simple_adds_each_round_until_its_adds_have_landed() {
        let l1 = simple();
        assert_eq!(l1.want(seen(100), spent(0)), Some(Want::Add { amount: 50 }));
        // Asked again with it not on chain: asked for again (no memory).
        assert_eq!(l1.want(seen(100), spent(1)), Some(Want::Add { amount: 50 }));
        assert_eq!(l1.want(seen(150), spent(0)), Some(Want::Add { amount: 60 }));
        assert_eq!(l1.want(seen(210), spent(0)), None);
    }

    // Rule 5, threshold: fires at `trigger_at`, sized up to `up_to`, capped by the budget.
    #[test]
    fn threshold_adds_at_its_trigger_up_to_its_target() {
        let l1 = threshold();
        assert_eq!(l1.want(seen(100), spent(79)), None);
        assert_eq!(
            l1.want(seen(100), spent(80)),
            Some(Want::Add { amount: 60 })
        );
        assert_eq!(
            l1.want(seen(100), spent(95)),
            Some(Want::Add { amount: 70 })
        );
        // 60 added, 10 of the budget left: the next is capped at that.
        assert_eq!(l1.want(seen(160), spent(100)), None);
        assert_eq!(
            l1.want(seen(160), spent(150)),
            Some(Want::Add { amount: 10 })
        );
        // The budget is spent: no more.
        assert_eq!(l1.want(seen(170), spent(169)), None);
    }

    // Rule 5, threshold on `InsufficientFunds` above its trigger.
    #[test]
    fn threshold_adds_on_insufficient_funds_above_its_trigger() {
        let l1 = threshold();
        assert_eq!(
            l1.want(seen(100), short(50)),
            Some(Want::Add { amount: 30 })
        );
        let zero = L1::new(
            100,
            Some(AddPolicy::Threshold {
                budget: 50,
                trigger_at: 0,
                up_to: 40,
            }),
        );
        // `trigger_at = 0` tops up only on `InsufficientFunds`.
        assert_eq!(zero.want(seen(100), spent(99)), None);
        assert_eq!(
            zero.want(seen(100), short(99)),
            Some(Want::Add { amount: 39 })
        );
    }

    // Rule 6.
    #[test]
    fn insufficient_funds_with_no_add_left_closes() {
        assert_eq!(none().want(seen(100), short(98)), Some(Want::Close));
        assert_eq!(simple().want(seen(210), short(205)), Some(Want::Close));
        assert_eq!(threshold().want(seen(170), short(165)), Some(Want::Close));
    }

    #[test]
    fn insufficient_funds_with_an_add_left_adds_without_one_closes() {
        assert_eq!(
            simple().want(seen(150), short(148)),
            Some(Want::Add { amount: 60 })
        );
        assert_eq!(simple().want(seen(210), short(208)), Some(Want::Close));
        assert_eq!(
            threshold().want(seen(100), short(99)),
            Some(Want::Add { amount: 70 })
        );
        assert_eq!(threshold().want(seen(170), short(169)), Some(Want::Close));
    }

    // Rule 7: with no Adds, no balance however low closes; only `InsufficientFunds` does.
    #[test]
    fn otherwise_nothing() {
        for l1 in every_l1() {
            assert_ne!(l1.want(seen(210), spent(10)), Some(Want::Close));
        }
        assert_eq!(none().want(seen(100), spent(100)), None);
    }

    #[test]
    fn never_closes_on_spendable_money() {
        for l1 in every_l1() {
            for funded in [100, 150, 160, 170, 210] {
                for spent in (0..=funded).step_by(5) {
                    assert_ne!(
                        l1.want(seen(funded), self::spent(spent)),
                        Some(Want::Close),
                        "funded {funded}, spent {spent}"
                    );
                }
            }
        }
    }
}
