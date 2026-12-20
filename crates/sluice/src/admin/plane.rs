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
        connection::Store,
    },
};

/// How long the store may take over one call. A call that takes longer is refused as if the
/// store could not be reached.
const STORE_WITHIN: Duration = Duration::from_secs(5);

pub struct Admin {
    pub config: CoreConfig,
    pub prices: PriceTable,
    pub store: Store,
}

/// A call as it came in, in order or not: what the admin log keeps of it.
struct Received<'a> {
    caller: &'a str,
    operation: Operation,
    /// The identifier in the path.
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
        // What the log can hold: the identifier, or else what was sent in its place.
        let target = match &id {
            Some(id) if fits_the_store(id) => id.as_ref(),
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
        let received = Received {
            caller: &caller,
            operation,
            target,
            body,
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
        let body = limited.collect().await.map_err(|e| {
            refused(format!(
                "the body could not be read, or is larger than {limit} bytes: {e}"
            ))
        })?;
        serde_json::from_slice(&body.to_bytes())
            .map_err(|e| refused(format!("the body is no JSON: {e}")))
    }

    /// Check all of a request that can be checked without the store.
    fn check(&self, operation: Operation, target: &str, body: &Value) -> Result<Asked, Refusal> {
        let currency = &self.prices.currency;
        Ok(match operation {
            Operation::PutTeam => {
                Asked::PutTeam(request::team(target, body, &self.config, &self.prices)?)
            }
            Operation::RegisterAttempt => Asked::Register(
                request::new_attempt_id(target)?,
                request::registration(body, currency)?,
            ),
            Operation::CreateTicket => {
                let ticket = request::ticket(body, &self.config)?;
                Asked::Ticket(request::known_attempt_id(target)?, ticket)
            }
            Operation::GetAttemptSpend => Asked::Spend(request::known_attempt_id(target)?),
            Operation::RevokeAttemptKey => Asked::Revoke(request::known_attempt_id(target)?),
        })
    }

    /// Do what was asked and write it down, in one transaction.
    async fn run(&self, received: &Received<'_>, asked: Result<Asked, Refusal>) -> Result<Done> {
        let mut connection = self.store.connection().await?;
        let tx = connection.transaction().await?;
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
