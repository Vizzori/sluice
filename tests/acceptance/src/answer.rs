//! What sluice answered, and the checks the contract puts on it.

use std::collections::BTreeMap;

use anyhow::{Context, Result, bail, ensure};
use rust_decimal::Decimal;
use serde_json::Value;

/// One HTTP answer, read whole.
#[derive(Debug, Clone)]
pub struct Answer {
    pub what: String,
    pub status: u16,
    pub headers: BTreeMap<String, String>,
    pub body: Vec<u8>,
}

/// The error types the contract's `Error` schema allows.
const ERROR_TYPES: &[&str] = &[
    "invalid_request_error",
    "authentication_error",
    "permission_error",
    "not_found_error",
    "conflict_error",
    "budget_exceeded",
    "rate_limit_error",
    "provider_error",
    "unavailable_error",
];

impl Answer {
    pub async fn read(what: impl Into<String>, res: reqwest::Response) -> Result<Self> {
        let status = res.status().as_u16();
        let headers = res
            .headers()
            .iter()
            .map(|(k, v)| {
                (
                    k.as_str().to_ascii_lowercase(),
                    String::from_utf8_lossy(v.as_bytes()).into_owned(),
                )
            })
            .collect();
        let body = res.bytes().await?.to_vec();
        Ok(Self {
            what: what.into(),
            status,
            headers,
            body,
        })
    }

    pub fn text(&self) -> String {
        let t = String::from_utf8_lossy(&self.body);
        match t.char_indices().nth(600) {
            Some((end, _)) => format!("{}…", t.split_at(end).0),
            None => t.into_owned(),
        }
    }

    pub fn json(&self) -> Result<Value> {
        serde_json::from_slice(&self.body).with_context(|| {
            format!(
                "{} answered a body that is not JSON: {}",
                self.what,
                self.text()
            )
        })
    }

    pub fn header(&self, name: &str) -> Option<&str> {
        self.headers
            .get(&name.to_ascii_lowercase())
            .map(String::as_str)
    }

    pub fn expect_status(&self, expected: u16) -> Result<()> {
        ensure!(
            self.status == expected,
            "{} answered {}, expected {expected}: {}",
            self.what,
            self.status,
            self.text()
        );
        Ok(())
    }

    /// The answer is the contract's refusal: this status, an `Error` body with this code, and
    /// for `rate_limited` a `Retry-After` of at least one second.
    pub fn expect_error(&self, status: u16, code: &str) -> Result<()> {
        self.expect_status(status)?;
        let body = self.json()?;
        let got_code = body.get("code").and_then(Value::as_str);
        ensure!(
            got_code == Some(code),
            "{} answered {status} with the code {got_code:?}, expected {code:?}: {}",
            self.what,
            self.text()
        );
        let ty = body.get("type").and_then(Value::as_str).unwrap_or("");
        ensure!(
            ERROR_TYPES.contains(&ty),
            "{}: the error type {ty:?} is not one the contract allows",
            self.what
        );
        ensure!(
            body.get("message").and_then(Value::as_str).is_some(),
            "{}: the error has no message",
            self.what
        );
        if code == "rate_limited" {
            let retry = self
                .header("retry-after")
                .with_context(|| format!("{}: 429 without a Retry-After header", self.what))?;
            let secs: u64 = retry
                .trim()
                .parse()
                .with_context(|| format!("Retry-After {retry:?} is not a number of seconds"))?;
            ensure!(secs >= 1, "Retry-After is {secs}, below one second");
        }
        Ok(())
    }

    pub fn retry_after(&self) -> Result<u64> {
        Ok(self
            .header("retry-after")
            .context("no Retry-After")?
            .trim()
            .parse()?)
    }
}

/// One Server-Sent Event: its `event:` name, if any, and its data.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct SseEvent {
    pub event: Option<String>,
    pub data: String,
}

/// Split an SSE body into its events, in order.
pub fn sse_events(body: &[u8]) -> Vec<SseEvent> {
    let text = String::from_utf8_lossy(body).replace("\r\n", "\n");
    text.split("\n\n")
        .filter_map(|block| {
            let mut event = None;
            let mut data = Vec::new();
            for line in block.lines() {
                if let Some(v) = line.strip_prefix("event:") {
                    event = Some(v.trim().to_string());
                } else if let Some(v) = line.strip_prefix("data:") {
                    data.push(v.trim_start().to_string());
                }
            }
            (event.is_some() || !data.is_empty()).then(|| SseEvent {
                event,
                data: data.join("\n"),
            })
        })
        .collect()
}

/// A Money object of the contract, read exactly.
pub fn money(v: &Value, field: &str) -> Result<Decimal> {
    let m = v.get(field).with_context(|| format!("no {field} in {v}"))?;
    let amount = m
        .get("amount")
        .and_then(Value::as_str)
        .with_context(|| format!("{field}.amount is not a string: {m}"))?;
    let currency = m.get("currency").and_then(Value::as_str).unwrap_or("");
    if currency.len() != 3 || !currency.chars().all(|c| c.is_ascii_uppercase()) {
        bail!("{field}.currency {currency:?} is not an ISO 4217 code");
    }
    Ok(amount.parse()?)
}

/// An `AttemptSpend` of the contract.
#[derive(Debug, Clone, PartialEq)]
pub struct Spend {
    pub state: String,
    pub team: String,
    pub budget: Decimal,
    pub spent: Decimal,
    pub reserved: Decimal,
    pub final_: bool,
    pub requests: u64,
    pub tokens: BTreeMap<String, u64>,
    pub raw: Value,
}

impl Spend {
    pub fn parse(v: Value) -> Result<Self> {
        let tokens = v
            .get("tokens")
            .and_then(Value::as_object)
            .map(|o| {
                o.iter()
                    .filter_map(|(k, v)| v.as_u64().map(|n| (k.clone(), n)))
                    .collect()
            })
            .unwrap_or_default();
        Ok(Self {
            state: v
                .get("state")
                .and_then(Value::as_str)
                .context("AttemptSpend without state")?
                .to_string(),
            team: v
                .get("teamId")
                .and_then(Value::as_str)
                .context("AttemptSpend without teamId")?
                .to_string(),
            budget: money(&v, "budget")?,
            spent: money(&v, "spent")?,
            reserved: money(&v, "reserved")?,
            final_: v
                .get("final")
                .and_then(Value::as_bool)
                .context("AttemptSpend without final")?,
            requests: v.get("requests").and_then(Value::as_u64).unwrap_or(0),
            tokens,
            raw: v,
        })
    }

    pub fn token(&self, class: &str) -> u64 {
        self.tokens.get(class).copied().unwrap_or(0)
    }
}
