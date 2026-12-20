//! SLUICE-ARCH-KEY-AT-EDGE, SLUICE-ARCH-RESERVE-FIRST, SLUICE-ARCH-TRUSTED-EDGE,
//! SLUICE-ARCH-ADMIN-LISTENER, SLUICE-ARCH-METERING and SLUICE-ARCH-MOCK.

use std::{sync::Arc, time::Duration};

use anyhow::{Context, bail, ensure};
use cucumber::{given, then, when};
use rust_decimal::Decimal;
use serde_json::{Value, json};

use crate::{
    answer::{Answer, money, sse_events},
    deployment::{PartName, SWEEP_AFTER_SECONDS},
    mock::{DEFAULT_COUNT, DEFAULT_INPUT, DEFAULT_OUTPUT},
    prices::Usage,
    step,
    steps::{
        common::{metered_before_cut, no_key_in_vm, spend_unchanged},
        pass_through::agent_stream,
    },
    world::{
        Caller, Format, Kind, OTHER_VM_ADDRESS, Registration, SluiceWorld, TeamSpec, VM_ADDRESS,
        VmRequest, dec,
    },
};

fn decimal_at(v: &Value, pointer: &str) -> anyhow::Result<Decimal> {
    let s = v
        .pointer(pointer)
        .and_then(Value::as_str)
        .with_context(|| format!("no {pointer} in {v}"))?;
    Ok(s.parse()?)
}

// ── SLUICE-ARCH-KEY-AT-EDGE ──────────────────────────────────────────────────────────────

#[given(regex = r"^an attempt VM whose agent sends model requests through the attempt edge$")]
async fn vm_sends_through_edge(w: &mut SluiceWorld) -> Result<(), String> {
    step! {
        w.new_agent(Kind::Anthropic, dec("1"), Duration::from_secs(1800)).await?;
        w.answers.clear();
        for _ in 0..2 {
            let body = w.standard_body(Format::Messages).await?;
            let a = w.agent_send(Format::Messages.path(), &body).await?;
            a.expect_status(200)?;
            w.set_last(a);
        }
        let body = w.standard_body(Format::Messages).await?;
        let a = agent_stream(w, Format::Messages, body).await?;
        a.expect_status(200)?;
        w.set_last(a);
        let a = w.agent_get("/v1/models").await?;
        a.expect_status(200)?;
        w.set_last(a);
        Ok(())
    }
}

#[when(
    regex = r"^the attempt finishes and the VM's disk, environment and network capture are searched$"
)]
async fn attempt_finishes(w: &mut SluiceWorld) -> Result<(), String> {
    step! {
        let agent = w.agent.clone().context("no agent")?;
        let saved = w.answers.clone();
        w.revoke(&agent.attempt).await?;
        w.answers = saved;
        Ok(())
    }
}

#[then(regex = r"^no attempt key and no provider key is found$")]
async fn no_key_found(w: &mut SluiceWorld) -> Result<(), String> {
    step! {
        let answers = w.answers.clone();
        ensure!(answers.len() == 4, "the VM received {} answers, its agent sent 4 requests", answers.len());
        no_key_in_vm(w, &answers).await?;
        // The model list is sluice's own answer: it holds model identifiers and nothing else.
        let list = answers.iter().find(|a| a.what.contains("/v1/models")).context("no model list")?.json()?;
        let models = w.team("team-a")?.models.clone();
        for m in list.get("data").and_then(Value::as_array).context("a ModelList without data")? {
            for (field, v) in m.as_object().context("a Model that is no object")? {
                let known = match v.as_str() {
                    Some(s) => s == "model" || models.iter().any(|m| m == s),
                    None => !v.is_object() && !v.is_array(),
                };
                ensure!(known, "the model list holds {field} = {v}, which is no model identifier");
            }
        }
        Ok(())
    }
}

#[then(regex = r"^every request that reached the core carried the attempt key$")]
async fn every_request_carried_key(w: &mut SluiceWorld) -> Result<(), String> {
    step! {
        let agent = w.agent.clone().context("no agent")?;
        let s = w.spend(&agent.attempt).await?;
        ensure!(s.requests == 3, "the attempt's key paid for {} model requests, the agent sent 3", s.requests);
        let team_key = w.dep().await?.provider_keys.get("anthropic-key-a").cloned().context("key")?;
        let got = w.mock().await?.requests().await?;
        for r in got.iter().filter(|r| r.is_inference()) {
            ensure!(r.header("x-api-key") == Some(team_key.as_str()), "a request reached the provider without the team's provider key");
        }
        Ok(())
    }
}

#[given(regex = r"^an agent that sends a Messages request with (.+) in the `?x-api-key`? header$")]
async fn agent_with_value_in_header(w: &mut SluiceWorld, value: String) -> Result<(), String> {
    step! {
        let team = w.ensure_team(Kind::Anthropic).await?;
        let agent = w.new_agent_on(&team, dec("1"), Duration::from_secs(1800)).await?;
        let header: Option<String> = match value.as_str() {
            "its attempt ticket" => Some(agent.ticket.clone()),
            "a value the agent made up" => Some("sluice-ticket-the-agent-made-up".into()),
            "a ticket that lapsed unused" => {
                let id = w.next_id("att");
                w.register(&id, Registration::new(&team, dec("0.5"), "PT30M")).await?;
                let t = w.ticket(&id, Duration::from_secs(1800), Some(1)).await?;
                tokio::time::sleep(Duration::from_secs(2)).await;
                Some(t)
            }
            "a ticket a newer one voided" => {
                let id = w.next_id("att");
                w.register(&id, Registration::new(&team, dec("0.5"), "PT30M")).await?;
                let old = w.ticket(&id, Duration::from_secs(1800), None).await?;
                w.ticket(&id, Duration::from_secs(1800), None).await?;
                Some(old)
            }
            "nothing" => None,
            other => bail!("the suite has no value {other:?}"),
        };
        w.scratch.insert("header_value".into(), json!(header));
        w.snapshot_spend().await?;
        Ok(())
    }
}

async fn send_with_header_value(w: &mut SluiceWorld) -> anyhow::Result<()> {
    let value = w
        .scratch
        .get("header_value")
        .and_then(Value::as_str)
        .map(str::to_string);
    let body = w.standard_body(Format::Messages).await?;
    w.mark_provider().await;
    let res = w
        .vm_send(VmRequest::messages(VM_ADDRESS, value.as_deref(), &body)?)
        .await?;
    let a = Answer::read("POST /v1/messages (attempt edge)", res).await?;
    w.set_last(a);
    Ok(())
}

#[when(regex = r"^the request passes the attempt edge$")]
async fn request_passes_edge(w: &mut SluiceWorld) -> Result<(), String> {
    step! { send_with_header_value(w).await }
}

#[when(regex = r"^the request reaches the attempt edge$")]
async fn request_reaches_edge(w: &mut SluiceWorld) -> Result<(), String> {
    step! { send_with_header_value(w).await }
}

#[then(regex = r"^the core receives it with the attempt key and not with the ticket$")]
async fn core_receives_key_not_ticket(w: &mut SluiceWorld) -> Result<(), String> {
    step! {
        w.last()?.expect_status(200)?;
        let agent = w.agent.clone().context("no agent")?;
        let s = w.spend(&agent.attempt).await?;
        ensure!(s.requests == 1 && s.spent > Decimal::ZERO, "the request was not paid by the attempt's key: {}", s.raw);
        let got = w.provider_received_since_mark().await?;
        for r in &got {
            let everything = format!("{:?}{}", r.headers, String::from_utf8_lossy(&r.body));
            ensure!(!everything.contains(&agent.ticket), "the ticket travelled past the attempt edge");
        }
        Ok(())
    }
}

#[then(regex = r"^the core receives nothing of the request$")]
async fn core_receives_nothing_of_request(w: &mut SluiceWorld) -> Result<(), String> {
    step! {
        let got = w.provider_received_since_mark().await?;
        ensure!(got.is_empty(), "the provider received {} request(s)", got.len());
        spend_unchanged(w).await
    }
}

#[given(
    regex = r"^a ticket one attempt VM has used, so that the attempt edge holds the attempt's key$"
)]
async fn ticket_used_by_one_vm(w: &mut SluiceWorld) -> Result<(), String> {
    step! {
        w.agent().await?;
        w.activate().await?;
        w.snapshot_spend().await?;
        Ok(())
    }
}

#[when(regex = r"^another VM in the same network sends a Messages request with that ticket$")]
async fn another_vm_sends(w: &mut SluiceWorld) -> Result<(), String> {
    step! {
        let agent = w.agent.clone().context("no agent")?;
        let body = w.standard_body(Format::Messages).await?;
        w.mark_provider().await;
        let res = w
            .vm_send(VmRequest::messages(OTHER_VM_ADDRESS, Some(&agent.ticket), &body)?)
            .await?;
        let a = Answer::read("POST /v1/messages from another VM", res).await?;
        w.set_last(a);
        Ok(())
    }
}

#[then(regex = r"^the attempt's spend is unchanged$")]
async fn attempt_spend_unchanged(w: &mut SluiceWorld) -> Result<(), String> {
    step! { spend_unchanged(w).await }
}

#[given(regex = r"^an attempt VM$")]
async fn an_attempt_vm(w: &mut SluiceWorld) -> Result<(), String> {
    step! {
        w.agent().await?;
        let before = w.dep().await?.ops("admin-log").await?;
        w.scratch.insert("admin_log_len".into(), json!(before.len()));
        Ok(())
    }
}

#[when(regex = r"^the agent sends a request to an admin path through the attempt edge$")]
async fn agent_sends_admin_path(w: &mut SluiceWorld) -> Result<(), String> {
    step! {
        let agent = w.agent.clone().context("no agent")?;
        let mut spec = TeamSpec::new("team-a", Kind::Anthropic);
        spec.budget = dec("1000000");
        w.mark_provider().await;
        let res = w
            .vm_send(VmRequest {
                source: agent.source,
                ticket: Some(&agent.ticket),
                method: reqwest::Method::PUT,
                path: "/v1/admin/teams/team-a",
                body: Some(serde_json::to_vec(&spec.body())?),
                headers: &[],
            })
            .await?;
        let a = Answer::read("PUT /v1/admin/teams/team-a (attempt edge)", res).await?;
        w.set_last(a);
        Ok(())
    }
}

#[then(regex = r"^the core receives nothing$")]
async fn core_receives_nothing(w: &mut SluiceWorld) -> Result<(), String> {
    step! {
        let got = w.provider_received_since_mark().await?;
        ensure!(got.is_empty(), "the provider received {} request(s)", got.len());
        let before = w.scratch.get("admin_log_len").and_then(Value::as_u64).unwrap_or(0);
        let after = w.dep().await?.ops("admin-log").await?;
        ensure!(u64::try_from(after.len())? == before, "the admin log grew from {before} to {} entries", after.len());
        Ok(())
    }
}

// ── SLUICE-ARCH-RESERVE-FIRST ────────────────────────────────────────────────────────────

#[given(regex = r"^an attempt key with budget left$")]
async fn key_with_budget_left(w: &mut SluiceWorld) -> Result<(), String> {
    step! {
        w.new_agent(Kind::Anthropic, dec("1"), Duration::from_secs(1800)).await?;
        w.activate().await?;
        w.scratch.insert("activated".into(), Value::Bool(true));
        Ok(())
    }
}

#[then(regex = r"^no key can be issued for the attempt$")]
async fn no_key_for_attempt(w: &mut SluiceWorld) -> Result<(), String> {
    step! {
        w.restore_store().await?;
        let (id, _) = w.pending_registration.clone().context("no registration was tried")?;
        let a = w.create_ticket_raw(&id, SluiceWorld::ticket_body(Duration::from_secs(1800), None)).await?;
        a.expect_error(404, "attempt_unknown").context("a ticket for the attempt the store could not register")
    }
}

#[given(regex = r"^plow's database role, on the database server that holds sluice's budget store$")]
async fn plow_role(w: &mut SluiceWorld) -> Result<(), String> {
    step! {
        let team = w.ensure_team(Kind::Anthropic).await?;
        w.register("att-held", Registration::new(&team, dec("1"), "PT30M")).await?;
        w.subjects = vec!["att-held".into()];
        w.snapshot_spend().await?;
        let s = w.spend("att-held").await?;
        w.scratch.insert("held_before".into(), s.raw);
        Ok(())
    }
}

#[when(regex = r"^it tries to read or change a reservation in sluice's tables$")]
async fn plow_tries_tables(w: &mut SluiceWorld) -> Result<(), String> {
    step! {
            let db = w.dep().await?.database.clone();
            let pg = crate::store::PgServer::get().await?;
            let plow = pg.connect_as_plow(&db).await?;
            let tables = plow
                .query(
                    "SELECT quote_ident(n.nspname) || '.' || quote_ident(c.relname), quote_ident(a.attname) \
                     FROM pg_catalog.pg_class c \
                     JOIN pg_catalog.pg_namespace n ON n.oid = c.relnamespace \
                     JOIN pg_catalog.pg_attribute a ON a.attrelid = c.oid AND a.attnum = 1 \
                     WHERE c.relkind IN ('r', 'p') AND n.nspname NOT IN ('pg_catalog', 'information_schema')",
                    &[],
                )
                .await?;
            let tables: Vec<(String, String)> = tables.iter().map(|r| (r.get(0), r.get(1))).collect();
            let mut outcomes = Vec::new();
            for (t, column) in &tables {
                for sql in [
                    format!("SELECT * FROM {t} LIMIT 1"),
                    format!("INSERT INTO {t} DEFAULT VALUES"),
                    format!("UPDATE {t} SET {column} = DEFAULT"),
                    format!("DELETE FROM {t}"),
                ] {
                    let r = plow.batch_execute(&format!("BEGIN; {sql}; ROLLBACK;")).await;
    #[expect(clippy::let_underscore_must_use, reason = "it fails only when no transaction is left open")]
                    let _ = plow.batch_execute("ROLLBACK").await;
                    let refused = match &r {
                        Err(e) => e.code() == Some(&tokio_postgres::error::SqlState::INSUFFICIENT_PRIVILEGE),
                        Ok(()) => false,
                    };
                    outcomes.push(json!({"sql": sql, "refused": refused}));
                }
            }
            w.scratch.insert("tables".into(), json!(tables));
            w.scratch.insert("outcomes".into(), json!(outcomes));
            Ok(())
        }
}

#[then(regex = r"^the database refuses it$")]
async fn database_refuses(w: &mut SluiceWorld) -> Result<(), String> {
    step! {
        let tables = w.scratch.get("tables").and_then(Value::as_array).cloned().unwrap_or_default();
        ensure!(!tables.is_empty(), "the budget store holds no table at all");
        let outcomes = w.scratch.get("outcomes").and_then(Value::as_array).cloned().unwrap_or_default();
        let allowed: Vec<_> = outcomes.iter().filter(|o| o["refused"] != json!(true)).map(|o| o["sql"].clone()).collect();
        ensure!(allowed.is_empty(), "plow's role was not refused: {allowed:?}");
        Ok(())
    }
}

#[then(regex = r"^the reservation is unchanged$")]
async fn reservation_unchanged(w: &mut SluiceWorld) -> Result<(), String> {
    step! {
        let before = w.scratch.get("held_before").cloned().context("no reservation")?;
        let now = w.spend("att-held").await?;
        ensure!(now.raw == before, "the attempt changed:\n{before}\n→\n{}", now.raw);
        let room = w.expected_room("team-a")?;
        w.assert_room("team-a", room).await
    }
}

#[given(regex = r"^an attempt key whose budget covers the reservation of exactly one request$")]
async fn budget_for_exactly_one(w: &mut SluiceWorld) -> Result<(), String> {
    step! {
        let mut spec = TeamSpec::new("team-a", Kind::Anthropic);
        spec.concurrency = 4;
        w.put_team(spec).await?;
        // At most one reservation fits, whichever input price the core reserves at; after one
        // request settles, what is left cannot cover another.
        let ceiling = w.prices.reservation_ceiling("mock-claude-a", DEFAULT_COUNT, 100)?;
        w.new_agent_on("team-a", ceiling * dec("1.05"), Duration::from_secs(1800)).await?;
        Ok(())
    }
}

#[given(regex = r"^a concurrency limit above one$")]
async fn concurrency_above_one(w: &mut SluiceWorld) -> Result<(), String> {
    step! {
        let c = w.team("team-a")?.concurrency;
        ensure!(c > 1, "fixture: the team's concurrency limit is {c}");
        Ok(())
    }
}

#[when(regex = r"^the agent sends several requests at the same moment$")]
async fn several_at_once(w: &mut SluiceWorld) -> Result<(), String> {
    step! {
        let agent = w.agent.clone().context("no agent")?;
        let body = w.standard_body(Format::Messages).await?;
        w.mark_provider().await;
        let dep = w.dep().await?;
        let url = format!("{}/v1/messages", dep.attempt_edge_base());
        let barrier = Arc::new(tokio::sync::Barrier::new(4));
        let mut tasks = Vec::new();
        for _ in 0..4 {
            let client = dep.vm_client(agent.source)?;
            let (url, body, ticket, barrier) = (url.clone(), body.clone(), agent.ticket.clone(), barrier.clone());
            tasks.push(tokio::spawn(async move {
                barrier.wait().await;
                let res = client.post(url).header("x-api-key", ticket).header("anthropic-version", "2023-06-01").json(&body).send().await?;
                Answer::read("POST /v1/messages (concurrent)", res).await
            }));
        }
        w.answers.clear();
        for t in tasks {
            let a = t.await??;
            w.set_last(a);
        }
        Ok(())
    }
}

#[then(regex = r"^exactly one is reserved and sent$")]
async fn exactly_one_sent(w: &mut SluiceWorld) -> Result<(), String> {
    step! {
        let ok = w.answers.iter().filter(|a| a.status == 200).count();
        let got: Vec<String> = w.answers.iter().map(|a| format!("{} {}", a.status, String::from_utf8_lossy(&a.body))).collect();
        ensure!(ok == 1, "{ok} requests passed: {}", got.join("; "));
        let sent = w.provider_received_since_mark().await?.into_iter().filter(|r| r.is_inference()).count();
        ensure!(sent == 1, "the provider received {sent} model requests");
        Ok(())
    }
}

#[then(regex = r"^the others are answered 422 with the code `?budget_exceeded`?$")]
async fn others_422(w: &mut SluiceWorld) -> Result<(), String> {
    step! {
        for a in w.answers.iter().filter(|a| a.status != 200) {
            a.expect_error(422, "budget_exceeded")?;
        }
        Ok(())
    }
}

#[given(regex = r"^a stream in flight with its reservation held$")]
async fn stream_in_flight_held(w: &mut SluiceWorld) -> Result<(), String> {
    step! {
        let mut spec = TeamSpec::new("team-a", Kind::Anthropic);
        spec.concurrency = 1;
        w.put_team(spec).await?;
        w.new_agent_on("team-a", dec("1"), Duration::from_secs(1800)).await?;
        w.start_held(Format::Messages, true, None).await?;
        Ok(())
    }
}

#[when(regex = r"^the core process is killed and restarted$")]
async fn core_killed(w: &mut SluiceWorld) -> Result<(), String> {
    step! {
            let dep = w.dep().await?;
            dep.kill(PartName::Core).await?;
            dep.spawn(PartName::Core).await?;
            // The client's stream ends with the core; the mock keeps nothing open.
            if let Some(h) = w.held.pop() {
                if let Some(s) = &h.script { w.mock().await?.release(s).await?; }
    #[expect(clippy::let_underscore_must_use, reason = "however the client's stream ended, the core was killed under it")]
                let _ = tokio::time::timeout(Duration::from_secs(10), h.task).await;
            }
            Ok(())
        }
}

#[then(regex = r"^the key's concurrency lease is free again$")]
async fn lease_free(w: &mut SluiceWorld) -> Result<(), String> {
    step! {
        let agent = w.agent.clone().context("no agent")?;
        let s = w.spend(&agent.attempt).await?;
        w.scratch.insert("reserved_after_restart".into(), json!(s.reserved.to_string()));
        let body = w.standard_body(Format::Messages).await?;
        let a = w.agent_send(Format::Messages.path(), &body).await?;
        a.expect_status(200).context("a request right after the restart")?;
        Ok(())
    }
}

#[then(regex = r"^the money stays reserved until the request is settled or swept$")]
async fn money_stays_reserved(w: &mut SluiceWorld) -> Result<(), String> {
    step! {
        let reserved: Decimal = w.scratch.get("reserved_after_restart").and_then(Value::as_str).context("no reading")?.parse()?;
        ensure!(reserved > Decimal::ZERO, "nothing was reserved right after the restart");
        let agent = w.agent.clone().context("no agent")?;
        let s = w.spend_until(&agent.attempt, SWEEP_AFTER_SECONDS * 3 + 10, |s| s.reserved.is_zero()).await.context("the sweep releasing the cut request")?;
        w.scratch.insert("spent_after_sweep".into(), json!(s.spent.to_string()));
        Ok(())
    }
}

/// The request log rows of the deployment, read with the operator command.
async fn request_log(w: &mut SluiceWorld) -> anyhow::Result<Vec<Value>> {
    w.dep().await?.ops("request-log").await
}

#[then(regex = r"^the request log never shows less than was metered$")]
async fn log_not_less_than_metered(w: &mut SluiceWorld) -> Result<(), String> {
    step! {
        let rows = request_log(w).await?;
        ensure!(rows.len() == 2, "the request log holds {} rows for the killed stream and the request after it", rows.len());
        // The held stream's message_start reported 1000 input tokens before the kill.
        let floor = w.prices.cost("mock-claude-a", Usage { input: DEFAULT_INPUT, ..Usage::default() })?;
        let mut costs: Vec<Decimal> = rows.iter().map(|r| decimal_at(r, "/cost/amount")).collect::<anyhow::Result<_>>()?;
        costs.sort();
        let lowest = costs.first().copied().unwrap_or_default();
        ensure!(lowest >= floor, "a request log row shows {lowest}, less than the {floor} metered before the kill");
        // What the log shows is what the key was charged.
        let spent: Decimal = w.scratch.get("spent_after_sweep").and_then(Value::as_str).context("no reading")?.parse()?;
        let logged: Decimal = costs.into_iter().sum();
        ensure!(logged == spent, "the request log sums to {logged}, the key was charged {spent}");
        Ok(())
    }
}

// ── SLUICE-ARCH-TRUSTED-EDGE ─────────────────────────────────────────────────────────────

#[given(
    regex = r"^plumb's review service, called by plow's core, with the client certificate issued to it$"
)]
async fn plumb_review_service(w: &mut SluiceWorld) -> Result<(), String> {
    step! {
        let mut spec = TeamSpec::new("team-a", Kind::Anthropic);
        spec.budget = dec("10");
        spec.attempt_budget = dec("1");
        w.put_team(spec).await?;
        let id = w.dep().await?.pki.plumb_review_client.clone();
        w.caller = Some(Caller { identity: Some(id), team: None });
        Ok(())
    }
}

#[when(
    regex = r"^it sends a Messages request through the trusted edge for the team `?([a-z0-9-]+)`?$"
)]
async fn trusted_messages_for_team(w: &mut SluiceWorld, team: String) -> Result<(), String> {
    step! {
        if let Some(c) = w.caller.as_mut() { c.team = Some(team); }
        let body = Format::Messages.body("mock-claude-a");
        w.mark_provider().await;
        let a = w.trusted_send(reqwest::Method::POST, "/v1/messages", Some(&body)).await?;
        w.set_last(a);
        Ok(())
    }
}

#[then(regex = r"^the request is reserved and metered against the budget of `?([a-z0-9-]+)`?$")]
async fn metered_against_team(w: &mut SluiceWorld, team: String) -> Result<(), String> {
    step! {
        w.last()?.expect_status(200)?;
        let rows = request_log(w).await?;
        let row = rows.last().context("the request log is empty")?.clone();
        ensure!(row.get("team_id").and_then(Value::as_str) == Some(team.as_str()), "the row's team is {:?}", row.get("team_id"));
        let cost = decimal_at(&row, "/cost/amount")?;
        let want = w.prices.cost("mock-claude-a", Usage { input: DEFAULT_INPUT, output: DEFAULT_OUTPUT, ..Usage::default() })?;
        ensure!(cost == want, "the request cost {cost}, the usage prices at {want}");
        // The caller key's own budget (the team's attempt budget, OQ-18) is reserved from the team.
        let room = w.team(&team)?.budget - w.team(&team)?.attempt_budget;
        w.assert_room(&team, room).await
    }
}

#[then(regex = r"^the request log names the trusted edge's caller key$")]
async fn log_names_caller_key(w: &mut SluiceWorld) -> Result<(), String> {
    step! {
        let rows = request_log(w).await?;
        let row = rows.last().context("the request log is empty")?;
        ensure!(row.get("key_kind").and_then(Value::as_str) == Some("caller"), "the row's key kind is {:?}", row.get("key_kind"));
        ensure!(row.get("key_id").and_then(Value::as_str).is_some_and(|k| !k.is_empty()), "the row names no key");
        ensure!(row.get("edge").and_then(Value::as_str) == Some("trusted"), "the row's edge is {:?}", row.get("edge"));
        Ok(())
    }
}

#[given(regex = r"^a caller of the trusted edge with its client certificate$")]
async fn caller_with_cert(w: &mut SluiceWorld) -> Result<(), String> {
    step! {
        w.ensure_team(Kind::Anthropic).await?;
        let id = w.dep().await?.pki.plow_core_client.clone();
        w.caller = Some(Caller { identity: Some(id), team: None });
        Ok(())
    }
}

#[when(regex = r"^it sends a Messages request without the `?Sluice-Team`? header$")]
async fn trusted_without_team(w: &mut SluiceWorld) -> Result<(), String> {
    step! {
        let body = Format::Messages.body("mock-claude-a");
        w.mark_provider().await;
        let a = w.trusted_send(reqwest::Method::POST, "/v1/messages", Some(&body)).await?;
        w.set_last(a);
        Ok(())
    }
}

#[then(regex = r"^nothing is reserved and the provider receives nothing$")]
async fn nothing_reserved_provider_nothing(w: &mut SluiceWorld) -> Result<(), String> {
    step! {
        let got = w.provider_received_since_mark().await?;
        ensure!(got.is_empty(), "the provider received {} request(s)", got.len());
        let room = w.expected_room("team-a")?;
        w.assert_room("team-a", room).await
    }
}

#[given(
    regex = r"^plumb's CLI in a CI job on a runner of a team's CI, without a client certificate the trusted edge accepts$"
)]
async fn plumb_cli_without_cert(w: &mut SluiceWorld) -> Result<(), String> {
    // The caller holds no certificate the trusted edge accepts; nothing to set up in sluice.
    step! { w.dep().await.map(|_| ()) }
}

#[when(regex = r"^it connects to the trusted edge$")]
async fn connects_to_trusted_edge(w: &mut SluiceWorld) -> Result<(), String> {
    step! {
        let dep = w.dep().await?;
        let (addr, pki) = (dep.trusted_edge_addr(), dep.pki.clone());
        let callers = [
            ("no client certificate", None),
            ("a certificate of another root", Some(&pki.foreign_client)),
            ("a certificate of sluice's root that is no trusted caller's", Some(&pki.admin_client)),
        ];
        let mut tried = Vec::new();
        for (who, identity) in callers {
            let outcome = dep.raw_request(addr, identity, "GET /v1/models HTTP/1.1\r\nHost: localhost\r\nSluice-Team: team-a\r\nConnection: close\r\n\r\n").await?;
            tried.push(json!([who, outcome]));
        }
        w.scratch.insert("connections".into(), Value::Array(tried));
        Ok(())
    }
}

// ── SLUICE-ARCH-ADMIN-LISTENER ───────────────────────────────────────────────────────────

#[given(regex = r"^a caller of the trusted edge$")]
async fn a_trusted_caller(w: &mut SluiceWorld) -> Result<(), String> {
    step! {
        w.ensure_team(Kind::Anthropic).await?;
        let id = w.dep().await?.pki.plow_core_client.clone();
        w.caller = Some(Caller { identity: Some(id), team: Some("team-a".into()) });
        let before = w.dep().await?.ops("admin-log").await?;
        w.scratch.insert("admin_log_len".into(), json!(before.len()));
        Ok(())
    }
}

#[when(regex = r"^it sends a request to `?(/v1/admin/[^`]+)`?$")]
async fn sends_to_admin_path(w: &mut SluiceWorld, path: String) -> Result<(), String> {
    step! {
        let mut spec = w.team("team-a")?.clone();
        spec.models = vec!["mock-claude-a".into()];
        spec.budget = dec("1000000");
        w.mark_provider().await;
        let a = w.trusted_send(reqwest::Method::PUT, &path, Some(&spec.body())).await?;
        w.set_last(a);
        Ok(())
    }
}

#[then(regex = r"^the request does not reach the admin API$")]
async fn not_reach_admin(w: &mut SluiceWorld) -> Result<(), String> {
    step! {
        w.last()?.expect_error(404, "route_unknown")?;
        let before = w.scratch.get("admin_log_len").and_then(Value::as_u64).unwrap_or(0);
        let after = w.dep().await?.ops("admin-log").await?;
        ensure!(u64::try_from(after.len())? == before, "the admin log grew from {before} to {} entries", after.len());
        Ok(())
    }
}

#[then(regex = r"^the team is unchanged$")]
async fn team_unchanged(w: &mut SluiceWorld) -> Result<(), String> {
    step! {
        let mut want = w.team("team-a")?.models.clone();
        want.sort();
        let got = w.trusted_models("team-a").await?;
        ensure!(got == want, "the team's models are now {got:?}, were {want:?}");
        Ok(())
    }
}

/// The admin log entry of the call that `pred` picks.
fn admin_entry(
    w: &SluiceWorld,
    what: &str,
    pred: impl Fn(&Value) -> bool,
) -> anyhow::Result<Value> {
    let rows = w
        .scratch
        .get("admin_log")
        .and_then(Value::as_array)
        .cloned()
        .context("the admin log was not read")?;
    rows.into_iter()
        .rev()
        .find(|r| pred(r))
        .with_context(|| format!("the admin log holds no {what}"))
}

pub fn check_caller_and_time(entry: &Value) -> anyhow::Result<()> {
    ensure!(
        entry.get("caller").and_then(Value::as_str) == Some("plow-admin"),
        "the entry's caller is {:?}",
        entry.get("caller")
    );
    let t = entry
        .get("time")
        .and_then(Value::as_str)
        .context("the entry has no time")?;
    let t = time::OffsetDateTime::parse(t, &time::format_description::well_known::Rfc3339)?;
    let age = time::OffsetDateTime::now_utc() - t;
    ensure!(
        age.whole_seconds().abs() < 600,
        "the entry's time {t} is not the call's"
    );
    Ok(())
}

#[given(regex = r"^plow puts the team `?([a-z0-9-]+)`? with a new monthly budget$")]
async fn puts_team_new_budget(w: &mut SluiceWorld, team: String) -> Result<(), String> {
    step! {
        let mut spec = TeamSpec::new(&team, Kind::Anthropic);
        spec.budget = dec("10");
        w.put_team(spec.clone()).await?;
        spec.budget = dec("20");
        w.put_team(spec).await?;
        Ok(())
    }
}

#[when(regex = r"^an operator reads the admin log$")]
async fn operator_reads_admin_log(w: &mut SluiceWorld) -> Result<(), String> {
    step! {
        let rows = w.dep().await?.ops("admin-log").await?;
        w.scratch.insert("admin_log".into(), Value::Array(rows));
        Ok(())
    }
}

#[then(
    regex = r"^the log holds the call with its caller, its time, and the budget before and after$"
)]
async fn log_team_change(w: &mut SluiceWorld) -> Result<(), String> {
    step! {
        let e = admin_entry(w, "putTeam of team-a to 20", |r| {
            r.get("operation").and_then(Value::as_str) == Some("putTeam")
                && r.pointer("/after/budget/amount").and_then(Value::as_str).and_then(|s| s.parse::<Decimal>().ok()) == Some(dec("20"))
        })?;
        check_caller_and_time(&e)?;
        let before = e.pointer("/before/budget/amount").and_then(Value::as_str).context("no budget before")?;
        ensure!(before.parse::<Decimal>()? == dec("10"), "the budget before is {before}");
        Ok(())
    }
}

#[given(regex = r"^plow registers an attempt of `?([a-z0-9-]+)`?$")]
async fn registers_attempt_of(w: &mut SluiceWorld, team: String) -> Result<(), String> {
    step! {
        w.put_team(TeamSpec::new(&team, Kind::Anthropic)).await?;
        let mut body = SluiceWorld::registration_body(&team, dec("1"), "PT30M");
        body["reference"] = json!("plow-task-42/attempt-1");
        let a = w.register_raw("att-logged", body).await?;
        a.expect_status(201).context("fixture: the registration must pass")?;
        Ok(())
    }
}

#[then(
    regex = r"^the log holds the call with its caller, its time, the attempt, its budget and the `?reference`? plow gave with it$"
)]
async fn log_registration(w: &mut SluiceWorld) -> Result<(), String> {
    step! {
        let e = admin_entry(w, "registerAttempt of att-logged", |r| {
            r.get("operation").and_then(Value::as_str) == Some("registerAttempt")
                && r.to_string().contains("att-logged")
        })?;
        check_caller_and_time(&e)?;
        let text = e.to_string();
        ensure!(text.contains("plow-task-42/attempt-1"), "the entry does not hold the reference: {e}");
        let budget = e.pointer("/request/budget").or_else(|| e.pointer("/after/budget")).context("the entry holds no budget")?;
        ensure!(money(&json!({"b": budget}), "b")? == dec("1"), "the entry's budget is {budget}");
        Ok(())
    }
}

// ── SLUICE-ARCH-METERING ─────────────────────────────────────────────────────────────────

#[given(regex = r"^a request that names one model and an answer that reports another$")]
async fn names_one_reports_another(w: &mut SluiceWorld) -> Result<(), String> {
    step! {
        w.new_agent(Kind::Anthropic, dec("1"), Duration::from_secs(1800)).await?;
        w.pending_body = Some(Format::Messages.body("mock-claude-b"));
        w.scratch.insert("script".into(), json!({"route": "messages", "times": 1, "model": "mock-claude-a"}));
        w.scratch.insert("format".into(), json!("messages"));
        Ok(())
    }
}

#[given(regex = r"^a Responses answer whose `?input_tokens`? include cached tokens$")]
async fn responses_cached(w: &mut SluiceWorld) -> Result<(), String> {
    step! {
        w.new_agent(Kind::OpenAi, dec("1"), Duration::from_secs(1800)).await?;
        w.pending_body = Some(Format::Responses.body("mock-gpt-a"));
        w.scratch.insert("script".into(), json!({
            "route": "responses", "times": 1,
            "usage": {"input_tokens": 1000, "input_tokens_details": {"cached_tokens": 600},
                      "output_tokens": 50, "output_tokens_details": {"reasoning_tokens": 0}, "total_tokens": 1050}
        }));
        w.scratch.insert("format".into(), json!("responses"));
        Ok(())
    }
}

#[given(regex = r"^a provider answer whose usage carries a field the core has never seen$")]
async fn usage_unknown_field(w: &mut SluiceWorld) -> Result<(), String> {
    step! {
        w.new_agent(Kind::Anthropic, dec("1"), Duration::from_secs(1800)).await?;
        w.pending_body = Some(Format::Messages.body("mock-claude-a"));
        w.scratch.insert("script".into(), json!({"route": "messages", "times": 1, "usage_extra": {"x_tokens_sluice_never_saw": 7}}));
        w.scratch.insert("format".into(), json!("messages"));
        Ok(())
    }
}

#[when(regex = r"^the core settles the request$")]
async fn core_settles(w: &mut SluiceWorld) -> Result<(), String> {
    step! {
        let format = match w.scratch.get("format").and_then(Value::as_str) {
            Some("responses") => Format::Responses,
            _ => Format::Messages,
        };
        let body = w.pending_body.clone().context("no request")?;
        // Hold the answer, read what the request holds reserved, then let it settle.
        let agent = w.agent.clone().context("no agent")?;
        let mock = w.mock().await?;
        let before = mock.requests().await?.len();
        let mut script = w.scratch.get("script").cloned().unwrap_or_else(|| json!({"route": format.route(), "times": 1}));
        script["hold"] = json!("before_first_byte");
        let hold = mock.script(script).await?;
        w.mark_provider().await;
        let dep = w.dep().await?;
        let client = dep.vm_client(agent.source)?;
        let req = format.sign(client.post(format!("{}{}", dep.attempt_edge_base(), format.path())).json(&body), &agent.ticket);
        let task = tokio::spawn(async move { req.send().await });
        let deadline = tokio::time::Instant::now() + Duration::from_secs(10);
        while mock.requests().await?.iter().skip(before).filter(|r| r.is_inference()).count() == 0 {
            ensure!(tokio::time::Instant::now() < deadline, "the request never reached the provider");
            tokio::time::sleep(Duration::from_millis(100)).await;
        }
        let held = w.spend(&agent.attempt).await?;
        w.scratch.insert("reserved_in_flight".into(), json!(held.reserved.to_string()));
        mock.release(&hold).await?;
        let res = task.await??;
        let a = Answer::read(format!("POST {}", format.path()), res).await?;
        w.set_last(a);
        w.spend_until(&agent.attempt, 10, |s| s.reserved.is_zero()).await.context("the request settled")?;
        Ok(())
    }
}

async fn spent(w: &mut SluiceWorld) -> anyhow::Result<crate::answer::Spend> {
    let agent = w.agent.clone().context("no agent")?;
    w.spend(&agent.attempt).await
}

#[then(regex = r"^the cost is priced at the answered model's prices$")]
async fn priced_at_answered_model(w: &mut SluiceWorld) -> Result<(), String> {
    step! {
        w.last()?.expect_status(200)?;
        let s = spent(w).await?;
        let usage = Usage { input: DEFAULT_INPUT, output: DEFAULT_OUTPUT, ..Usage::default() };
        let want = w.prices.cost("mock-claude-a", usage)?;
        let asked = w.prices.cost("mock-claude-b", usage)?;
        ensure!(s.spent == want, "charged {}; the answered model prices it at {want} (the asked one at {asked})", s.spent);
        Ok(())
    }
}

#[then(
    regex = r"^the cached tokens are charged at the cache-read price and the rest of the input at the input price$"
)]
async fn cached_at_cache_read(w: &mut SluiceWorld) -> Result<(), String> {
    step! {
        w.last()?.expect_status(200)?;
        let s = spent(w).await?;
        let want = w.prices.cost("mock-gpt-a", Usage { input: 400, cache_read: 600, output: 50, ..Usage::default() })?;
        ensure!(s.spent == want, "charged {}, expected {want}", s.spent);
        Ok(())
    }
}

#[then(regex = r"^no token is charged twice$")]
async fn no_token_twice(w: &mut SluiceWorld) -> Result<(), String> {
    step! {
        let s = spent(w).await?;
        ensure!(
            s.token("input") == 400 && s.token("cacheRead") == 600 && s.token("output") == 50,
            "the tokens by class are {:?}; expected input 400, cacheRead 600, output 50", s.tokens
        );
        Ok(())
    }
}

#[then(regex = r"^the core charges the whole reservation$")]
async fn charges_whole_reservation(w: &mut SluiceWorld) -> Result<(), String> {
    step! {
        let reserved: Decimal = w.scratch.get("reserved_in_flight").and_then(Value::as_str).context("no reading")?.parse()?;
        ensure!(reserved > Decimal::ZERO, "nothing was reserved while the request was in flight");
        let s = spent(w).await?;
        ensure!(s.spent == reserved, "charged {}, the whole reservation was {reserved}", s.spent);
        Ok(())
    }
}

#[then(regex = r"^an alert names the field$")]
async fn alert_names_field(w: &mut SluiceWorld) -> Result<(), String> {
    step! {
        let log = w.dep().await?.log(PartName::Core);
        let found = log.lines().any(|l| {
            serde_json::from_str::<Value>(l).is_ok_and(|v| {
                v.get("level").and_then(Value::as_str) == Some("alert")
                    && v.to_string().contains("x_tokens_sluice_never_saw")
            })
        });
        ensure!(found, "the core's log holds no alert naming x_tokens_sluice_never_saw");
        Ok(())
    }
}

#[then(regex = r"^the client receives the answer unchanged$")]
async fn client_receives_unchanged(w: &mut SluiceWorld) -> Result<(), String> {
    step! {
        let last = w.last()?.clone();
        last.expect_status(200)?;
        let answers = w.mock().await?.answers().await?;
        ensure!(answers.iter().any(|a| a.body == last.body), "the client's answer is not the provider's");
        Ok(())
    }
}

#[given(regex = r"^a configured retention period, and request log rows younger than it$")]
async fn retention_rows(w: &mut SluiceWorld) -> Result<(), String> {
    step! {
        w.agent().await?;
        w.activate().await?;
        w.activate().await?;
        let rows = request_log(w).await?;
        ensure!(rows.len() >= 2, "fixture: the request log holds {} rows", rows.len());
        w.scratch.insert("rows_before".into(), Value::Array(rows));
        Ok(())
    }
}

#[when(regex = r"^the retention job runs$")]
async fn retention_runs(w: &mut SluiceWorld) -> Result<(), String> {
    step! {
        w.dep().await?.ops("retention").await?;
        Ok(())
    }
}

#[then(regex = r"^those rows are still in the request log$")]
async fn rows_still_there(w: &mut SluiceWorld) -> Result<(), String> {
    step! {
        let before = w.scratch.get("rows_before").and_then(Value::as_array).cloned().unwrap_or_default();
        let after = request_log(w).await?;
        for row in &before {
            let id = row.get("provider_request_id").cloned().unwrap_or(Value::Null);
            ensure!(after.iter().any(|r| r.get("provider_request_id") == Some(&id)), "the row of {id} is gone");
        }
        Ok(())
    }
}

#[given(regex = r"^a day of requests of one team to one provider$")]
async fn day_of_requests(w: &mut SluiceWorld) -> Result<(), String> {
    step! {
        let team = w.ensure_team(Kind::Anthropic).await?;
        let mut attempts = Vec::new();
        for n in 0..2 {
            let agent = w.new_agent_on(&team, dec("1"), Duration::from_secs(1800)).await?;
            attempts.push(json!(agent.attempt));
            for _ in 0..=n {
                w.activate().await?;
            }
        }
        w.scratch.insert("day_attempts".into(), Value::Array(attempts));
        Ok(())
    }
}

#[when(regex = r"^the request log rows of that team, provider and day are summed$")]
async fn rows_summed(w: &mut SluiceWorld) -> Result<(), String> {
    step! {
        let today = time::OffsetDateTime::now_utc().date().to_string();
        let rows: Vec<Value> = request_log(w).await?.into_iter().filter(|r| {
            r.get("team_id").and_then(Value::as_str) == Some("team-a")
                && r.get("provider").and_then(Value::as_str) == Some("mock-anthropic")
                && r.get("time").and_then(Value::as_str).is_some_and(|t| t.starts_with(&today))
        }).collect();
        let sum: Decimal = rows.iter().map(|r| decimal_at(r, "/cost/amount")).collect::<anyhow::Result<Vec<_>>>()?.into_iter().sum();
        w.scratch.insert("day_rows".into(), Value::Array(rows));
        w.scratch.insert("day_sum".into(), json!(sum.to_string()));
        Ok(())
    }
}

#[then(regex = r"^every row names the provider's request identifier$")]
async fn rows_name_request_id(w: &mut SluiceWorld) -> Result<(), String> {
    step! {
        let rows = w.scratch.get("day_rows").and_then(Value::as_array).cloned().unwrap_or_default();
        ensure!(rows.len() == 3, "the day has {} rows, the team made 3 requests", rows.len());
        let answers = w.mock().await?.answers().await?;
        let ids: Vec<String> = answers.iter().filter_map(|a| a.headers.get("request-id").cloned()).collect();
        for r in &rows {
            let id = r.get("provider_request_id").and_then(Value::as_str).unwrap_or_default();
            ensure!(!id.is_empty() && ids.iter().any(|i| i == id), "the row {r} names no request identifier the provider gave");
        }
        Ok(())
    }
}

#[then(regex = r"^the sum is what sluice charged the team for that day$")]
async fn sum_is_charged(w: &mut SluiceWorld) -> Result<(), String> {
    step! {
        let sum: Decimal = w.scratch.get("day_sum").and_then(Value::as_str).context("no sum")?.parse()?;
        let attempts = w.scratch.get("day_attempts").and_then(Value::as_array).cloned().unwrap_or_default();
        let mut charged = Decimal::ZERO;
        for a in attempts {
            charged += w.spend(a.as_str().unwrap_or_default()).await?.spent;
        }
        ensure!(sum == charged, "the request log sums to {sum}, sluice charged {charged}");
        ensure!(charged > Decimal::ZERO, "nothing was charged");
        Ok(())
    }
}

// ── SLUICE-ARCH-MOCK ─────────────────────────────────────────────────────────────────────

#[given(regex = r"^a production configuration with the mock provider enabled$")]
async fn production_with_mock(w: &mut SluiceWorld) -> Result<(), String> {
    step! { w.dep().await.map(|_| ()) }
}

#[when(regex = r"^the core starts$")]
async fn the_core_starts(w: &mut SluiceWorld) -> Result<(), String> {
    step! {
        let (status, out, listening) = w.dep().await?.start_production_core_with_mock(Duration::from_secs(10)).await?;
        w.scratch.insert("production_core".into(), json!({
            "exited": status.is_some(),
            "success": status.map(|s| s.success()),
            "output": out,
            "listening": listening,
        }));
        Ok(())
    }
}

#[then(regex = r"^the core refuses to start and says why$")]
async fn core_refuses(w: &mut SluiceWorld) -> Result<(), String> {
    step! {
        let r = w.scratch.get("production_core").cloned().context("the core was not started")?;
        ensure!(r["exited"] == json!(true), "the core did not stop: it is running with the mock in production");
        ensure!(r["success"] == json!(false), "the core exited successfully");
        ensure!(r["listening"] == json!(false), "the core opened a listener before it refused");
        let out = r["output"].as_str().unwrap_or_default().to_lowercase();
        ensure!(out.contains("mock") && out.contains("production"), "the core did not say why: {out}");
        Ok(())
    }
}

#[given(regex = r"^a recorded Messages stream that the mock breaks in the middle of the text$")]
async fn broken_stream(w: &mut SluiceWorld) -> Result<(), String> {
    step! {
        w.new_agent(Kind::Anthropic, dec("1"), Duration::from_secs(1800)).await?;
        w.mock().await?.script(json!({"route": "messages", "times": 3, "break": "mid_text"})).await?;
        Ok(())
    }
}

#[when(regex = r"^the conformance tests replay it through the attempt edge$")]
async fn replay_broken(w: &mut SluiceWorld) -> Result<(), String> {
    step! {
        w.answers.clear();
        for _ in 0..3 {
            let body = w.standard_body(Format::Messages).await?;
            let a = agent_stream(w, Format::Messages, body).await?;
            w.set_last(a);
        }
        Ok(())
    }
}

#[then(regex = r"^the request is settled by the same rule on every run$")]
async fn same_rule_every_run(w: &mut SluiceWorld) -> Result<(), String> {
    step! {
        let agent = w.agent.clone().context("no agent")?;
        w.spend_until(&agent.attempt, SWEEP_AFTER_SECONDS * 3 + 10, |s| s.reserved.is_zero() && s.requests == 3).await.context("all three runs settled")?;
        let rows = request_log(w).await?;
        ensure!(rows.len() == 3, "the request log holds {} rows for 3 runs", rows.len());
        let costs: Vec<Decimal> = rows.iter().map(|r| decimal_at(r, "/cost/amount")).collect::<anyhow::Result<_>>()?;
        ensure!(costs.windows(2).all(|c| c[0] == c[1]), "the runs were charged differently: {costs:?}");
        Ok(())
    }
}

#[then(
    regex = r"^the request log never shows less than the usage the stream reported before the break$"
)]
async fn not_less_than_before_break(w: &mut SluiceWorld) -> Result<(), String> {
    step! {
        let answers = w.mock().await?.answers().await?;
        let rows = request_log(w).await?;
        for a in answers.iter().filter(|a| !a.complete) {
            let floor = metered_before_cut(w, "mock-claude-a", &a.body)?;
            for r in &rows {
                let cost = decimal_at(r, "/cost/amount")?;
                ensure!(cost >= floor, "a row shows {cost}, below the {floor} the stream reported before the break");
            }
        }
        ensure!(answers.iter().any(|a| !a.complete), "the mock broke no stream");
        Ok(())
    }
}

#[given(regex = r"^the conformance suite$")]
async fn the_conformance_suite(w: &mut SluiceWorld) -> Result<(), String> {
    step! {
        w.ensure_team(Kind::Anthropic).await?;
        w.ensure_team(Kind::OpenAi).await?;
        Ok(())
    }
}

#[when(regex = r"^it runs against the mock provider$")]
async fn runs_against_mock(w: &mut SluiceWorld) -> Result<(), String> {
    step! {
        w.answers.clear();
        let mut passed = Vec::new();
        for format in [Format::Messages, Format::Responses, Format::Chat] {
            let agent = w.new_agent(format.kind(), dec("1"), Duration::from_secs(1800)).await?;
            let body = w.standard_body(format).await?;
            let mut spent = Decimal::ZERO;
            for (n, stream) in [(1, false), (2, true)] {
                w.mark_provider().await;
                let a = if stream {
                    agent_stream(w, format, body.clone()).await?
                } else {
                    w.agent_send(format.path(), &body).await?
                };
                a.expect_status(200)?;
                let s = w.spend_until(&agent.attempt, 10, |s| s.requests == n && s.reserved.is_zero()).await.context("the request settled")?;
                let sent = w.provider_received_since_mark().await?.into_iter().find(|r| r.is_inference()).context("the provider received no model request")?;
                let answer = w.mock().await?.answers().await?.into_iter().find(|x| x.request_seq == sent.seq).context("the mock recorded no answer")?;
                passed.push(json!({
                    "format": format.route(),
                    "stream": stream,
                    "charged": (s.spent - spent).to_string(),
                    "answer_unchanged": if stream { sse_events(&a.body) == sse_events(&answer.body) } else { a.body == answer.body },
                    "asked_for_usage": sent.json()?.pointer("/stream_options/include_usage"),
                }));
                spent = s.spent;
            }
        }
        w.scratch.insert("conformance".into(), Value::Array(passed));
        // Without the store: a registration, and a key for a ticket issued before the cut.
        let spare = w.new_agent(Kind::Anthropic, dec("1"), Duration::from_secs(1800)).await?;
        w.cut_store().await?;
        w.mark_provider().await;
        let reg = w.register_raw("att-during-outage", SluiceWorld::registration_body("team-a", dec("0.5"), "PT30M")).await?;
        let body = w.standard_body(Format::Messages).await?;
        let res = w.vm_send(VmRequest::messages(spare.source, Some(&spare.ticket), &body)?).await?;
        let first = Answer::read("POST /v1/messages during the outage", res).await?;
        w.scratch.insert("outage".into(), json!({"registration": reg.status, "request": first.status, "request_body": first.text()}));
        w.answers = vec![reg, first];
        Ok(())
    }
}

#[then(regex = r"^it passes requests in the Messages, Responses and Chat Completions formats$")]
async fn passes_all_formats(w: &mut SluiceWorld) -> Result<(), String> {
    step! {
        let runs = w.scratch.get("conformance").and_then(Value::as_array).cloned().unwrap_or_default();
        ensure!(runs.len() == 6, "only {} runs", runs.len());
        let usage = Usage { input: DEFAULT_INPUT, output: DEFAULT_OUTPUT, ..Usage::default() };
        for r in &runs {
            ensure!(r["answer_unchanged"] == json!(true), "the client did not receive the provider's answer: {r}");
            // Streamed or not, each request costs exactly what the provider's usage prices at.
            let model = if r["format"] == json!("messages") { "mock-claude-a" } else { "mock-gpt-a" };
            let want = w.prices.cost(model, usage)?;
            ensure!(decimal_at(r, "/charged")? == want, "the request was charged otherwise than {want}: {r}");
            // A Chat Completions stream reports usage only when it is asked to.
            if r["format"] == json!("chat") && r["stream"] == json!(true) {
                ensure!(r["asked_for_usage"] == json!(true), "the provider was not asked for the stream's usage: {r}");
            }
        }
        Ok(())
    }
}

#[then(
    regex = r"^it shows that a budget store that cannot be reached means no key and no provider call$"
)]
async fn outage_no_key_no_call(w: &mut SluiceWorld) -> Result<(), String> {
    step! {
        let reg = w.answers.first().cloned().context("no registration")?;
        reg.expect_error(503, "store_unavailable")?;
        let first = w.answers.get(1).cloned().context("no request")?;
        first.expect_error(503, "store_unavailable")?;
        let got = w.provider_received_since_mark().await?;
        ensure!(got.is_empty(), "the provider received {} request(s) during the outage", got.len());
        Ok(())
    }
}
