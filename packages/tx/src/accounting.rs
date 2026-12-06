//! Marginal byte size of a batch of [`Will`]s and [`Open`]s: each item's
//! `size_estimate`, a [`step::redeemer_witness_overhead`] per `Will`, and
//! [`step::signer_bytes`] + [`step::vkey_witness_bytes`] once per *unique*
//! signer. Fuel, collateral, change and fee are assembly's; the caller's
//! `max_size` reserves margin for them.

use std::collections::BTreeSet;

use subbit_core::Hash28;

use crate::{
    Open,
    step::{self, Will},
};

/// Cheap to clone: each `try_add_*` tries on a clone and keeps it if it fits.
#[derive(Debug, Clone, Default)]
pub struct Accounting {
    will_bytes: usize,
    n_wills: usize,
    open_bytes: usize,
    signers: BTreeSet<Hash28>,
}

impl Accounting {
    pub fn size(&self) -> usize {
        self.will_bytes
            + self.n_wills * step::redeemer_witness_overhead()
            + self.open_bytes
            + self.signers.len() * (step::signer_bytes() + step::vkey_witness_bytes())
    }

    pub fn n_wills(&self) -> usize {
        self.n_wills
    }

    pub fn n_signers(&self) -> usize {
        self.signers.len()
    }

    /// `false`, and `self` untouched, if it would exceed `max_size`.
    pub fn try_add_will(&mut self, will: &Will, signer: Hash28, max_size: usize) -> bool {
        let mut next = self.clone();
        next.will_bytes += will.size_estimate();
        next.n_wills += 1;
        next.signers.insert(signer);
        if next.size() > max_size {
            return false;
        }
        *self = next;
        true
    }

    pub fn try_add_open(&mut self, open: &Open, max_size: usize) -> bool {
        let mut next = self.clone();
        next.open_bytes += open.size_estimate();
        if next.size() > max_size {
            return false;
        }
        *self = next;
        true
    }
}
