//! Pricing lookup, owned by `Stamp` (`set_catalog` loads or replaces it). A path that
//! matches nothing is always the caller's decision, via a [`MissPolicy`].

pub use subbit_cost::{Catalog, CatalogError};
use subbit_l2_dto::ResourceInfo;

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Charge {
    Reject,
    /// Send with no payment envelope.
    Unpriced,
    Priced(u64),
}

#[derive(Debug, Clone)]
pub enum MissDecision {
    Reject,
    /// Unmetered, this one time.
    Unpriced,
    /// Not remembered.
    Once(u64),
    /// Pay the quote and register `pattern`/`info`, so later matches hit.
    Learn(String, ResourceInfo),
}

/// Any `Fn(&str) -> MissDecision` is one; stateful policies are capturing closures.
pub trait MissPolicy: Send + Sync {
    fn on_miss(&self, path: &str) -> MissDecision;
}

impl<F> MissPolicy for F
where
    F: Fn(&str) -> MissDecision + Send + Sync,
{
    fn on_miss(&self, path: &str) -> MissDecision {
        self(path)
    }
}

pub fn reject(_path: &str) -> MissDecision {
    MissDecision::Reject
}

pub fn unpriced(_path: &str) -> MissDecision {
    MissDecision::Unpriced
}

pub fn fixed(amount: u64) -> impl Fn(&str) -> MissDecision + Send + Sync + Clone {
    move |_path: &str| MissDecision::Once(amount)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_plain_closure_is_a_complete_policy() {
        let policy: &dyn MissPolicy = &reject;
        assert!(matches!(policy.on_miss("/x"), MissDecision::Reject));
    }

    #[test]
    fn fixed_always_answers_the_same_amount() {
        let policy = fixed(42);
        assert!(matches!(policy.on_miss("/a"), MissDecision::Once(42)));
        assert!(matches!(policy.on_miss("/b"), MissDecision::Once(42)));
    }
}
