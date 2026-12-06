//! Whether a lineage item has reached the matched Terms' `confirmation_depth`.
//! A depth heuristic computed here, not a protocol guarantee.

/// Heights are `subbit_index_dto_http::Point::height`s.
pub fn is_final(tip_height: u64, item_height: u64, confirmation_depth: u32) -> bool {
    tip_height.saturating_sub(item_height) >= u64::from(confirmation_depth)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn exactly_at_depth_is_final() {
        assert!(is_final(10, 7, 3));
    }

    #[test]
    fn short_of_depth_is_not_final() {
        assert!(!is_final(10, 8, 3));
    }

    #[test]
    fn item_newer_than_tip_does_not_underflow() {
        // Stale tip: must not panic.
        assert!(!is_final(5, 10, 1));
    }
}
