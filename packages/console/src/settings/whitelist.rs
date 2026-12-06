//! Validator script hashes `Ctx` treats as subbit channels; scopes every Floe
//! discovery call, so a validator not listed is never queried.

use std::collections::BTreeSet;

use cardano_sdk::Hash;

#[derive(Debug, Clone, serde::Serialize, serde::Deserialize)]
pub struct Whitelist {
    hashes: BTreeSet<Hash<28>>,
}

impl Default for Whitelist {
    fn default() -> Self {
        Self {
            hashes: BTreeSet::from([subbit_tx::VALIDATOR.hash]),
        }
    }
}

impl Whitelist {
    pub fn add(&mut self, script_hash: Hash<28>) {
        self.hashes.insert(script_hash);
    }

    pub fn remove(&mut self, script_hash: &Hash<28>) -> bool {
        self.hashes.remove(script_hash)
    }

    pub fn hashes(&self) -> &BTreeSet<Hash<28>> {
        &self.hashes
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn add_remove_roundtrip() {
        let mut whitelist = Whitelist {
            hashes: BTreeSet::new(),
        };
        let hash = Hash::<28>::from([7u8; 28]);
        assert!(whitelist.hashes().is_empty());

        whitelist.add(hash);
        assert!(whitelist.hashes().contains(&hash));

        assert!(whitelist.remove(&hash));
        assert!(!whitelist.remove(&hash));
        assert!(whitelist.hashes().is_empty());
    }
}
