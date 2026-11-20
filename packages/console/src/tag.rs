//! Tags are user-chosen bytes. People think of them as hex (what the
//! stamp/gate configs and keytags use) or as a name; the choice a user
//! made is remembered per channel (`channels::meta::ChannelMeta::
//! is_tag_unicode`) purely to decide how to *show* the bytes.

use subbit_core::Tag;

use crate::Error;

/// Turns what a user typed into a tag, and whether to show it as text.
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

/// How to show `tag`: as text when the user said it is text (and it
/// really is printable UTF-8), otherwise hex.
pub fn display(tag: &Tag, is_unicode: bool) -> String {
    match std::str::from_utf8(tag.as_ref()) {
        Ok(s) if is_unicode && !s.is_empty() && !s.chars().any(char::is_control) => s.to_string(),
        _ => tag.to_string(),
    }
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
    fn display_shows_text_only_when_asked_and_printable() {
        let (t, _) = parse("hello", Some(true)).unwrap();
        assert_eq!(display(&t, true), "hello");
        assert_eq!(display(&t, false), hex::encode("hello"));
        let binary = Tag::from(vec![0xff, 0x00]);
        assert_eq!(display(&binary, true), "ff00");
    }
}
