//! Steps of sluice's own scenarios (`features/own`): what a requirement says and none of its
//! generated scenarios shows.

use std::{sync::Arc, time::Duration};

use anyhow::{Context, bail, ensure};
use cucumber::{given, then, when};
use serde_json::{Value, json};

use crate::{
    answer::Answer,
    deployment::{PartName, raw_request_of, rustls_client_config},
    step,
    steps::arch::check_caller_and_time,
    store::PgServer,
    world::{Kind, Registration, SluiceWorld, TeamSpec, dec},
};

/// A call that changes nothing: the spend of an attempt nobody registered.
const SPEND_OF_NONE: &str =
    "GET /v1/admin/attempts/att-1/spend HTTP/1.1\r\nHost: localhost\r\nConnection: close\r\n\r\n";

#[when(regex = r"^a client with (.+) connects to the (admin listener|core's internal listener)$")]
async fn client_connects(
    w: &mut SluiceWorld,
    certificate: String,
    listener: String,
) -> Result<(), String> {
    step! {
        let dep = w.dep().await?;
        let pki = dep.pki.clone();
        let identity = match certificate.as_str() {
            "no certificate" => None,
            "a certificate of another root" => Some(&pki.foreign_client),
            "plow's admin client certificate" => Some(&pki.admin_client),
            "the certificate of plow's core" => Some(&pki.plow_core_client),
            "the certificate of an edge" => Some(&pki.attempt_edge_client),
            other => bail!("the suite has no client with {other:?}"),
        };
        let addr = match listener.as_str() {
            "admin listener" => dep.admin_addr(),
            _ => dep.internal_addr(),
        };
        let outcome = dep
            .raw_request(addr, identity, SPEND_OF_NONE)
            .await?;
        w.scratch.insert("connections".into(), json!([[certificate, outcome]]));
        Ok(())
    }
}

/// Long enough for a first call on a busy machine.
const SHORT_LIVED: Duration = Duration::from_secs(5);

#[given(regex = r"^an admin client whose certificate is about to expire has sent a call$")]
async fn short_lived_client(w: &mut SluiceWorld) -> Result<(), String> {
    step! {
        let dep = w.dep().await?;
        let dir = dep.core_config().parent().context("the deployment has no directory")?.to_path_buf();
        // To the second, so it has expired once a whole second more than its life has passed.
        let expired = tokio::time::Instant::now() + SHORT_LIVED + Duration::from_secs(1);
        let identity = dep.pki.admin_client_for(&dir, SHORT_LIVED.try_into()?)?;
        let client = Arc::new(rustls_client_config(&dep.pki.root.cert_pem, Some(&identity))?);
        let outcome = raw_request_of(client.clone(), dep.admin_addr(), SPEND_OF_NONE).await?;
        ensure!(outcome.starts_with("ANSWERED: HTTP/1.1 404"), "fixture: with a valid certificate: {outcome}");
        w.short_lived = Some((client, expired));
        Ok(())
    }
}

#[when(
    regex = r"^its certificate has expired and it connects again, with the TLS session it kept$"
)]
async fn expired_client_connects(w: &mut SluiceWorld) -> Result<(), String> {
    step! {
        let (client, expired) = w.short_lived.take().context("no client with a certificate")?;
        tokio::time::sleep_until(expired).await;
        let outcome = raw_request_of(client, w.dep().await?.admin_addr(), SPEND_OF_NONE).await?;
        w.scratch.insert("connections".into(), json!([["an expired certificate", outcome]]));
        Ok(())
    }
}

#[when(regex = r"^plow's admin client sends half of a registration and then nothing more$")]
async fn half_a_registration(w: &mut SluiceWorld) -> Result<(), String> {
    step! {
        let dep = w.dep().await?;
        let client = dep.pki.admin_client.clone();
        let request = "PUT /v1/admin/attempts/att-half HTTP/1.1\r\nHost: localhost\r\nContent-Length: 100\r\n\r\n{\"teamId\":";
        let outcome = dep.raw_request(dep.admin_addr(), Some(&client), request).await?;
        w.scratch.insert("half".into(), json!(outcome));
        Ok(())
    }
}

#[then(
    regex = r"^the core answers 400 with the code `request_refused`, and the refusal is on record$"
)]
async fn half_refused(w: &mut SluiceWorld) -> Result<(), String> {
    step! {
        let outcome = w.scratch.get("half").and_then(Value::as_str).context("nothing was sent")?;
        ensure!(
            outcome.starts_with("ANSWERED: HTTP/1.1 400") && outcome.contains("\"request_refused\""),
            "the half registration got: {outcome}"
        );
        let rows = w.dep().await?.ops("admin-log").await?;
        let e = rows.iter().find(|r| r["target"] == json!("att-half")).context("the call is not in the admin log")?;
        check_caller_and_time(e)?;
        ensure!(e["status"] == json!(400) && e["request"].is_null(), "the entry is {e}");
        Ok(())
    }
}

#[when(regex = r"^every part of sluice has started$")]
async fn every_part_started(w: &mut SluiceWorld) -> Result<(), String> {
    step! { w.dep().await.map(|_| ()) }
}

/// The parts with a listener that answers every request `501`. A part goes from here, and
/// `stubs.feature` with the last one, when it is implemented.
const STUBS: [PartName; 5] = [
    PartName::Core,
    PartName::Broker,
    PartName::AttemptEdge,
    PartName::TrustedEdge,
    PartName::Mock,
];

#[then(regex = r"^the log of each part that answers every request 501 warns of it$")]
async fn stubs_warn(w: &mut SluiceWorld) -> Result<(), String> {
    step! {
        let dep = w.dep().await?;
        for part in STUBS {
            let log = dep.log(part);
            let warned = log
                .lines()
                .filter_map(|line| serde_json::from_str::<Value>(line).ok())
                .any(|line| line["level"] == "warn" && line["message"].as_str().is_some_and(|m| m.contains("stub")));
            ensure!(warned, "{part:?} does not say that it is a stub:\n{log}");
        }
        Ok(())
    }
}

#[given(regex = r"^a registration sluice refused because it does not hold the team$")]
async fn refused_registration(w: &mut SluiceWorld) -> Result<(), String> {
    step! {
        let body = SluiceWorld::registration_body("team-nobody-holds", dec("0.5"), "PT30M");
        w.register_raw("att-refused", body).await?.expect_error(404, "team_unknown")
    }
}

#[then(regex = r"^the log holds the refused call with its caller, its time and the answer$")]
async fn log_holds_refused(w: &mut SluiceWorld) -> Result<(), String> {
    step! {
        let rows = w.scratch.get("admin_log").and_then(Value::as_array).cloned().context("the admin log was not read")?;
        let e = rows.iter().find(|r| r["target"] == json!("att-refused")).context("the refused call is not in the admin log")?;
        check_caller_and_time(e)?;
        ensure!(e["operation"] == json!("registerAttempt"), "the entry's operation is {}", e["operation"]);
        ensure!(e["status"] == json!(404) && e["code"] == json!("team_unknown"), "the entry's answer is {} {}", e["status"], e["code"]);
        ensure!(e.pointer("/request/teamId") == Some(&json!("team-nobody-holds")), "the entry does not hold what was asked: {e}");
        Ok(())
    }
}

#[when(
    regex = r"^the budget store, the admin log and the logs of every part are searched for the ticket$"
)]
async fn search_for_ticket(w: &mut SluiceWorld) -> Result<(), String> {
    step! {
        let ticket = w.agent.clone().context("no agent")?.ticket;
        // A second ticket, so that a voided one is searched for too.
        let attempt = w.subjects.first().cloned().context("no attempt")?;
        let newer = w.ticket(&attempt, Duration::from_secs(1800), None).await?;
        let dep = w.dep().await?;
        let admin_log = Value::Array(dep.ops("admin-log").await?).to_string();
        let store = PgServer::get().await?.dump(&dep.database).await?;
        ensure!(store.contains(&attempt), "fixture: the search of the budget store did not see the attempt");
        let places = [("the budget store", store), ("the admin log", admin_log.clone()), ("the logs", dep.logs())];
        let mut found = Vec::new();
        for t in [&ticket, &newer] {
            let hex: String = t.bytes().map(|b| format!("{b:02x}")).collect();
            for (place, text) in &places {
                if text.contains(t.as_str()) || text.contains(&hex) {
                    found.push(*place);
                }
            }
        }
        w.scratch.insert("found_in".into(), json!(found));
        w.scratch.insert("admin_log_text".into(), json!(admin_log));
        w.scratch.insert("tickets".into(), json!([ticket, newer]));
        Ok(())
    }
}

#[then(regex = r"^the ticket is found nowhere, and the admin log holds its hash$")]
async fn ticket_nowhere(w: &mut SluiceWorld) -> Result<(), String> {
    step! {
        let found = w.scratch.get("found_in").cloned().context("nothing was searched")?;
        ensure!(found == json!([]), "a ticket is kept in plain text in {found}");
        let log = w.scratch.get("admin_log_text").and_then(Value::as_str).context("no admin log")?;
        for t in w.scratch.get("tickets").and_then(Value::as_array).context("no tickets")? {
            let digest = aws_lc_rs::digest::digest(&aws_lc_rs::digest::SHA256, t.as_str().unwrap_or_default().as_bytes());
            let hash: String = digest.as_ref().iter().map(|b| format!("{b:02x}")).collect();
            ensure!(log.contains(&hash), "the admin log does not hold the ticket's SHA-256");
        }
        Ok(())
    }
}

#[when(regex = r"^sluice's own database role tries to change, delete and empty the admin log$")]
async fn tries_to_change_admin_log(w: &mut SluiceWorld) -> Result<(), String> {
    step! {
        let before = w.dep().await?.ops("admin-log").await?;
        ensure!(!before.is_empty(), "fixture: the admin log is empty");
        let db = w.dep().await?.database.clone();
        let sluice = PgServer::get().await?.connect_as_sluice(&db).await?;
        let mut taken = Vec::new();
        for sql in [
            "UPDATE sluice.admin_log SET caller = 'somebody-else'",
            "DELETE FROM sluice.admin_log",
            "TRUNCATE sluice.admin_log",
        ] {
            match sluice.batch_execute(sql).await {
                Ok(()) => taken.push(sql.to_string()),
                Err(e) if e.as_db_error().is_some_and(|d| d.message().contains("append-only")) => {}
                Err(e) => bail!("{sql} failed for another reason: {e:?}"),
            }
        }
        w.scratch.insert("taken".into(), json!(taken));
        w.scratch.insert("admin_log_before".into(), Value::Array(before));
        Ok(())
    }
}

#[then(regex = r"^the database refuses each, and the admin log is as it was$")]
async fn admin_log_as_it_was(w: &mut SluiceWorld) -> Result<(), String> {
    step! {
        let taken = w.scratch.get("taken").cloned().context("nothing was tried")?;
        ensure!(taken == json!([]), "the database took {taken}");
        let before = w.scratch.get("admin_log_before").cloned().context("no admin log")?;
        let now = Value::Array(w.dep().await?.ops("admin-log").await?);
        ensure!(now == before, "the admin log changed");
        Ok(())
    }
}

#[given(regex = r"^an attempt plow registered before the budget store went down$")]
async fn registered_then_store_down(w: &mut SluiceWorld) -> Result<(), String> {
    step! {
        let team = w.ensure_team(Kind::Anthropic).await?;
        w.register("att-held", Registration::new(&team, dec("1"), "PT30M")).await?;
        let before = w.spend("att-held").await?;
        w.scratch.insert("held_before".into(), before.raw);
        w.cut_store().await
    }
}

/// Every admin call once, each in order on its own: the team with a new budget, a new attempt,
/// and a ticket, the spend and the revocation of the attempt registered before.
async fn every_admin_call(w: &mut SluiceWorld) -> anyhow::Result<Vec<Answer>> {
    let mut spec = w.team("team-a")?.clone();
    spec.budget += dec("1");
    let registration = SluiceWorld::registration_body("team-a", dec("0.5"), "PT30M");
    let ticket = SluiceWorld::ticket_body(Duration::from_secs(600), None);
    Ok(vec![
        w.put_team_raw("team-a", spec.body()).await?,
        w.register_raw("att-new", registration).await?,
        w.create_ticket_raw("att-held", ticket).await?,
        w.spend_raw("att-held").await?,
        w.revoke_raw("att-held").await?,
    ])
}

#[when(regex = r"^plow sends every admin call$")]
async fn sends_every_admin_call(w: &mut SluiceWorld) -> Result<(), String> {
    step! {
        w.answers = every_admin_call(w).await?;
        Ok(())
    }
}

#[then(regex = r"^sluice answers each 503 with the code `store_unavailable`$")]
async fn answers_each_503(w: &mut SluiceWorld) -> Result<(), String> {
    step! {
        ensure!(w.answers.len() == 5, "plow sent {} calls", w.answers.len());
        for a in &w.answers {
            a.expect_error(503, "store_unavailable")?;
        }
        Ok(())
    }
}

#[then(regex = r"^once the budget store is back nothing has changed, and each call passes$")]
async fn nothing_changed_and_each_passes(w: &mut SluiceWorld) -> Result<(), String> {
    step! {
        w.restore_store().await?;
        let held = w.spend("att-held").await?;
        let before = w.scratch.get("held_before").cloned().context("no reading")?;
        ensure!(held.raw == before, "the attempt is {}, it was {before}", held.raw);
        w.spend_raw("att-new").await?.expect_error(404, "attempt_unknown")?;
        let answers = every_admin_call(w).await?;
        for (a, status) in answers.iter().zip([200, 201, 201, 200, 204]) {
            a.expect_status(status)?;
        }
        // The team had its old budget until now.
        let rows = w.dep().await?.ops("admin-log").await?;
        let puts: Vec<_> = rows.iter().filter(|r| r["operation"] == json!("putTeam")).collect();
        ensure!(puts.len() == 2, "the admin log holds {} changes of the team", puts.len());
        ensure!(puts[1]["before"] == puts[0]["after"], "the team changed while the store was down");
        Ok(())
    }
}

#[given(
    regex = r"^the budget store's database gives every transaction `repeatable read` by default$"
)]
async fn stricter_database(w: &mut SluiceWorld) -> Result<(), String> {
    step! {
        let dep = w.dep().await?;
        let (pg, db) = (PgServer::get().await?, dep.database.clone());
        let setting = format!("ALTER DATABASE {db} SET default_transaction_isolation = 'repeatable read'");
        pg.connect_as_sluice(&db).await?.batch_execute(&setting).await?;
        let row = pg.connect_as_sluice(&db).await?.query_one("SHOW default_transaction_isolation", &[]).await?;
        ensure!(row.get::<_, String>(0) == "repeatable read", "fixture: the database kept its default");
        // A connection keeps the default it was opened with.
        dep.restart(PartName::Core).await
    }
}

#[given(regex = r"^a team whose monthly budget covers three attempts$")]
async fn team_of_three(w: &mut SluiceWorld) -> Result<(), String> {
    step! {
        let mut spec = TeamSpec::new("team-a", Kind::Anthropic);
        spec.budget = dec("3");
        spec.attempt_budget = dec("1");
        w.put_team(spec).await
    }
}

/// Register attempts of `team-a` by these identifiers, all at the same moment.
async fn register_at_once(w: &mut SluiceWorld, ids: &[String]) -> anyhow::Result<()> {
    let dep = w.dep().await?;
    let (client, base) = (dep.admin_client()?, dep.admin_base());
    let body = SluiceWorld::registration_body("team-a", dec("1"), "PT30M");
    let calls = ids.iter().map(|id| {
        let call = client
            .put(format!("{base}/v1/admin/attempts/{id}"))
            .json(&body)
            .send();
        async move { Answer::read(format!("registerAttempt of {id}"), call.await?).await }
    });
    w.answers = futures::future::try_join_all(calls).await?;
    Ok(())
}

#[when(regex = r"^plow registers eight attempts of the team at the same moment$")]
async fn eight_attempts_at_once(w: &mut SluiceWorld) -> Result<(), String> {
    step! {
        let ids: Vec<String> = (1..=8).map(|n| format!("att-{n}")).collect();
        register_at_once(w, &ids).await
    }
}

#[when(regex = r"^plow sends the same registration eight times at the same moment$")]
async fn same_registration_at_once(w: &mut SluiceWorld) -> Result<(), String> {
    step! { register_at_once(w, &vec!["att-1".to_string(); 8]).await }
}

#[then(
    regex = r"^three are registered, and the others are answered 422 with the code `budget_exceeded`$"
)]
async fn three_registered(w: &mut SluiceWorld) -> Result<(), String> {
    step! {
        let (registered, refused): (Vec<_>, Vec<_>) = w.answers.iter().partition(|a| a.status == 201);
        ensure!(registered.len() == 3 && refused.len() == 5, "{} of {} were registered", registered.len(), w.answers.len());
        for a in refused {
            a.expect_error(422, "budget_exceeded")?;
        }
        Ok(())
    }
}

#[then(regex = r"^one is answered 201 and the others 200$")]
async fn one_created(w: &mut SluiceWorld) -> Result<(), String> {
    step! {
        let mut statuses: Vec<u16> = w.answers.iter().map(|a| a.status).collect();
        statuses.sort_unstable();
        ensure!(statuses == [200, 200, 200, 200, 200, 200, 200, 201], "the answers are {statuses:?}");
        Ok(())
    }
}

#[then(regex = r"^the team can still give two attempts their budget$")]
async fn room_for_two(w: &mut SluiceWorld) -> Result<(), String> {
    step! { w.assert_room("team-a", dec("2")).await }
}

#[given(regex = r"^the attempt `(.+)` of the team is registered$")]
async fn other_registered(w: &mut SluiceWorld, id: String) -> Result<(), String> {
    step! { w.register(&id, Registration::new("team-a", dec("1"), "PT30M")).await }
}

#[when(regex = r"^plow registers `(.+)` too, and asks for its ticket and its spend$")]
async fn registers_unkeepable(w: &mut SluiceWorld, id: String) -> Result<(), String> {
    step! {
        let registration = SluiceWorld::registration_body("team-a", dec("1"), "PT30M");
        let ticket = SluiceWorld::ticket_body(Duration::from_secs(600), None);
        w.answers = vec![
            w.register_raw(&id, registration).await?,
            w.create_ticket_raw(&id, ticket).await?,
            w.spend_raw(&id).await?,
        ];
        Ok(())
    }
}

#[then(regex = r"^the registration is answered 400 with the code `request_refused`$")]
async fn registration_refused(w: &mut SluiceWorld) -> Result<(), String> {
    step! { w.answers.first().context("plow sent nothing")?.expect_error(400, "request_refused") }
}

#[then(regex = r"^the ticket and the spend are answered 404 with the code `attempt_unknown`$")]
async fn ticket_and_spend_unknown(w: &mut SluiceWorld) -> Result<(), String> {
    step! {
        ensure!(w.answers.len() == 3, "plow sent {} calls", w.answers.len());
        for a in w.answers.iter().skip(1) {
            a.expect_error(404, "attempt_unknown")?;
        }
        Ok(())
    }
}

#[given(regex = r"^an attempt registered for one minute$")]
async fn registered_for_a_minute(w: &mut SluiceWorld) -> Result<(), String> {
    step! {
        let team = w.ensure_team(Kind::Anthropic).await?;
        w.register("att-minute", Registration::new(&team, dec("1"), "PT1M")).await
    }
}

#[when(regex = r"^plow asks for a ticket that lives fifteen minutes$")]
async fn asks_for_long_ticket(w: &mut SluiceWorld) -> Result<(), String> {
    step! {
        let registered = w.spend("att-minute").await?;
        w.scratch.insert("registered".into(), registered.raw);
        let body = SluiceWorld::ticket_body(Duration::from_secs(1800), Some(900));
        let a = w.create_ticket_raw("att-minute", body).await?;
        w.set_last(a);
        Ok(())
    }
}

#[then(regex = r"^the ticket lapses at the moment the registration does$")]
async fn ticket_within_registration(w: &mut SluiceWorld) -> Result<(), String> {
    step! {
        let a = w.last()?;
        a.expect_status(201)?;
        let lapses = a.json()?["expiresAt"].clone();
        let registered = w.scratch.get("registered").context("no reading")?["expiresAt"].clone();
        ensure!(lapses.is_string() && lapses == registered, "the ticket lapses at {lapses}, the registration at {registered}");
        Ok(())
    }
}

#[given(regex = r"^one attempt of the team is registered$")]
async fn one_registered(w: &mut SluiceWorld) -> Result<(), String> {
    step! {
        w.register("att-held", Registration::new("team-a", dec("1"), "PT30M")).await?;
        let before = w.spend("att-held").await?;
        w.scratch.insert("held_before".into(), before.raw);
        Ok(())
    }
}

#[when(regex = r"^the core is killed and started on the same budget store$")]
async fn core_started_again(w: &mut SluiceWorld) -> Result<(), String> {
    step! { w.dep().await?.restart(PartName::Core).await }
}

#[then(regex = r"^the attempt is as it was$")]
async fn attempt_as_it_was(w: &mut SluiceWorld) -> Result<(), String> {
    step! {
        let held = w.spend("att-held").await?;
        let before = w.scratch.get("held_before").cloned().context("no reading")?;
        ensure!(held.raw == before, "the attempt is {}, it was {before}", held.raw);
        Ok(())
    }
}
