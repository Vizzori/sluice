//! The budget store: teams, attempt registrations with their tickets, and the admin log, in
//! PostgreSQL. Every function here that changes something runs in its caller's transaction, so a
//! change and its entry in the admin log are written together or not at all.
//!
//! Two rules keep the money right when calls meet. A call that reads a team's or an attempt's row
//! to change it takes its lock first, the attempt's before the team's. And time is always the
//! database's: every state follows from the times in the row and `statement_timestamp()`.

use std::time::Duration;

use anyhow::{Context, Result, ensure};
use deadpool_postgres::{
    Manager, ManagerConfig, Object, Pool, RecyclingMethod, Runtime, Transaction,
};
use rust_decimal::Decimal;
use serde_json::Value;
use time::OffsetDateTime;
use tokio_postgres::{NoTls, Row};

/// How long one step towards a usable connection may take.
const CONNECT_WITHIN: Duration = Duration::from_secs(2);
const MAX_CONNECTIONS: usize = 16;

const MIGRATIONS: [(i32, &str); 1] =
    [(1, include_str!("../migrations/0001_teams_and_attempts.sql"))];

#[derive(Clone)]
pub struct Store {
    pool: Pool,
    /// The time zone in which a team's month turns.
    time_zone: String,
}

#[derive(Clone, Debug, PartialEq)]
pub struct Team {
    pub id: String,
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

/// What plow asks to have registered, and what makes two registrations the same.
#[derive(Clone, Debug, PartialEq)]
pub struct Registration {
    pub team_id: String,
    pub budget: Decimal,
    pub reserved_for_seconds: i64,
}

/// A registered attempt as it stood at `now`.
#[derive(Clone, Debug, PartialEq)]
pub struct Attempt {
    pub id: String,
    pub registration: Registration,
    pub lapses_at: OffsetDateTime,
    pub ticket_lapses_at: Option<OffsetDateTime>,
    pub revoked_at: Option<OffsetDateTime>,
    pub spent: Decimal,
    pub requests: i64,
    pub tokens: Tokens,
    pub now: OffsetDateTime,
}

#[derive(Clone, Copy, Debug, Default, PartialEq)]
pub struct Tokens {
    pub input: i64,
    pub output: i64,
    pub cache_read: i64,
    pub cache_write: i64,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum State {
    Registered,
    Ticketed,
    Expired,
    Revoked,
}

impl State {
    pub fn as_str(self) -> &'static str {
        match self {
            State::Registered => "registered",
            State::Ticketed => "ticketed",
            State::Expired => "expired",
            State::Revoked => "revoked",
        }
    }
}

impl Attempt {
    pub fn state(&self) -> State {
        if self.revoked_at.is_some() {
            State::Revoked
        } else if self.lapses_at <= self.now {
            State::Expired
        } else if self.ticket_lapses_at.is_some_and(|t| t > self.now) {
            State::Ticketed
        } else {
            State::Registered
        }
    }

    /// Whether the attempt is over: it can never have a ticket or a key again.
    pub fn is_closed(&self) -> bool {
        matches!(self.state(), State::Expired | State::Revoked)
    }

    /// When what the state rests on lapses; for an expired attempt, when it lapsed.
    pub fn expires_at(&self) -> Option<OffsetDateTime> {
        match self.state() {
            State::Registered | State::Expired => Some(self.lapses_at),
            State::Ticketed => self.ticket_lapses_at,
            State::Revoked => None,
        }
    }
}

/// A ticket to write down: its hash, never the ticket.
pub struct NewTicket<'a> {
    pub sha256: &'a [u8],
    pub edge: &'a str,
    pub lives_seconds: i64,
    pub key_lapses_at: OffsetDateTime,
}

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

/// What a lock is for.
pub enum Lock<'a> {
    Team(&'a str),
    Attempt(&'a str),
}

const ATTEMPT: &str = "attempt_id, team_id, budget, reserved_for_seconds, lapses_at, \
    ticket_lapses_at, revoked_at, spent, requests, input_tokens, output_tokens, \
    cache_read_tokens, cache_write_tokens, statement_timestamp() AS now";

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

    /// Bring the store's schema up to this version of sluice, and check what the core needs of
    /// the database before it serves anything.
    pub async fn prepare(&self) -> Result<()> {
        let mut connection = self.connection().await?;
        let tx = connection.transaction().await?;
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

    pub async fn team(&self, tx: &Transaction<'_>, id: &str) -> Result<Option<TeamNow>> {
        let row = tx
            .query_opt(
                "SELECT t.*, coalesce(m.spent, 0) AS spent
                 FROM sluice.teams t
                 LEFT JOIN sluice.team_months m ON m.team_id = t.team_id
                     AND m.month = date_trunc('month', statement_timestamp() AT TIME ZONE $2)::date
                 WHERE t.team_id = $1",
                &[&id, &self.time_zone],
            )
            .await?;
        row.as_ref().map(team_now).transpose()
    }

    /// Whether the team's monthly budget covers `amount` besides what the team has spent this
    /// month and what its attempts hold.
    pub async fn team_covers(
        &self,
        tx: &Transaction<'_>,
        id: &str,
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
                &[&id, &amount, &self.time_zone],
            )
            .await?;
        Ok(row.try_get(0)?)
    }
}

/// Wait for the lock of a team or an attempt, whether or not it exists yet, and hold it to the
/// end of the transaction.
pub async fn lock(tx: &Transaction<'_>, what: Lock<'_>) -> Result<()> {
    let name = match what {
        Lock::Team(id) => format!("team/{id}"),
        Lock::Attempt(id) => format!("attempt/{id}"),
    };
    tx.execute(
        "SELECT pg_advisory_xact_lock(hashtextextended($1, 0))",
        &[&name],
    )
    .await?;
    Ok(())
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
            &team.id,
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

pub async fn attempt(tx: &Transaction<'_>, id: &str) -> Result<Option<Attempt>> {
    let sql = format!("SELECT {ATTEMPT} FROM sluice.attempts WHERE attempt_id = $1");
    let row = tx.query_opt(&sql, &[&id]).await?;
    row.as_ref().map(attempt_now).transpose()
}

pub async fn insert_attempt(
    tx: &Transaction<'_>,
    id: &str,
    registration: &Registration,
) -> Result<Attempt> {
    let sql = format!(
        "INSERT INTO sluice.attempts
             (attempt_id, team_id, budget, reserved_for_seconds, registered_at, lapses_at)
         VALUES ($1, $2, $3, $4::bigint, statement_timestamp(),
             statement_timestamp() + $4::bigint * interval '1 second')
         RETURNING {ATTEMPT}"
    );
    let r = registration;
    let row = tx
        .query_one(&sql, &[&id, &r.team_id, &r.budget, &r.reserved_for_seconds])
        .await?;
    attempt_now(&row)
}

/// Make `ticket` the attempt's ticket, which voids the one before. It never outlives the
/// attempt's registration.
pub async fn set_ticket(tx: &Transaction<'_>, id: &str, ticket: &NewTicket<'_>) -> Result<Attempt> {
    let sql = format!(
        "UPDATE sluice.attempts SET
             ticket_sha256 = $2,
             ticket_edge = $3,
             ticket_lapses_at =
                 least(lapses_at, statement_timestamp() + $4::bigint * interval '1 second'),
             ticket_key_lapses_at = $5
         WHERE attempt_id = $1
         RETURNING {ATTEMPT}"
    );
    let t = ticket;
    let row = tx
        .query_one(
            &sql,
            &[&id, &t.sha256, &t.edge, &t.lives_seconds, &t.key_lapses_at],
        )
        .await?;
    attempt_now(&row)
}

/// Revoke the attempt, unless it is revoked already.
pub async fn revoke(tx: &Transaction<'_>, id: &str) -> Result<Attempt> {
    let sql = format!(
        "UPDATE sluice.attempts SET revoked_at = coalesce(revoked_at, statement_timestamp())
         WHERE attempt_id = $1
         RETURNING {ATTEMPT}"
    );
    attempt_now(&tx.query_one(&sql, &[&id]).await?)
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

fn team_now(row: &Row) -> Result<TeamNow> {
    Ok(TeamNow {
        team: Team {
            id: row.try_get("team_id")?,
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

fn attempt_now(row: &Row) -> Result<Attempt> {
    Ok(Attempt {
        id: row.try_get("attempt_id")?,
        registration: Registration {
            team_id: row.try_get("team_id")?,
            budget: row.try_get("budget")?,
            reserved_for_seconds: row.try_get("reserved_for_seconds")?,
        },
        lapses_at: row.try_get("lapses_at")?,
        ticket_lapses_at: row.try_get("ticket_lapses_at")?,
        revoked_at: row.try_get("revoked_at")?,
        spent: row.try_get("spent")?,
        requests: row.try_get("requests")?,
        tokens: Tokens {
            input: row.try_get("input_tokens")?,
            output: row.try_get("output_tokens")?,
            cache_read: row.try_get("cache_read_tokens")?,
            cache_write: row.try_get("cache_write_tokens")?,
        },
        now: row.try_get("now")?,
    })
}

#[cfg(test)]
pub mod tests {
    use super::*;

    /// An attempt registered at the epoch for a minute, as it stands `now` seconds later.
    pub fn attempt_at(now: i64) -> Attempt {
        let at = |s| OffsetDateTime::from_unix_timestamp(s).expect("a time");
        Attempt {
            id: "att-1".into(),
            registration: Registration {
                team_id: "team-a".into(),
                budget: Decimal::ONE,
                reserved_for_seconds: 60,
            },
            lapses_at: at(60),
            ticket_lapses_at: None,
            revoked_at: None,
            spent: Decimal::ZERO,
            requests: 0,
            tokens: Tokens::default(),
            now: at(now),
        }
    }

    fn at(s: i64) -> Option<OffsetDateTime> {
        OffsetDateTime::from_unix_timestamp(s).ok()
    }

    #[test]
    fn a_registration_lapses_at_the_end_of_its_waiting_time() {
        let before = attempt_at(59);
        assert_eq!(before.state(), State::Registered);
        assert!(!before.is_closed());
        assert_eq!(before.expires_at(), at(60));

        let after = attempt_at(60);
        assert_eq!(after.state(), State::Expired);
        assert!(after.is_closed());
        assert_eq!(after.expires_at(), at(60));
    }

    #[test]
    fn an_unused_ticket_lapses_and_the_registration_stays() {
        let mut attempt = attempt_at(10);
        attempt.ticket_lapses_at = at(20);
        assert_eq!(attempt.state(), State::Ticketed);
        assert_eq!(attempt.expires_at(), at(20));

        let mut attempt = attempt_at(20);
        attempt.ticket_lapses_at = at(20);
        assert_eq!(attempt.state(), State::Registered);
        assert_eq!(attempt.expires_at(), at(60));
    }

    #[test]
    fn revoked_is_revoked_whatever_else_has_lapsed() {
        for now in [10, 100] {
            let mut attempt = attempt_at(now);
            attempt.ticket_lapses_at = at(20);
            attempt.revoked_at = at(5);
            assert_eq!(attempt.state(), State::Revoked);
            assert!(attempt.is_closed());
            assert_eq!(attempt.expires_at(), None);
        }
    }
}
