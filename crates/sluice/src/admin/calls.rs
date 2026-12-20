//! What each admin call does to the store, inside the one transaction the call has.

use anyhow::{Context, Result};
use aws_lc_rs::digest::{SHA256, digest};
use base64::{Engine, prelude::BASE64_URL_SAFE_NO_PAD};
use deadpool_postgres::Transaction;
use hyper::StatusCode;
use serde_json::{Value, json};

use super::{
    request::{RegistrationRequest, TicketRequest, attempt_unknown},
    view::{attempt_view, team_view},
};
use crate::{
    kernel::{
        ids::{AttemptId, TeamId},
        timestamp::rfc3339,
    },
    net::http::{Code, Refusal},
    store::{
        attempts::{self, Attempt, NewTicket, Registration},
        connection::{Lock, Store, lock},
        teams::{self, Team},
    },
};

/// A call whose request is in order.
pub enum Asked {
    PutTeam(Team),
    Register(AttemptId, RegistrationRequest),
    Ticket(AttemptId, TicketRequest),
    Spend(AttemptId),
    Revoke(AttemptId),
}

/// How a call ended, and the team or attempt before and after it.
pub struct Done {
    pub answer: Result<(StatusCode, Option<Value>), Refusal>,
    pub before: Option<Value>,
    pub after: Option<Value>,
}

impl Done {
    /// A refused call, which left `unchanged` as it was.
    pub fn refused(refusal: Refusal, unchanged: Option<Value>) -> Self {
        Self {
            answer: Err(refusal),
            before: unchanged.clone(),
            after: unchanged,
        }
    }

    pub fn status(&self) -> StatusCode {
        match &self.answer {
            Ok((status, _)) => *status,
            Err(refusal) => refusal.code.status(),
        }
    }
}

/// The transaction one call runs in, and what the call needs to know about the deployment.
pub struct Call<'a> {
    pub tx: &'a Transaction<'a>,
    pub store: &'a Store,
    pub currency: &'a str,
}

impl Call<'_> {
    pub async fn run(&self, asked: Asked) -> Result<Done> {
        match asked {
            Asked::PutTeam(team) => self.put_team(&team).await,
            Asked::Register(id, asked) => self.register(&id, asked).await,
            Asked::Ticket(id, asked) => self.create_ticket(&id, &asked).await,
            Asked::Spend(id) => self.spend(&id).await,
            Asked::Revoke(id) => self.revoke(&id).await,
        }
    }

    async fn put_team(&self, team: &Team) -> Result<Done> {
        lock(self.tx, Lock::Team(&team.id)).await?;
        let before = self.store.team(self.tx, &team.id).await?;
        teams::put_team(self.tx, team).await?;
        let after = self.store.team(self.tx, &team.id).await?;
        let after = after.context("the team just put is not there")?;
        let after = team_view(&after, self.currency);
        Ok(Done {
            answer: Ok((StatusCode::OK, Some(after.clone()))),
            before: before.map(|t| team_view(&t, self.currency)),
            after: Some(after),
        })
    }

    async fn register(&self, id: &AttemptId, asked: RegistrationRequest) -> Result<Done> {
        let refused = |code, message: String, unchanged| {
            Ok(Done::refused(Refusal::new(code, message), unchanged))
        };
        lock(self.tx, Lock::Attempt(id)).await?;
        if let Some(attempt) = attempts::attempt(self.tx, id).await? {
            let view = Some(self.view(&attempt));
            if !asked.is_for(&attempt.registration) {
                let message = "the attempt is registered with another team, budget or reservedFor";
                return refused(Code::AttemptExists, message.into(), view);
            }
            return Ok(Done {
                answer: Ok((StatusCode::OK, view.clone())),
                before: view.clone(),
                after: view,
            });
        }
        let unknown = format!("sluice holds no team {:?}", asked.team_id);
        let Some(team_id) = TeamId::parse(&asked.team_id) else {
            return refused(Code::TeamUnknown, unknown, None);
        };
        lock(self.tx, Lock::Team(&team_id)).await?;
        let Some(team) = self.store.team(self.tx, &team_id).await? else {
            return refused(Code::TeamUnknown, unknown, None);
        };
        let most = team.team.limits.attempt_budget;
        if asked.budget > most {
            let message = format!(
                "the team gives one attempt at most {most} {}",
                self.currency
            );
            return refused(Code::RequestRefused, message, None);
        }
        let covered = self.store.team_covers(self.tx, &team_id, asked.budget);
        if !covered.await? {
            let message = "the team's monthly budget cannot cover the attempt's budget";
            return refused(Code::BudgetExceeded, message.into(), None);
        }
        let registration = Registration {
            team_id,
            budget: asked.budget,
            reserved_for_seconds: asked.reserved_for_seconds,
        };
        let attempt = attempts::insert_attempt(self.tx, id, &registration).await?;
        let view = Some(self.view(&attempt));
        Ok(Done {
            answer: Ok((StatusCode::CREATED, view.clone())),
            before: None,
            after: view,
        })
    }

    async fn create_ticket(&self, id: &AttemptId, asked: &TicketRequest) -> Result<Done> {
        let Some(attempt) = self.locked_attempt(id).await? else {
            return Ok(Done::refused(attempt_unknown(id.as_str()), None));
        };
        let before = Some(self.view(&attempt));
        if attempt.is_closed() {
            let message = format!("the attempt is {}", attempt.state().as_str());
            let refusal = Refusal::new(Code::AttemptClosed, message);
            return Ok(Done::refused(refusal, before));
        }
        if asked.key_lapses_at <= attempt.now {
            let refusal = Refusal::new(Code::RequestRefused, "keyExpiresAt has already passed");
            return Ok(Done::refused(refusal, before));
        }
        let ticket = new_ticket()?;
        let sha256 = digest(&SHA256, ticket.as_bytes());
        let new = NewTicket {
            sha256: sha256.as_ref(),
            edge: &asked.edge,
            lives_seconds: asked.lives_seconds,
            key_lapses_at: asked.key_lapses_at,
        };
        let attempt = attempts::set_ticket(self.tx, id, &new).await?;
        let lapses_at = attempt
            .ticket_lapses_at
            .context("a ticket that never lapses")?;
        let mut after = self.view(&attempt);
        #[expect(
            clippy::indexing_slicing,
            reason = "an attempt's view is a JSON object, and assigning to a new key adds it"
        )]
        {
            after["ticketSha256"] = hex(sha256.as_ref()).into();
        }
        let answer = json!({"ticket": ticket, "expiresAt": rfc3339(lapses_at)});
        Ok(Done {
            answer: Ok((StatusCode::CREATED, Some(answer))),
            before,
            after: Some(after),
        })
    }

    async fn spend(&self, id: &AttemptId) -> Result<Done> {
        // No lock: one statement reads one consistent row.
        let Some(attempt) = attempts::attempt(self.tx, id).await? else {
            return Ok(Done::refused(attempt_unknown(id.as_str()), None));
        };
        let view = Some(self.view(&attempt));
        Ok(Done {
            answer: Ok((StatusCode::OK, view.clone())),
            before: view.clone(),
            after: view,
        })
    }

    async fn revoke(&self, id: &AttemptId) -> Result<Done> {
        let Some(before) = self.locked_attempt(id).await? else {
            return Ok(Done::refused(attempt_unknown(id.as_str()), None));
        };
        let after = attempts::revoke(self.tx, id).await?;
        Ok(Done {
            answer: Ok((StatusCode::NO_CONTENT, None)),
            before: Some(self.view(&before)),
            after: Some(self.view(&after)),
        })
    }

    async fn locked_attempt(&self, id: &AttemptId) -> Result<Option<Attempt>> {
        lock(self.tx, Lock::Attempt(id)).await?;
        attempts::attempt(self.tx, id).await
    }

    fn view(&self, attempt: &Attempt) -> Value {
        attempt_view(attempt, self.currency)
    }
}

/// A fresh ticket: 256 random bits, behind a prefix that secret scanners can find.
fn new_ticket() -> Result<String> {
    let mut secret = [0; 32];
    aws_lc_rs::rand::fill(&mut secret).context("no randomness for a ticket")?;
    Ok(format!(
        "sluice_ticket_{}",
        BASE64_URL_SAFE_NO_PAD.encode(secret)
    ))
}

fn hex(bytes: &[u8]) -> String {
    bytes.iter().map(|b| format!("{b:02x}")).collect()
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn no_two_tickets_are_alike() {
        let (a, b) = (new_ticket().expect("a"), new_ticket().expect("b"));
        assert_ne!(a, b);
        assert_eq!(a.len(), "sluice_ticket_".len() + 43);
    }
}
