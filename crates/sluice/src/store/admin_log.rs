//! The admin log: one row for every admin call, which nothing can change afterwards.

use anyhow::{Context, Result};
use deadpool_postgres::{Object, Transaction};
use futures_util::{Stream, TryStreamExt, future};
use serde_json::{Value, json};
use tokio_postgres::{Row, types::ToSql};

use crate::kernel::timestamp::rfc3339;

/// One admin call, as the admin log keeps it.
pub struct AdminEntry<'a> {
    pub caller: &'a str,
    pub operation: &'a str,
    pub target: &'a str,
    pub request: Option<&'a Value>,
    pub status: u16,
    pub code: Option<&'a str>,
    pub before: Option<&'a Value>,
    pub after: Option<&'a Value>,
}

pub async fn log_admin_call(tx: &Transaction<'_>, entry: &AdminEntry<'_>) -> Result<()> {
    tx.execute(
        "INSERT INTO sluice.admin_log
             (caller, operation, target, request, status, code, before, after)
         VALUES ($1, $2, $3, $4, $5, $6, $7, $8)",
        &[
            &entry.caller,
            &entry.operation,
            &entry.target,
            &entry.request,
            &i32::from(entry.status),
            &entry.code,
            &entry.before,
            &entry.after,
        ],
    )
    .await?;
    Ok(())
}

/// Every call on record, the oldest first, each as one JSON object.
pub async fn admin_calls(connection: &Object) -> Result<impl Stream<Item = Result<Value>>> {
    let rows = connection
        .query_raw(
            "SELECT time, caller, operation, target, request, status, code, before, after
             FROM sluice.admin_log ORDER BY id",
            std::iter::empty::<&(dyn ToSql + Sync)>(),
        )
        .await
        .context("reading the admin log")?;
    Ok(rows
        .map_err(anyhow::Error::from)
        .and_then(|row| future::ready(admin_call(&row))))
}

fn admin_call(row: &Row) -> Result<Value> {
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
