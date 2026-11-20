//! Human formatting shared by every UI. Pure: no I/O, no clock. Raw
//! values stay raw in `--json`/`*Json`; these only build the strings a
//! person reads, so the CLI and the web app can't format differently.

use crate::Error;
use crate::settings::assets::AssetClass;

/// `1,234.5 ₳` -- thousands separators, decimals trimmed of trailing zeros.
pub fn amount(class: &AssetClass, n: u64) -> String {
    let div = 10u128.pow(class.decimals as u32);
    let (int, frac) = (n as u128 / div, n as u128 % div);
    let digits = int.to_string();
    let mut out = String::new();
    for (i, c) in digits.chars().enumerate() {
        if i > 0 && (digits.len() - i) % 3 == 0 {
            out.push(',');
        }
        out.push(c);
    }
    if frac > 0 {
        let f = format!("{frac:0>w$}", w = class.decimals as usize);
        out += &format!(".{}", f.trim_end_matches('0'));
    }
    format!("{out} {}", class.symbol)
}

/// What a person types for an amount -> base units.
/// - a bare integer is already base units (`5000000`);
/// - with the class's symbol it is display units, decimals allowed up to the
///   class's places (`5 ₳`, `10.5usd`, `1,234.5 ada`).
///
/// A decimal point without the symbol is refused: it is too easy to mean the wrong unit.
pub fn parse_amount(class: &AssetClass, input: &str) -> Result<u64, Error> {
    let bad = |why: &str| Error::Amount(format!("{input:?}: {why}"));
    let s = input.trim();
    let (number, with_symbol) = match s.strip_suffix(class.symbol.as_str()) {
        Some(rest) => (rest.trim(), true),
        None => (s, false),
    };
    let number = number.replace(',', "");
    if number.is_empty() || !number.chars().all(|c| c.is_ascii_digit() || c == '.') {
        return Err(bad(&format!(
            "expected a number, optionally followed by {}",
            class.symbol
        )));
    }
    let (int, frac) = number.split_once('.').unwrap_or((&number, ""));
    if int.is_empty() || frac.contains('.') {
        return Err(bad("not a valid number"));
    }
    if !with_symbol {
        return if number.contains('.') {
            Err(bad(&format!(
                "write decimals with the symbol, e.g. {} {}",
                number, class.symbol
            )))
        } else {
            int.parse().map_err(|_| bad("too large"))
        };
    }
    if frac.len() > class.decimals as usize {
        return Err(bad(&format!(
            "{} has at most {} decimal places",
            class.symbol, class.decimals
        )));
    }
    let scale = 10u128.pow(class.decimals as u32);
    let whole: u128 = int.parse().map_err(|_| bad("too large"))?;
    let part: u128 = if frac.is_empty() {
        0
    } else {
        format!("{frac:0<w$}", w = class.decimals as usize)
            .parse()
            .map_err(|_| bad("not a number"))?
    };
    u64::try_from(whole * scale + part).map_err(|_| bad("too large"))
}

/// `just now`, `3m ago`, `2h ago`, `5d ago` -- `then` is in the past of `now`
/// (both unix seconds).
pub fn ago(now: u64, then: u64) -> String {
    let secs = now.saturating_sub(then);
    match secs {
        0..=9 => "just now".to_string(),
        10..=59 => format!("{secs}s ago"),
        60..=3599 => format!("{}m ago", secs / 60),
        3600..=86399 => format!("{}h ago", secs / 3600),
        _ => format!("{}d ago", secs / 86400),
    }
}

/// `15m`, `2h 5m`, `3d` -- at most two units, from milliseconds.
pub fn duration(ms: u64) -> String {
    const UNITS: [(&str, u64); 4] = [
        ("d", 86_400_000),
        ("h", 3_600_000),
        ("m", 60_000),
        ("s", 1_000),
    ];
    let mut rest = ms;
    let mut parts = Vec::new();
    for (name, size) in UNITS {
        if rest >= size && parts.len() < 2 {
            parts.push(format!("{}{name}", rest / size));
            rest %= size;
        }
    }
    if parts.is_empty() {
        format!("{ms}ms")
    } else {
        parts.join(" ")
    }
}

/// A long unbroken alphanumeric token (hash, key) as `abcd1234…ef5678`;
/// anything else is returned as is.
pub fn short(s: &str) -> String {
    if s.len() > 20 && s.chars().all(|c| c.is_ascii_alphanumeric()) {
        format!("{}…{}", &s[..8], &s[s.len() - 6..])
    } else {
        s.to_string()
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use subbit_core::Asset;

    fn class(symbol: &str, decimals: u8) -> AssetClass {
        AssetClass {
            asset: Asset::Lovelace,
            symbol: symbol.into(),
            decimals,
        }
    }

    #[test]
    fn amounts() {
        assert_eq!(amount(&class("₳", 6), 5_000_000), "5 ₳");
        assert_eq!(amount(&class("₳", 6), 1_234_567_890), "1,234.56789 ₳");
        assert_eq!(amount(&class("₳", 6), 1), "0.000001 ₳");
        assert_eq!(amount(&class("usd", 2), 1_050), "10.5 usd");
        assert_eq!(amount(&class("pts", 0), 1_000), "1,000 pts");
        assert_eq!(amount(&class("x", 18), u64::MAX), "18.446744073709551615 x");
        assert_eq!(amount(&class("₳", 6), 0), "0 ₳");
    }

    #[test]
    fn parses_what_people_type() {
        let ada = class("₳", 6);
        let ok = |s: &str| parse_amount(&ada, s).unwrap();
        assert_eq!(ok("5000000"), 5_000_000, "bare integer is base units");
        assert_eq!(
            (ok("5 ₳"), ok("5₳"), ok(" 5.5 ₳ ")),
            (5_000_000, 5_000_000, 5_500_000)
        );
        assert_eq!(ok("1,234.567891 ₳"), 1_234_567_891);
        assert_eq!(ok("0.000001 ₳"), 1);
        for bad in [
            "5.5",
            "",
            "₳",
            "abc",
            "5.1234567 ₳",
            "1.2.3 ₳",
            ".5 ₳",
            "99999999999999999999 ₳",
            "5 usd",
        ] {
            assert!(
                parse_amount(&ada, bad).is_err(),
                "{bad:?} should be refused"
            );
        }
        let usd = class("usd", 2);
        assert_eq!(parse_amount(&usd, "10.5usd").unwrap(), 1_050);
        assert!(parse_amount(&usd, "10.555 usd").is_err());
    }

    #[test]
    fn relative_time() {
        assert_eq!(ago(100, 100), "just now");
        assert_eq!(ago(130, 100), "30s ago");
        assert_eq!(ago(100 + 180, 100), "3m ago");
        assert_eq!(ago(100 + 7300, 100), "2h ago");
        assert_eq!(ago(100 + 3 * 86400, 100), "3d ago");
        assert_eq!(ago(50, 100), "just now", "a clock behind never panics");
    }

    #[test]
    fn durations_and_shortening() {
        assert_eq!(duration(900_000), "15m");
        assert_eq!(duration(7_500_000), "2h 5m");
        assert_eq!(duration(90_061_000), "1d 1h");
        assert_eq!(duration(0), "0ms");
        assert_eq!(short(&"ab".repeat(14)), "abababab…ababab");
        assert_eq!(
            short("https://x.io/a/b/c/d/e/f/g/h"),
            "https://x.io/a/b/c/d/e/f/g/h"
        );
    }
}
