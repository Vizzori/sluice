//! Connections to the budget store, and the locks calls meet at.

use std::time::Duration;

use anyhow::{Context, Result};
use deadpool_postgres::{
    Manager, ManagerConfig, Object, Pool, RecyclingMethod, Runtime, Transaction,
};
use tokio_postgres::{IsolationLevel, NoTls};

use crate::kernel::ids::{AttemptId, TeamId};

/// How long one step towards a usable connection may take.
const CONNECT_WITHIN: Duration = Duration::from_secs(2);
const MAX_CONNECTIONS: usize = 16;

#[derive(Clone)]
pub struct Store {
    pool: Pool,
    /// The time zone in which a team's month turns.
    pub(super) time_zone: String,
}

/// What a lock is for.
pub enum Lock<'a> {
    Team(&'a TeamId),
    Attempt(&'a AttemptId),
}

impl Store {
    /// The store at `url`. Nothing connects yet.
    pub fn new(url: &str, time_zone: &str) -> Result<Self> {
        let mut config: tokio_postgres::Config = url.parse().context("[store] url")?;
        config.connect_timeout(CONNECT_WITHIN);
        if config.get_application_name().is_none() {
            config.application_name("sluice");
        }
        // Verified: a connection that died with the database is found out here, not by a call.
        let manager = Manager::from_config(
            config,
            NoTls,
            ManagerConfig {
                recycling_method: RecyclingMethod::Verified,
            },
        );
        let pool = Pool::builder(manager)
            .max_size(MAX_CONNECTIONS)
            .runtime(Runtime::Tokio1)
            .wait_timeout(Some(CONNECT_WITHIN))
            .create_timeout(Some(CONNECT_WITHIN))
            .recycle_timeout(Some(CONNECT_WITHIN))
            .build()?;
        Ok(Self {
            pool,
            time_zone: time_zone.to_string(),
        })
    }

    pub async fn connection(&self) -> Result<Object> {
        self.pool
            .get()
            .await
            .context("connecting to the budget store")
    }
}

/// Begin a transaction in which each statement sees all that was committed before it, whatever the
/// database's default is. With one snapshot for the whole transaction, a call that waited for a
/// lock would not see what the call before it did, and would give the same budget away again.
pub async fn begin(connection: &mut Object) -> Result<Transaction<'_>> {
    let transaction = connection
        .build_transaction()
        .isolation_level(IsolationLevel::ReadCommitted);
    Ok(transaction.start().await?)
}

/// Wait for the lock of a team or an attempt, whether or not it exists yet, and hold it to the
/// end of the transaction.
pub async fn lock(tx: &Transaction<'_>, what: Lock<'_>) -> Result<()> {
    let name = match what {
        Lock::Team(id) => format!("team/{}", id.as_str()),
        Lock::Attempt(id) => format!("attempt/{}", id.as_str()),
    };
    tx.execute(
        "SELECT pg_advisory_xact_lock(hashtextextended($1, 0))",
        &[&name],
    )
    .await?;
    Ok(())
}
