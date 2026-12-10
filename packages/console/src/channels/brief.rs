//! Resolves a `Constants`' iou_key/consumer/provider to known labels for the
//! Channels tab's per-Constants widget, plus whether matched providers' Terms
//! agree (via `reconcile`). Owned (no borrows): it crosses the wasm boundary.

use std::collections::{BTreeMap, BTreeSet};

use subbit_core::{Hash28, VerifyingKey};
use subbit_l1_dto::Constants;

use crate::channels::reconcile::{self, Divergence};
use crate::{Consumers, IouKeys, Keyring, Providers};

#[derive(Debug, Clone, serde::Serialize)]
pub struct Brief {
    pub consumer_label: Option<String>,
    pub iou_key_label: Option<String>,
    /// Same decision as `channels::status::is_mine`.
    pub mine: bool,
    /// Whether we can sign as `consumer` now: a `Keyring` `is_consumer` entry
    /// holds the vkh, or `active_signer` (the frontend's connected backend) is
    /// it. This, not `mine`, gates consumer actions: `mine` also counts a vkh
    /// that is only labelled.
    pub can_sign: bool,
    /// The provider is the vkh of a keyring entry flagged `is_provider`: we
    /// hold a key to act as it (`Keyring::signing_key_for_provider`).
    pub provider_mine: bool,
    /// Many-match, as `Providers::by_provider`.
    pub provider_matches: Vec<ProviderMatch>,
}

#[derive(Debug, Clone, serde::Serialize)]
pub struct ProviderMatch {
    pub label: String,
    pub base_url: String,
    /// A label can exist with no Terms cached yet.
    pub has_terms: bool,
    pub divergences: Vec<Divergence>,
}

impl Brief {
    pub fn known(&self) -> bool {
        self.mine
            || self.consumer_label.is_some()
            || self.iou_key_label.is_some()
            || !self.provider_matches.is_empty()
    }
}

/// One `Brief`, for a single lookup (tests); many go through `Known`.
#[cfg(test)]
pub(crate) fn brief(
    constants: &Constants,
    consumers: &Consumers,
    iou_keys: &IouKeys,
    keyring: &Keyring,
    providers: &Providers,
    active_signer: Option<Hash28>,
) -> Brief {
    Known::new(consumers, iou_keys, keyring).brief(constants, providers, active_signer)
}

/// Indexed once for many `brief`s (one per channel, thousands). Same answers
/// as the per-call lookups: first label in `effective` order wins.
pub(crate) struct Known {
    consumer_labels: BTreeMap<Hash28, String>,
    iou_labels: BTreeMap<VerifyingKey, String>,
    signers: BTreeSet<Hash28>,
    provider_signers: BTreeSet<Hash28>,
}

impl Known {
    pub(crate) fn new(consumers: &Consumers, iou_keys: &IouKeys, keyring: &Keyring) -> Self {
        let mut consumer_labels = BTreeMap::new();
        for (label, vkh) in consumers.effective(keyring) {
            consumer_labels.entry(vkh).or_insert_with(|| label.clone());
        }
        let mut iou_labels = BTreeMap::new();
        for (label, key) in iou_keys.effective(keyring) {
            iou_labels.entry(key).or_insert_with(|| label.clone());
        }
        Self {
            consumer_labels,
            iou_labels,
            signers: keyring.consumer_signers().collect(),
            provider_signers: keyring.provider_signers().collect(),
        }
    }

    pub(crate) fn brief(
        &self,
        constants: &Constants,
        providers: &Providers,
        active_signer: Option<Hash28>,
    ) -> Brief {
        let consumer_label = self.consumer_labels.get(constants.consumer()).cloned();
        let iou_key_label = self.iou_labels.get(constants.iou_key()).cloned();
        let mine = consumer_label.is_some() || iou_key_label.is_some();
        let can_sign = self.signers.contains(constants.consumer())
            || active_signer == Some(*constants.consumer());
        let provider_matches =
            reconcile::reconcile(constants, providers.by_provider(constants.provider()))
                .into_iter()
                .map(|m| ProviderMatch {
                    label: m.label.to_string(),
                    base_url: m.entry.base_url.clone(),
                    has_terms: m.entry.terms.is_some(),
                    divergences: m.divergences,
                })
                .collect();
        Brief {
            consumer_label,
            iou_key_label,
            mine,
            can_sign,
            provider_mine: self.provider_signers.contains(constants.provider()),
            provider_matches,
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::ProviderEntry;
    use subbit_core::{Duration, Hash28, Tag, VerifyingKey};
    use subbit_l1_dto::Asset;
    use subbit_l2_dto::{Catalog, Cost, Network, ResourceInfo, Terms};

    fn constants(iou_key: VerifyingKey, consumer: Hash28, provider: Hash28) -> Constants {
        Constants::new(
            Tag::from(b"t".to_vec()),
            Asset::Lovelace,
            iou_key,
            consumer,
            provider,
            Duration::from_secs(900),
        )
    }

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
    fn unknown_keys_and_provider_leave_everything_unlabeled() {
        let c = constants(
            VerifyingKey::from([1u8; 32]),
            Hash28::from([2u8; 28]),
            Hash28::from([3u8; 28]),
        );
        let b = brief(
            &c,
            &Consumers::default(),
            &IouKeys::default(),
            &Keyring::default(),
            &Providers::default(),
            None,
        );
        assert_eq!(b.consumer_label, None);
        assert_eq!(b.iou_key_label, None);
        assert!(!b.mine);
        assert!(!b.can_sign);
        assert!(b.provider_matches.is_empty());
    }

    #[test]
    fn matched_consumer_and_iou_key_are_labelled() {
        let iou_key = VerifyingKey::from([1u8; 32]);
        let consumer_vkh = Hash28::from([2u8; 28]);
        let c = constants(iou_key, consumer_vkh, Hash28::from([3u8; 28]));

        let keyring = Keyring::default();
        let mut consumers = Consumers::default();
        consumers
            .insert("alice".to_string(), consumer_vkh, &keyring)
            .unwrap();
        let mut iou_keys = IouKeys::default();
        iou_keys
            .insert("alice-iou".to_string(), iou_key, &keyring)
            .unwrap();

        let b = brief(
            &c,
            &consumers,
            &iou_keys,
            &keyring,
            &Providers::default(),
            None,
        );
        assert_eq!(b.consumer_label, Some("alice".to_string()));
        assert_eq!(b.iou_key_label, Some("alice-iou".to_string()));
        assert!(b.mine);
        // Independent entry, no key, no active signer: `mine` but not `can_sign`.
        assert!(!b.can_sign);
    }

    #[test]
    fn keyring_held_consumer_key_signs_with_no_active_signer_needed() {
        let consumers = Consumers::default();
        let iou_keys = IouKeys::default();
        let mut keyring = Keyring::default();
        // Flagged keys don't pick their own vkh.
        let consumer_vkh = keyring
            .generate("k".to_string(), true, false, false, &consumers, &iou_keys)
            .unwrap()
            .consumer_hash();
        let c = constants(
            VerifyingKey::from([1u8; 32]),
            consumer_vkh,
            Hash28::from([3u8; 28]),
        );

        let b = brief(
            &c,
            &consumers,
            &iou_keys,
            &keyring,
            &Providers::default(),
            None,
        );
        assert!(b.can_sign);
    }

    #[test]
    fn active_signer_matching_consumer_signs_even_with_no_label_at_all() {
        let consumer_vkh = Hash28::from([2u8; 28]);
        let c = constants(
            VerifyingKey::from([1u8; 32]),
            consumer_vkh,
            Hash28::from([3u8; 28]),
        );

        let b = brief(
            &c,
            &Consumers::default(),
            &IouKeys::default(),
            &Keyring::default(),
            &Providers::default(),
            Some(consumer_vkh),
        );
        assert_eq!(b.consumer_label, None, "no label at all -- not even `mine`");
        assert!(!b.mine);
        assert!(
            b.can_sign,
            "the active signer's own vkh still makes it signable"
        );
    }

    #[test]
    fn active_signer_for_a_different_vkh_does_not_sign() {
        let c = constants(
            VerifyingKey::from([1u8; 32]),
            Hash28::from([2u8; 28]),
            Hash28::from([3u8; 28]),
        );

        let b = brief(
            &c,
            &Consumers::default(),
            &IouKeys::default(),
            &Keyring::default(),
            &Providers::default(),
            Some(Hash28::from([9u8; 28])),
        );
        assert!(!b.can_sign);
    }

    #[test]
    fn matched_provider_reports_label_and_terms_agreement() {
        let provider = Hash28::from([9u8; 28]);
        let c = constants(
            VerifyingKey::from([1u8; 32]),
            Hash28::from([2u8; 28]),
            provider,
        );

        let mut providers = Providers::default();
        providers
            .insert(
                "acme".to_string(),
                ProviderEntry::manual("https://acme.example".to_string(), terms(provider)),
            )
            .unwrap();

        let b = brief(
            &c,
            &Consumers::default(),
            &IouKeys::default(),
            &Keyring::default(),
            &providers,
            None,
        );
        assert_eq!(b.provider_matches.len(), 1);
        assert_eq!(b.provider_matches[0].label, "acme");
        assert!(b.provider_matches[0].has_terms);
        assert!(b.provider_matches[0].divergences.is_empty());
    }
}
