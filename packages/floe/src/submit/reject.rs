//! Classifies a submit error. Floe's typed errors match on variant; only the
//! node's rejection reason is read as text (amaru's wording) -- the one place
//! that string-matches a backend message. `classify_message` is for callers
//! holding only a string (e.g. a CIP-30 wallet).

use std::time::Duration;

use floe_client::{Common, submit_tx};

/// `<tx hash>#<index>`, as named in a rejection.
#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord)]
pub struct OutRef {
    pub tx_hash: [u8; 32],
    pub index: u64,
}

impl std::fmt::Display for OutRef {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        write!(f, "{}#{}", hex::encode(self.tx_hash), self.index)
    }
}

/// What a failed submit means for the tx. Each case says what, if anything, can cure it.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Rejection {
    /// The backend already has this exact tx (amaru: `Transaction is a duplicate`).
    AlreadyKnown,
    /// A named input is unknown to the backend's validation context: spent, or
    /// (briefly) not yet visible to it. Evidence, not a verdict: only the chain says which.
    MissingInput(OutRef),
    /// The validity interval starts ahead of the chain. Waiting `wait` cures it.
    NotYetValid { wait: Duration },
    /// Too big, or over the script budget. `bytes` is set when the message
    /// names measured size and ceiling.
    Oversize { bytes: Option<Overrun> },
    /// The backend refused it for a reason resubmitting the same tx cannot change.
    Refused,
    /// Mempool full (amaru: `Mempool is full`). Backpressure, not a refusal.
    Busy,
    /// Nothing was decided (unreachable or timed out); retry.
    Unavailable,
}

/// As the node measured it: signed, so it can exceed what the builder saw.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct Overrun {
    pub supplied: u64,
    pub limit: u64,
}

/// A node rejection is a decision, so never `Unavailable` whatever it says.
pub fn classify(error: &floe_client::Error<submit_tx::Error>) -> Rejection {
    match error {
        floe_client::Error::Op(submit_tx::Error::Rejected { reason }) => {
            match classify_message(reason) {
                Rejection::Unavailable => Rejection::Refused,
                rejection => rejection,
            }
        }
        floe_client::Error::Op(submit_tx::Error::Unavailable { .. }) => Rejection::Unavailable,
        other => classify_other(other),
    }
}

/// Any Floe error, from any RPC (an `Op` is a refusal). Out-of-scope errors
/// (transport, a proxy's response, an undecodable body) decided nothing, so
/// are `Unavailable`.
pub fn classify_other<E>(error: &floe_client::Error<E>) -> Rejection {
    match (error, error.common()) {
        (_, Some(Common::NotReady(_) | Common::Internal(_))) => Rejection::Unavailable,
        (_, Some(Common::InvalidArgument(_) | Common::Unimplemented(_))) => Rejection::Refused,
        (floe_client::Error::Op(_) | floe_client::Error::Unrecognized(_), None) => {
            Rejection::Refused
        }
        (_, None) => Rejection::Unavailable,
    }
}

pub fn classify_message(message: &str) -> Rejection {
    if is_duplicate(message) {
        Rejection::AlreadyKnown
    } else if is_mempool_full(message) {
        Rejection::Busy
    } else if let Some(out_ref) = missing_input(message) {
        Rejection::MissingInput(out_ref)
    } else if let Some(wait) = too_early_wait(message) {
        Rejection::NotYetValid { wait }
    } else if is_size_rejection(message) {
        Rejection::Oversize {
            bytes: overrun(message),
        }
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

/// `unknown (but required) transaction input or reference input: <hash>#<ix>`
fn missing_input(message: &str) -> Option<OutRef> {
    let needle = "transaction input or reference input: ";
    let start = message.find(needle)? + needle.len();
    let rest = message.get(start..)?;
    let hash_hex = rest.get(..64)?;
    let tx_hash: [u8; 32] = hex::decode(hash_hex).ok()?.try_into().ok()?;
    let index = parse_u64_after(rest, "#")?;
    Some(OutRef { tx_hash, index })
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

fn overrun(message: &str) -> Option<Overrun> {
    parse_max_tx_size_mismatch(message)
        .filter(|(supplied, expected)| expected < supplied)
        .map(|(supplied, limit)| Overrun { supplied, limit })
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
fn too_early_wait(message: &str) -> Option<Duration> {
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
    Some(Duration::from_secs(needed - current + 5))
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
        assert_eq!(hex::encode(r.tx_hash), h);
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
                    bytes: Some(Overrun {
                        supplied,
                        limit: 16_384
                    })
                },
                "{message}"
            );
        }
    }

    #[test]
    fn a_script_budget_rejection_is_oversize_with_no_ceiling() {
        assert_eq!(
            classify_message("rejected by amaru: ExUnitsTooBigUTxO"),
            Rejection::Oversize { bytes: None }
        );
    }

    #[test]
    fn too_early_waits_until_the_lower_bound_plus_a_buffer() {
        for message in [
            "current slot 100 not within transaction validity interval [140, +\u{221e})",
            "current slot 100 not within transaction validity interval [140, 200)",
        ] {
            assert_eq!(
                classify_message(message),
                Rejection::NotYetValid {
                    wait: Duration::from_secs(45)
                },
                "{message}"
            );
        }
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
        assert_eq!(classify(&rejected("Mempool is full")), Rejection::Busy);
    }

    fn rejected(reason: &str) -> floe_client::Error<submit_tx::Error> {
        floe_client::Error::Op(submit_tx::Error::Rejected {
            reason: reason.into(),
        })
    }

    #[test]
    fn a_node_rejection_is_read_by_its_wording() {
        assert_eq!(
            classify(&rejected("Transaction is a duplicate")),
            Rejection::AlreadyKnown
        );
        assert_eq!(
            classify(&rejected("ExUnitsTooBigUTxO")),
            Rejection::Oversize { bytes: None }
        );
    }

    #[test]
    fn a_node_rejection_is_never_unavailable() {
        assert_eq!(
            classify(&rejected("connection to peer unavailable")),
            Rejection::Refused
        );
    }

    #[test]
    fn floes_typed_errors_say_whether_to_retry() {
        let unavailable: floe_client::Error<submit_tx::Error> =
            floe_client::Error::Op(submit_tx::Error::Unavailable {
                message: "duplicate".into(),
            });
        assert_eq!(classify(&unavailable), Rejection::Unavailable);
        let not_ready: floe_client::Error<submit_tx::Error> =
            floe_client::Error::Common(Common::NotReady("x".into()));
        assert_eq!(classify(&not_ready), Rejection::Unavailable);
        let invalid: floe_client::Error<submit_tx::Error> =
            floe_client::Error::Common(Common::InvalidArgument("x".into()));
        assert_eq!(classify(&invalid), Rejection::Refused);
    }

    #[test]
    fn an_out_of_scope_error_is_unavailable() {
        let e: floe_client::Error<submit_tx::Error> =
            floe_client::Error::msg("Transaction is a duplicate");
        assert_eq!(classify(&e), Rejection::Unavailable);
        let e: floe_client::Error = floe_client::Error::UnexpectedHttp {
            status: 502,
            body: b"bad gateway".to_vec(),
            server_build: None,
        };
        assert_eq!(classify_other(&e), Rejection::Unavailable);
    }

    #[test]
    fn unrecognised_wording_is_a_refusal_not_a_retry() {
        assert_eq!(
            classify_message("TxSendError: ApplyTxError [ScriptFailure]"),
            Rejection::Refused
        );
    }
}
