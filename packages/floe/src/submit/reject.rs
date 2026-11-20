//! Classifies a submit error by amaru's own wording. The only place that
//! string-matches a backend message. Takes the `floe_client::Error` (the
//! message may be wrapped in `Grpc`/`Context`/...), or a bare message for
//! callers that only hold a stringified error.

/// A named input, as it appears in a rejection: `<tx hash>#<index>`.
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

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Rejection {
    /// The backend already has this exact tx (confirmed live against preprod
    /// amaru: `Transaction is a duplicate`). Not a failure.
    AlreadyKnown,
    /// A named input is unknown to the backend's validation context: spent, or
    /// (briefly) not yet visible to it. Evidence, not a verdict.
    MissingInput(OutRef),
    Other,
}

pub fn classify(error: &floe_client::Error) -> Rejection {
    classify_message(&error.to_string())
}

pub fn classify_message(message: &str) -> Rejection {
    if is_duplicate(message) {
        Rejection::AlreadyKnown
    } else if let Some(out_ref) = missing_input(message) {
        Rejection::MissingInput(out_ref)
    } else {
        Rejection::Other
    }
}

pub fn is_duplicate(message: &str) -> bool {
    message.to_lowercase().contains("duplicate")
}

pub fn parse_u64_after(message: &str, needle: &str) -> Option<u64> {
    let start = message.find(needle)? + needle.len();
    message[start..]
        .chars()
        .take_while(|c| c.is_ascii_digit())
        .collect::<String>()
        .parse()
        .ok()
}

/// `unknown (but required) transaction input or reference input: <hash>#<ix>`
pub fn missing_input(message: &str) -> Option<OutRef> {
    let needle = "transaction input or reference input: ";
    let start = message.find(needle)? + needle.len();
    let rest = message.get(start..)?;
    let hash_hex = rest.get(..64)?;
    let tx_hash: [u8; 32] = hex::decode(hash_hex).ok()?.try_into().ok()?;
    let index = parse_u64_after(rest, "#")?;
    Some(OutRef { tx_hash, index })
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
        assert_eq!(classify_message("some other rejection"), Rejection::Other);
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
}
