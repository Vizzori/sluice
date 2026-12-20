//! SLUICE-PASS-THROUGH and SLUICE-REQUEST-CHECKS.

use std::time::Duration;

use anyhow::{Context, bail, ensure};
use cucumber::{given, then, when};
use serde_json::{Value, json};

use crate::{
    answer::{Answer, sse_events},
    deployment::{MAX_BODY_BYTES, PartName},
    step,
    world::{Format, Kind, SluiceWorld, TeamSpec, check, dec, read_run},
};

/// The one model request the provider received since the When step began.
async fn the_provider_request(w: &mut SluiceWorld) -> anyhow::Result<crate::mock::MockRequest> {
    let got: Vec<_> = w
        .provider_received_since_mark()
        .await?
        .into_iter()
        .filter(|r| r.is_inference())
        .collect();
    ensure!(
        got.len() == 1,
        "the provider received {} model requests, expected 1",
        got.len()
    );
    got.into_iter().next().context("no request")
}

/// The mock's answer to the request it received last.
async fn the_provider_answer(w: &mut SluiceWorld) -> anyhow::Result<crate::mock::MockAnswer> {
    let req = the_provider_request(w).await?;
    let answers = w.mock().await?.answers().await?;
    answers
        .into_iter()
        .find(|a| a.request_seq == req.seq)
        .context("the mock recorded no answer to the request")
}

// ── SLUICE-PASS-THROUGH ──────────────────────────────────────────────────────────────────

#[given(regex = r"^an attempt key of a team that may use an Anthropic model$")]
async fn key_of_anthropic_team(w: &mut SluiceWorld) -> Result<(), String> {
    step! {
        w.new_agent(Kind::Anthropic, dec("1"), Duration::from_secs(1800)).await?;
        Ok(())
    }
}

#[when(
    regex = r"^the agent sends a Messages request whose message content carries a nested field sluice has never seen$"
)]
async fn send_unknown_nested(w: &mut SluiceWorld) -> Result<(), String> {
    step! {
        let mut body = w.standard_body(Format::Messages).await?;
        body["messages"] = json!([{
            "role": "user",
            "content": [{
                "type": "text",
                "text": "Say hello.",
                "x_never_seen_by_sluice": {"nested": [1, 2, {"deeper": "kept as sent"}]}
            }]
        }]);
        w.scratch.insert("sent_body".into(), body.clone());
        w.mark_provider().await;
        let a = w.agent_send(Format::Messages.path(), &body).await?;
        w.set_last(a);
        Ok(())
    }
}

#[then(regex = r"^the provider receives the same request body the agent sent$")]
async fn provider_receives_same_body(w: &mut SluiceWorld) -> Result<(), String> {
    step! {
        w.last()?.expect_status(200)?;
        let sent = w.scratch.get("sent_body").cloned().context("nothing sent")?;
        let got = the_provider_request(w).await?.json()?;
        ensure!(got == sent, "the provider received\n{got}\nbut the agent sent\n{sent}");
        Ok(())
    }
}

#[then(regex = r"^the agent receives the provider's answer unchanged$")]
async fn agent_receives_answer_unchanged(w: &mut SluiceWorld) -> Result<(), String> {
    step! {
        let last = w.last()?.clone();
        last.expect_status(200)?;
        let answer = the_provider_answer(w).await?;
        ensure!(
            last.body == answer.body,
            "the agent received\n{}\nbut the provider answered\n{}",
            last.text(),
            String::from_utf8_lossy(&answer.body)
        );
        Ok(())
    }
}

#[given(regex = r"^a Responses request with `?stream`? set to true$")]
async fn responses_stream_request(w: &mut SluiceWorld) -> Result<(), String> {
    step! {
        w.new_agent(Kind::OpenAi, dec("1"), Duration::from_secs(1800)).await?;
        let mut body = w.standard_body(Format::Responses).await?;
        body["stream"] = json!(true);
        w.pending_body = Some(body);
        Ok(())
    }
}

#[when(regex = r"^the provider streams its answer$")]
async fn provider_streams(w: &mut SluiceWorld) -> Result<(), String> {
    step! {
        // The provider holds its stream after the first event until the client has read it, so a
        // gateway that collects the stream before it answers does not pass.
        let body = w.pending_body.clone().context("no request prepared")?;
        w.start_held(Format::Responses, true, Some(body)).await?;
        let run = w.release_all().await?.pop().context("no stream was sent")?;
        ensure!(!run.cut, "the stream was cut before its end");
        w.set_last(run.into_answer("stream /v1/responses (attempt edge)"));
        Ok(())
    }
}

#[then(regex = r"^the client receives every event as the provider sent it, in the same order$")]
async fn every_event_in_order(w: &mut SluiceWorld) -> Result<(), String> {
    step! {
        let last = w.last()?.clone();
        last.expect_status(200)?;
        let answers = w.mock().await?.answers().await?;
        let sent = answers.last().context("the provider sent no answer")?;
        let ours = sse_events(&last.body);
        let theirs = sse_events(&sent.body);
        ensure!(theirs.len() >= 3, "the provider's stream has {} events", theirs.len());
        ensure!(
            ours == theirs,
            "the client received {} events, the provider sent {}; first difference at {:?}",
            ours.len(),
            theirs.len(),
            ours.iter().zip(&theirs).position(|(a, b)| a != b)
        );
        Ok(())
    }
}

#[then(
    regex = r"^the last event the client receives is the provider's `?response\.completed`? with its usage$"
)]
async fn last_event_completed(w: &mut SluiceWorld) -> Result<(), String> {
    step! {
        let events = sse_events(&w.last()?.body);
        let last = events.last().context("the client received no event")?;
        let data: Value = serde_json::from_str(&last.data)?;
        ensure!(
            data.get("type").and_then(Value::as_str) == Some("response.completed"),
            "the last event is {:?}",
            data.get("type")
        );
        ensure!(
            data.pointer("/response/usage").is_some(),
            "response.completed carries no usage"
        );
        Ok(())
    }
}

#[given(regex = r"^a Messages request with an `?anthropic-beta`? header$")]
async fn messages_with_beta(w: &mut SluiceWorld) -> Result<(), String> {
    step! {
        w.new_agent(Kind::Anthropic, dec("1"), Duration::from_secs(1800)).await?;
        w.pending_headers = vec![("anthropic-beta".into(), "test-beta-2026-01-01,other-beta-2026-02-02".into())];
        Ok(())
    }
}

#[when(regex = r"^sluice sends the request on$")]
async fn sluice_sends_on(w: &mut SluiceWorld) -> Result<(), String> {
    step! {
        let body = w.standard_body(Format::Messages).await?;
        w.mark_provider().await;
        let a = w.agent_send(Format::Messages.path(), &body).await?;
        w.set_last(a);
        Ok(())
    }
}

#[then(regex = r"^the provider receives the same `?anthropic-beta`? header$")]
async fn provider_receives_beta(w: &mut SluiceWorld) -> Result<(), String> {
    step! {
        w.last()?.expect_status(200)?;
        let req = the_provider_request(w).await?;
        let sent = w.pending_headers.first().map(|(_, v)| v.clone()).unwrap_or_default();
        ensure!(
            req.header("anthropic-beta") == Some(sent.as_str()),
            "the provider received anthropic-beta {:?}, the agent sent {sent:?}",
            req.header("anthropic-beta")
        );
        ensure!(
            req.header("anthropic-version") == Some("2023-06-01"),
            "anthropic-version did not pass unchanged: {:?}",
            req.header("anthropic-version")
        );
        Ok(())
    }
}

#[given(regex = r"^a Chat Completions request whose reservation has been made$")]
async fn chat_request_reserved(w: &mut SluiceWorld) -> Result<(), String> {
    step! {
        let agent = w.new_agent(Kind::OpenAi, dec("1"), Duration::from_secs(1800)).await?;
        w.start_held(Format::Chat, false, None).await?;
        let s = w.spend(&agent.attempt).await?;
        ensure!(s.reserved > rust_decimal::Decimal::ZERO, "nothing is reserved while the provider holds its answer");
        Ok(())
    }
}

#[when(regex = r"^the provider cannot be reached$")]
async fn provider_unreachable(w: &mut SluiceWorld) -> Result<(), String> {
    step! {
        w.dep().await?.kill(PartName::Mock).await?;
        // The request in flight: the provider fails before it answers.
        let held = w.held.pop().context("no request in flight")?;
        let run = tokio::time::timeout(Duration::from_secs(20), held.task)
            .await
            .context("the request in flight got no answer within 20 s of the provider's failure")???;
        run.into_answer("POST /v1/chat/completions (in flight when the provider failed)")
            .expect_error(502, "provider_error")?;
        // The next one: the provider cannot be reached at all.
        let body = w.standard_body(Format::Chat).await?;
        let a = w.agent_send(Format::Chat.path(), &body).await?;
        w.set_last(a);
        Ok(())
    }
}

#[then(regex = r"^the request's reservation is released$")]
async fn reservation_released(w: &mut SluiceWorld) -> Result<(), String> {
    step! {
        let agent = w.agent.clone().context("no agent")?;
        let s = w.spend(&agent.attempt).await?;
        ensure!(s.reserved.is_zero(), "the attempt still holds {} reserved", s.reserved);
        ensure!(s.spent.is_zero(), "the failed request was charged {}", s.spent);
        Ok(())
    }
}

// ── SLUICE-REQUEST-CHECKS ────────────────────────────────────────────────────────────────

#[given(regex = r"^an attempt key of a team$")]
async fn key_of_a_team(w: &mut SluiceWorld) -> Result<(), String> {
    step! {
        // Both kinds: the outline sends Messages and Responses requests.
        w.ensure_team(Kind::OpenAi).await?;
        w.new_agent(Kind::Anthropic, dec("1"), Duration::from_secs(1800)).await?;
        Ok(())
    }
}

#[given(regex = r"^an attempt key of a team that may use two models$")]
async fn key_of_two_model_team(w: &mut SluiceWorld) -> Result<(), String> {
    step! {
        w.new_agent(Kind::OpenAi, dec("1"), Duration::from_secs(1800)).await?;
        let team = w.team("team-o")?;
        ensure!(team.models.len() == 2, "fixture: the team has {} models", team.models.len());
        Ok(())
    }
}

/// A body of `format` that breaks the rule named in the scenario's words.
fn breaking_body(format: Format, model: &str, breaks: &str) -> anyhow::Result<Value> {
    let mut b = format.body(model);
    match breaks.trim() {
        "carries a top-level field `api_base`" => {
            b["api_base"] = json!("https://example.invalid/");
        }
        "asks for the web search tool" => {
            b["tools"] =
                json!([{"type": "web_search_20250305", "name": "web_search", "max_uses": 3}]);
        }
        "carries `mcp_servers`" => {
            b["mcp_servers"] =
                json!([{"type": "url", "url": "https://example.invalid/mcp", "name": "x"}]);
        }
        "asks for the `mcp` tool" => {
            b["tools"] = json!([{"type": "mcp", "server_label": "x", "server_url": "https://example.invalid/mcp"}]);
        }
        "is larger than the size limit" => {
            let filler = "a".repeat(MAX_BODY_BYTES + 1024);
            b["messages"] = json!([{"role": "user", "content": filler}]);
        }
        "carries an image given by its URL" => {
            b["messages"] = json!([{
                "role": "user",
                "content": [
                    {"type": "image", "source": {"type": "url", "url": "https://example.invalid/cat.png"}},
                    {"type": "text", "text": "What is this?"}
                ]
            }]);
        }
        other => bail!("the suite has no request that {other:?}"),
    }
    Ok(b)
}

#[when(regex = r"^the agent sends a (Messages|Responses|Chat Completions) request that (.+)$")]
async fn send_request_that(
    w: &mut SluiceWorld,
    format: String,
    breaks: String,
) -> Result<(), String> {
    step! {
        let format = Format::parse(&format)?;
        let body = match breaks.as_str() {
            "names a third model" => format.body("mock-gpt-c"),
            "names the second" => format.body("mock-claude-b"),
            _ => {
                let model = match format.kind() {
                    Kind::Anthropic => "mock-claude-a",
                    Kind::OpenAi => "mock-gpt-a",
                };
                breaking_body(format, model, &breaks)?
            }
        };
        // A Responses request goes from an agent of a team on the OpenAI provider.
        if format.kind() != w.agent().await?.kind {
            w.new_agent(format.kind(), dec("1"), Duration::from_secs(1800)).await?;
        }
        w.snapshot_spend().await?;
        w.mark_provider().await;
        let a = w.agent_send(format.path(), &body).await?;
        w.set_last(a);
        Ok(())
    }
}

#[given(regex = r"^a team with an output-token cap$")]
async fn team_with_cap(w: &mut SluiceWorld) -> Result<(), String> {
    step! {
        for kind in [Kind::Anthropic, Kind::OpenAi] {
            let id = match kind { Kind::Anthropic => "team-a", Kind::OpenAi => "team-o" };
            let mut spec = TeamSpec::new(id, kind);
            spec.max_tokens = 64;
            w.put_team(spec).await?;
        }
        Ok(())
    }
}

#[when(regex = r"^the agent sends a Responses request without `?max_output_tokens`?$")]
async fn responses_without_limit(w: &mut SluiceWorld) -> Result<(), String> {
    step! {
        w.new_agent(Kind::OpenAi, dec("1"), Duration::from_secs(1800)).await?;
        let mut body = w.standard_body(Format::Responses).await?;
        body.as_object_mut().context("body")?.remove("max_output_tokens");
        w.scratch.insert("sent_body".into(), body.clone());
        w.scratch.insert("format".into(), json!("responses"));
        w.mark_provider().await;
        let a = w.agent_send(Format::Responses.path(), &body).await?;
        w.set_last(a);
        Ok(())
    }
}

#[when(regex = r"^the agent sends a Messages request whose `?max_tokens`? is above the cap$")]
async fn messages_above_cap(w: &mut SluiceWorld) -> Result<(), String> {
    step! {
        w.new_agent(Kind::Anthropic, dec("1"), Duration::from_secs(1800)).await?;
        let mut body = w.standard_body(Format::Messages).await?;
        body["max_tokens"] = json!(5000);
        w.scratch.insert("sent_body".into(), body.clone());
        w.mark_provider().await;
        let a = w.agent_send(Format::Messages.path(), &body).await?;
        w.set_last(a);
        Ok(())
    }
}

#[then(
    regex = r"^the provider receives the request with `?(max_output_tokens|max_tokens)`? equal to the team's cap$"
)]
async fn provider_receives_cap(w: &mut SluiceWorld, field: String) -> Result<(), String> {
    step! {
        w.last()?.expect_status(200)?;
        let got = the_provider_request(w).await?.json()?;
        ensure!(
            got.get(&field).and_then(Value::as_u64) == Some(64),
            "the provider received {field} = {:?}, the team's cap is 64",
            got.get(&field)
        );
        // Everything else passes unchanged.
        let mut sent = w.scratch.get("sent_body").cloned().context("nothing sent")?;
        sent[&field] = json!(64);
        ensure!(got == sent, "the provider received\n{got}\nexpected\n{sent}");
        Ok(())
    }
}

/// The reservation a held Responses request holds while the provider holds its answer.
async fn reserved_while_held(
    w: &mut SluiceWorld,
    body: Value,
) -> anyhow::Result<rust_decimal::Decimal> {
    let agent = w.agent.clone().context("no agent")?;
    w.start_held(Format::Responses, false, Some(body)).await?;
    let s = w.spend(&agent.attempt).await?;
    let runs = w.release_all().await?;
    for r in runs {
        check(r.status == 200, || {
            format!("a held request answered {}", r.status)
        })?;
    }
    w.spend_until(&agent.attempt, 10, "nothing reserved", |s| {
        s.reserved.is_zero()
    })
    .await?;
    Ok(s.reserved)
}

#[then(regex = r"^the request's reservation is made from that cap$")]
async fn reservation_from_cap(w: &mut SluiceWorld) -> Result<(), String> {
    step! {
        let base = w.scratch.get("sent_body").cloned().context("nothing sent")?;
        let without = reserved_while_held(w, base.clone()).await?;
        let mut at_cap = base.clone();
        at_cap["max_output_tokens"] = json!(64);
        let explicit = reserved_while_held(w, at_cap).await?;
        let mut below = base;
        below["max_output_tokens"] = json!(16);
        let lower = reserved_while_held(w, below).await?;
        ensure!(without > rust_decimal::Decimal::ZERO, "nothing was reserved for the request");
        ensure!(
            without == explicit,
            "without a limit sluice reserved {without}; with the cap given explicitly, {explicit}"
        );
        ensure!(lower < explicit, "a lower limit reserved {lower}, not less than {explicit}");
        Ok(())
    }
}

/// Send a stream through the attempt edge and read it whole.
pub async fn agent_stream(
    w: &mut SluiceWorld,
    format: Format,
    mut body: Value,
) -> anyhow::Result<Answer> {
    body["stream"] = json!(true);
    let agent = w.agent().await?;
    let dep = w.dep().await?;
    let client = dep.vm_client(agent.source)?;
    let mut req = client
        .post(format!("{}{}", dep.attempt_edge_base(), format.path()))
        .json(&body);
    req = match format {
        Format::Messages => req
            .header("x-api-key", &agent.ticket)
            .header("anthropic-version", "2023-06-01"),
        _ => req.bearer_auth(&agent.ticket),
    };
    Ok(read_run(req)
        .await?
        .into_answer(format!("stream {}", format.path())))
}
