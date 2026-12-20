//! The suite's reading of sluice's pinned price table (`prices/prices.toml`), from which it
//! works out what each request must cost.

use std::collections::BTreeMap;

use anyhow::{Context, Result};
use rust_decimal::Decimal;
use serde::Deserialize;

use crate::deployment::workspace_root;

#[derive(Debug, Deserialize)]
pub struct PriceTable {
    pub currency: String,
    pub models: BTreeMap<String, ModelPrice>,
}

#[derive(Debug, Deserialize, Clone)]
pub struct ModelPrice {
    pub format: String,
    pub input: Decimal,
    pub output: Decimal,
    #[serde(default)]
    pub cache_write_5m: Option<Decimal>,
    #[serde(default)]
    pub cache_write_1h: Option<Decimal>,
    pub cache_read: Decimal,
}

/// Usage in one meaning: `input` excludes cached and cache-written tokens.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub struct Usage {
    pub input: u64,
    pub output: u64,
    pub cache_read: u64,
    pub cache_write_5m: u64,
}

const MILLION: Decimal = Decimal::from_parts(1_000_000, 0, 0, false, 0);

impl PriceTable {
    pub fn load() -> Result<Self> {
        let path = workspace_root().join("prices/prices.toml");
        let text = std::fs::read_to_string(&path).with_context(|| path.display().to_string())?;
        Ok(toml::from_str(&text)?)
    }

    pub fn model(&self, model: &str) -> Result<&ModelPrice> {
        self.models
            .get(model)
            .with_context(|| format!("no price for {model}"))
    }

    /// The cost of `usage` at `model`'s prices.
    pub fn cost(&self, model: &str, usage: Usage) -> Result<Decimal> {
        let m = self.model(model)?;
        let w5 = m.cache_write_5m.unwrap_or(m.input);
        Ok((Decimal::from(usage.input) * m.input
            + Decimal::from(usage.output) * m.output
            + Decimal::from(usage.cache_read) * m.cache_read
            + Decimal::from(usage.cache_write_5m) * w5)
            / MILLION)
    }

    /// The lowest a reservation of `input` estimated tokens and an output limit of
    /// `max_output` can be: every input token at the plain input price.
    pub fn reservation_floor(&self, model: &str, input: u64, max_output: u64) -> Result<Decimal> {
        self.cost(
            model,
            Usage {
                input,
                output: max_output,
                ..Usage::default()
            },
        )
    }

    /// The highest a reservation can be for the same request: every input token at the
    /// highest input-side price the table knows for the model (SLUICE-ARCH-RESERVE-FIRST:
    /// "at the highest price that can apply").
    pub fn reservation_ceiling(&self, model: &str, input: u64, max_output: u64) -> Result<Decimal> {
        let m = self.model(model)?;
        let highest_input = [
            Some(m.input),
            m.cache_write_5m,
            m.cache_write_1h,
            Some(m.cache_read),
        ]
        .into_iter()
        .flatten()
        .max()
        .unwrap_or(m.input);
        Ok((Decimal::from(input) * highest_input + Decimal::from(max_output) * m.output) / MILLION)
    }
}
