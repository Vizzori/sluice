//! The store's schema, brought up to this version of sluice when the core starts.

use anyhow::{Context, Result, ensure};

use super::connection::{Store, begin};

const MIGRATIONS: [(i32, &str); 1] = [(
    1,
    include_str!("../../migrations/0001_teams_and_attempts.sql"),
)];

impl Store {
    /// Bring the store's schema up to this version of sluice, and check what the core needs of
    /// the database before it serves anything.
    pub async fn prepare(&self) -> Result<()> {
        let mut connection = self.connection().await?;
        let tx = begin(&mut connection).await?;
        tx.execute(
            "SELECT pg_advisory_xact_lock(hashtextextended('sluice/migrations', 0))",
            &[],
        )
        .await?;
        let row = tx
            .query_one("SELECT to_regnamespace('sluice') IS NULL", &[])
            .await?;
        if row.get(0) {
            tx.batch_execute("CREATE SCHEMA sluice")
                .await
                .context("creating the schema sluice")?;
        }
        tx.batch_execute(
            "CREATE TABLE IF NOT EXISTS sluice.migrations (
                 version    integer     PRIMARY KEY,
                 applied_at timestamptz NOT NULL DEFAULT now()
             )",
        )
        .await?;
        let row = tx
            .query_one(
                "SELECT coalesce(max(version), 0) FROM sluice.migrations",
                &[],
            )
            .await?;
        let applied: i32 = row.get(0);
        let known = MIGRATIONS.map(|(version, _)| version);
        ensure!(
            applied == 0 || known.contains(&applied),
            "the budget store is at schema version {applied}, which this sluice does not know"
        );
        for (version, sql) in MIGRATIONS {
            if version > applied {
                tx.batch_execute(sql)
                    .await
                    .with_context(|| format!("migrating the budget store to version {version}"))?;
                tx.execute(
                    "INSERT INTO sluice.migrations (version) VALUES ($1)",
                    &[&version],
                )
                .await?;
            }
        }
        tx.query_one("SELECT now() AT TIME ZONE $1", &[&self.time_zone])
            .await
            .with_context(|| format!("[deployment] month_time_zone = {:?}", self.time_zone))?;
        tx.commit().await?;
        Ok(())
    }
}
