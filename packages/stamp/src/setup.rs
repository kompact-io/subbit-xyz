//! What a stamp needs for one channel, as one line to copy from the console
//! and paste into a client: `subbit-stamp:1:<signing key hex>:<tag hex>`.

use std::fmt;
use std::str::FromStr;

use subbit_core::{Secret, Tag};

use crate::{Id, id};

const PREFIX: &str = "subbit-stamp:1:";

#[derive(Debug, Clone)]
pub struct StampSetup(id::Config);

#[derive(Debug, thiserror::Error)]
pub enum SetupError {
    #[error("not a stamp setup (expected `{PREFIX}…`)")]
    Prefix,
    #[error("stamp setup: expected `<signing key>:<tag>` after the prefix")]
    Shape,
    #[error("stamp setup: signing key must be 32 bytes of hex")]
    Key,
    #[error("stamp setup: tag must be hex")]
    Tag,
}

impl StampSetup {
    pub fn new(signing_key: [u8; 32], tag: Tag) -> Self {
        Self(id::Config {
            signing_key: Secret::new(signing_key),
            tag,
        })
    }
}

impl From<StampSetup> for Id {
    fn from(setup: StampSetup) -> Self {
        setup.0.into()
    }
}

impl fmt::Display for StampSetup {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        write!(
            f,
            "{PREFIX}{}:{}",
            hex::encode(self.0.signing_key.expose()),
            self.0.tag
        )
    }
}

impl FromStr for StampSetup {
    type Err = SetupError;

    fn from_str(s: &str) -> Result<Self, SetupError> {
        let rest = s.trim().strip_prefix(PREFIX).ok_or(SetupError::Prefix)?;
        let (key, tag) = rest.split_once(':').ok_or(SetupError::Shape)?;
        let key: [u8; 32] = hex::decode(key)
            .ok()
            .and_then(|k| k.try_into().ok())
            .ok_or(SetupError::Key)?;
        let tag = hex::decode(tag).map_err(|_| SetupError::Tag)?;
        Ok(Self::new(key, Tag::from(tag)))
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn roundtrips_through_its_text() {
        let setup = StampSetup::new([7; 32], Tag::from(b"t".to_vec()));
        let text = setup.to_string();
        assert_eq!(text, format!("subbit-stamp:1:{}:74", "07".repeat(32)));
        let back: StampSetup = text.parse().unwrap();
        assert_eq!(back.0.signing_key.expose(), &[7; 32]);
        assert_eq!(back.0.tag, Tag::from(b"t".to_vec()));
    }

    #[test]
    fn debug_redacts_the_key_display_does_not() {
        let setup = StampSetup::new([0xAB; 32], Tag::from(b"t".to_vec()));
        let key_hex = "ab".repeat(32);
        let shown = format!("{setup:?}");
        assert!(shown.contains("signing_key: <redacted>"));
        assert!(!shown.contains(&key_hex) && !shown.contains("171"));
        assert!(setup.to_string().contains(&key_hex));
    }

    #[test]
    fn an_empty_tag_roundtrips() {
        let text = StampSetup::new([1; 32], Tag::from(vec![])).to_string();
        let back: StampSetup = text.parse().unwrap();
        assert_eq!(back.0.tag, Tag::from(vec![]));
    }

    #[test]
    fn surrounding_whitespace_from_a_paste_is_ignored() {
        let text = format!("  {}\n", StampSetup::new([1; 32], Tag::from(vec![1])));
        assert!(text.parse::<StampSetup>().is_ok());
    }

    #[test]
    fn rejects_the_wrong_prefix_short_key_and_bad_tag() {
        let key = "07".repeat(32);
        assert!(matches!(
            format!("subbit-stamp:2:{key}:74").parse::<StampSetup>(),
            Err(SetupError::Prefix)
        ));
        assert!(matches!(
            "subbit-stamp:1:0707:74".parse::<StampSetup>(),
            Err(SetupError::Key)
        ));
        assert!(matches!(
            format!("subbit-stamp:1:{key}:zz").parse::<StampSetup>(),
            Err(SetupError::Tag)
        ));
        assert!(matches!(
            format!("subbit-stamp:1:{key}").parse::<StampSetup>(),
            Err(SetupError::Shape)
        ));
    }
}
