//! Steps more than one requirement's scenarios share.

use anyhow::{Context, ensure};
use cucumber::{given, then, when};
use rust_decimal::Decimal;
use serde_json::Value;

use crate::{
    answer::{Answer, Spend, sse_events},
    prices::Usage,
    world::{Format, Registration, SluiceWorld, dec},
};

/// Run a step body written against `anyhow`, and fail the step with the whole error chain.
#[macro_export]
macro_rules! step {
    ($($body:tt)*) => {{
        let r: anyhow::Result<()> = async { $($body)* }.await;
        r.map_err(|e| format!("{e:#}"))
    }};
}

// ── Given ────────────────────────────────────────────────────────────────────────────────

/// A store sluice cannot reach. Before the cut, the scenario gets what a refusal needs to be
/// about: an agent whose key is in use, and a second attempt that is registered and has no key
/// (the subject of the admin steps that follow).
#[given(regex = r"^a budget store that cannot be reached$")]
async fn store_unreachable(w: &mut SluiceWorld) -> Result<(), String> {
    step! {
        let agent = w.agent().await?;
        if !w.scratch.contains_key("activated") {
            w.activate().await?;
            w.scratch.insert("activated".into(), Value::Bool(true));
        }
        let team = w.attempts.get(&agent.attempt).map(|a| a.team.clone()).context("agent team")?;
        let spare = w.next_id("att-spare");
        w.register(&spare, Registration::new(&team, dec("0.5"), "PT30M")).await?;
        w.subjects = vec![spare];
        w.cut_store().await?;
        Ok(())
    }
}

// ── When ─────────────────────────────────────────────────────────────────────────────────

#[when(regex = r"^the agent sends a Messages request$")]
async fn agent_sends_messages(w: &mut SluiceWorld) -> Result<(), String> {
    step! {
        let body = match w.pending_body.clone() {
            Some(b) => b,
            None => w.standard_body(Format::Messages).await?,
        };
        w.mark_provider().await;
        let a = w.agent_send(Format::Messages.path(), &body).await?;
        w.set_last(a);
        Ok(())
    }
}

// ── Then ─────────────────────────────────────────────────────────────────────────────────

#[then(
    regex = r"^(?:sluice|the core|the attempt edge|the trusted edge) answers (\d{3}) with the code `?([a-z_]+)`?$"
)]
async fn answers_with_code(w: &mut SluiceWorld, status: u16, code: String) -> Result<(), String> {
    step! {
        w.last()?.expect_error(status, &code)
    }
}

#[then(regex = r"^sluice answers 204$")]
async fn answers_204(w: &mut SluiceWorld) -> Result<(), String> {
    step! {
        ensure!(!w.answers.is_empty(), "no answer yet");
        for a in &w.answers {
            a.expect_status(204)?;
        }
        Ok(())
    }
}

#[then(regex = r"^the provider receives nothing$")]
async fn provider_receives_nothing(w: &mut SluiceWorld) -> Result<(), String> {
    step! {
        let got = w.provider_received_since_mark().await?;
        ensure!(
            got.is_empty(),
            "the provider received {} request(s): {:?}",
            got.len(),
            got.iter().map(|r| r.path.clone()).collect::<Vec<_>>()
        );
        Ok(())
    }
}

/// The agent's attempt spent, holds and counted exactly what it did before the When step.
pub async fn spend_unchanged(w: &mut SluiceWorld) -> anyhow::Result<()> {
    let agent = w.agent.clone().context("no agent")?;
    let now = w.spend(&agent.attempt).await?;
    let (spent, reserved, requests) = match &w.spend_snapshot {
        Some(s) => (s.spent, s.reserved, s.requests),
        None => (Default::default(), Default::default(), 0),
    };
    ensure!(
        now.spent == spent && now.reserved == reserved && now.requests == requests,
        "the key's spend changed: spent {spent} → {}, reserved {reserved} → {}, requests {requests} → {}",
        now.spent,
        now.reserved,
        now.requests
    );
    Ok(())
}

/// The headers an answer of sluice's own needs on the wire. Every other header an attempt VM
/// receives must be the provider's.
const TRANSPORT_HEADERS: &[&str] = &[
    "connection",
    "content-length",
    "content-type",
    "date",
    "transfer-encoding",
];

/// No answer carried a key into the attempt VM. The suite does not know the attempt key, so
/// besides searching for the provider keys it requires every model answer to be the provider's
/// byte for byte, and refuses every header that neither the provider sent nor HTTP needs.
pub async fn no_key_in_vm(w: &mut SluiceWorld, answers: &[Answer]) -> anyhow::Result<()> {
    let keys: Vec<String> = w.dep().await?.provider_keys.values().cloned().collect();
    let sent = w.mock().await?.answers().await?;
    for a in answers {
        let everything = format!("{:?}{}", a.headers, String::from_utf8_lossy(&a.body));
        for k in &keys {
            ensure!(
                !everything.contains(k.as_str()),
                "{} carried a provider key into the VM",
                a.what
            );
        }
        let same_body = || sent.iter().filter(|p| p.body == a.body);
        // The model list is sluice's own answer; every other answer is the provider's.
        if a.status == 200 && !a.what.contains("/v1/models") {
            ensure!(
                same_body().next().is_some(),
                "{} differs from every answer the provider sent",
                a.what
            );
        }
        for (name, value) in &a.headers {
            let providers = same_body().any(|p| {
                p.headers
                    .iter()
                    .any(|(k, v)| k.eq_ignore_ascii_case(name) && v == value)
            });
            ensure!(
                providers || TRANSPORT_HEADERS.contains(&name.as_str()),
                "{} carried a header of sluice's own into the VM: {name}",
                a.what
            );
        }
    }
    Ok(())
}

/// What a Messages stream had reported before it was cut: the usage of its `message_start`, at
/// `model`'s prices.
pub fn metered_before_cut(w: &SluiceWorld, model: &str, stream: &[u8]) -> anyhow::Result<Decimal> {
    let start = sse_events(stream)
        .into_iter()
        .find(|e| e.event.as_deref() == Some("message_start"))
        .context("the cut stream had no message_start")?;
    let v: Value = serde_json::from_str(&start.data)?;
    let tokens = |field: &str| {
        v.pointer(&format!("/message/usage/{field}"))
            .and_then(Value::as_u64)
            .with_context(|| format!("message_start reports no {field}: {v}"))
    };
    w.prices.cost(
        model,
        Usage {
            input: tokens("input_tokens")?,
            output: tokens("output_tokens")?,
            ..Usage::default()
        },
    )
}

/// Every connection the When step tried was refused: `connections` holds who tried it and what
/// came back.
#[then(regex = r"^the connection is refused before any request is read$")]
async fn connection_refused(w: &mut SluiceWorld) -> Result<(), String> {
    step! {
        let tried = w.scratch.get("connections").and_then(Value::as_array).cloned().unwrap_or_default();
        ensure!(!tried.is_empty(), "no connection was tried");
        for t in &tried {
            let (who, outcome) = (t[0].as_str().unwrap_or("?"), t[1].as_str().unwrap_or_default());
            ensure!(!outcome.is_empty() && !outcome.starts_with("ANSWERED"), "a caller with {who} was served: {outcome}");
        }
        Ok(())
    }
}

#[then(regex = r"^the key's spend is unchanged$")]
async fn key_spend_unchanged(w: &mut SluiceWorld) -> Result<(), String> {
    step! { spend_unchanged(w).await }
}

#[then(regex = r"^sluice reserves the request and sends it to the provider$")]
async fn reserves_and_sends(w: &mut SluiceWorld) -> Result<(), String> {
    step! {
        w.last()?.expect_status(200)?;
        let got = w.provider_received_since_mark().await?;
        let n = got.iter().filter(|r| r.is_inference()).count();
        ensure!(n == 1, "the provider received {n} model requests, expected 1");
        let agent = w.agent.clone().context("no agent")?;
        let s: Spend = w.spend(&agent.attempt).await?;
        ensure!(s.spent > rust_decimal::Decimal::ZERO, "nothing was charged: {}", s.raw);
        Ok(())
    }
}
