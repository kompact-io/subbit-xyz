use serde::{Deserialize, Serialize};
use subbit_stamp::local;

#[derive(Debug, Clone, Copy, Default, Serialize, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum Dialect {
    #[default]
    Vanilla,
    X402,
}

#[derive(Serialize, Deserialize)]
pub struct Config {
    pub base_url: String,
    /// Only read when `subbit` is present.
    pub dialect: Dialect,
    /// Absent: plain requests.
    pub subbit: Option<local::Config>,
}

impl Default for Config {
    fn default() -> Self {
        Self {
            base_url: "http://127.0.0.1:3246".into(),
            dialect: Dialect::default(),
            // Included (rather than omitted) so `init` shows the shape of
            // it. Delete the section, or set signing_key/tag, to go plain.
            subbit: Some(local::Config::default()),
        }
    }
}

impl Config {
    pub fn write_default(path: &std::path::Path) -> anyhow::Result<()> {
        let toml = toml::to_string_pretty(&Self::default())?;
        std::fs::write(path, toml)?;
        Ok(())
    }
}
