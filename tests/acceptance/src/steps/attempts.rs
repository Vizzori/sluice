//! SLUICE-REGISTER, SLUICE-ATTEMPT-KEY, SLUICE-TICKETS, SLUICE-ATTEMPT-SPEND and SLUICE-REVOKE.

use std::time::Duration;

use anyhow::{Context, ensure};
use cucumber::{given, then, when};
use rust_decimal::Decimal;
use serde_json::{Value, json};

use crate::{
    answer::{Answer, sse_events},
    deployment::PartName,
    mock::{DEFAULT_INPUT, DEFAULT_OUTPUT},
    prices::Usage,
    step,
    world::{Format, Kind, SluiceWorld, TeamSpec, VM_ADDRESS, dec},
};

/// A team whose monthly budget and attempt budget are both `budget`.
async fn team_of(w: &mut SluiceWorld, budget: &str) -> anyhow::Result<String> {
    let mut spec = TeamSpec::new("team-a", Kind::Anthropic);
    spec.budget = dec(budget);
    spec.attempt_budget = dec(budget);
    w.put_team(spec).await?;
    Ok("team-a".into())
}

fn subject(w: &SluiceWorld) -> anyhow::Result<String> {
    w.subjects.first().cloned().context("no attempt to act on")
}

// ── SLUICE-REGISTER ──────────────────────────────────────────────────────────────────────

#[given(regex = r"^a team whose monthly budget has room for one more attempt budget$")]
async fn room_for_one_more(w: &mut SluiceWorld) -> Result<(), String> {
    step! {
        let mut spec = TeamSpec::new("team-a", Kind::Anthropic);
        spec.budget = dec("2");
        spec.attempt_budget = dec("1");
        w.put_team(spec).await?;
        w.register("att-first", "team-a", dec("1"), "PT30M").await?;
        Ok(())
    }
}

#[when(regex = r"^plow registers an attempt of the team with that budget and a waiting time$")]
async fn register_with_budget(w: &mut SluiceWorld) -> Result<(), String> {
    step! {
        let body = SluiceWorld::registration_body("team-a", dec("1"), "PT30M");
        let a = w.register_raw("att-second", body).await?;
        if a.status == 201 {
            w.attempts.insert("att-second".into(), crate::world::AttemptFixture {
                team: "team-a".into(), budget: dec("1"), reserved_for: "PT30M".into(),
                holds_reservation: true, ticket: None,
            });
        }
        w.subjects = vec!["att-second".into()];
        w.set_last(a);
        Ok(())
    }
}

fn expect_attempt(
    a: &Answer,
    status: u16,
    state: &str,
    id: &str,
    budget: Decimal,
) -> anyhow::Result<()> {
    a.expect_status(status)?;
    let v = a.json()?;
    let s = crate::answer::Spend::parse(v.clone())?;
    ensure!(
        s.state == state,
        "the attempt is {:?}, expected {state:?}",
        s.state
    );
    ensure!(
        v.get("attemptId").and_then(Value::as_str) == Some(id),
        "attemptId is {:?}",
        v.get("attemptId")
    );
    ensure!(
        s.budget == budget,
        "the attempt's budget is {}, expected {budget}",
        s.budget
    );
    ensure!(s.spent.is_zero(), "a new attempt has spent {}", s.spent);
    Ok(())
}

#[then(regex = r"^sluice answers 201 with the attempt in the state `?registered`?$")]
async fn answers_201_registered(w: &mut SluiceWorld) -> Result<(), String> {
    step! {
        let id = subject(w)?;
        expect_attempt(w.last()?, 201, "registered", &id, dec("1"))
    }
}

#[then(
    regex = r"^the team's monthly budget has the attempt's whole budget less to give to any other reservation$"
)]
async fn whole_budget_less(w: &mut SluiceWorld) -> Result<(), String> {
    step! { w.assert_room("team-a", Decimal::ZERO).await }
}

#[given(regex = r"^an attempt plow has registered$")]
async fn attempt_registered(w: &mut SluiceWorld) -> Result<(), String> {
    step! {
        team_of(w, "2").await?;
        w.register("att-1", "team-a", dec("1"), "PT30M").await?;
        w.subjects = vec!["att-1".into()];
        Ok(())
    }
}

#[when(regex = r"^plow sends the same registration again$")]
async fn same_registration_again(w: &mut SluiceWorld) -> Result<(), String> {
    step! {
        let body = SluiceWorld::registration_body("team-a", dec("1"), "PT30M");
        let a = w.register_raw("att-1", body).await?;
        w.set_last(a);
        Ok(())
    }
}

#[then(regex = r"^sluice answers 200 with the attempt as it stands$")]
async fn answers_200_as_it_stands(w: &mut SluiceWorld) -> Result<(), String> {
    step! { expect_attempt(w.last()?, 200, "registered", "att-1", dec("1")) }
}

#[then(regex = r"^the team's budget holds one reservation for the attempt$")]
async fn one_reservation(w: &mut SluiceWorld) -> Result<(), String> {
    step! {
        let room = w.expected_room("team-a")?;
        w.assert_room("team-a", room).await
    }
}

#[given(regex = r"^a budget larger than the team's attempt budget$")]
async fn budget_larger_than_attempt_budget(w: &mut SluiceWorld) -> Result<(), String> {
    step! {
        let mut spec = TeamSpec::new("team-a", Kind::Anthropic);
        spec.attempt_budget = dec("1");
        w.put_team(spec).await?;
        w.pending_registration = Some(("att-new".into(), SluiceWorld::registration_body("team-a", dec("1.5"), "PT30M")));
        Ok(())
    }
}

#[given(regex = r"^a team sluice does not hold$")]
async fn team_not_held(w: &mut SluiceWorld) -> Result<(), String> {
    step! {
        w.ensure_team(Kind::Anthropic).await?;
        w.pending_registration = Some(("att-new".into(), SluiceWorld::registration_body("team-nobody-holds", dec("0.5"), "PT30M")));
        Ok(())
    }
}

#[given(regex = r"^the same attempt registered before with a different budget$")]
async fn registered_different_budget(w: &mut SluiceWorld) -> Result<(), String> {
    step! {
        team_of(w, "2").await?;
        w.register("att-new", "team-a", dec("1"), "PT30M").await?;
        w.pending_registration = Some(("att-new".into(), SluiceWorld::registration_body("team-a", dec("0.5"), "PT30M")));
        Ok(())
    }
}

#[given(regex = r"^a team whose monthly budget cannot cover the attempt's budget$")]
async fn team_cannot_cover(w: &mut SluiceWorld) -> Result<(), String> {
    step! {
        team_of(w, "1").await?;
        w.register("att-first", "team-a", dec("1"), "PT30M").await?;
        w.pending_registration = Some(("att-new".into(), SluiceWorld::registration_body("team-a", dec("1"), "PT30M")));
        Ok(())
    }
}

#[when(regex = r"^plow registers an attempt$")]
async fn plow_registers(w: &mut SluiceWorld) -> Result<(), String> {
    step! {
        let (id, body) = match w.pending_registration.clone() {
            Some(p) => p,
            None => {
                let team = match w.teams.keys().next() { Some(t) => t.clone(), None => w.ensure_team(Kind::Anthropic).await? };
                ("att-new".to_string(), SluiceWorld::registration_body(&team, dec("0.5"), "PT30M"))
            }
        };
        w.pending_registration = Some((id.clone(), body.clone()));
        let a = w.register_raw(&id, body).await?;
        w.set_last(a);
        Ok(())
    }
}

#[then(regex = r"^nothing is registered and nothing more is reserved$")]
async fn nothing_registered(w: &mut SluiceWorld) -> Result<(), String> {
    step! {
        w.restore_store().await?;
        let (id, _) = w.pending_registration.clone().context("nothing was registered")?;
        match w.attempts.get(&id).cloned() {
            // It existed before: it is as it was.
            Some(before) => {
                let s = w.spend(&id).await?;
                ensure!(s.budget == before.budget, "the attempt's budget changed to {}", s.budget);
            }
            None => {
                let a = w.spend_raw(&id).await?;
                a.expect_error(404, "attempt_unknown").context("the refused attempt exists")?;
            }
        }
        if w.teams.contains_key("team-a") {
            let room = w.expected_room("team-a")?;
            w.assert_room("team-a", room).await?;
        }
        Ok(())
    }
}

#[given(regex = r"^an attempt plow registered that never got a key$")]
async fn registered_no_key(w: &mut SluiceWorld) -> Result<(), String> {
    step! {
        team_of(w, "1").await?;
        w.register("att-1", "team-a", dec("1"), "PT2S").await?;
        w.subjects = vec!["att-1".into()];
        Ok(())
    }
}

#[when(regex = r"^its waiting time has passed since the registration$")]
async fn waiting_time_passed(w: &mut SluiceWorld) -> Result<(), String> {
    step! {
        tokio::time::sleep(Duration::from_secs(3)).await;
        if let Some(a) = w.attempts.get_mut("att-1") { a.holds_reservation = false; }
        Ok(())
    }
}

#[then(regex = r"^the attempt's state is `?expired`?$")]
async fn state_expired(w: &mut SluiceWorld) -> Result<(), String> {
    step! {
        let id = subject(w)?;
        w.spend_until(&id, 10, "the state expired", |s| s.state == "expired").await?;
        Ok(())
    }
}

#[then(regex = r"^its reservation is back in the team's monthly budget$")]
async fn reservation_back_monthly(w: &mut SluiceWorld) -> Result<(), String> {
    step! {
        let room = w.expected_room("team-a")?;
        w.assert_room("team-a", room).await
    }
}

#[then(
    regex = r"^a later request for its ticket is answered 409 with the code `?attempt_closed`?, and no key is issued$"
)]
async fn later_ticket_409(w: &mut SluiceWorld) -> Result<(), String> {
    step! {
        let id = subject(w)?;
        let a = w.create_ticket_raw(&id, SluiceWorld::ticket_body(Duration::from_secs(600), None)).await?;
        a.expect_error(409, "attempt_closed")?;
        ensure!(a.json()?.get("ticket").is_none(), "a ticket was issued");
        let s = w.spend(&id).await?;
        ensure!(s.state == "expired", "the attempt is {} after the refusal", s.state);
        Ok(())
    }
}

// ── SLUICE-ATTEMPT-KEY ───────────────────────────────────────────────────────────────────

#[given(
    regex = r"^an attempt plow registered for a team, whose VM holds the ticket plow got for it$"
)]
async fn registered_with_ticket_in_vm(w: &mut SluiceWorld) -> Result<(), String> {
    step! {
        w.new_agent(Kind::Anthropic, dec("0.5"), Duration::from_secs(1800)).await?;
        Ok(())
    }
}

#[when(
    regex = r"^the VM sends its first request, and the attempt edge exchanges the ticket with the key broker$"
)]
async fn vm_first_request(w: &mut SluiceWorld) -> Result<(), String> {
    step! {
        let body = w.standard_body(Format::Messages).await?;
        w.mark_provider().await;
        let a = w.agent_send(Format::Messages.path(), &body).await?;
        w.set_last(a);
        Ok(())
    }
}

/// The attempt's key is in use, on the attempt's team, with the attempt's budget.
async fn key_with_attempt_budget(w: &mut SluiceWorld) -> anyhow::Result<()> {
    w.last()?.expect_status(200)?;
    let agent = w.agent.clone().context("no agent")?;
    let fixture = w
        .attempts
        .get(&agent.attempt)
        .cloned()
        .context("no attempt")?;
    let s = w.spend(&agent.attempt).await?;
    ensure!(
        s.state == "active",
        "the attempt is {}, not active",
        s.state
    );
    ensure!(
        s.team == fixture.team,
        "the key is of team {}, not {}",
        s.team,
        fixture.team
    );
    ensure!(
        s.budget == fixture.budget,
        "the key's budget is {}, not the attempt's {}",
        s.budget,
        fixture.budget
    );
    Ok(())
}

#[then(
    regex = r"^the broker gives the attempt edge an attempt key of that team, with the attempt's budget$"
)]
async fn broker_gives_key_of_team(w: &mut SluiceWorld) -> Result<(), String> {
    step! { key_with_attempt_budget(w).await }
}

#[then(regex = r"^the agent's requests reach the core with that key$")]
async fn requests_reach_core_with_key(w: &mut SluiceWorld) -> Result<(), String> {
    step! {
        let agent = w.agent.clone().context("no agent")?;
        let s = w.spend(&agent.attempt).await?;
        ensure!(s.requests == 1, "the attempt's key made {} requests, expected 1", s.requests);
        ensure!(s.spent > Decimal::ZERO, "the request was not paid with the attempt's key");
        Ok(())
    }
}

/// Everything the VM sent and received: no provider key, no credential added, and the
/// answer is the provider's, byte for byte.
#[then(regex = r"^no request, file or answer inside the VM holds the key$")]
async fn nothing_in_vm_holds_key(w: &mut SluiceWorld) -> Result<(), String> {
    step! {
        let keys: Vec<String> = w.dep().await?.provider_keys.values().cloned().collect();
        let answers = w.answers.clone();
        let provider_answers = w.mock().await?.answers().await?;
        for a in &answers {
            let everything = format!("{:?}{}", a.headers, String::from_utf8_lossy(&a.body));
            for k in &keys {
                ensure!(!everything.contains(k.as_str()), "{} carried a provider key into the VM", a.what);
            }
            for h in ["x-api-key", "authorization", "sluice-key", "set-cookie"] {
                ensure!(a.header(h).is_none(), "{} carried a {h} header into the VM", a.what);
            }
            if a.status == 200 {
                ensure!(
                    provider_answers.iter().any(|p| p.body == a.body),
                    "{} differs from every answer the provider sent", a.what
                );
            }
        }
        Ok(())
    }
}

#[given(
    regex = r"^a ticket that was exchanged for an attempt key, and an attempt edge that restarted and lost the key from its memory$"
)]
async fn exchanged_then_edge_restarted(w: &mut SluiceWorld) -> Result<(), String> {
    step! {
        team_of(w, "2").await?;
        w.new_agent_on("team-a", dec("1"), Duration::from_secs(1800)).await?;
        w.activate().await?;
        w.dep().await?.restart(PartName::AttemptEdge).await?;
        Ok(())
    }
}

#[when(regex = r"^the attempt edge exchanges the same ticket again$")]
async fn exchange_same_again(w: &mut SluiceWorld) -> Result<(), String> {
    step! {
        let body = w.standard_body(Format::Messages).await?;
        let a = w.agent_send(Format::Messages.path(), &body).await?;
        w.set_last(a);
        Ok(())
    }
}

#[then(regex = r"^the broker returns the key already issued$")]
async fn returns_key_already_issued(w: &mut SluiceWorld) -> Result<(), String> {
    step! {
        w.last()?.expect_status(200)?;
        let agent = w.agent.clone().context("no agent")?;
        let s = w.spend(&agent.attempt).await?;
        ensure!(s.requests == 2, "the attempt's key shows {} requests; both should be on one key", s.requests);
        ensure!(s.state == "active", "the attempt is {}", s.state);
        Ok(())
    }
}

#[then(regex = r"^the team's budget holds one reservation for the attempt, not two$")]
async fn one_reservation_not_two(w: &mut SluiceWorld) -> Result<(), String> {
    step! {
        let room = w.expected_room("team-a")?;
        w.assert_room("team-a", room).await
    }
}

#[given(regex = r"^an attempt key whose `?keyExpiresAt`? has passed$")]
async fn key_expires_passed(w: &mut SluiceWorld) -> Result<(), String> {
    step! {
        team_of(w, "1").await?;
        w.new_agent_on("team-a", dec("1"), Duration::from_secs(4)).await?;
        w.activate().await?;
        tokio::time::sleep(Duration::from_secs(5)).await;
        w.snapshot_spend().await?;
        Ok(())
    }
}

#[then(
    regex = r"^once no request of the key is in flight, what it has not spent is back in the team's budget$"
)]
async fn unspent_back(w: &mut SluiceWorld) -> Result<(), String> {
    step! {
        let agent = w.agent.clone().context("no agent")?;
        let s = w.spend_until(&agent.attempt, 10, "final spend", |s| s.final_).await?;
        if let Some(a) = w.attempts.get_mut(&agent.attempt) { a.holds_reservation = false; }
        // The team's budget less what the key spent is free again.
        let room = w.expected_room("team-a")? - s.spent;
        w.assert_room("team-a", room).await
    }
}

// ── SLUICE-TICKETS ───────────────────────────────────────────────────────────────────────

#[given(regex = r"^a ticket plow got for a registered attempt$")]
async fn ticket_for_registered(w: &mut SluiceWorld) -> Result<(), String> {
    step! {
        team_of(w, "2").await?;
        w.new_agent_on("team-a", dec("1"), Duration::from_secs(1800)).await?;
        Ok(())
    }
}

#[when(regex = r"^the attempt edge exchanges the ticket with the key broker$")]
async fn edge_exchanges_ticket(w: &mut SluiceWorld) -> Result<(), String> {
    step! {
        let body = w.standard_body(Format::Messages).await?;
        let a = w.agent_send(Format::Messages.path(), &body).await?;
        w.set_last(a);
        Ok(())
    }
}

#[then(regex = r"^the broker gives the edge an attempt key with the attempt's budget$")]
async fn broker_gives_edge_key(w: &mut SluiceWorld) -> Result<(), String> {
    step! { key_with_attempt_budget(w).await }
}

#[then(
    regex = r"^a second exchange of the same ticket returns the same key, and no second key exists$"
)]
async fn second_exchange_same_key(w: &mut SluiceWorld) -> Result<(), String> {
    step! {
        // A restarted edge has to exchange the ticket again.
        w.dep().await?.restart(PartName::AttemptEdge).await?;
        let body = w.standard_body(Format::Messages).await?;
        let a = w.agent_send(Format::Messages.path(), &body).await?;
        a.expect_status(200)?;
        let agent = w.agent.clone().context("no agent")?;
        let s = w.spend(&agent.attempt).await?;
        ensure!(s.requests == 2, "the attempt's key shows {} requests", s.requests);
        let room = w.expected_room("team-a")?;
        w.assert_room("team-a", room).await
    }
}

#[given(
    regex = r"^a registered attempt with no key, and a ticket plow never received because the answer was lost$"
)]
async fn lost_ticket(w: &mut SluiceWorld) -> Result<(), String> {
    step! {
        team_of(w, "2").await?;
        let agent = w.new_agent_on("team-a", dec("1"), Duration::from_secs(1800)).await?;
        w.scratch.insert("first_ticket".into(), json!(agent.ticket));
        Ok(())
    }
}

#[when(regex = r"^plow asks for a ticket for the attempt again$")]
async fn ticket_again(w: &mut SluiceWorld) -> Result<(), String> {
    step! {
        let id = subject(w)?;
        let a = w.create_ticket_raw(&id, SluiceWorld::ticket_body(Duration::from_secs(1800), None)).await?;
        w.set_last(a);
        Ok(())
    }
}

#[then(regex = r"^sluice answers 201 with a new ticket, and nothing more is reserved$")]
async fn new_ticket_nothing_more(w: &mut SluiceWorld) -> Result<(), String> {
    step! {
        let a = w.last()?.clone();
        a.expect_status(201)?;
        let v = a.json()?;
        let new = v.get("ticket").and_then(Value::as_str).context("no ticket")?.to_string();
        ensure!(v.get("expiresAt").and_then(Value::as_str).is_some(), "the ticket has no expiresAt");
        let first = w.scratch.get("first_ticket").and_then(Value::as_str).unwrap_or_default().to_string();
        ensure!(new != first, "the new ticket is the old one");
        if let Some(agent) = w.agent.as_mut() { agent.ticket = new; }
        let room = w.expected_room("team-a")?;
        w.assert_room("team-a", room).await
    }
}

#[then(regex = r"^the key broker refuses the first ticket$")]
async fn first_ticket_refused(w: &mut SluiceWorld) -> Result<(), String> {
    step! {
        let first = w.scratch.get("first_ticket").and_then(Value::as_str).context("no first ticket")?.to_string();
        let body = w.standard_body(Format::Messages).await?;
        w.mark_provider().await;
        let res = w.vm_send(VM_ADDRESS, Some(&first), reqwest::Method::POST, "/v1/messages", Some(serde_json::to_vec(&body)?), &[]).await?;
        Answer::read("POST /v1/messages with the first ticket", res).await?.expect_error(401, "key_invalid")?;
        let got = w.provider_received_since_mark().await?;
        ensure!(got.is_empty(), "the provider received a request paid by the voided ticket");
        // The new ticket buys the key.
        let a = w.agent_send(Format::Messages.path(), &body).await?;
        a.expect_status(200).context("the new ticket must buy the key")?;
        Ok(())
    }
}

#[given(regex = r"^a ticket whose lifetime has passed without an exchange$")]
async fn ticket_lifetime_passed(w: &mut SluiceWorld) -> Result<(), String> {
    step! {
        team_of(w, "2").await?;
        w.register("att-1", "team-a", dec("1"), "PT30M").await?;
        let t = w.ticket("att-1", Duration::from_secs(1800), Some(1)).await?;
        w.agent = Some(crate::world::Agent { attempt: "att-1".into(), ticket: t, source: VM_ADDRESS, kind: Kind::Anthropic });
        w.subjects = vec!["att-1".into()];
        tokio::time::sleep(Duration::from_secs(2)).await;
        Ok(())
    }
}

#[when(regex = r"^the attempt edge exchanges it with the key broker$")]
async fn edge_exchanges_it(w: &mut SluiceWorld) -> Result<(), String> {
    step! {
        let body = w.standard_body(Format::Messages).await?;
        w.mark_provider().await;
        let a = w.agent_send(Format::Messages.path(), &body).await?;
        w.set_last(a);
        Ok(())
    }
}

#[then(regex = r"^the broker refuses it and issues no key$")]
async fn broker_refuses(w: &mut SluiceWorld) -> Result<(), String> {
    step! {
        w.last()?.expect_error(401, "key_invalid")?;
        let id = subject(w)?;
        let s = w.spend(&id).await?;
        ensure!(s.state != "active", "the attempt has a key");
        Ok(())
    }
}

#[then(regex = r"^the attempt's budget is still reserved, and plow can ask for a new ticket$")]
async fn budget_still_reserved(w: &mut SluiceWorld) -> Result<(), String> {
    step! {
        let id = subject(w)?;
        let t = w.ticket(&id, Duration::from_secs(1800), None).await?;
        ensure!(!t.is_empty(), "an empty ticket");
        let room = w.expected_room("team-a")?;
        w.assert_room("team-a", room).await
    }
}

/// An attempt registered on the default team, with no ticket and no key.
async fn bare_attempt(w: &mut SluiceWorld, reserved_for: &str) -> anyhow::Result<String> {
    let team = w.ensure_team(Kind::Anthropic).await?;
    let id = w.next_id("att");
    w.register(&id, &team, dec("0.5"), reserved_for).await?;
    w.subjects = vec![id.clone()];
    Ok(id)
}

#[given(regex = r"^a ticket lifetime above 900 seconds$")]
async fn lifetime_above_900(w: &mut SluiceWorld) -> Result<(), String> {
    step! {
        bare_attempt(w, "PT30M").await?;
        w.pending_ticket = Some(SluiceWorld::ticket_body(Duration::from_secs(1800), Some(901)));
        Ok(())
    }
}

#[given(regex = r"^a `?keyExpiresAt`? that has already passed$")]
async fn key_expires_already_passed(w: &mut SluiceWorld) -> Result<(), String> {
    step! {
        bare_attempt(w, "PT30M").await?;
        let mut b = SluiceWorld::ticket_body(Duration::from_secs(0), None);
        let past = time::OffsetDateTime::now_utc() - time::Duration::minutes(1);
        b["keyExpiresAt"] = json!(past.format(&time::format_description::well_known::Rfc3339)?);
        w.pending_ticket = Some(b);
        Ok(())
    }
}

#[given(regex = r"^an attempt edge the deployment does not have$")]
async fn unknown_edge(w: &mut SluiceWorld) -> Result<(), String> {
    step! {
        bare_attempt(w, "PT30M").await?;
        let mut b = SluiceWorld::ticket_body(Duration::from_secs(1800), None);
        b["edge"] = json!("edge-nobody-has");
        w.pending_ticket = Some(b);
        Ok(())
    }
}

#[given(regex = r"^an attempt sluice has not registered$")]
async fn attempt_not_registered(w: &mut SluiceWorld) -> Result<(), String> {
    step! {
        w.ensure_team(Kind::Anthropic).await?;
        w.subjects = vec!["att-nobody-registered".into()];
        Ok(())
    }
}

#[given(regex = r"^an attempt that already has its key$")]
async fn attempt_has_key(w: &mut SluiceWorld) -> Result<(), String> {
    step! {
        w.agent().await?;
        w.activate().await?;
        Ok(())
    }
}

#[given(regex = r"^an attempt whose registration lapsed$")]
async fn registration_lapsed(w: &mut SluiceWorld) -> Result<(), String> {
    step! {
        let id = bare_attempt(w, "PT2S").await?;
        w.spend_until(&id, 10, "the state expired", |s| s.state == "expired").await?;
        Ok(())
    }
}

#[given(regex = r"^an attempt plow revoked$")]
async fn attempt_revoked(w: &mut SluiceWorld) -> Result<(), String> {
    step! {
        let id = bare_attempt(w, "PT30M").await?;
        w.revoke(&id).await?;
        w.answers.clear();
        Ok(())
    }
}

#[when(regex = r"^plow asks for a ticket for an attempt$")]
async fn plow_asks_ticket(w: &mut SluiceWorld) -> Result<(), String> {
    step! {
        let id = subject(w)?;
        let body = w.pending_ticket.clone().unwrap_or_else(|| SluiceWorld::ticket_body(Duration::from_secs(1800), None));
        let a = w.create_ticket_raw(&id, body).await?;
        w.set_last(a);
        Ok(())
    }
}

#[then(regex = r"^no ticket is issued$")]
async fn no_ticket_issued(w: &mut SluiceWorld) -> Result<(), String> {
    step! {
        let a = w.last()?.clone();
        ensure!(a.status != 201, "a ticket was issued");
        if let Ok(v) = a.json() {
            ensure!(v.get("ticket").is_none(), "the refusal carries a ticket");
        }
        w.restore_store().await?;
        let id = subject(w)?;
        if w.attempts.contains_key(&id) {
            let s = w.spend(&id).await?;
            ensure!(s.state != "ticketed", "the attempt is ticketed after the refusal");
        }
        Ok(())
    }
}

// ── SLUICE-ATTEMPT-SPEND ─────────────────────────────────────────────────────────────────

#[given(regex = r"^an attempt whose key was revoked and has no request in flight$")]
async fn revoked_idle(w: &mut SluiceWorld) -> Result<(), String> {
    step! {
        let agent = w.agent().await?;
        w.activate().await?;
        w.activate().await?;
        w.revoke(&agent.attempt).await?;
        w.answers.clear();
        Ok(())
    }
}

#[when(regex = r"^plow reads the attempt's spend$")]
async fn reads_spend(w: &mut SluiceWorld) -> Result<(), String> {
    step! {
        let id = subject(w)?;
        let a = w.spend_raw(&id).await?;
        w.set_last(a);
        Ok(())
    }
}

#[then(regex = r"^the answer holds the metered spend of every request the key made$")]
async fn holds_metered_spend(w: &mut SluiceWorld) -> Result<(), String> {
    step! {
        let a = w.last()?.clone();
        a.expect_status(200)?;
        let s = crate::answer::Spend::parse(a.json()?)?;
        let one = w.prices.cost("mock-claude-a", Usage { input: DEFAULT_INPUT, output: DEFAULT_OUTPUT, ..Usage::default() })?;
        ensure!(s.requests == 2, "the spend counts {} requests, the key made 2", s.requests);
        ensure!(s.spent == one * Decimal::from(2), "the spend is {}, the two requests cost {}", s.spent, one * Decimal::from(2));
        ensure!(s.token("input") == 2 * DEFAULT_INPUT && s.token("output") == 2 * DEFAULT_OUTPUT,
            "the tokens are {:?}", s.tokens);
        ensure!(s.reserved.is_zero(), "{} is still reserved", s.reserved);
        Ok(())
    }
}

#[then(regex = r"^the answer says the spend is final$")]
async fn spend_final(w: &mut SluiceWorld) -> Result<(), String> {
    step! {
        let s = crate::answer::Spend::parse(w.last()?.json()?)?;
        ensure!(s.final_, "the spend is not final");
        ensure!(s.state == "revoked", "the attempt is {}, not revoked", s.state);
        Ok(())
    }
}

#[given(regex = r"^an attempt whose key has a stream in flight$")]
async fn key_with_stream_in_flight(w: &mut SluiceWorld) -> Result<(), String> {
    step! {
        w.agent().await?;
        w.start_held(Format::Messages, true, None).await?;
        Ok(())
    }
}

#[then(regex = r"^the answer shows what that stream holds as reserved$")]
async fn shows_stream_reserved(w: &mut SluiceWorld) -> Result<(), String> {
    step! {
        let a = w.last()?.clone();
        a.expect_status(200)?;
        let s = crate::answer::Spend::parse(a.json()?)?;
        let floor = w.prices.reservation_floor("mock-claude-a", crate::mock::DEFAULT_COUNT, 100)?;
        let ceiling = w.prices.reservation_ceiling("mock-claude-a", crate::mock::DEFAULT_COUNT, 100)?;
        ensure!(s.reserved >= floor && s.reserved <= ceiling,
            "the stream holds {} reserved; its reservation is between {floor} and {ceiling}", s.reserved);
        Ok(())
    }
}

#[then(regex = r"^the answer says the spend is not final$")]
async fn spend_not_final(w: &mut SluiceWorld) -> Result<(), String> {
    step! {
        let s = crate::answer::Spend::parse(w.last()?.json()?)?;
        ensure!(!s.final_, "the spend is final while a stream is in flight");
        w.release_all().await?;
        Ok(())
    }
}

// ── SLUICE-REVOKE ────────────────────────────────────────────────────────────────────────

#[given(regex = r"^an attempt key with a stream in flight$")]
async fn attempt_key_stream_in_flight(w: &mut SluiceWorld) -> Result<(), String> {
    step! {
        w.agent().await?;
        w.start_held(Format::Messages, true, None).await?;
        Ok(())
    }
}

#[when(regex = r"^plow revokes the attempt's key$")]
async fn plow_revokes(w: &mut SluiceWorld) -> Result<(), String> {
    step! {
        w.answers.clear();
        for id in w.subjects.clone() {
            let a = w.revoke_raw(&id).await?;
            if a.status == 204 && let Some(f) = w.attempts.get_mut(&id) { f.holds_reservation = false; }
            w.set_last(a);
        }
        Ok(())
    }
}

#[then(regex = r"^the stream in flight is closed$")]
async fn stream_closed(w: &mut SluiceWorld) -> Result<(), String> {
    step! {
        // The mock still holds the stream; only sluice can end it.
        let held = w.held.pop().context("no stream in flight")?;
        let run = tokio::time::timeout(Duration::from_secs(10), held.task)
            .await
            .context("the stream in flight was still open 10 s after the revocation")???;
        let events = sse_events(&run.body);
        ensure!(
            !events.iter().any(|e| e.event.as_deref() == Some("message_stop")),
            "the stream ran to its end instead of being closed"
        );
        Ok(())
    }
}

#[then(regex = r"^the agent's next request is answered 401 with the code `?key_invalid`?$")]
async fn next_request_401(w: &mut SluiceWorld) -> Result<(), String> {
    step! {
        let body = w.standard_body(Format::Messages).await?;
        let a = w.agent_send(Format::Messages.path(), &body).await?;
        a.expect_error(401, "key_invalid")
    }
}

#[given(regex = r"^an attempt that is registered, or whose ticket has not been exchanged yet$")]
async fn registered_or_ticketed(w: &mut SluiceWorld) -> Result<(), String> {
    step! {
        team_of(w, "2").await?;
        w.register("att-registered", "team-a", dec("1"), "PT30M").await?;
        w.register("att-ticketed", "team-a", dec("1"), "PT30M").await?;
        let t = w.ticket("att-ticketed", Duration::from_secs(1800), None).await?;
        w.scratch.insert("unexchanged_ticket".into(), json!(t));
        w.subjects = vec!["att-registered".into(), "att-ticketed".into()];
        Ok(())
    }
}

#[then(
    regex = r"^its ticket, if it has one, buys no key, and a later request for a ticket is answered 409 with the code `?attempt_closed`?$"
)]
async fn ticket_buys_nothing_409(w: &mut SluiceWorld) -> Result<(), String> {
    step! {
        let t = w.scratch.get("unexchanged_ticket").and_then(Value::as_str).context("no ticket")?.to_string();
        let body = w.standard_body(Format::Messages).await?;
        w.mark_provider().await;
        let res = w.vm_send(VM_ADDRESS, Some(&t), reqwest::Method::POST, "/v1/messages", Some(serde_json::to_vec(&body)?), &[]).await?;
        Answer::read("POST /v1/messages with the revoked attempt's ticket", res).await?.expect_error(401, "key_invalid")?;
        ensure!(w.provider_received_since_mark().await?.is_empty(), "the provider received a request");
        for id in w.subjects.clone() {
            let a = w.create_ticket_raw(&id, SluiceWorld::ticket_body(Duration::from_secs(1800), None)).await?;
            a.expect_error(409, "attempt_closed").with_context(|| format!("a ticket for {id}"))?;
        }
        Ok(())
    }
}

#[then(regex = r"^the attempt's reservation is back in the team's budget$")]
async fn reservation_back(w: &mut SluiceWorld) -> Result<(), String> {
    step! {
        w.assert_room("team-a", dec("2")).await
    }
}

#[given(regex = r"^an attempt whose key plow has revoked$")]
async fn key_revoked_before(w: &mut SluiceWorld) -> Result<(), String> {
    step! {
        let agent = w.agent().await?;
        w.activate().await?;
        w.revoke(&agent.attempt).await?;
        w.snapshot_spend().await?;
        w.answers.clear();
        Ok(())
    }
}

#[when(regex = r"^plow revokes it again$")]
async fn revokes_again(w: &mut SluiceWorld) -> Result<(), String> {
    step! {
        let id = subject(w)?;
        let a = w.revoke_raw(&id).await?;
        w.set_last(a);
        Ok(())
    }
}

#[then(regex = r"^sluice answers 204 and nothing changes$")]
async fn answers_204_nothing_changes(w: &mut SluiceWorld) -> Result<(), String> {
    step! {
        w.last()?.expect_status(204)?;
        let id = subject(w)?;
        let now = w.spend(&id).await?;
        let before = w.spend_snapshot.clone().context("no snapshot")?;
        ensure!(now.raw == before.raw, "the attempt changed:\n{}\n→\n{}", before.raw, now.raw);
        Ok(())
    }
}

#[when(regex = r"^plow revokes an attempt's key$")]
async fn revokes_an_attempt(w: &mut SluiceWorld) -> Result<(), String> {
    step! {
        let id = subject(w)?;
        let a = w.revoke_raw(&id).await?;
        w.set_last(a);
        Ok(())
    }
}

#[then(regex = r"^plow can send the same revocation again$")]
async fn same_revocation_again(w: &mut SluiceWorld) -> Result<(), String> {
    step! {
        let id = subject(w)?;
        let first = w.last()?.status;
        w.restore_store().await?;
        let a = w.revoke_raw(&id).await?;
        if w.attempts.contains_key(&id) {
            // The store came back: the attempt was as it was, and now the revocation lands.
            ensure!(first == 503, "fixture: the first revocation was not refused for the store");
            a.expect_status(204)?;
        } else {
            a.expect_error(404, "attempt_unknown")?;
        }
        Ok(())
    }
}
