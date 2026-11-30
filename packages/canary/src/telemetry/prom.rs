//! A Prometheus text body as a flat map, the shape the JSONL's `metrics` has always had.

use super::derive::Prom;

/// `name{labels}` to value; a value that is not a number is kept as its text.
pub async fn scrape(client: &reqwest::Client, url: &str) -> anyhow::Result<Prom> {
    let body = client
        .get(url)
        .send()
        .await?
        .error_for_status()?
        .text()
        .await?;
    Ok(parse(&body))
}

fn parse(body: &str) -> Prom {
    let mut metrics = Prom::new();
    for line in body.lines().map(str::trim) {
        if line.is_empty() || line.starts_with('#') {
            continue;
        }
        // `name{labels} value` -- the value is after the last space.
        let Some((name, value)) = line.rsplit_once(' ') else {
            continue;
        };
        let value = value.parse::<f64>().map_or_else(
            |_| serde_json::Value::String(value.into()),
            |v| serde_json::json!(v),
        );
        metrics.insert(name.to_string(), value);
    }
    metrics
}

#[cfg(test)]
mod tests {
    #[test]
    fn parses_names_with_labels_and_skips_comments() {
        let m = super::parse(
            "# HELP x y\n# TYPE x counter\nx 3\nreq{verb=\"spend\",reason=\"a b\"} 4.5\n",
        );
        assert_eq!(m["x"], serde_json::json!(3.0));
        assert_eq!(
            m["req{verb=\"spend\",reason=\"a b\"}"],
            serde_json::json!(4.5)
        );
    }
}
