//! Labelled known providers: base_url + cached `Terms`. Fetching is the
//! caller's job. Entries stay editable after a fetch; `fetched_at` lets a
//! frontend flag drift but nothing enforces it.

use std::collections::BTreeMap;

use subbit_core::Hash28;
use subbit_l2_dto::Terms;

use crate::Error;

#[derive(Debug, Clone, serde::Serialize, serde::Deserialize)]
pub struct ProviderEntry {
    pub base_url: String,
    pub terms: Option<Terms>,
    /// Unix seconds; `None` if always hand-entered.
    pub fetched_at: Option<u64>,
}

impl ProviderEntry {
    pub fn manual(base_url: String, terms: Terms) -> Self {
        Self {
            base_url,
            terms: Some(terms),
            fetched_at: None,
        }
    }

    pub fn fetched(base_url: String, terms: Terms, fetched_at: u64) -> Self {
        Self {
            base_url,
            terms: Some(terms),
            fetched_at: Some(fetched_at),
        }
    }
}

/// The few `Terms` fields console itself acts on, for a provider with no
/// discovery endpoint; the rest take this build's defaults.
#[derive(Debug, Clone, serde::Deserialize)]
pub struct ManualTerms {
    pub provider: Hash28,
    #[serde(default = "lovelace")]
    pub asset: subbit_l1_dto::Asset,
    pub close_period_secs: u64,
    pub confirmation_depth: u32,
}

fn lovelace() -> subbit_l1_dto::Asset {
    subbit_l1_dto::Asset::Lovelace
}

impl ManualTerms {
    pub(crate) fn into_terms(self, network: subbit_l2_dto::Network) -> Terms {
        Terms {
            network,
            script: Hash28::from(<[u8; 28]>::from(subbit_tx::VALIDATOR.hash)),
            asset: self.asset,
            provider: self.provider,
            close_period: subbit_core::Duration::from_secs(self.close_period_secs),
            confirmation_depth: self.confirmation_depth,
            min_iou_amount: 0,
            catalog: subbit_l2_dto::Catalog {
                resources: BTreeMap::new(),
            },
            reference_script: None,
        }
    }
}

#[derive(Debug, Clone, Default, serde::Serialize, serde::Deserialize)]
pub struct Providers {
    entries: BTreeMap<String, ProviderEntry>,
}

impl Providers {
    pub fn insert(&mut self, label: String, entry: ProviderEntry) -> Result<(), Error> {
        if self.entries.contains_key(&label) {
            return Err(Error::LabelTaken(label));
        }
        self.entries.insert(label, entry);
        Ok(())
    }

    /// Overwrites, unlike `insert`.
    pub fn set(&mut self, label: String, entry: ProviderEntry) {
        self.entries.insert(label, entry);
    }

    pub fn remove(&mut self, label: &str) -> Option<ProviderEntry> {
        self.entries.remove(label)
    }

    pub fn get(&self, label: &str) -> Option<&ProviderEntry> {
        self.entries.get(label)
    }

    pub fn labels(&self) -> impl Iterator<Item = &String> {
        self.entries.keys()
    }

    pub fn iter(&self) -> impl Iterator<Item = (&String, &ProviderEntry)> {
        self.entries.iter()
    }

    /// Many-match: one provider key can back several labelled services
    /// (distinct `Terms`).
    pub fn by_provider(&self, provider: &Hash28) -> Vec<(&String, &ProviderEntry)> {
        self.entries
            .iter()
            .filter(|(_, entry)| {
                entry
                    .terms
                    .as_ref()
                    .is_some_and(|terms| &terms.provider == provider)
            })
            .collect()
    }

    pub fn is_empty(&self) -> bool {
        self.entries.is_empty()
    }

    /// What a refetch can't restore: every URL, and the terms of hand-entered
    /// entries (`Ctx::essentials`).
    pub fn essentials(&self) -> Self {
        let entries = self.entries.iter().map(|(label, e)| {
            let entry = ProviderEntry {
                base_url: e.base_url.clone(),
                terms: e.terms.clone().filter(|_| e.fetched_at.is_none()),
                fetched_at: None,
            };
            (label.clone(), entry)
        });
        Self {
            entries: entries.collect(),
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use subbit_core::Duration;
    use subbit_l2_dto::{Asset, Catalog, Cost, Network, ResourceInfo};

    fn terms(provider: Hash28) -> Terms {
        Terms {
            network: Network::Preprod,
            script: Hash28::from([0u8; 28]),
            asset: Asset::Lovelace,
            provider,
            close_period: Duration::from_secs(900),
            confirmation_depth: 3,
            min_iou_amount: 0,
            catalog: Catalog {
                resources: BTreeMap::from([(
                    "/{*rest}".to_string(),
                    ResourceInfo {
                        cost: Cost::Flat(0),
                        description: String::new(),
                        mime_type: String::new(),
                        max_timeout_seconds: 0,
                        service_name: None,
                        tags: None,
                        icon_url: None,
                    },
                )]),
            },
            reference_script: None,
        }
    }

    #[test]
    fn by_provider_returns_every_service_sharing_that_key() {
        let shared = Hash28::from([9u8; 28]);
        let mut book = Providers::default();
        book.insert(
            "metered-api".to_string(),
            ProviderEntry::manual("https://metered.example".to_string(), terms(shared)),
        )
        .unwrap();
        book.insert(
            "bulk-api".to_string(),
            ProviderEntry::manual("https://bulk.example".to_string(), terms(shared)),
        )
        .unwrap();
        book.insert(
            "unrelated".to_string(),
            ProviderEntry::manual(
                "https://unrelated.example".to_string(),
                terms(Hash28::from([1u8; 28])),
            ),
        )
        .unwrap();

        let mut labels: Vec<_> = book
            .by_provider(&shared)
            .into_iter()
            .map(|(label, _)| label.clone())
            .collect();
        labels.sort();
        assert_eq!(
            labels,
            vec!["bulk-api".to_string(), "metered-api".to_string()]
        );
    }

    #[test]
    fn by_provider_skips_entries_with_no_terms() {
        let mut book = Providers::default();
        book.insert(
            "no-terms-yet".to_string(),
            ProviderEntry {
                base_url: "https://not-fetched.example".to_string(),
                terms: None,
                fetched_at: None,
            },
        )
        .unwrap();

        assert!(book.by_provider(&Hash28::from([9u8; 28])).is_empty());
    }

    #[test]
    fn essentials_keep_urls_and_hand_entered_terms_only() {
        let key = Hash28::from([9u8; 28]);
        let mut book = Providers::default();
        book.set(
            "manual".to_string(),
            ProviderEntry::manual("https://manual.example".to_string(), terms(key)),
        );
        book.set(
            "fetched".to_string(),
            ProviderEntry::fetched("https://fetched.example".to_string(), terms(key), 1),
        );

        let kept = book.essentials();
        assert!(kept.get("manual").unwrap().terms.is_some());
        let fetched = kept.get("fetched").unwrap();
        assert_eq!(fetched.base_url, "https://fetched.example");
        assert!(fetched.terms.is_none() && fetched.fetched_at.is_none());
    }
}
