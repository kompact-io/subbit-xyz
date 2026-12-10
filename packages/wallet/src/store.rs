//! Persisted wallet material: at most one signing key and one delegation
//! credential. Nothing else, so serializing `Store` is the export.

use cardano_sdk::{Credential, LeakableSigningKey};

#[derive(Debug, Clone, Default)]
#[cfg_attr(feature = "serde", derive(serde::Serialize, serde::Deserialize))]
pub struct Store {
    pub signing_key: Option<LeakableSigningKey>,
    pub delegation: Option<Credential>,
}

impl Store {
    pub fn is_empty(&self) -> bool {
        self.signing_key.is_none()
    }

    /// Drops both fields; does not wipe the bytes from memory (no `zeroize`).
    /// Persisting is the caller's job.
    pub fn scrub(&mut self) {
        self.signing_key = None;
        self.delegation = None;
    }
}

#[cfg(feature = "serde")]
pub use persist::{Error, reveal_hex};

#[cfg(feature = "serde")]
mod persist {
    use std::path::Path;

    use cardano_sdk::LeakableSigningKey;

    use super::Store;

    /// Raw hex seed, for display/backup. Goes through `LeakableSigningKey`'s
    /// serde impl so no caller duplicates its `unsafe` leak.
    pub fn reveal_hex(key: &LeakableSigningKey) -> String {
        match serde_json::to_value(key) {
            Ok(serde_json::Value::String(hex)) => hex,
            _ => unreachable!("LeakableSigningKey always serializes to a JSON string"),
        }
    }

    #[derive(Debug, thiserror::Error)]
    pub enum Error {
        #[error("io error: {0}")]
        Io(#[from] std::io::Error),
        #[error("toml decode error: {0}")]
        TomlDecode(#[from] toml::de::Error),
        #[error("toml encode error: {0}")]
        TomlEncode(#[from] toml::ser::Error),
        #[error("json error: {0}")]
        Json(#[from] serde_json::Error),
    }

    impl Store {
        // Browser: caller owns localStorage.

        pub fn to_json(&self) -> Result<String, Error> {
            Ok(serde_json::to_string(self)?)
        }

        pub fn from_json(json: &str) -> Result<Self, Error> {
            Ok(serde_json::from_str(json)?)
        }

        pub fn load(path: &Path) -> Result<Self, Error> {
            if !path.exists() {
                return Ok(Self::default());
            }
            let text = std::fs::read_to_string(path)?;
            Ok(toml::from_str(&text)?)
        }

        pub fn save(&self, path: &Path) -> Result<(), Error> {
            let text = toml::to_string_pretty(self)?;
            std::fs::write(path, text)?;
            Ok(())
        }
    }

    #[cfg(test)]
    mod tests {
        use cardano_sdk::Credential;

        use super::*;

        #[test]
        fn json_round_trip() {
            let mut store = Store::default();
            assert!(store.is_empty());
            store.signing_key = Some(LeakableSigningKey::from(cardano_sdk::SigningKey::from(
                [7u8; 32],
            )));
            store.delegation = Some(Credential::from_key(cardano_sdk::Hash::<28>::from(
                [9u8; 28],
            )));
            assert!(!store.is_empty());

            let json = store.to_json().unwrap();
            let restored = Store::from_json(&json).unwrap();
            assert!(!restored.is_empty());
            assert!(restored.delegation.is_some());
        }

        #[test]
        fn toml_round_trip() {
            let dir = tempdir();
            let path = dir.join("subbit-wallet.toml");

            let store = Store {
                signing_key: Some(LeakableSigningKey::from(cardano_sdk::SigningKey::from(
                    [1u8; 32],
                ))),
                delegation: None,
            };
            store.save(&path).unwrap();

            let restored = Store::load(&path).unwrap();
            assert!(!restored.is_empty());

            std::fs::remove_file(&path).ok();
        }

        #[test]
        fn load_missing_file_is_default() {
            let dir = tempdir();
            let path = dir.join("does-not-exist.toml");
            let store = Store::load(&path).unwrap();
            assert!(store.is_empty());
        }

        fn tempdir() -> std::path::PathBuf {
            let dir =
                std::env::temp_dir().join(format!("subbit-wallet-test-{}", std::process::id()));
            std::fs::create_dir_all(&dir).unwrap();
            dir
        }
    }
}

#[cfg(test)]
mod tests {
    use cardano_sdk::Credential;

    use super::*;

    #[test]
    fn scrub_clears_both_fields() {
        let mut store = Store {
            signing_key: Some(LeakableSigningKey::from(cardano_sdk::SigningKey::from(
                [2u8; 32],
            ))),
            delegation: Some(Credential::from_key(cardano_sdk::Hash::<28>::from(
                [3u8; 28],
            ))),
        };
        store.scrub();
        assert!(store.is_empty());
        assert!(store.delegation.is_none());
    }
}
