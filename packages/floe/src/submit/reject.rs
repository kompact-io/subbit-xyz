//! A rejection read from wording Floe never saw: a CIP-30 wallet's error
//! string. Floe's own rejections arrive typed (`floe_client::Rejection::of`);
//! this is the one place that string-matches a backend message (amaru's
//! wording, which wallets relay).

use std::time::Duration;

use floe_client::Rejection;
use floe_dto_http::query::TxoRef;

/// How long to hold a tx that is `NotYetValid { wait_slots }`. A slot is a
/// second on every public network; the margin lets the chain move past the
/// lower bound before the tx arrives.
pub fn not_yet_valid_wait(wait_slots: u64) -> Duration {
    Duration::from_secs(wait_slots.saturating_add(5))
}

pub fn classify_message(message: &str) -> Rejection {
    if is_duplicate(message) {
        Rejection::AlreadyKnown
    } else if is_mempool_full(message) {
        Rejection::Busy
    } else if let Some(missing) = missing_input(message) {
        // Out of range for a `TxoRef` is no input we could have sent.
        missing.map_or(Rejection::Refused, Rejection::MissingInput)
    } else if let Some(wait_slots) = too_early_slots(message) {
        Rejection::NotYetValid { wait_slots }
    } else if is_size_rejection(message) {
        let (supplied, limit) = parse_max_tx_size_mismatch(message).unzip();
        Rejection::Oversize { supplied, limit }
    } else if is_transport_failure(message) {
        Rejection::Unavailable
    } else {
        // Unrecognised is a refusal: failing at once costs a retry; waiting on a
        // tx that never lands costs minutes.
        Rejection::Refused
    }
}

fn is_transport_failure(message: &str) -> bool {
    let message = message.to_lowercase();
    [
        "transport error",
        "connection",
        "timed out",
        "timeout",
        "deadline exceeded",
        "unavailable",
        "dns error",
    ]
    .iter()
    .any(|marker| message.contains(marker))
}

/// amaru's submit API: `503 Service Unavailable`, body `Mempool is full`.
fn is_mempool_full(message: &str) -> bool {
    message.to_lowercase().contains("mempool is full")
}

fn is_duplicate(message: &str) -> bool {
    message.to_lowercase().contains("duplicate")
}

fn parse_u64_after(message: &str, needle: &str) -> Option<u64> {
    let start = message.find(needle)? + needle.len();
    message[start..]
        .chars()
        .take_while(|c| c.is_ascii_digit())
        .collect::<String>()
        .parse()
        .ok()
}

/// `unknown (but required) transaction input or reference input: <hash>#<ix>`.
/// `Some(None)`: that wording, but an index no `TxoRef` holds.
fn missing_input(message: &str) -> Option<Option<TxoRef>> {
    let needle = "transaction input or reference input: ";
    let start = message.find(needle)? + needle.len();
    let rest = message.get(start..)?;
    let hash: [u8; 32] = hex::decode(rest.get(..64)?).ok()?.try_into().ok()?;
    let index = parse_u64_after(rest, "#")?;
    Some(
        u16::try_from(index)
            .ok()
            .map(|index| TxoRef { hash, index }),
    )
}

/// `MaxTxSizeUTxO` mismatch: `supplied: N, expected: N`, or amaru's
/// `provided N bytes, maximum N bytes`.
fn parse_max_tx_size_mismatch(message: &str) -> Option<(u64, u64)> {
    if let (Some(supplied), Some(expected)) = (
        parse_u64_after(message, "supplied: "),
        parse_u64_after(message, "expected: "),
    ) {
        return Some((supplied, expected));
    }
    Some((
        parse_u64_after(message, "provided ")?,
        parse_u64_after(message, "maximum ")?,
    ))
}

/// Only what shrinking the batch cures: tx size or per-tx ExUnits. Validity,
/// bad inputs or script failure are not fixed by picking less.
fn is_size_rejection(message: &str) -> bool {
    parse_max_tx_size_mismatch(message).is_some()
        || message.contains("MaxTxSize")
        || message.contains("ExUnits")
        || message.contains("OutOfEx")
}

/// `None` unless simply early: upper <= lower (two wills with disjoint
/// windows) or already behind never becomes valid by waiting.
fn too_early_slots(message: &str) -> Option<u64> {
    let current = parse_u64_after(message, "current slot ")?;
    let needed = parse_u64_after(message, "validity interval [")?;
    if needed <= current {
        return None;
    }
    let upper = message
        .find("validity interval [")
        .and_then(|start| message[start..].find(", ").map(|i| start + i + 2))
        .and_then(|start| parse_u64_after(&message[start..], ""));
    if upper.is_some_and(|upper| upper <= needed) {
        return None;
    }
    Some(needed - current)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn duplicate_matches_amarus_own_wording() {
        assert_eq!(
            classify_message("rejected by amaru: Transaction is a duplicate"),
            Rejection::AlreadyKnown
        );
    }

    #[test]
    fn missing_input_parses_hash_and_index() {
        let h = "58503287f3c403f8cd33b1c4b2122f3ac5a74ccc15ea77698f048ec622c31d15";
        let msg = format!(
            "failed to hydrate validation context: unknown (but required) transaction input or reference input: {h}#1"
        );
        let Rejection::MissingInput(r) = classify_message(&msg) else {
            panic!("not classified")
        };
        assert_eq!(r.index, 1);
        assert_eq!(hex::encode(r.hash), h);
        let out_of_range = msg.replace("#1", "#70000");
        assert_eq!(classify_message(&out_of_range), Rejection::Refused);
    }

    #[test]
    fn a_size_rejection_names_the_ceiling_in_either_wording() {
        for (message, supplied) in [
            (
                "MaxTxSizeUTxO Mismatch {supplied: 20000, expected: 16384}",
                20_000,
            ),
            (
                "transaction too large: provided 16500 bytes, maximum 16384 bytes",
                16_500,
            ),
        ] {
            assert_eq!(
                classify_message(message),
                Rejection::Oversize {
                    supplied: Some(supplied),
                    limit: Some(16_384)
                },
                "{message}"
            );
        }
    }

    #[test]
    fn a_script_budget_rejection_is_oversize_with_no_ceiling() {
        assert_eq!(
            classify_message("rejected by amaru: ExUnitsTooBigUTxO"),
            Rejection::Oversize {
                supplied: None,
                limit: None
            }
        );
    }

    #[test]
    fn too_early_waits_until_the_lower_bound() {
        for message in [
            "current slot 100 not within transaction validity interval [140, +\u{221e})",
            "current slot 100 not within transaction validity interval [140, 200)",
        ] {
            assert_eq!(
                classify_message(message),
                Rejection::NotYetValid { wait_slots: 40 },
                "{message}"
            );
        }
        assert_eq!(not_yet_valid_wait(40), Duration::from_secs(45));
    }

    /// Observed live: a `Close`'s upper batched with an `Elapse`'s later lower.
    #[test]
    fn an_interval_waiting_cannot_cure_is_refused() {
        for message in [
            "rejected by amaru: current slot 138813459 not within transaction validity interval [138813793, 138813643)",
            "rejected by amaru: current slot 138813746 not within transaction validity interval [-\u{221e}, 138813643)",
        ] {
            assert_eq!(classify_message(message), Rejection::Refused, "{message}");
        }
    }

    #[test]
    fn a_refusal_is_told_from_an_unreachable_backend() {
        assert_eq!(
            classify_message("rejected by amaru: some ledger rule failed"),
            Rejection::Refused
        );
        for message in [
            "transport error: connection reset",
            "status: Unavailable, message: \"upstream down\"",
            "request timed out",
        ] {
            assert_eq!(
                classify_message(message),
                Rejection::Unavailable,
                "{message}"
            );
        }
    }

    #[test]
    fn a_full_mempool_is_backpressure() {
        assert_eq!(
            classify_message("rejected by amaru: Mempool is full"),
            Rejection::Busy
        );
    }

    #[test]
    fn unrecognised_wording_is_a_refusal_not_a_retry() {
        assert_eq!(
            classify_message("TxSendError: ApplyTxError [ScriptFailure]"),
            Rejection::Refused
        );
    }
}
