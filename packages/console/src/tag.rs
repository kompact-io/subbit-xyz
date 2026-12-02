//! Tags are user-chosen bytes; showing them as hex or text is display only:
//! a global default a channel can override, resolved by `Ctx::tag_as_text`.

use subbit_core::Tag;

use crate::Error;

/// Also returns whether to show it as text.
///
/// `force_unicode`:
/// - `None` (command line): hex if it parses as hex, otherwise text.
///   `@name` forces text (`@` dropped); `\@name` is the text `@name`.
/// - `Some(true)` / `Some(false)` (the web toggle): text only / hex only.
pub fn parse(input: &str, force_unicode: Option<bool>) -> Result<(Tag, bool), Error> {
    if input.is_empty() {
        return Err(Error::Tag("tag is empty".to_string()));
    }
    let text = |s: &str| Ok((Tag::from(s.as_bytes().to_vec()), true));
    match force_unicode {
        Some(true) => text(input),
        Some(false) => Ok((Tag::from(hex::decode(input)?), false)),
        None => {
            if let Some(rest) = input.strip_prefix("\\@") {
                text(&format!("@{rest}"))
            } else if let Some(rest) = input.strip_prefix('@') {
                if rest.is_empty() {
                    return Err(Error::Tag("nothing after `@`".to_string()));
                }
                text(rest)
            } else {
                match hex::decode(input) {
                    Ok(bytes) => Ok((Tag::from(bytes), false)),
                    Err(_) => text(input),
                }
            }
        }
    }
}

/// Hex is exact. Text is lossy but one readable line: non-UTF-8 becomes
/// U+FFFD and control characters are escaped, so a tag can't break a table or
/// terminal. An empty tag shows as empty hex.
pub fn display(tag: &Tag, as_text: bool) -> String {
    let bytes = tag.as_ref();
    if !as_text || bytes.is_empty() {
        return tag.to_string();
    }
    String::from_utf8_lossy(bytes)
        .chars()
        .map(|c| {
            if c.is_control() {
                format!("\\u{{{:x}}}", c as u32)
            } else {
                c.to_string()
            }
        })
        .collect()
}

#[cfg(test)]
mod tests {
    use super::*;

    fn p(s: &str, f: Option<bool>) -> (String, bool) {
        let (t, u) = parse(s, f).unwrap();
        (t.to_string(), u)
    }

    #[test]
    fn auto_prefers_hex_then_falls_back_to_text() {
        assert_eq!(p("cafe", None), ("cafe".into(), false));
        assert_eq!(p("my-service", None), (hex::encode("my-service"), true));
        assert_eq!(
            p("abc", None),
            (hex::encode("abc"), true),
            "odd length is not hex"
        );
    }

    #[test]
    fn at_forces_text_and_backslash_escapes_it() {
        assert_eq!(p("@cafe", None), (hex::encode("cafe"), true));
        assert_eq!(p("\\@cafe", None), (hex::encode("@cafe"), true));
        assert!(parse("@", None).is_err() && parse("", None).is_err());
    }

    #[test]
    fn forced_modes_do_not_guess() {
        assert_eq!(p("cafe", Some(true)), (hex::encode("cafe"), true));
        assert_eq!(p("cafe", Some(false)), ("cafe".into(), false));
        assert!(parse("zz", Some(false)).is_err());
    }

    #[test]
    fn display_shows_text_only_when_asked() {
        let (t, _) = parse("hello", Some(true)).unwrap();
        assert_eq!(display(&t, true), "hello");
        assert_eq!(display(&t, false), hex::encode("hello"));
        assert_eq!(display(&Tag::from(vec![]), true), "");
    }

    #[test]
    fn text_is_lossy_but_always_one_readable_line() {
        // Invalid UTF-8 becomes U+FFFD; the valid parts survive.
        let mixed = Tag::from(vec![b'a', 0xff, b'b', 0xc3]);
        assert_eq!(display(&mixed, true), "a\u{fffd}b\u{fffd}");
        // Control characters are escaped, never emitted raw.
        let ctl = Tag::from(b"x\ny\t\x00\x1b".to_vec());
        assert_eq!(display(&ctl, true), "x\\u{a}y\\u{9}\\u{0}\\u{1b}");
        assert!(!display(&ctl, true).chars().any(char::is_control));
        // Non-ASCII text is kept as is; hex stays exact.
        let uni = Tag::from("café ✓".as_bytes().to_vec());
        assert_eq!(display(&uni, true), "café ✓");
        assert_eq!(display(&mixed, false), "61ff62c3");
    }
}
