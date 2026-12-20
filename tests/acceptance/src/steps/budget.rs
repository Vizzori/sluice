//! SLUICE-TOKEN-COUNT, SLUICE-MODEL-LIST and SLUICE-BUDGET-REFUSAL.

use std::time::Duration;

use anyhow::{Context, bail, ensure};
use cucumber::{given, then, when};
use serde_json::{Value, json};

use crate::{
    deployment::PartName,
    mock::DEFAULT_COUNT,
    step,
    world::{Caller, Format, Kind, SluiceWorld, TeamSpec, dec, model_ids},
};

/// Make the agent's key unable to cover one more standard Messages request: an attempt budget
/// that covers one reservation, and one request that spends part of it.
async fn spend_down(w: &mut SluiceWorld) -> anyhow::Result<()> {
    w.ensure_team(Kind::Anthropic).await?;
    let ceiling = w
        .prices
        .reservation_ceiling("mock-claude-a", DEFAULT_COUNT, 100)?;
    w.new_agent(
        Kind::Anthropic,
        ceiling * dec("1.05"),
        Duration::from_secs(1800),
    )
    .await?;
    w.activate().await?;
    let body = w.standard_body(Format::Messages).await?;
    let a = w.agent_send(Format::Messages.path(), &body).await?;
    a.expect_error(422, "budget_exceeded")
        .context("fixture: the key's budget should now be spent")?;
    w.snapshot_spend().await
}

/// An agent whose key was used once, and then revoked.
async fn revoked_key(w: &mut SluiceWorld) -> anyhow::Result<()> {
    let agent = w.agent().await?;
    w.activate().await?;
    w.revoke(&agent.attempt).await?;
    w.snapshot_spend().await
}

/// An agent whose key passed its `keyExpiresAt` after one use.
async fn expired_key(w: &mut SluiceWorld) -> anyhow::Result<()> {
    w.new_agent(Kind::Anthropic, dec("1"), Duration::from_secs(4))
        .await?;
    w.activate().await?;
    tokio::time::sleep(Duration::from_secs(5)).await;
    w.snapshot_spend().await
}

// ── SLUICE-TOKEN-COUNT ───────────────────────────────────────────────────────────────────

#[given(regex = r"^an attempt key whose budget is fully spent$")]
async fn key_budget_spent(w: &mut SluiceWorld) -> Result<(), String> {
    step! { spend_down(w).await }
}

#[given(regex = r"^a request that carries a top-level field outside the allowlist$")]
async fn request_outside_allowlist(w: &mut SluiceWorld) -> Result<(), String> {
    step! {
        w.agent().await?;
        let mut b = w.standard_body(Format::Messages).await?;
        b["api_base"] = json!("https://example.invalid/");
        w.pending_body = Some(b);
        Ok(())
    }
}

#[given(regex = r"^an attempt key that was revoked$")]
async fn key_was_revoked(w: &mut SluiceWorld) -> Result<(), String> {
    step! { revoked_key(w).await }
}

#[given(regex = r"^a request that names a model outside the team's models$")]
async fn request_outside_models(w: &mut SluiceWorld) -> Result<(), String> {
    step! {
        w.agent().await?;
        let b = Format::Messages.body("mock-claude-c");
        w.pending_body = Some(b);
        Ok(())
    }
}

#[given(regex = r"^an attempt key that has used its requests for the minute$")]
async fn key_used_requests(w: &mut SluiceWorld) -> Result<(), String> {
    step! {
        let mut spec = TeamSpec::new("team-a", Kind::Anthropic);
        spec.requests_per_minute = 1;
        w.put_team(spec).await?;
        w.new_agent(Kind::Anthropic, dec("1"), Duration::from_secs(1800)).await?;
        let body = w.standard_body(Format::Messages).await?;
        let a = w.agent_send("/v1/messages/count_tokens", &body).await?;
        a.expect_status(200).context("fixture: the minute's one request must pass")?;
        Ok(())
    }
}

#[given(regex = r"^a provider that cannot be reached$")]
async fn provider_cannot_be_reached(w: &mut SluiceWorld) -> Result<(), String> {
    step! {
        w.agent().await?;
        w.activate().await?;
        w.dep().await?.kill(PartName::Mock).await?;
        Ok(())
    }
}

#[when(regex = r"^the agent asks to count the input tokens of a Messages request$")]
async fn agent_counts(w: &mut SluiceWorld) -> Result<(), String> {
    step! {
        let body = match w.pending_body.clone() {
            Some(b) => b,
            None => w.standard_body(Format::Messages).await?,
        };
        w.mark_provider().await;
        let a = w.agent_send("/v1/messages/count_tokens", &body).await?;
        w.set_last(a);
        Ok(())
    }
}

#[then(regex = r"^sluice answers with the provider's count$")]
async fn answers_providers_count(w: &mut SluiceWorld) -> Result<(), String> {
    step! {
        let last = w.last()?.clone();
        last.expect_status(200)?;
        let got = last.json()?;
        let requests = w.provider_received_since_mark().await?;
        let count = requests.iter().find(|r| r.route == "count_tokens").context("the provider was not asked to count")?;
        let answers = w.mock().await?.answers().await?;
        let theirs = answers.iter().find(|a| a.request_seq == count.seq).context("no count answer")?;
        let theirs: Value = serde_json::from_slice(&theirs.body)?;
        ensure!(got == theirs, "sluice answered {got}, the provider counted {theirs}");
        ensure!(got.get("input_tokens").and_then(Value::as_u64).is_some(), "no input_tokens in {got}");
        Ok(())
    }
}

// ── SLUICE-MODEL-LIST ────────────────────────────────────────────────────────────────────

#[given(regex = r"^a team that may use two models of a provider that offers many$")]
async fn team_two_of_many(w: &mut SluiceWorld) -> Result<(), String> {
    step! {
        let offered = w.prices.models.values().filter(|m| m.format == "anthropic").count();
        ensure!(offered > 2, "fixture: the provider offers only {offered} models");
        w.ensure_team(Kind::Anthropic).await?;
        Ok(())
    }
}

#[when(regex = r"^the agent lists the models with an attempt key of that team$")]
async fn agent_lists_models(w: &mut SluiceWorld) -> Result<(), String> {
    step! {
        w.new_agent(Kind::Anthropic, dec("1"), Duration::from_secs(1800)).await?;
        w.mark_provider().await;
        let a = w.agent_get("/v1/models").await?;
        w.set_last(a);
        Ok(())
    }
}

#[then(regex = r"^the answer holds exactly those two models$")]
async fn holds_exactly_two(w: &mut SluiceWorld) -> Result<(), String> {
    step! {
        let last = w.last()?.clone();
        last.expect_status(200)?;
        let mut want = w.team("team-a")?.models.clone();
        want.sort();
        let got = model_ids(&last.json()?)?;
        ensure!(got == want, "sluice listed {got:?}, the team may use {want:?}");
        let asked = w.provider_received_since_mark().await?;
        ensure!(asked.is_empty(), "sluice asked the provider for the list");
        Ok(())
    }
}

#[given(regex = r"^a trusted caller that names no team in `?Sluice-Team`?$")]
async fn trusted_no_team(w: &mut SluiceWorld) -> Result<(), String> {
    step! {
        w.ensure_team(Kind::Anthropic).await?;
        let id = w.dep().await?.pki.plow_core_client.clone();
        w.caller = Some(Caller { identity: Some(id), team: None });
        Ok(())
    }
}

#[given(regex = r"^a trusted caller that names a team sluice does not hold$")]
async fn trusted_unknown_team(w: &mut SluiceWorld) -> Result<(), String> {
    step! {
        w.ensure_team(Kind::Anthropic).await?;
        let id = w.dep().await?.pki.plow_core_client.clone();
        w.caller = Some(Caller { identity: Some(id), team: Some("team-nobody-holds".into()) });
        Ok(())
    }
}

#[when(regex = r"^the caller lists the models$")]
async fn caller_lists(w: &mut SluiceWorld) -> Result<(), String> {
    step! {
        let a = if w.caller.is_some() {
            w.trusted_send(reqwest::Method::GET, "/v1/models", None).await?
        } else {
            w.agent_get("/v1/models").await?
        };
        w.set_last(a);
        Ok(())
    }
}

// ── SLUICE-BUDGET-REFUSAL ────────────────────────────────────────────────────────────────

#[given(regex = r"^an attempt key and (.+)$")]
async fn key_and_state(w: &mut SluiceWorld, state: String) -> Result<(), String> {
    step! {
        match state.as_str() {
            "a key budget that cannot cover the request's reservation" => {
                w.new_agent(Kind::Anthropic, dec("0.0001"), Duration::from_secs(1800)).await?;
                w.snapshot_spend().await?;
            }
            "a team monthly budget that cannot cover the request's reservation" => {
                w.new_agent(Kind::Anthropic, dec("1"), Duration::from_secs(1800)).await?;
                let mut spec = w.team("team-a")?.clone();
                spec.budget = dec("0.0001");
                w.put_team(spec).await?;
                w.snapshot_spend().await?;
            }
            "as many requests of the key in flight as its concurrency limit allows" => {
                let mut spec = TeamSpec::new("team-a", Kind::Anthropic);
                spec.concurrency = 1;
                w.put_team(spec).await?;
                w.new_agent(Kind::Anthropic, dec("1"), Duration::from_secs(1800)).await?;
                w.start_held(Format::Messages, true, None).await?;
            }
            "a key that has used its tokens for the minute" => {
                let mut spec = TeamSpec::new("team-a", Kind::Anthropic);
                spec.tokens_per_minute = 1100;
                w.put_team(spec).await?;
                w.new_agent(Kind::Anthropic, dec("1"), Duration::from_secs(1800)).await?;
                // One request of 1000 input tokens (the mock's count and usage) and up to 100
                // output tokens fills the minute. A second one does not fit on its output limit
                // alone, whether the minute is counted by reservation (1100) or by metered usage
                // (1050), so sluice can refuse it without asking the provider to count its input.
                w.activate().await?;
            }
            "a budget store that cannot be reached" => {
                w.new_agent(Kind::Anthropic, dec("1"), Duration::from_secs(1800)).await?;
                w.activate().await?;
                w.cut_store().await?;
            }
            "a key that was revoked" => {
                revoked_key(w).await?;
            }
            "a key past its time to live" => {
                expired_key(w).await?;
            }
            other => bail!("the suite has no state {other:?}"),
        }
        Ok(())
    }
}

#[given(
    regex = r"^an attempt key that was answered 429 because its requests in flight reached its concurrency limit$"
)]
async fn answered_429(w: &mut SluiceWorld) -> Result<(), String> {
    step! {
        let mut spec = TeamSpec::new("team-a", Kind::Anthropic);
        spec.concurrency = 1;
        w.put_team(spec).await?;
        w.new_agent(Kind::Anthropic, dec("1"), Duration::from_secs(1800)).await?;
        w.start_held(Format::Messages, true, None).await?;
        let body = w.standard_body(Format::Messages).await?;
        let a = w.agent_send(Format::Messages.path(), &body).await?;
        a.expect_error(429, "rate_limited").context("fixture: the second request must be answered 429")?;
        w.scratch.insert("retry_after".into(), json!(a.retry_after()?));
        w.scratch.insert("sent_body".into(), body);
        Ok(())
    }
}

#[given(regex = r"^one of those requests has since finished$")]
async fn one_finished(w: &mut SluiceWorld) -> Result<(), String> {
    step! {
        let runs = w.release_all().await?;
        ensure!(runs.iter().all(|r| r.status == 200), "fixture: the held request failed");
        Ok(())
    }
}

#[when(regex = r"^the agent sends the same request again after the `?Retry-After`? delay$")]
async fn same_again_after_delay(w: &mut SluiceWorld) -> Result<(), String> {
    step! {
        let secs = w.scratch.get("retry_after").and_then(Value::as_u64).context("no Retry-After")?;
        tokio::time::sleep(Duration::from_secs(secs)).await;
        let body = w.scratch.get("sent_body").cloned().context("nothing sent")?;
        w.mark_provider().await;
        let a = w.agent_send(Format::Messages.path(), &body).await?;
        w.set_last(a);
        Ok(())
    }
}

#[given(regex = r"^an attempt key that was answered 422 with the code `?budget_exceeded`?$")]
async fn answered_422(w: &mut SluiceWorld) -> Result<(), String> {
    step! {
        w.new_agent(Kind::Anthropic, dec("0.0001"), Duration::from_secs(1800)).await?;
        let body = w.standard_body(Format::Messages).await?;
        let a = w.agent_send(Format::Messages.path(), &body).await?;
        a.expect_error(422, "budget_exceeded").context("fixture: the request must be answered 422")?;
        w.scratch.insert("sent_body".into(), body);
        Ok(())
    }
}

#[when(regex = r"^the agent sends the same request again$")]
async fn same_again(w: &mut SluiceWorld) -> Result<(), String> {
    step! {
        let body = w.scratch.get("sent_body").cloned().context("nothing sent")?;
        w.mark_provider().await;
        let a = w.agent_send(Format::Messages.path(), &body).await?;
        w.set_last(a);
        Ok(())
    }
}

#[then(regex = r"^sluice answers 422 with the code `?budget_exceeded`? again$")]
async fn answers_422_again(w: &mut SluiceWorld) -> Result<(), String> {
    step! { w.last()?.expect_error(422, "budget_exceeded") }
}

#[given(
    regex = r"^a team whose monthly budget is spent, so that a request with an attempt key of the team that has budget left was answered 422$"
)]
async fn team_budget_spent(w: &mut SluiceWorld) -> Result<(), String> {
    step! {
        w.new_agent(Kind::Anthropic, dec("1"), Duration::from_secs(1800)).await?;
        w.activate().await?;
        let mut spec = w.team("team-a")?.clone();
        spec.budget = dec("0.0001");
        w.put_team(spec).await?;
        let body = w.standard_body(Format::Messages).await?;
        let a = w.agent_send(Format::Messages.path(), &body).await?;
        a.expect_error(422, "budget_exceeded").context("fixture: the team's spent budget must refuse")?;
        w.scratch.insert("sent_body".into(), body);
        Ok(())
    }
}

#[when(regex = r"^plow puts the team with a higher monthly budget$")]
async fn put_higher_budget(w: &mut SluiceWorld) -> Result<(), String> {
    step! {
        let mut spec = w.team("team-a")?.clone();
        spec.budget = dec("100");
        w.put_team(spec).await?;
        Ok(())
    }
}
