//! The routes canary's consumers spend against: one `roman/<numeral>` route per classical
//! Roman numeral symbol. What each costs is the provider's to say, in its catalog
//! (`consumer::any_stamp` reads it from the terms); a provider serving canary lists each
//! level under both `/roman/<level>` (gate's own lookup) and `/v1/spend/roman/<level>` (the
//! path the client middleware matches).

/// Every level, lowest value first.
pub const LEVELS: &[char] = &['i', 'v', 'x', 'l', 'c', 'd', 'm'];

/// `level`'s own route, relative to `/v1/spend/` -- e.g. `roman/i`.
pub fn path(level: char) -> String {
    format!("roman/{level}")
}
