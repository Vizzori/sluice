//! The suite's client of sluice's mock provider (SLUICE-ARCH-MOCK). The mock serves the three
//! formats and `count_tokens` the way a provider does, and a control API under `/_mock/` that
//! the suite uses to script answers (hold, break, report another model or extra usage) and to
//! read what the provider received and what it sent. The control API is a test seam; its
//! contract is in `docs/design/test-seams.md`.

use std::collections::BTreeMap;

use anyhow::{Context, Result, bail};
use base64::Engine;
use serde::Deserialize;
use serde_json::{Value, json};

/// What the mock answers to `count_tokens` unless a script says otherwise.
pub const DEFAULT_COUNT: u64 = 1000;
/// The usage the mock reports unless a script says otherwise.
pub const DEFAULT_INPUT: u64 = 1000;
pub const DEFAULT_OUTPUT: u64 = 50;

#[derive(Clone)]
pub struct MockControl {
    base: String,
    client: reqwest::Client,
}

#[derive(Debug, Clone)]
pub struct MockRequest {
    pub seq: u64,
    pub route: String,
    pub path: String,
    pub headers: BTreeMap<String, String>,
    pub body: Vec<u8>,
}

impl MockRequest {
    pub fn json(&self) -> Result<Value> {
        serde_json::from_slice(&self.body).context("the provider received a body that is not JSON")
    }
    pub fn header(&self, name: &str) -> Option<&str> {
        self.headers
            .iter()
            .find(|(k, _)| k.eq_ignore_ascii_case(name))
            .map(|(_, v)| v.as_str())
    }
    pub fn is_inference(&self) -> bool {
        matches!(self.route.as_str(), "messages" | "responses" | "chat")
    }
}

#[derive(Debug, Clone)]
pub struct MockAnswer {
    pub seq: u64,
    pub request_seq: u64,
    pub status: u16,
    pub headers: BTreeMap<String, String>,
    pub body: Vec<u8>,
    pub complete: bool,
}

#[derive(Deserialize)]
struct RawRequest {
    seq: u64,
    route: String,
    path: String,
    headers: BTreeMap<String, String>,
    body: String,
}

#[derive(Deserialize)]
struct RawAnswer {
    seq: u64,
    request_seq: u64,
    status: u16,
    headers: BTreeMap<String, String>,
    body: String,
    complete: bool,
}

fn b64(s: &str) -> Result<Vec<u8>> {
    Ok(base64::engine::general_purpose::STANDARD.decode(s)?)
}

impl MockControl {
    pub fn new(base: String, client: reqwest::Client) -> Self {
        Self { base, client }
    }

    async fn call(
        &self,
        method: reqwest::Method,
        path: &str,
        body: Option<Value>,
    ) -> Result<Value> {
        let mut req = self.client.request(method, format!("{}{path}", self.base));
        if let Some(b) = body {
            req = req.json(&b);
        }
        let res = req
            .send()
            .await
            .with_context(|| format!("sluice's mock provider control API {path}"))?;
        let status = res.status();
        let text = res.text().await?;
        if !status.is_success() {
            bail!("sluice's mock provider control API answered {status} to {path}: {text}");
        }
        if text.trim().is_empty() {
            return Ok(Value::Null);
        }
        Ok(serde_json::from_str(&text)?)
    }

    /// Queue a scripted answer; returns the script's id.
    pub async fn script(&self, script: Value) -> Result<String> {
        let v = self
            .call(reqwest::Method::POST, "/_mock/script", Some(script))
            .await?;
        v.get("id")
            .and_then(Value::as_str)
            .map(str::to_string)
            .context("the mock gave no script id")
    }

    /// Let every answer the script holds go on.
    pub async fn release(&self, id: &str) -> Result<()> {
        self.call(reqwest::Method::POST, &format!("/_mock/release/{id}"), None)
            .await
            .map(|_| ())
    }

    pub async fn requests(&self) -> Result<Vec<MockRequest>> {
        let v = self
            .call(reqwest::Method::GET, "/_mock/requests", None)
            .await?;
        let raw: Vec<RawRequest> =
            serde_json::from_value(v.get("requests").cloned().unwrap_or(json!([])))?;
        raw.into_iter()
            .map(|r| {
                Ok(MockRequest {
                    seq: r.seq,
                    route: r.route,
                    path: r.path,
                    headers: r.headers,
                    body: b64(&r.body)?,
                })
            })
            .collect()
    }

    pub async fn answers(&self) -> Result<Vec<MockAnswer>> {
        let v = self
            .call(reqwest::Method::GET, "/_mock/answers", None)
            .await?;
        let raw: Vec<RawAnswer> =
            serde_json::from_value(v.get("answers").cloned().unwrap_or(json!([])))?;
        raw.into_iter()
            .map(|a| {
                Ok(MockAnswer {
                    seq: a.seq,
                    request_seq: a.request_seq,
                    status: a.status,
                    headers: a.headers,
                    body: b64(&a.body)?,
                    complete: a.complete,
                })
            })
            .collect()
    }
}
