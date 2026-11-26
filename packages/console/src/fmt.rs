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

/// `1h 0m 30s`: every unit down to the second, nothing rounded away
/// (milliseconds only when there are some).
pub fn duration_exact(ms: u64) -> String {
    let (s, rest_ms) = (ms / 1000, ms % 1000);
    let (d, h, m, sec) = (s / 86_400, s % 86_400 / 3600, s % 3600 / 60, s % 60);
    let mut parts = Vec::new();
    let mut started = false;
    for (n, u) in [(d, "d"), (h, "h"), (m, "m"), (sec, "s")] {
        started |= n > 0;
        if started {
            parts.push(format!("{n}{u}"));
        }
    }
    // Drop trailing zero units: 15m, not 15m 0s.
    while parts.len() > 1 && parts.last().is_some_and(|p| p.starts_with('0')) {
        parts.pop();
    }
    if rest_ms > 0 || parts.is_empty() {
        parts.push(format!("{rest_ms}ms"));
    }
    parts.join(" ")
}

/// A span of time to the minute, in at most two units: `4d 6h`, `4h 3m`,
/// `3m`; under a minute, `<1m`.
pub fn span(ms: u64) -> String {
    let m = ms / 60_000;
    let (d, h, min) = (m / 1440, m % 1440 / 60, m % 60);
    match (d, h, min) {
        (0, 0, 0) => "<1m".into(),
        (0, 0, min) => format!("{min}m"),
        (0, h, 0) => format!("{h}h"),
        (0, h, min) => format!("{h}h {min}m"),
        (d, 0, _) => format!("{d}d"),
        (d, h, _) => format!("{d}d {h}h"),
    }
}

/// A long unbroken alphanumeric token (hash, key) as `abcd1234…ef5678`,
/// and a txo reference `hash#index` as `abcd1234…ef5678#index`;
/// anything else is returned as is.
pub fn short(s: &str) -> String {
    let token = |t: &str| t.len() > 20 && t.chars().all(|c| c.is_ascii_alphanumeric());
    if token(s) {
        return format!("{}…{}", &s[..8], &s[s.len() - 6..]);
    }
    match s.split_once('#') {
        Some((hash, index))
            if token(hash) && !index.is_empty() && index.chars().all(|c| c.is_ascii_digit()) =>
        {
            format!("{}#{index}", short(hash))
        }
        _ => s.to_string(),
    }
}

// --- Display settings: how numbers and times are shown ---------------------

/// How a number is written (`config::Display::notation`).
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, serde::Serialize, serde::Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum Notation {
    /// `1,234.5`
    #[default]
    Plain,
    /// Short, as wallets and spreadsheets write it: `12.3K`, `4.56M`,
    /// `1.2B`, `7T` from a thousand up; `3e-6` for an amount too small to
    /// show at `precision`; plain otherwise. At most 3 decimals on the
    /// short forms (fewer if `precision` says), trailing zeros dropped.
    #[serde(alias = "scientific")]
    Compact,
}

/// How a moment is written (`config::Display::time`).
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, serde::Serialize, serde::Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum TimeStyle {
    /// Relative within a day (`3m ago`, `in 4m`), else the date and time.
    #[default]
    Auto,
    /// Always relative.
    Relative,
    /// Always the date and time (`2026-11-25 21:03`).
    Absolute,
}

/// `n` base units of `class` in display units, at most `precision` decimals
/// (rounded half up, trailing zeros dropped), no symbol. A non-zero amount
/// that rounds to zero shows as `<0.001` (at that precision), never `0`.
pub fn number(class: &AssetClass, n: u64, precision: u8, notation: Notation) -> String {
    let dec = class.decimals as u32;
    if notation == Notation::Compact
        && n != 0
        && let Some(short) = compact(n as f64 / 10f64.powi(dec as i32), precision)
    {
        return short;
    }
    let p = (precision as u32).min(dec);
    let drop = 10u128.pow(dec - p);
    let rounded = (n as u128 + drop / 2) / drop; // in units of 10^-p
    if rounded == 0 && n != 0 {
        return if p == 0 {
            "<1".into()
        } else {
            format!("<0.{}1", "0".repeat(p as usize - 1))
        };
    }
    let div = 10u128.pow(p);
    let (int, frac) = (rounded / div, rounded % div);
    let digits = int.to_string();
    let mut out = String::new();
    for (i, c) in digits.chars().enumerate() {
        if i > 0 && (digits.len() - i) % 3 == 0 {
            out.push(',');
        }
        out.push(c);
    }
    if frac > 0 {
        let f = format!("{frac:0>w$}", w = p as usize);
        out += &format!(".{}", f.trim_end_matches('0'));
    }
    out
}

/// The short form of `x` (see `Notation::Compact`), or `None` when plain
/// is already short.
fn compact(x: f64, precision: u8) -> Option<String> {
    let p = precision.min(3) as usize;
    let trim = |s: String| {
        if s.contains('.') {
            s.trim_end_matches('0').trim_end_matches('.').to_string()
        } else {
            s
        }
    };
    const SCALES: [(f64, &str); 4] = [(1e3, "K"), (1e6, "M"), (1e9, "B"), (1e12, "T")];
    // The largest scale `x` reaches, judged after rounding (999,999.9 is 1M).
    let mut best = None;
    for (scale, suffix) in SCALES {
        let m = trim(format!("{:.p$}", x / scale));
        if m.parse::<f64>().is_ok_and(|v| v >= 1.0) {
            best = Some(format!("{m}{suffix}"));
        }
    }
    if best.is_some() {
        return best;
    }
    if x < 10f64.powi(-(precision as i32)) {
        let s = format!("{x:.p$e}");
        let (m, e) = s.split_once('e')?;
        return Some(format!("{}e{e}", trim(m.to_string())));
    }
    None
}

/// A signed change: `+ 12.3222`, `- 0.003` (see `number`).
pub fn delta(
    class: &AssetClass,
    before: u64,
    after: u64,
    precision: u8,
    notation: Notation,
) -> String {
    if after >= before {
        format!("+ {}", number(class, after - before, precision, notation))
    } else {
        format!("- {}", number(class, before - after, precision, notation))
    }
}

/// `then` (unix ms) as a person reads it from `now` (unix ms). `tz_offset_min`
/// is minutes *east* of UTC for absolute times (the browser's
/// `-getTimezoneOffset()`; 0 for UTC).
pub fn when(then_ms: u64, now_ms: u64, style: TimeStyle, tz_offset_min: i32) -> String {
    // Two units, to the minute: many steps happen within an hour, and
    // `1h ago` would not tell them apart.
    let relative = || {
        if then_ms <= now_ms {
            format!("{} ago", span(now_ms - then_ms))
        } else {
            format!("in {}", span(then_ms - now_ms))
        }
    };
    match style {
        TimeStyle::Relative => relative(),
        TimeStyle::Absolute => datetime(then_ms, tz_offset_min),
        TimeStyle::Auto if then_ms.abs_diff(now_ms) < 86_400_000 => relative(),
        TimeStyle::Auto => datetime(then_ms, tz_offset_min),
    }
}

/// `2026-11-25 21:03` at `tz_offset_min` minutes east of UTC.
pub fn datetime(ms: u64, tz_offset_min: i32) -> String {
    let secs = ms as i64 / 1000 + tz_offset_min as i64 * 60;
    let (days, rem) = (secs.div_euclid(86_400), secs.rem_euclid(86_400));
    // Days since 1970-01-01 to a civil date (H. Hinnant's algorithm).
    let z = days + 719_468;
    let era = z.div_euclid(146_097);
    let doe = z.rem_euclid(146_097);
    let yoe = (doe - doe / 1460 + doe / 36_524 - doe / 146_096) / 365;
    let doy = doe - (365 * yoe + yoe / 4 - yoe / 100);
    let mp = (5 * doy + 2) / 153;
    let d = doy - (153 * mp + 2) / 5 + 1;
    let m = if mp < 10 { mp + 3 } else { mp - 9 };
    let y = yoe + era * 400 + i64::from(m <= 2);
    format!(
        "{y:04}-{m:02}-{d:02} {:02}:{:02}",
        rem / 3600,
        rem % 3600 / 60
    )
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
    fn numbers_follow_precision_and_notation() {
        let ada = class("₳", 6);
        let n = |x, p, no| number(&ada, x, p, no);
        assert_eq!(n(12_322_249, 4, Notation::Plain), "12.3222");
        assert_eq!(n(12_322_250, 4, Notation::Plain), "12.3223", "half up");
        assert_eq!(n(3_000, 3, Notation::Plain), "0.003");
        assert_eq!(n(40, 3, Notation::Plain), "<0.001", "tiny but not zero");
        assert_eq!(n(0, 3, Notation::Plain), "0");
        assert_eq!(n(1_234_567_890_000, 2, Notation::Plain), "1,234,567.89");
        assert_eq!(
            n(5_000_000, 9, Notation::Plain),
            "5",
            "precision past the decimals is exact"
        );
        let c = |x, p| n(x, p, Notation::Compact);
        assert_eq!(c(1_234_567_890_000, 2), "1.23M");
        assert_eq!(c(12_300_000_000, 4), "12.3K", "at most 3 decimals");
        assert_eq!(c(999_999_900_000, 2), "1M", "judged after rounding");
        assert_eq!(c(12_000_000_000_000_000, 1), "12B");
        assert_eq!(c(5_000_000, 3), "5", "plain when already short");
        assert_eq!(c(9_765_900, 4), "9.7659");
        assert_eq!(c(3, 3), "3e-6", "too small for the precision");
        assert_eq!(c(1_250, 2), "1.25e-3");
        assert_eq!(c(3_000, 3), "0.003", "shown at the precision: plain");
        assert_eq!(c(0, 3), "0");
        assert_eq!(
            delta(&ada, 5_000_000, 17_322_200, 4, Notation::Plain),
            "+ 12.3222"
        );
        assert_eq!(delta(&ada, 3_000, 0, 3, Notation::Plain), "- 0.003");
    }

    #[test]
    fn times_follow_the_style() {
        let now = 1_764_100_000_000; // 2025-11-25 19:46:40 UTC
        assert_eq!(when(now - 180_000, now, TimeStyle::Auto, 0), "3m ago");
        assert_eq!(
            when(now - 14_580_000, now, TimeStyle::Auto, 0),
            "4h 3m ago",
            "to the minute"
        );
        assert_eq!(when(now - 20_000, now, TimeStyle::Auto, 0), "<1m ago");
        assert_eq!(
            when(
                now - (4 * 86_400_000 + 6 * 3_600_000 + 999),
                now,
                TimeStyle::Relative,
                0
            ),
            "4d 6h ago"
        );
        assert_eq!(duration_exact(3_630_000), "1h 0m 30s");
        assert_eq!(duration_exact(900_000), "15m");
        assert_eq!(duration_exact(60_500), "1m 500ms");
        assert_eq!(when(now + 240_000, now, TimeStyle::Auto, 0), "in 4m");
        assert_eq!(
            when(now - 3 * 86_400_000, now, TimeStyle::Auto, 0),
            "2025-11-22 19:46"
        );
        assert_eq!(
            when(now - 180_000, now, TimeStyle::Absolute, 60),
            "2025-11-25 20:43"
        );
        assert_eq!(
            when(now - 3 * 86_400_000, now, TimeStyle::Relative, 0),
            "3d ago"
        );
        assert_eq!(datetime(0, 0), "1970-01-01 00:00");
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
            short(&format!("{}#3", "ab".repeat(32))),
            "abababab…ababab#3"
        );
        assert_eq!(short("label#3"), "label#3");
        assert_eq!(short(&format!("{}#x", "ab".repeat(32))).len(), 66);
        assert_eq!(
            short("https://x.io/a/b/c/d/e/f/g/h"),
            "https://x.io/a/b/c/d/e/f/g/h"
        );
    }
}
