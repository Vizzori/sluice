//! Answering an admin call. Every call is one transaction that ends with its entry in the admin
//! log, so no call is answered that is not on record.

use std::{sync::Arc, time::Duration};

use anyhow::{Result, anyhow};
use http_body_util::{BodyExt, Limited};
use hyper::{Request, Response, body::Incoming};
use percent_encoding::percent_decode_str;
use serde_json::{Value, json};

use super::{
    calls::{Asked, Call, Done},
    request,
    route::{Operation, route},
};
use crate::{
    config::CoreConfig,
    kernel::{ids::fits_the_store, log},
    net::http::{Body, Code, Peer, Refusal, empty_response, json_response},
    prices::PriceTable,
    store::{
        admin_log::{AdminEntry, log_admin_call},
        connection::{Store, begin},
    },
};

/// How long the store may take over one call. A call that takes longer is refused as if the
/// store could not be reached.
const STORE_WITHIN: Duration = Duration::from_secs(5);
/// How long a client may take to send the body of a call.
const BODY_WITHIN: Duration = Duration::from_secs(10);

pub struct Admin {
    pub config: CoreConfig,
    pub prices: PriceTable,
    pub store: Store,
}

/// A call as it came in, in order or not: what the admin log keeps of it.
struct Received<'a> {
    caller: &'a str,
    operation: Operation,
    /// The identifier in the path, if what was sent there is text.
    id: Option<&'a str>,
    /// What the log calls it: the identifier, or else what was sent in its place. Never an
    /// identifier itself then: `a%00b` as it was sent is what `a%2500b` means.
    target: &'a str,
    body: Option<Value>,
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
        let id = id.as_deref();
        let target = id.filter(|id| fits_the_store(id)).unwrap_or(raw_id);
        let (body, unread) = if operation.has_body() {
            match self.read_body(request).await {
                Ok(body) => (Some(body), None),
                Err(refusal) => (None, Some(refusal)),
            }
        } else {
            (None, None)
        };
        let received = Received {
            caller: &caller,
            operation,
            id,
            target,
            body,
        };
        let asked = match unread {
            Some(refusal) => Err(refusal),
            None => self.check(&received),
        };
        let done = tokio::time::timeout(STORE_WITHIN, self.run(&received, asked))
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
        let Ok(body) = tokio::time::timeout(BODY_WITHIN, limited.collect()).await else {
            let within = BODY_WITHIN.as_secs();
            return Err(refused(format!("the body took longer than {within} s")));
        };
        let body = body.map_err(|e| {
            refused(format!(
                "the body could not be read, or is larger than {limit} bytes: {e}"
            ))
        })?;
        serde_json::from_slice(&body.to_bytes())
            .map_err(|e| refused(format!("the body is no JSON: {e}")))
    }

    /// Check all of a request that can be checked without the store.
    fn check(&self, received: &Received<'_>) -> Result<Asked, Refusal> {
        let body = received.body.as_ref().unwrap_or(&Value::Null);
        let id = received.id;
        let known = || request::known_attempt_id(id, received.target);
        Ok(match received.operation {
            Operation::PutTeam => {
                Asked::PutTeam(request::team(id, body, &self.config, &self.prices)?)
            }
            Operation::RegisterAttempt => Asked::Register(
                request::new_attempt_id(id)?,
                request::registration(body, &self.prices.currency)?,
            ),
            Operation::CreateTicket => {
                let ticket = request::ticket(body, &self.config)?;
                Asked::Ticket(known()?, ticket)
            }
            Operation::GetAttemptSpend => Asked::Spend(known()?),
            Operation::RevokeAttemptKey => Asked::Revoke(known()?),
        })
    }

    /// Do what was asked and write it down, in one transaction.
    async fn run(&self, received: &Received<'_>, asked: Result<Asked, Refusal>) -> Result<Done> {
        let mut connection = self.store.connection().await?;
        let tx = begin(&mut connection).await?;
        let call = Call {
            tx: &tx,
            store: &self.store,
            currency: &self.prices.currency,
        };
        let done = match asked {
            Ok(asked) => call.run(asked).await?,
            Err(refusal) => Done::refused(refusal, None),
        };
        let entry = AdminEntry {
            caller: received.caller,
            operation: received.operation.as_str(),
            target: received.target,
            request: received.body.as_ref(),
            status: done.status().as_u16(),
            code: done.answer.as_ref().err().map(|r| r.code.as_str()),
            before: done.before.as_ref(),
            after: done.after.as_ref(),
        };
        log_admin_call(&tx, &entry).await?;
        tx.commit().await?;
        Ok(done)
    }
}
