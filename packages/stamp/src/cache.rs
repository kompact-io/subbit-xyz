use std::collections::BTreeMap;

use minicbor::{Decode, Encode};
use subbit_l2_dto::{Catalog, MacTtl as Mac};

/// What the cache remembers about one request that has been sent and not yet settled.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Encode, Decode)]
pub struct InFlight {
    /// The cost already added to `spent` for it.
    #[n(0)]
    pub cost: u64,
    /// Whether the request carries an IOU. At most one in-flight request ever does, so
    /// IOUs reach the server in the order they were minted.
    #[n(1)]
    pub carries_iou: bool,
}

/// Server-observed state, everything a caller needs to persist/restore to
/// resume a session across a restart (e.g. the CLI, where `spend` and
/// `response` run as separate processes).
///
/// Field `n(4)` once held `charged: Option<u64>`, the cost of the one request in flight.
/// It is no longer written; an old cache that has it decodes as one ticket in `in_flight`.
#[derive(Debug, Clone, Default, Encode)]
pub struct Cache {
    #[n(0)]
    spent: u64,
    #[n(1)]
    committed: Option<u64>,
    #[n(2)]
    mac: Option<Mac>,
    #[n(3)]
    catalog: Option<Catalog>,
    /// Requests sent and not yet settled, by ticket. Their cost is already in `spent`.
    /// Kept here, not on the stamp, so a CLI that sends and receives in separate
    /// processes still hands a cost back if the reply is a failure.
    #[n(5)]
    in_flight: BTreeMap<u64, InFlight>,
    /// The next ticket to hand out. Monotonic, never reused.
    #[n(6)]
    next_ticket: u64,
    /// Some request ended with no protocol reply: `spent` may be off until a reply
    /// carrying the server's status resyncs it.
    #[n(7)]
    needs_resync: bool,
}

/// The on-disk shape, a superset of every field ever written.
#[derive(Decode)]
struct Raw {
    #[n(0)]
    spent: u64,
    #[n(1)]
    committed: Option<u64>,
    #[n(2)]
    mac: Option<Mac>,
    #[n(3)]
    catalog: Option<Catalog>,
    #[n(4)]
    charged: Option<u64>,
    #[n(5)]
    in_flight: Option<BTreeMap<u64, InFlight>>,
    #[n(6)]
    next_ticket: Option<u64>,
    #[n(7)]
    needs_resync: Option<bool>,
}

impl<'b, C> Decode<'b, C> for Cache {
    fn decode(d: &mut minicbor::Decoder<'b>, ctx: &mut C) -> Result<Self, minicbor::decode::Error> {
        let raw = Raw::decode(d, ctx)?;
        let mut in_flight = raw.in_flight.unwrap_or_default();
        let mut next_ticket = raw.next_ticket.unwrap_or(0);
        if let Some(cost) = raw.charged {
            // The old single slot becomes one ticket. Whether it carried an IOU was never
            // recorded; it makes no difference, since settling the ticket releases the
            // IOU gate either way.
            let ticket = next_ticket;
            next_ticket += 1;
            in_flight.insert(
                ticket,
                InFlight {
                    cost,
                    carries_iou: false,
                },
            );
        }
        Ok(Self {
            spent: raw.spent,
            committed: raw.committed,
            mac: raw.mac,
            catalog: raw.catalog,
            in_flight,
            next_ticket,
            needs_resync: raw.needs_resync.unwrap_or(false),
        })
    }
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

    /// Requests sent and not yet settled, by ticket.
    pub fn in_flight(&self) -> &BTreeMap<u64, InFlight> {
        &self.in_flight
    }

    /// The next ticket that will be handed out.
    pub fn next_ticket(&self) -> u64 {
        self.next_ticket
    }

    /// Some request ended with no protocol reply, and no reply carrying the server's
    /// status has resynced `spent` since.
    pub fn needs_resync(&self) -> bool {
        self.needs_resync
    }

    pub(crate) fn set_needs_resync(&mut self, v: bool) {
        self.needs_resync = v;
    }

    /// Records a new in-flight request, returning its ticket.
    pub(crate) fn open_ticket(&mut self, cost: u64, carries_iou: bool) -> u64 {
        let ticket = self.next_ticket;
        self.next_ticket += 1;
        self.in_flight
            .insert(ticket, InFlight { cost, carries_iou });
        ticket
    }

    pub(crate) fn close_ticket(&mut self, ticket: u64) -> Option<InFlight> {
        self.in_flight.remove(&ticket)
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
            (cache.spent(), cache.committed(), cache.in_flight().len()),
            (7, Some(9), 0)
        );
    }

    /// A cache written when `charged` was a single slot (`n(4)`) decodes it as one ticket.
    #[test]
    fn an_old_charged_slot_decodes_as_one_ticket() {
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
            #[n(4)]
            charged: Option<u64>,
        }
        let bytes = minicbor::to_vec(Old {
            spent: 7,
            committed: Some(9),
            mac: None,
            catalog: None,
            charged: Some(5),
        })
        .unwrap();
        let cache: Cache = minicbor::decode(&bytes).unwrap();
        assert_eq!(cache.spent(), 7);
        assert_eq!(cache.in_flight().len(), 1);
        let (ticket, f) = cache.in_flight().iter().next().unwrap();
        assert_eq!(f.cost, 5);
        assert_eq!(cache.next_ticket(), ticket + 1);
        assert!(!cache.needs_resync());

        // And it round-trips in the new shape.
        let again: Cache = minicbor::decode(&minicbor::to_vec(&cache).unwrap()).unwrap();
        assert_eq!(again.in_flight(), cache.in_flight());
        assert_eq!(again.next_ticket(), cache.next_ticket());
    }

    #[test]
    fn tickets_and_flags_round_trip() {
        let mut cache = Cache::new();
        let a = cache.open_ticket(3, false);
        let b = cache.open_ticket(4, true);
        cache.close_ticket(a);
        cache.set_needs_resync(true);
        let again: Cache = minicbor::decode(&minicbor::to_vec(&cache).unwrap()).unwrap();
        assert_eq!(again.in_flight().len(), 1);
        assert_eq!(again.in_flight()[&b].cost, 4);
        assert!(again.in_flight()[&b].carries_iou);
        assert_eq!(again.next_ticket(), 2);
        assert!(again.needs_resync());
    }
}
