//! Teams, and what they have spent this month.

use anyhow::{Context, Result};
use deadpool_postgres::Transaction;
use rust_decimal::Decimal;
use tokio_postgres::Row;

use super::connection::Store;
use crate::kernel::ids::TeamId;

#[derive(Clone, Debug, PartialEq)]
pub struct Team {
    pub id: TeamId,
    pub budget: Decimal,
    pub models: Vec<String>,
    pub limits: Limits,
    pub provider_key_ref: String,
}

#[derive(Clone, Debug, PartialEq)]
pub struct Limits {
    pub concurrency_per_key: i64,
    pub tokens_per_minute: i64,
    pub requests_per_minute: i64,
    pub max_tokens: i64,
    pub attempt_budget: Decimal,
}

/// A team, and what it has spent this month.
#[derive(Clone, Debug, PartialEq)]
pub struct TeamNow {
    pub team: Team,
    pub spent: Decimal,
}

impl Store {
    pub async fn team(&self, tx: &Transaction<'_>, id: &TeamId) -> Result<Option<TeamNow>> {
        let row = tx
            .query_opt(
                "SELECT t.*, coalesce(m.spent, 0) AS spent
                 FROM sluice.teams t
                 LEFT JOIN sluice.team_months m ON m.team_id = t.team_id
                     AND m.month = date_trunc('month', statement_timestamp() AT TIME ZONE $2)::date
                 WHERE t.team_id = $1",
                &[&id.as_str(), &self.time_zone],
            )
            .await?;
        row.as_ref().map(team_now).transpose()
    }

    /// Whether the team's monthly budget covers `amount` besides what the team has spent this
    /// month and what its attempts hold.
    pub async fn team_covers(
        &self,
        tx: &Transaction<'_>,
        id: &TeamId,
        amount: Decimal,
    ) -> Result<bool> {
        let row = tx
            .query_one(
                "SELECT t.budget >= $2
                     + coalesce((SELECT m.spent FROM sluice.team_months m
                           WHERE m.team_id = t.team_id AND m.month =
                               date_trunc('month', statement_timestamp() AT TIME ZONE $3)::date), 0)
                     + coalesce((SELECT sum(greatest(a.budget - a.spent, 0)) FROM sluice.attempts a
                           WHERE a.team_id = t.team_id AND a.revoked_at IS NULL
                               AND a.lapses_at > statement_timestamp()), 0)
                 FROM sluice.teams t WHERE t.team_id = $1",
                &[&id.as_str(), &amount, &self.time_zone],
            )
            .await?;
        Ok(row.try_get(0)?)
    }
}

pub async fn put_team(tx: &Transaction<'_>, team: &Team) -> Result<()> {
    tx.execute(
        "INSERT INTO sluice.teams (team_id, budget, models, concurrency_per_key,
             tokens_per_minute, requests_per_minute, max_tokens, attempt_budget, provider_key_ref)
         VALUES ($1, $2, $3, $4, $5, $6, $7, $8, $9)
         ON CONFLICT (team_id) DO UPDATE SET
             budget = excluded.budget,
             models = excluded.models,
             concurrency_per_key = excluded.concurrency_per_key,
             tokens_per_minute = excluded.tokens_per_minute,
             requests_per_minute = excluded.requests_per_minute,
             max_tokens = excluded.max_tokens,
             attempt_budget = excluded.attempt_budget,
             provider_key_ref = excluded.provider_key_ref",
        &[
            &team.id.as_str(),
            &team.budget,
            &team.models,
            &team.limits.concurrency_per_key,
            &team.limits.tokens_per_minute,
            &team.limits.requests_per_minute,
            &team.limits.max_tokens,
            &team.limits.attempt_budget,
            &team.provider_key_ref,
        ],
    )
    .await?;
    Ok(())
}

fn team_now(row: &Row) -> Result<TeamNow> {
    Ok(TeamNow {
        team: Team {
            id: team_id(row)?,
            budget: row.try_get("budget")?,
            models: row.try_get("models")?,
            limits: Limits {
                concurrency_per_key: row.try_get("concurrency_per_key")?,
                tokens_per_minute: row.try_get("tokens_per_minute")?,
                requests_per_minute: row.try_get("requests_per_minute")?,
                max_tokens: row.try_get("max_tokens")?,
                attempt_budget: row.try_get("attempt_budget")?,
            },
            provider_key_ref: row.try_get("provider_key_ref")?,
        },
        spent: row.try_get("spent")?,
    })
}

/// The team a row names. The store holds only what `TeamId` let in, so anything else there is
/// damage, and the call fails rather than goes on.
pub fn team_id(row: &Row) -> Result<TeamId> {
    let held: String = row.try_get("team_id")?;
    TeamId::parse(&held).with_context(|| format!("the store holds a team {held:?}"))
}
