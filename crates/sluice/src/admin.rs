//! The admin plane: teams, attempt registrations, tickets, spend and revocation, for plow alone.
//! Every call is one transaction that ends with its entry in the admin log, so no call is
//! answered that is not on record.

use std::{sync::Arc, time::Duration};

use anyhow::{Context, Result, anyhow};
use aws_lc_rs::digest::{SHA256, digest};
use base64::{Engine, prelude::BASE64_URL_SAFE_NO_PAD};
use deadpool_postgres::Transaction;
use http_body_util::{BodyExt, Limited};
use hyper::{Method, Request, Response, StatusCode, body::Incoming};
use percent_encoding::percent_decode_str;
use serde_json::{Value, json};

use crate::{
    config::CoreConfig,
    contract::{self, TicketRequest, attempt_view, team_view},
    http::{Body, Code, Peer, Refusal, empty_response, json_response},
    log,
    prices::PriceTable,
    store::{self, AdminEntry, Lock, NewTicket, Registration, Store, Team},
};

/// How long the store may take over one call. A call that takes longer is refused as if the
/// store could not be reached.
const STORE_WITHIN: Duration = Duration::from_secs(5);

pub struct Admin {
    pub config: CoreConfig,
    pub prices: PriceTable,
    pub store: Store,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum Operation {
    PutTeam,
    RegisterAttempt,
    CreateTicket,
    GetAttemptSpend,
    RevokeAttemptKey,
}

impl Operation {
    /// The operation's `operationId`.
    fn as_str(self) -> &'static str {
        match self {
            Operation::PutTeam => "putTeam",
            Operation::RegisterAttempt => "registerAttempt",
            Operation::CreateTicket => "createTicket",
            Operation::GetAttemptSpend => "getAttemptSpend",
            Operation::RevokeAttemptKey => "revokeAttemptKey",
        }
    }

    fn has_body(self) -> bool {
        matches!(
            self,
            Operation::PutTeam | Operation::RegisterAttempt | Operation::CreateTicket
        )
    }
}

/// The operation a request asks for, and the identifier in its path as it was sent.
fn route<'a>(method: &Method, path: &'a str) -> Option<(Operation, &'a str)> {
    let mut segments = path.strip_prefix("/v1/admin/")?.split('/');
    let (kind, id) = (segments.next()?, segments.next()?);
    let (what, end) = (segments.next(), segments.next());
    if id.is_empty() || end.is_some() {
        return None;
    }
    let operation = match (method, kind, what) {
        (&Method::PUT, "teams", None) => Operation::PutTeam,
        (&Method::PUT, "attempts", None) => Operation::RegisterAttempt,
        (&Method::POST, "attempts", Some("ticket")) => Operation::CreateTicket,
        (&Method::GET, "attempts", Some("spend")) => Operation::GetAttemptSpend,
        (&Method::DELETE, "attempts", Some("key")) => Operation::RevokeAttemptKey,
        _ => return None,
    };
    Some((operation, id))
}

/// A call whose request is in order.
enum Asked {
    PutTeam(Team),
    Register(String, Registration),
    Ticket(String, TicketRequest),
    Spend(String),
    Revoke(String),
}

/// How a call ended, and the team or attempt before and after it.
struct Done {
    answer: Result<(StatusCode, Option<Value>), Refusal>,
    before: Option<Value>,
    after: Option<Value>,
}

impl Done {
    fn refused(code: Code, message: impl Into<String>, unchanged: Option<Value>) -> Self {
        Refusal::new(code, message).leaving(unchanged)
    }

    fn status(&self) -> StatusCode {
        match &self.answer {
            Ok((status, _)) => *status,
            Err(refusal) => refusal.code.status(),
        }
    }
}

impl Refusal {
    /// The refusal of a call that left `unchanged` as it was.
    fn leaving(self, unchanged: Option<Value>) -> Done {
        Done {
            answer: Err(self),
            before: unchanged.clone(),
            after: unchanged,
        }
    }
}

impl Admin {
    pub async fn answer(self: Arc<Self>, request: Request<Incoming>, peer: Peer) -> Response<Body> {
        let path = request.uri().path().to_string();
        let routed = route(request.method(), &path);
        // The listener takes no client without a name; if it ever did, it would get nothing here.
        let (Some((operation, raw_id)), Some(caller)) = (routed, peer.name) else {
            let message = format!("the admin plane has no {} {path}", request.method());
            return Refusal::new(Code::RouteUnknown, message).response();
        };
        let id = percent_decode_str(raw_id).decode_utf8().ok();
        // What the log can hold: the identifier, or else what was sent in its place.
        let target = match &id {
            Some(id) if contract::is_attempt_id(id) => id.as_ref(),
            _ => raw_id,
        };
        let (body, asked) = if operation.has_body() {
            match self.read_body(request).await {
                Ok(body) => {
                    let asked = self.check(operation, target, &body);
                    (Some(body), asked)
                }
                Err(refusal) => (None, Err(refusal)),
            }
        } else {
            (None, self.check(operation, target, &Value::Null))
        };
        let call = self.run(&caller, operation, target, body, asked);
        let done = tokio::time::timeout(STORE_WITHIN, call)
            .await
            .unwrap_or_else(|_| Err(anyhow!("no answer within {} s", STORE_WITHIN.as_secs())));
        match done.map(|done| done.answer) {
            Ok(Ok((status, Some(body)))) => json_response(status, &body),
            Ok(Ok((status, None))) => empty_response(status),
            Ok(Err(refusal)) => refusal.response(),
            Err(e) => {
                log::error(
                    "an admin call was refused: the budget store failed",
                    json!({
                        "caller": caller, "operation": operation.as_str(), "target": target,
                        "error": format!("{e:#}"),
                    }),
                );
                Refusal::new(
                    Code::StoreUnavailable,
                    "the budget store cannot be reached; send the same request again later",
                )
                .response()
            }
        }
    }

    async fn read_body(&self, request: Request<Incoming>) -> Result<Value, Refusal> {
        let refused = |message: String| Refusal::new(Code::RequestRefused, message);
        let limit = self.config.deployment.max_body_bytes;
        let limited = Limited::new(
            request.into_body(),
            usize::try_from(limit).unwrap_or(usize::MAX),
        );
        let body = limited.collect().await.map_err(|_| {
            refused(format!(
                "the body could not be read, or is larger than {limit} bytes"
            ))
        })?;
        serde_json::from_slice(&body.to_bytes())
            .map_err(|e| refused(format!("the body is no JSON: {e}")))
    }

    /// Check all of a request that can be checked without the store.
    fn check(&self, operation: Operation, id: &str, body: &Value) -> Result<Asked, Refusal> {
        let currency = &self.prices.currency;
        let id_owned = id.to_string();
        Ok(match operation {
            Operation::PutTeam => {
                Asked::PutTeam(contract::team(id, body, &self.config, &self.prices)?)
            }
            Operation::RegisterAttempt => {
                Asked::Register(id_owned, contract::registration(id, body, currency)?)
            }
            Operation::CreateTicket => {
                Asked::Ticket(id_owned, contract::ticket_request(body, &self.config)?)
            }
            Operation::GetAttemptSpend => Asked::Spend(id_owned),
            Operation::RevokeAttemptKey => Asked::Revoke(id_owned),
        })
    }

    /// Do what was asked and write it down, in one transaction.
    async fn run(
        &self,
        caller: &str,
        operation: Operation,
        target: &str,
        request: Option<Value>,
        asked: Result<Asked, Refusal>,
    ) -> Result<Done> {
        let mut connection = self.store.connection().await?;
        let tx = connection.transaction().await?;
        let done = match asked {
            Ok(Asked::PutTeam(team)) => self.put_team(&tx, &team).await?,
            Ok(Asked::Register(id, r)) => self.register(&tx, &id, &r).await?,
            Ok(Asked::Ticket(id, t)) => self.create_ticket(&tx, &id, &t).await?,
            Ok(Asked::Spend(id)) => self.spend(&tx, &id).await?,
            Ok(Asked::Revoke(id)) => self.revoke(&tx, &id).await?,
            Err(refusal) => refusal.leaving(None),
        };
        let entry = AdminEntry {
            caller,
            operation: operation.as_str(),
            target,
            request: request.as_ref(),
            status: done.status().as_u16(),
            code: done.answer.as_ref().err().map(|r| r.code.as_str()),
            before: done.before.as_ref(),
            after: done.after.as_ref(),
        };
        store::log_admin_call(&tx, &entry).await?;
        tx.commit().await?;
        Ok(done)
    }

    async fn put_team(&self, tx: &Transaction<'_>, team: &Team) -> Result<Done> {
        let currency = &self.prices.currency;
        store::lock(tx, Lock::Team(&team.id)).await?;
        let before = self.store.team(tx, &team.id).await?;
        store::put_team(tx, team).await?;
        let after = self.store.team(tx, &team.id).await?;
        let after = after.context("the team just put is not there")?;
        let after = team_view(&after, currency);
        Ok(Done {
            answer: Ok((StatusCode::OK, Some(after.clone()))),
            before: before.map(|t| team_view(&t, currency)),
            after: Some(after),
        })
    }

    async fn register(&self, tx: &Transaction<'_>, id: &str, asked: &Registration) -> Result<Done> {
        let currency = &self.prices.currency;
        store::lock(tx, Lock::Attempt(id)).await?;
        if let Some(attempt) = store::attempt(tx, id).await? {
            let view = Some(attempt_view(&attempt, currency));
            if attempt.registration != *asked {
                let message = "the attempt is registered with another team, budget or reservedFor";
                return Ok(Done::refused(Code::AttemptExists, message, view));
            }
            return Ok(Done {
                answer: Ok((StatusCode::OK, view.clone())),
                before: view.clone(),
                after: view,
            });
        }
        let team_id = &asked.team_id;
        let unknown = || {
            let message = format!("sluice holds no team {team_id:?}");
            Ok(Done::refused(Code::TeamUnknown, message, None))
        };
        if !contract::is_team_id(team_id) {
            return unknown();
        }
        store::lock(tx, Lock::Team(team_id)).await?;
        let Some(team) = self.store.team(tx, team_id).await? else {
            return unknown();
        };
        let most = team.team.limits.attempt_budget;
        if asked.budget > most {
            let message = format!("the team gives one attempt at most {most} {currency}");
            return Ok(Done::refused(Code::RequestRefused, message, None));
        }
        if !self.store.team_covers(tx, team_id, asked.budget).await? {
            let message = "the team's monthly budget cannot cover the attempt's budget";
            return Ok(Done::refused(Code::BudgetExceeded, message, None));
        }
        let attempt = store::insert_attempt(tx, id, asked).await?;
        let view = Some(attempt_view(&attempt, currency));
        Ok(Done {
            answer: Ok((StatusCode::CREATED, view.clone())),
            before: None,
            after: view,
        })
    }

    async fn create_ticket(
        &self,
        tx: &Transaction<'_>,
        id: &str,
        asked: &TicketRequest,
    ) -> Result<Done> {
        let currency = &self.prices.currency;
        let Some(attempt) = locked_attempt(tx, id).await? else {
            return Ok(attempt_unknown(id));
        };
        let before = Some(attempt_view(&attempt, currency));
        if attempt.is_closed() {
            let message = format!("the attempt is {}", attempt.state().as_str());
            return Ok(Done::refused(Code::AttemptClosed, message, before));
        }
        if asked.key_lapses_at <= attempt.now {
            let message = "keyExpiresAt has already passed";
            return Ok(Done::refused(Code::RequestRefused, message, before));
        }
        let ticket = new_ticket()?;
        let sha256 = digest(&SHA256, ticket.as_bytes());
        let new = NewTicket {
            sha256: sha256.as_ref(),
            edge: &asked.edge,
            lives_seconds: asked.lives_seconds,
            key_lapses_at: asked.key_lapses_at,
        };
        let attempt = store::set_ticket(tx, id, &new).await?;
        let lapses_at = attempt
            .ticket_lapses_at
            .context("a ticket that never lapses")?;
        let mut after = attempt_view(&attempt, currency);
        after["ticketSha256"] = hex(sha256.as_ref()).into();
        let answer = json!({"ticket": ticket, "expiresAt": contract::rfc3339(lapses_at)});
        Ok(Done {
            answer: Ok((StatusCode::CREATED, Some(answer))),
            before,
            after: Some(after),
        })
    }

    async fn spend(&self, tx: &Transaction<'_>, id: &str) -> Result<Done> {
        // No lock: one statement reads one consistent row.
        let found = match contract::is_attempt_id(id) {
            true => store::attempt(tx, id).await?,
            false => None,
        };
        let Some(attempt) = found else {
            return Ok(attempt_unknown(id));
        };
        let view = Some(attempt_view(&attempt, &self.prices.currency));
        Ok(Done {
            answer: Ok((StatusCode::OK, view.clone())),
            before: view.clone(),
            after: view,
        })
    }

    async fn revoke(&self, tx: &Transaction<'_>, id: &str) -> Result<Done> {
        let currency = &self.prices.currency;
        let Some(before) = locked_attempt(tx, id).await? else {
            return Ok(attempt_unknown(id));
        };
        let after = store::revoke(tx, id).await?;
        Ok(Done {
            answer: Ok((StatusCode::NO_CONTENT, None)),
            before: Some(attempt_view(&before, currency)),
            after: Some(attempt_view(&after, currency)),
        })
    }
}

async fn locked_attempt(tx: &Transaction<'_>, id: &str) -> Result<Option<store::Attempt>> {
    if !contract::is_attempt_id(id) {
        return Ok(None);
    }
    store::lock(tx, Lock::Attempt(id)).await?;
    store::attempt(tx, id).await
}

fn attempt_unknown(id: &str) -> Done {
    let message = format!("sluice has not registered the attempt {id:?}");
    Done::refused(Code::AttemptUnknown, message, None)
}

/// A fresh ticket: 256 random bits, behind a prefix that secret scanners can find.
fn new_ticket() -> Result<String> {
    let mut secret = [0; 32];
    aws_lc_rs::rand::fill(&mut secret).map_err(|_| anyhow!("no randomness for a ticket"))?;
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
    fn the_admin_plane_has_five_operations() {
        for (method, path, want) in [
            (Method::PUT, "/v1/admin/teams/t", Operation::PutTeam),
            (
                Method::PUT,
                "/v1/admin/attempts/a",
                Operation::RegisterAttempt,
            ),
            (
                Method::POST,
                "/v1/admin/attempts/a/ticket",
                Operation::CreateTicket,
            ),
            (
                Method::GET,
                "/v1/admin/attempts/a/spend",
                Operation::GetAttemptSpend,
            ),
            (
                Method::DELETE,
                "/v1/admin/attempts/a/key",
                Operation::RevokeAttemptKey,
            ),
        ] {
            assert_eq!(route(&method, path).map(|(o, _)| o), Some(want), "{path}");
        }
    }

    #[test]
    fn everything_else_is_no_route() {
        for (method, path) in [
            (Method::GET, "/v1/admin/teams/t"),
            (Method::PUT, "/v1/admin/teams/"),
            (Method::PUT, "/v1/admin/teams"),
            (Method::PUT, "/v1/admin/teams/t/"),
            (Method::PUT, "/v1/admin/teams/t/key"),
            (Method::GET, "/v1/admin/attempts//spend"),
            (Method::GET, "/v1/admin/attempts/a/spend/b"),
            (Method::POST, "/v1/admin/attempts/a/key"),
            (Method::POST, "/v1/messages"),
            (Method::GET, "/v1/models"),
            (Method::PUT, "/V1/admin/teams/t"),
            (Method::PUT, "//v1/admin/teams/t"),
        ] {
            assert_eq!(route(&method, path), None, "{method} {path}");
        }
    }

    #[test]
    fn an_identifier_may_hold_an_encoded_slash() {
        let routed = route(&Method::GET, "/v1/admin/attempts/plow%2F42/spend");
        assert_eq!(routed, Some((Operation::GetAttemptSpend, "plow%2F42")));
    }

    #[test]
    fn no_two_tickets_are_alike() {
        let (a, b) = (new_ticket().expect("a"), new_ticket().expect("b"));
        assert_ne!(a, b);
        assert_eq!(a.len(), "sluice_ticket_".len() + 43);
    }
}
