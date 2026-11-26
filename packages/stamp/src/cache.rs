use minicbor::{Decode, Encode};
use subbit_l2_dto::{Catalog, MacTtl as Mac};

/// Server-observed state, everything a caller needs to persist/restore to
/// resume a session across a restart (e.g. the CLI, where `spend` and
/// `response` run as separate processes).
#[derive(Debug, Clone, Default, Encode, Decode)]
pub struct Cache {
    #[n(0)]
    spent: u64,
    #[n(1)]
    committed: Option<u64>,
    #[n(2)]
    mac: Option<Mac>,
    #[n(3)]
    catalog: Option<Catalog>,
    /// The cost already added to `spent` for a request that has not been answered yet.
    /// Kept here, not on the stamp, so a CLI that sends and receives in separate
    /// processes still hands it back if the reply is a failure.
    #[n(4)]
    charged: Option<u64>,
}

impl Cache {
    pub fn new() -> Self {
        Self::default()
    }

    pub fn spent(&self) -> u64 {
        self.spent
    }

    pub fn committed(&self) -> Option<u64> {
        self.committed
    }

    pub fn mac(&self) -> Option<&Mac> {
        self.mac.as_ref()
    }

    pub fn catalog(&self) -> Option<&Catalog> {
        self.catalog.as_ref()
    }

    pub fn charged(&self) -> Option<u64> {
        self.charged
    }

    pub fn set_charged(&mut self, cost: Option<u64>) {
        self.charged = cost;
    }

    pub fn take_charged(&mut self) -> Option<u64> {
        self.charged.take()
    }

    pub fn set_spent(&mut self, spent: u64) {
        self.spent = spent;
    }

    pub fn set_committed(&mut self, committed: u64) {
        self.committed = Some(committed);
    }

    pub fn set_mac(&mut self, mac: Mac) {
        self.mac = Some(mac);
    }

    pub fn clear_mac(&mut self) {
        self.mac = None;
    }

    pub fn set_catalog(&mut self, catalog: Catalog) {
        self.catalog = Some(catalog);
    }
}

#[cfg(test)]
mod tests {
    use subbit_core::{Instant, MacSig, Tag, VerifyingKey};
    use subbit_l2_dto::KeyTagTtl;

    use super::*;

    fn mac() -> Mac {
        Mac {
            body: KeyTagTtl {
                key: VerifyingKey::from([9u8; 32]),
                tag: Tag::from(b"t".to_vec()),
                expires_at: Instant::from_secs(60),
            },
            sig: MacSig::from([0u8; 20]),
        }
    }

    #[test]
    fn starts_with_nothing_committed_or_spent() {
        let cache = Cache::new();
        assert_eq!(cache.spent(), 0);
        assert_eq!(cache.committed(), None);
        assert!(cache.mac().is_none());
    }

    #[test]
    fn clear_mac_drops_a_cached_mac() {
        let mut cache = Cache::new();
        cache.set_mac(mac());
        assert!(cache.mac().is_some());
        cache.clear_mac();
        assert!(cache.mac().is_none());
    }

    fn catalog() -> Catalog {
        Catalog {
            resources: vec![(
                "/{*rest}".to_string(),
                subbit_l2_dto::ResourceInfo {
                    cost: subbit_l2_dto::Cost::ByRequest(10),
                    description: "Access to a metered resource".to_string(),
                    mime_type: "application/octet-stream".to_string(),
                    max_timeout_seconds: 60,
                    service_name: None,
                    tags: None,
                    icon_url: None,
                },
            )],
        }
    }

    #[test]
    fn set_catalog_caches_it() {
        let mut cache = Cache::new();
        assert!(cache.catalog().is_none());
        cache.set_catalog(catalog());
        assert!(cache.catalog().is_some());
    }

    /// A cache file written before `charged` existed still decodes.
    #[test]
    fn a_cache_written_without_charged_still_decodes() {
        #[derive(Encode)]
        struct Old {
            #[n(0)]
            spent: u64,
            #[n(1)]
            committed: Option<u64>,
            #[n(2)]
            mac: Option<Mac>,
            #[n(3)]
            catalog: Option<Catalog>,
        }
        let bytes = minicbor::to_vec(Old {
            spent: 7,
            committed: Some(9),
            mac: None,
            catalog: None,
        })
        .unwrap();
        let cache: Cache = minicbor::decode(&bytes).unwrap();
        assert_eq!(
            (cache.spent(), cache.committed(), cache.charged()),
            (7, Some(9), None)
        );
    }
}
