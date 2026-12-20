//! Operator commands that read the budget store.

use std::{
    io::{BufWriter, Write},
    path::Path,
    pin::pin,
};

use anyhow::Result;
use futures_util::TryStreamExt;

use crate::{
    config::CoreConfig,
    store::{admin_log::admin_calls, connection::Store},
};

/// Print the admin log, oldest call first, one JSON object per line.
#[expect(
    clippy::disallowed_methods,
    reason = "an operator command's answer is what it prints"
)]
pub async fn admin_log(config_path: &Path) -> Result<()> {
    let config = CoreConfig::load(config_path)?;
    let store = Store::new(&config.store.url, &config.deployment.month_time_zone)?;
    let connection = store.connection().await?;
    let mut calls = pin!(admin_calls(&connection).await?);
    let mut out = BufWriter::new(std::io::stdout().lock());
    while let Some(call) = calls.try_next().await? {
        writeln!(out, "{call}")?;
    }
    out.flush()?;
    Ok(())
}
