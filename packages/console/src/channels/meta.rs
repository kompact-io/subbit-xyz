//! What the user keeps about a channel that the chain doesn't carry.
//! One `ChannelMeta` per channel: `channel` says which (its keytag),
//! `meta` is the dumping ground for everything else -- add a field to
//! `Extras` (with a serde default) and it is stored, editable and
//! persisted with no other plumbing.

#[derive(Debug, Clone, Default, PartialEq, Eq, serde::Serialize, serde::Deserialize)]
#[serde(from = "StoredExtras")]
pub struct Extras {
    /// This channel's own choice of how to show its tag, overriding the
    /// global `config::Display::tags_as_text`: `Some(true)` text, `Some(false)`
    /// hex, `None` follow the global default. `Ctx::channel_set_tag_unicode`
    /// clears it when a flip lands back on the global value, so only
    /// channels that really differ keep a record.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub tag_as_text: Option<bool>,
}

/// `Extras` as stored, old and new. Before the global default existed the
/// flag was `is_tag_unicode: bool`, written only when `true` (an all-default
/// record is dropped); that `true` is an override to text, and its absence
/// means "follow the global default" -- which, the default being hex, shows
/// the same as before.
#[derive(serde::Deserialize)]
struct StoredExtras {
    #[serde(default)]
    tag_as_text: Option<bool>,
    #[serde(default)]
    is_tag_unicode: bool,
}

impl From<StoredExtras> for Extras {
    fn from(s: StoredExtras) -> Self {
        Self {
            tag_as_text: s.tag_as_text.or(s.is_tag_unicode.then_some(true)),
        }
    }
}

#[derive(Debug, Clone, PartialEq, Eq, serde::Serialize, serde::Deserialize)]
pub struct ChannelMeta {
    /// The channel's keytag (`iou_key` + `tag`).
    pub channel: String,
    pub meta: Extras,
}

/// Every channel with something recorded; anything absent has the defaults.
#[derive(Debug, Clone, Default, serde::Serialize, serde::Deserialize)]
pub struct ChannelMetas {
    entries: Vec<ChannelMeta>,
}

impl ChannelMetas {
    pub fn get(&self, channel: &str) -> ChannelMeta {
        self.entries
            .iter()
            .find(|m| m.channel == channel)
            .cloned()
            .unwrap_or_else(|| ChannelMeta {
                channel: channel.to_string(),
                meta: Extras::default(),
            })
    }

    /// Edits `channel`'s extras in place; an all-default record is dropped.
    pub fn update(&mut self, channel: &str, edit: impl FnOnce(&mut Extras)) {
        let mut entry = self.get(channel);
        edit(&mut entry.meta);
        self.entries.retain(|m| m.channel != channel);
        if entry.meta != Extras::default() {
            self.entries.push(entry);
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn defaults_edit_and_drop_when_default_again() {
        let mut m = ChannelMetas::default();
        assert_eq!(
            m.get("k"),
            ChannelMeta {
                channel: "k".into(),
                meta: Extras::default()
            }
        );
        m.update("k", |e| e.tag_as_text = Some(false));
        assert_eq!(m.get("k").meta.tag_as_text, Some(false));
        assert_eq!(m.get("other").meta.tag_as_text, None);
        m.update("k", |e| e.tag_as_text = None);
        assert!(m.entries.is_empty());
    }

    #[test]
    fn old_is_tag_unicode_true_migrates_to_a_text_override() {
        let old = r#"{"entries":[{"channel":"a","meta":{"is_tag_unicode":true}},{"channel":"b","meta":{"is_tag_unicode":false}},{"channel":"c","meta":{}}]}"#;
        let m: ChannelMetas = serde_json::from_str(old).unwrap();
        assert_eq!(m.get("a").meta.tag_as_text, Some(true));
        assert_eq!(m.get("b").meta.tag_as_text, None);
        assert_eq!(m.get("c").meta.tag_as_text, None);
        // Written back in the new shape only, and it round-trips.
        let json = serde_json::to_string(&m.get("a").meta).unwrap();
        assert_eq!(json, r#"{"tag_as_text":true}"#);
        assert_eq!(
            serde_json::to_string(&Extras::default()).unwrap(),
            "{}",
            "nothing to say, nothing written"
        );
        let hex: Extras = serde_json::from_str(r#"{"tag_as_text":false}"#).unwrap();
        assert_eq!(hex.tag_as_text, Some(false));
    }
}
