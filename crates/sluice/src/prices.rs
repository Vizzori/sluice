//! sluice's pinned price table, `prices/prices.toml`, built into the core.

use std::collections::BTreeMap;

use anyhow::{Context, Result};
use serde::Deserialize;

use crate::config::Format;

#[derive(Debug, Deserialize)]
pub struct PriceTable {
    /// The one currency sluice reckons in.
    pub currency: String,
    models: BTreeMap<String, Model>,
}

#[derive(Debug, Deserialize)]
pub struct Model {
    pub format: Format,
    /// Served only while the mock provider is enabled.
    #[serde(default)]
    mock_only: bool,
}

impl PriceTable {
    pub fn built_in() -> Result<Self> {
        toml::from_str(include_str!("../../../prices/prices.toml"))
            .context("in the built-in price table")
    }

    /// The model, if it has a price and this deployment may serve it.
    pub fn model(&self, name: &str, mock_enabled: bool) -> Option<&Model> {
        self.models
            .get(name)
            .filter(|m| mock_enabled || !m.mock_only)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn the_mock_models_are_served_only_with_the_mock() {
        let prices = PriceTable::built_in().expect("the built-in table");
        let model = prices.model("mock-claude-a", true).expect("a mock model");
        assert_eq!(model.format, Format::Anthropic);
        assert!(prices.model("mock-claude-a", false).is_none());
        assert!(prices.model("no-such-model", true).is_none());
    }
}
