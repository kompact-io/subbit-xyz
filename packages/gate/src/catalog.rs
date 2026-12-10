//! Provider side of `subbit-cost`: `actual_cost` settles a quote against
//! what was served.

use http::HeaderMap;
use subbit_gate_dto::{COST_HEADER, REQUEST_LENGTH_HEADER};
use subbit_l2_dto::Cost;

pub use subbit_cost::{Catalog, CatalogError as Error, dto::Catalog as CatalogDto};
pub use subbit_l2_dto::ResourceInfo;

/// `Bytes` from `REQUEST_LENGTH_HEADER` and `Content-Length`, each read only
/// if its direction is priced; `Custom` from `COST_HEADER` as-is. `None` (a
/// priced length or the cost missing, `Flat`, or no catalog entry) means
/// nothing served: `Ctx::refund_amount` refunds the full quote.
pub fn actual_cost(catalog: &Catalog, path: &str, headers: &HeaderMap) -> Option<u64> {
    match &catalog.resolve(path)?.cost {
        Cost::Bytes(rule) => {
            let length = |priced: bool, name: &str| {
                if priced {
                    parse_u64_header(headers, name)
                } else {
                    Some(0)
                }
            };
            let ingress = length(rule.ingress.is_some(), REQUEST_LENGTH_HEADER)?;
            let egress = length(rule.egress.is_some(), http::header::CONTENT_LENGTH.as_str())?;
            Some(rule.cost(ingress, egress))
        }
        Cost::Custom(_) => parse_u64_header(headers, COST_HEADER),
        Cost::Flat(_) => None,
    }
}

fn parse_u64_header(headers: &HeaderMap, name: &str) -> Option<u64> {
    headers.get(name)?.to_str().ok()?.parse().ok()
}

#[cfg(test)]
mod tests {
    use super::*;
    use subbit_l2_dto::{Bytes, PerKib};

    const PER_KIB: PerKib = PerKib {
        per_kib: 2,
        max_bytes: 10_240,
    };

    fn resource_info(cost: Cost) -> ResourceInfo {
        ResourceInfo {
            cost,
            description: "Access to a metered resource".to_string(),
            mime_type: "application/octet-stream".to_string(),
            max_timeout_seconds: 60,
            service_name: None,
            tags: None,
            icon_url: None,
        }
    }

    fn catalog(info: ResourceInfo) -> Catalog {
        Catalog::new(CatalogDto {
            resources: std::collections::BTreeMap::from([("/{*rest}".to_string(), info)]),
        })
        .unwrap()
    }

    fn bytes_catalog(ingress: Option<PerKib>, egress: Option<PerKib>) -> Catalog {
        catalog(resource_info(Cost::Bytes(Bytes {
            base: 5,
            ingress,
            egress,
        })))
    }

    fn egress_catalog() -> Catalog {
        bytes_catalog(None, Some(PER_KIB))
    }

    fn lengths(request: Option<u64>, response: Option<u64>) -> HeaderMap {
        let mut headers = HeaderMap::new();
        let mut put = |name: &str, bytes: Option<u64>| {
            if let Some(bytes) = bytes {
                headers.insert(
                    http::HeaderName::from_bytes(name.as_bytes()).unwrap(),
                    http::HeaderValue::from_str(&bytes.to_string()).unwrap(),
                );
            }
        };
        put(REQUEST_LENGTH_HEADER, request);
        put(http::header::CONTENT_LENGTH.as_str(), response);
        headers
    }

    fn content_length(bytes: u64) -> HeaderMap {
        lengths(None, Some(bytes))
    }

    #[test]
    fn egress_actual_cost_uses_the_real_length_ceil_rounded() {
        let catalog = egress_catalog();
        // base 5 + per_kib 2 * ceil(1 / 1024) = 5 + 2*1 = 7
        assert_eq!(
            actual_cost(&catalog, "/resource", &content_length(1)),
            Some(7)
        );
        // exactly on a kib boundary: ceil(2048/1024) = 2
        assert_eq!(
            actual_cost(&catalog, "/resource", &content_length(2048)),
            Some(5 + 2 * 2)
        );
        assert_eq!(
            actual_cost(&catalog, "/resource", &content_length(0)),
            Some(5)
        );
    }

    #[test]
    fn egress_actual_cost_clamps_to_max_bytes() {
        let catalog = egress_catalog();
        assert_eq!(
            actual_cost(&catalog, "/resource", &content_length(1_000_000)),
            catalog.cost("/resource")
        );
    }

    #[test]
    fn egress_actual_cost_is_none_without_a_content_length_header() {
        let catalog = egress_catalog();
        assert_eq!(actual_cost(&catalog, "/resource", &HeaderMap::new()), None);
    }

    #[test]
    fn ingress_actual_cost_reads_the_request_length_only() {
        let catalog = bytes_catalog(Some(PER_KIB), None);
        assert_eq!(
            actual_cost(&catalog, "/resource", &lengths(Some(2048), Some(9_999))),
            Some(5 + 2 * 2)
        );
        assert_eq!(
            actual_cost(&catalog, "/resource", &content_length(9_999)),
            None
        );
    }

    #[test]
    fn bytes_actual_cost_prices_both_lengths_capped() {
        let catalog = bytes_catalog(Some(PER_KIB), Some(PER_KIB));
        assert_eq!(
            actual_cost(&catalog, "/resource", &lengths(Some(1), Some(2048))),
            Some(5 + 2 + 2 * 2)
        );
        assert_eq!(
            actual_cost(
                &catalog,
                "/resource",
                &lengths(Some(1_000_000), Some(1_000_000))
            ),
            catalog.cost("/resource")
        );
        assert_eq!(
            actual_cost(&catalog, "/resource", &lengths(Some(1), None)),
            None
        );
    }

    #[test]
    fn custom_actual_cost_reads_the_cost_header() {
        let catalog = catalog(resource_info(Cost::Custom(42)));
        let mut headers = HeaderMap::new();
        headers.insert(COST_HEADER, http::HeaderValue::from_static("7"));
        assert_eq!(actual_cost(&catalog, "/resource", &headers), Some(7));
        assert_eq!(actual_cost(&catalog, "/resource", &HeaderMap::new()), None);
    }
}
