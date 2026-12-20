//! Operator commands that read the budget store.

use std::{
    io::{BufWriter, Write},
    path::Path,
    pin::pin,
};

use anyhow::{Context, Result};
use futures_util::TryStreamExt;
use serde_json::{Value, json};
use tokio_postgres::{Row, types::ToSql};

use crate::{config::CoreConfig, contract::rfc3339, store::Store};

/// Print the admin log, oldest call first, one JSON object per line.
pub async fn admin_log(config_path: &Path) -> Result<()> {
    let config = CoreConfig::load(config_path)?;
    let store = Store::new(&config.store.url, &config.deployment.month_time_zone)?;
    let connection = store.connection().await?;
    let rows = connection
        .query_raw(
            "SELECT time, caller, operation, target, request, status, code, before, after
             FROM sluice.admin_log ORDER BY id",
            std::iter::empty::<&(dyn ToSql + Sync)>(),
        )
        .await
        .context("reading the admin log")?;
    let mut rows = pin!(rows);
    let mut out = BufWriter::new(std::io::stdout().lock());
    while let Some(row) = rows.try_next().await? {
        writeln!(out, "{}", admin_row(&row)?)?;
    }
    out.flush()?;
    Ok(())
}

fn admin_row(row: &Row) -> Result<Value> {
    Ok(json!({
        "time": rfc3339(row.try_get("time")?),
        "caller": row.try_get::<_, String>("caller")?,
        "operation": row.try_get::<_, String>("operation")?,
        "target": row.try_get::<_, String>("target")?,
        "request": row.try_get::<_, Option<Value>>("request")?,
        "status": row.try_get::<_, i32>("status")?,
        "code": row.try_get::<_, Option<String>>("code")?,
        "before": row.try_get::<_, Option<Value>>("before")?,
        "after": row.try_get::<_, Option<Value>>("after")?,
    }))
}
