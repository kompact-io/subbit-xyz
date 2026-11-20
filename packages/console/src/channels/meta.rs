//! What the user keeps about a channel that the chain doesn't carry.
//! One `ChannelMeta` per channel: `channel` says which (its keytag),
//! `meta` is the dumping ground for everything else -- add a field to
//! `Extras` (with a serde default) and it is stored, editable and
//! persisted with no other plumbing.

#[derive(Debug, Clone, Default, PartialEq, Eq, serde::Serialize, serde::Deserialize)]
pub struct Extras {
    /// Show the tag as text rather than hex.
    #[serde(default)]
    pub is_tag_unicode: bool,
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
        m.update("k", |e| e.is_tag_unicode = true);
        assert!(m.get("k").meta.is_tag_unicode);
        assert!(!m.get("other").meta.is_tag_unicode);
        m.update("k", |e| e.is_tag_unicode = false);
        assert!(m.entries.is_empty());
    }
}
