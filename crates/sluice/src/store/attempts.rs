//! Attempt registrations, with their tickets and what they have spent. The state of an attempt is
//! never stored: it follows from the times in its row.

use anyhow::{Context, Result};
use deadpool_postgres::Transaction;
use rust_decimal::Decimal;
use time::OffsetDateTime;
use tokio_postgres::Row;

use super::teams::team_id;
use crate::kernel::ids::{AttemptId, TeamId};

/// A registration as it is held.
#[derive(Clone, Debug, PartialEq)]
pub struct Registration {
    pub team_id: TeamId,
    pub budget: Decimal,
    pub reserved_for_seconds: i64,
}

/// A registered attempt as it stood at `now`.
#[derive(Clone, Debug, PartialEq)]
pub struct Attempt {
    pub id: AttemptId,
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

const ATTEMPT: &str = "attempt_id, team_id, budget, reserved_for_seconds, lapses_at, \
    ticket_lapses_at, revoked_at, spent, requests, input_tokens, output_tokens, \
    cache_read_tokens, cache_write_tokens, statement_timestamp() AS now";

pub async fn attempt(tx: &Transaction<'_>, id: &AttemptId) -> Result<Option<Attempt>> {
    let sql = format!("SELECT {ATTEMPT} FROM sluice.attempts WHERE attempt_id = $1");
    let row = tx.query_opt(&sql, &[&id.as_str()]).await?;
    row.as_ref().map(attempt_now).transpose()
}

pub async fn insert_attempt(
    tx: &Transaction<'_>,
    id: &AttemptId,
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
        .query_one(
            &sql,
            &[
                &id.as_str(),
                &r.team_id.as_str(),
                &r.budget,
                &r.reserved_for_seconds,
            ],
        )
        .await?;
    attempt_now(&row)
}

/// Make `ticket` the attempt's ticket, which voids the one before. It never outlives the
/// attempt's registration.
pub async fn set_ticket(
    tx: &Transaction<'_>,
    id: &AttemptId,
    ticket: &NewTicket<'_>,
) -> Result<Attempt> {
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
            &[
                &id.as_str(),
                &t.sha256,
                &t.edge,
                &t.lives_seconds,
                &t.key_lapses_at,
            ],
        )
        .await?;
    attempt_now(&row)
}

/// Revoke the attempt, unless it is revoked already.
pub async fn revoke(tx: &Transaction<'_>, id: &AttemptId) -> Result<Attempt> {
    let sql = format!(
        "UPDATE sluice.attempts SET revoked_at = coalesce(revoked_at, statement_timestamp())
         WHERE attempt_id = $1
         RETURNING {ATTEMPT}"
    );
    attempt_now(&tx.query_one(&sql, &[&id.as_str()]).await?)
}

/// As `team_id` is for teams.
fn attempt_id(row: &Row) -> Result<AttemptId> {
    let held: String = row.try_get("attempt_id")?;
    AttemptId::parse(&held).with_context(|| format!("the store holds an attempt {held:?}"))
}

fn attempt_now(row: &Row) -> Result<Attempt> {
    Ok(Attempt {
        id: attempt_id(row)?,
        registration: Registration {
            team_id: team_id(row)?,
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
            id: AttemptId::parse("att-1").expect("an attempt"),
            registration: Registration {
                team_id: TeamId::parse("team-a").expect("a team"),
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
