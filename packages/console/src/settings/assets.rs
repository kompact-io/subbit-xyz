//! Asset classes: how to *show* an asset -- its symbol and decimal
//! places -- for the assets this user knows about (e.g. a stable
//! token as `usd` with 2dp). Display only: on-chain amounts stay raw
//! integers everywhere; `crate::fmt::amount` is the one consumer.
//!
//! Lovelace has a built-in class (`₳`, 6dp) with no entry needed (one
//! can still be saved to override it); any other asset without a saved
//! class falls back to its name and 0dp.

use subbit_core::Asset;

use crate::Error;

#[derive(Debug, Clone, PartialEq, Eq, serde::Serialize, serde::Deserialize)]
pub struct AssetClass {
    pub asset: Asset,
    /// What follows the number: `₳`, `usd`, a ticker.
    pub symbol: String,
    /// Decimal places: the on-chain integer is `amount * 10^decimals`.
    pub decimals: u8,
}

/// Plenty for u64 amounts, and keeps `10^decimals` inside `u128`.
const MAX_DECIMALS: u8 = 18;
const MAX_SYMBOL: usize = 12;

#[derive(Debug, Clone, Default, serde::Serialize, serde::Deserialize)]
pub struct Assets {
    classes: Vec<AssetClass>,
}

impl Assets {
    /// Saves (or replaces, per asset) a class.
    pub fn set(&mut self, class: AssetClass) -> Result<(), Error> {
        let symbol = class.symbol.trim();
        if symbol.is_empty()
            || symbol.chars().count() > MAX_SYMBOL
            || symbol.contains(char::is_whitespace)
        {
            return Err(Error::Asset(format!(
                "symbol must be 1-{MAX_SYMBOL} characters, no spaces"
            )));
        }
        if class.decimals > MAX_DECIMALS {
            return Err(Error::Asset(format!(
                "decimals must be at most {MAX_DECIMALS}"
            )));
        }
        let class = AssetClass {
            symbol: symbol.to_string(),
            ..class
        };
        self.classes.retain(|c| c.asset != class.asset);
        self.classes.push(class);
        Ok(())
    }

    pub fn remove(&mut self, asset: &Asset) -> bool {
        let before = self.classes.len();
        self.classes.retain(|c| &c.asset != asset);
        self.classes.len() != before
    }

    /// Only what was saved, not the built-in fallbacks.
    pub fn saved(&self) -> &[AssetClass] {
        &self.classes
    }

    /// The class to render `asset` with: saved, else a fallback.
    pub fn class(&self, asset: &Asset) -> AssetClass {
        if let Some(c) = self.classes.iter().find(|c| &c.asset == asset) {
            return c.clone();
        }
        let (symbol, decimals) = match asset {
            Asset::Lovelace => ("₳".to_string(), 6),
            Asset::Native { name, .. } => (
                match std::str::from_utf8(name) {
                    Ok(s) if !s.is_empty() && s.chars().all(|c| c.is_ascii_graphic()) => {
                        s.to_string()
                    }
                    _ => hex::encode(name),
                },
                0,
            ),
        };
        AssetClass {
            asset: asset.clone(),
            symbol,
            decimals,
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use subbit_core::Hash28;

    fn usd() -> Asset {
        Asset::Native {
            hash: Hash28::from([1u8; 28]),
            name: b"USDM".to_vec(),
        }
    }

    #[test]
    fn fallbacks_then_saved_overrides_and_validation() {
        let mut a = Assets::default();
        assert_eq!(a.class(&Asset::Lovelace).symbol, "₳");
        assert_eq!(a.class(&Asset::Lovelace).decimals, 6);
        assert_eq!(
            (a.class(&usd()).symbol.as_str(), a.class(&usd()).decimals),
            ("USDM", 0)
        );

        a.set(AssetClass {
            asset: usd(),
            symbol: " usd ".into(),
            decimals: 2,
        })
        .unwrap();
        a.set(AssetClass {
            asset: usd(),
            symbol: "usd".into(),
            decimals: 6,
        })
        .unwrap();
        assert_eq!(a.saved().len(), 1, "same asset replaces");
        assert_eq!(
            (a.class(&usd()).symbol.as_str(), a.class(&usd()).decimals),
            ("usd", 6)
        );

        for bad in ["", "two words", "waytoolongsymbolhere"] {
            assert!(
                a.set(AssetClass {
                    asset: usd(),
                    symbol: bad.into(),
                    decimals: 0
                })
                .is_err()
            );
        }
        assert!(
            a.set(AssetClass {
                asset: usd(),
                symbol: "x".into(),
                decimals: 19
            })
            .is_err()
        );
        assert!(a.remove(&usd()) && !a.remove(&usd()));
    }
}
