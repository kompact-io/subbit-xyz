//! Frontend-agnostic action log so every UI narrates the same messages. Not on
//! `Ctx`: session state, not persisted; each skin owns its own. Narration only:
//! data the user must see (a fresh key, an export) is written directly.

#[derive(Debug, Clone, Copy, PartialEq, Eq, serde::Serialize, serde::Deserialize)]
pub enum Level {
    Info,
    Error,
}

#[derive(Debug, Clone, serde::Serialize, serde::Deserialize)]
pub struct Entry {
    pub level: Level,
    pub message: String,
}

/// Oldest dropped, so a long browser session stays bounded.
const CAP: usize = 200;

#[derive(Debug, Clone, Default, serde::Serialize, serde::Deserialize)]
pub struct Logs {
    entries: Vec<Entry>,
}

impl Logs {
    pub fn push(&mut self, level: Level, message: impl Into<String>) {
        self.entries.push(Entry {
            level,
            message: message.into(),
        });
        if self.entries.len() > CAP {
            self.entries.remove(0);
        }
    }

    pub fn info(&mut self, message: impl Into<String>) {
        self.push(Level::Info, message);
    }

    pub fn error(&mut self, message: impl Into<String>) {
        self.push(Level::Error, message);
    }

    pub fn entries(&self) -> &[Entry] {
        &self.entries
    }

    pub fn clear(&mut self) {
        self.entries.clear();
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn caps_at_oldest_dropped() {
        let mut logs = Logs::default();
        for i in 0..(CAP + 10) {
            logs.info(format!("entry {i}"));
        }
        assert_eq!(logs.entries().len(), CAP);
        assert_eq!(logs.entries()[0].message, "entry 10");
    }

    #[test]
    fn clear_empties() {
        let mut logs = Logs::default();
        logs.error("oops");
        assert_eq!(logs.entries().len(), 1);
        logs.clear();
        assert!(logs.entries().is_empty());
    }
}
