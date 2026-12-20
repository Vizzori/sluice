//! The state of one scenario, and the fixtures its steps share. Every fixture goes through
//! sluice's contract (`openapi.yaml`): teams, attempts and tickets through the admin listener
//! with plow's admin certificate, model requests through the attempt edge from an attempt VM's
//! address or through the trusted edge with a trusted caller's certificate.

use std::{
    collections::BTreeMap,
    fmt,
    net::{IpAddr, Ipv4Addr},
    sync::Arc,
    time::Duration,
};

use anyhow::{Context, Result, bail, ensure};
use rust_decimal::Decimal;
use serde_json::{Value, json};
use time::{OffsetDateTime, format_description::well_known::Rfc3339};
use tokio::task::JoinHandle;

use crate::{
    answer::{Answer, Spend},
    deployment::Deployment,
    mock::{DEFAULT_COUNT, MockControl, MockRequest},
    pki::Pem,
    prices::PriceTable,
};

/// The two kinds of provider a team can be on: a team has one provider key reference, so one
/// provider (see the open question about `providerKeyRef` in the design notes).
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Kind {
    Anthropic,
    OpenAi,
}

/// The request formats of the data plane.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Format {
    Messages,
    Responses,
    Chat,
}

impl Format {
    pub fn parse(s: &str) -> Result<Self> {
        Ok(match s.trim() {
            "Messages" => Format::Messages,
            "Responses" => Format::Responses,
            "Chat Completions" => Format::Chat,
            other => bail!("unknown request format {other:?}"),
        })
    }
    pub fn path(self) -> &'static str {
        match self {
            Format::Messages => "/v1/messages",
            Format::Responses => "/v1/responses",
            Format::Chat => "/v1/chat/completions",
        }
    }
    /// Put `ticket` where a client of the format puts its key.
    pub fn sign(self, request: reqwest::RequestBuilder, ticket: &str) -> reqwest::RequestBuilder {
        match self {
            Format::Messages => request
                .header("x-api-key", ticket)
                .header("anthropic-version", "2023-06-01"),
            Format::Responses | Format::Chat => request.bearer_auth(ticket),
        }
    }
    pub fn kind(self) -> Kind {
        match self {
            Format::Messages => Kind::Anthropic,
            Format::Responses | Format::Chat => Kind::OpenAi,
        }
    }
    pub fn route(self) -> &'static str {
        match self {
            Format::Messages => "messages",
            Format::Responses => "responses",
            Format::Chat => "chat",
        }
    }
    /// The field that carries the output-token limit.
    pub fn limit_field(self) -> &'static str {
        match self {
            Format::Messages => "max_tokens",
            Format::Responses => "max_output_tokens",
            Format::Chat => "max_completion_tokens",
        }
    }
    /// A plain request of this format, within every cap the default team sets.
    pub fn body(self, model: &str) -> Value {
        match self {
            Format::Messages => json!({
                "model": model,
                "max_tokens": 100,
                "messages": [{"role": "user", "content": "Say hello."}],
            }),
            Format::Responses => json!({
                "model": model,
                "input": "Say hello.",
                "max_output_tokens": 100,
            }),
            Format::Chat => json!({
                "model": model,
                "messages": [{"role": "user", "content": "Say hello."}],
                "max_completion_tokens": 100,
            }),
        }
    }
}

/// A team as the suite puts it.
#[derive(Clone, Debug)]
pub struct TeamSpec {
    pub id: String,
    pub kind: Kind,
    pub budget: Decimal,
    pub models: Vec<String>,
    pub concurrency: u32,
    pub tokens_per_minute: u64,
    pub requests_per_minute: u64,
    pub max_tokens: u64,
    pub attempt_budget: Decimal,
    pub provider_key_ref: String,
}

pub fn dec(s: &str) -> Decimal {
    s.parse().unwrap_or_default()
}

pub fn money(d: Decimal) -> Value {
    json!({"amount": d.normalize().to_string(), "currency": "USD"})
}

impl TeamSpec {
    pub fn new(id: &str, kind: Kind) -> Self {
        let (models, key) = match kind {
            Kind::Anthropic => (vec!["mock-claude-a", "mock-claude-b"], "anthropic-key-a"),
            Kind::OpenAi => (vec!["mock-gpt-a", "mock-gpt-b"], "openai-key-a"),
        };
        Self {
            id: id.to_string(),
            kind,
            budget: dec("100"),
            models: models.into_iter().map(str::to_string).collect(),
            concurrency: 2,
            tokens_per_minute: 10_000_000,
            requests_per_minute: 10_000,
            max_tokens: 1000,
            attempt_budget: dec("10"),
            provider_key_ref: key.to_string(),
        }
    }

    pub fn body(&self) -> Value {
        json!({
            "budget": money(self.budget),
            "models": self.models,
            "limits": {
                "concurrencyPerKey": self.concurrency,
                "tokensPerMinute": self.tokens_per_minute,
                "requestsPerMinute": self.requests_per_minute,
                "maxTokens": self.max_tokens,
                "attemptBudget": money(self.attempt_budget),
            },
            "providerKeyRef": self.provider_key_ref,
        })
    }

    pub fn model(&self) -> &str {
        self.models
            .first()
            .map(String::as_str)
            .unwrap_or("mock-claude-a")
    }
}

/// An attempt the suite registered.
#[derive(Clone, Debug)]
pub struct AttemptFixture {
    pub team: String,
    pub budget: Decimal,
    pub reserved_for: String,
    /// Whether its whole budget still holds a reservation in the team's budget.
    pub holds_reservation: bool,
    pub ticket: Option<String>,
}

/// The agent in an attempt VM: its attempt, its ticket and the VM's source address.
#[derive(Clone, Debug)]
pub struct Agent {
    pub attempt: String,
    pub ticket: String,
    pub source: IpAddr,
    pub kind: Kind,
}

/// A trusted caller of the trusted edge.
#[derive(Clone, Debug)]
pub struct Caller {
    pub identity: Option<Pem>,
    pub team: Option<String>,
}

/// A request sent and still running in the background.
pub struct Held {
    pub script: Option<String>,
    pub task: JoinHandle<Result<StreamRun>>,
}

/// What a client read from one answer, chunk by chunk.
#[derive(Debug, Clone)]
pub struct StreamRun {
    pub status: u16,
    pub headers: BTreeMap<String, String>,
    pub body: Vec<u8>,
    /// Whether the body ended with an error (the connection was cut) rather than cleanly.
    pub cut: bool,
}

impl StreamRun {
    pub fn into_answer(self, what: impl Into<String>) -> Answer {
        Answer {
            what: what.into(),
            status: self.status,
            headers: self.headers,
            body: self.body,
        }
    }
}

pub const VM_ADDRESS: IpAddr = IpAddr::V4(Ipv4Addr::new(127, 0, 0, 2));
pub const OTHER_VM_ADDRESS: IpAddr = IpAddr::V4(Ipv4Addr::new(127, 0, 0, 3));

/// A request sent from an attempt's VM to the attempt edge.
pub struct VmRequest<'a> {
    pub source: IpAddr,
    /// Goes in the key header of the format the path belongs to.
    pub ticket: Option<&'a str>,
    pub method: reqwest::Method,
    pub path: &'a str,
    pub body: Option<Vec<u8>>,
    pub headers: &'a [(String, String)],
}

impl<'a> VmRequest<'a> {
    /// An ordinary Messages request.
    pub fn messages(source: IpAddr, ticket: Option<&'a str>, body: &Value) -> Result<Self> {
        Ok(Self {
            source,
            ticket,
            method: reqwest::Method::POST,
            path: Format::Messages.path(),
            body: Some(serde_json::to_vec(body)?),
            headers: &[],
        })
    }
}

/// What plow asks to have registered for an attempt.
pub struct Registration<'a> {
    pub team: &'a str,
    pub budget: Decimal,
    pub reserved_for: &'a str,
}

impl<'a> Registration<'a> {
    pub fn new(team: &'a str, budget: Decimal, reserved_for: &'a str) -> Self {
        Self {
            team,
            budget,
            reserved_for,
        }
    }
}

#[derive(cucumber::World)]
#[world(init = Self::new)]
pub struct SluiceWorld {
    dep: Option<Deployment>,
    pub prices: Arc<PriceTable>,
    pub teams: BTreeMap<String, TeamSpec>,
    pub attempts: BTreeMap<String, AttemptFixture>,
    pub agent: Option<Agent>,
    /// The attempts the When step acts on.
    pub subjects: Vec<String>,
    pub caller: Option<Caller>,
    /// A body the When step sends, when a Given prepared one.
    pub pending_body: Option<Value>,
    pub pending_headers: Vec<(String, String)>,
    pub pending_registration: Option<(String, Value)>,
    pub pending_ticket: Option<Value>,
    pub last: Option<Answer>,
    pub answers: Vec<Answer>,
    /// The provider's request count when the When step began, or why it could not be read.
    pub mock_mark: Option<Result<usize, String>>,
    pub spend_snapshot: Option<Spend>,
    pub held: Vec<Held>,
    pub runs: Vec<StreamRun>,
    /// A client whose certificate has expired at the given time.
    pub short_lived: Option<(Arc<rustls::ClientConfig>, tokio::time::Instant)>,
    pub scratch: BTreeMap<String, Value>,
    seq: u64,
}

impl fmt::Debug for SluiceWorld {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("SluiceWorld")
            .field("teams", &self.teams.keys().collect::<Vec<_>>())
            .field("attempts", &self.attempts)
            .field("agent", &self.agent)
            .field("subjects", &self.subjects)
            .field("last", &self.last.as_ref().map(|a| (a.status, a.text())))
            .finish_non_exhaustive()
    }
}

fn rfc3339(t: OffsetDateTime) -> String {
    t.format(&Rfc3339).unwrap_or_default()
}

impl SluiceWorld {
    fn new() -> Result<Self> {
        Ok(Self {
            dep: None,
            prices: Arc::new(PriceTable::load()?),
            teams: BTreeMap::new(),
            attempts: BTreeMap::new(),
            agent: None,
            subjects: Vec::new(),
            caller: None,
            pending_body: None,
            pending_headers: Vec::new(),
            pending_registration: None,
            pending_ticket: None,
            last: None,
            answers: Vec::new(),
            mock_mark: None,
            spend_snapshot: None,
            held: Vec::new(),
            runs: Vec::new(),
            short_lived: None,
            scratch: BTreeMap::new(),
            seq: 0,
        })
    }

    pub fn next_id(&mut self, prefix: &str) -> String {
        self.seq += 1;
        format!("{prefix}-{}", self.seq)
    }

    /// The scenario's deployment, started on first use.
    pub async fn dep(&mut self) -> Result<&mut Deployment> {
        if self.dep.is_none() {
            self.dep = Some(Deployment::start().await.context("starting sluice")?);
        }
        self.dep.as_mut().context("no deployment")
    }

    pub async fn mock(&mut self) -> Result<MockControl> {
        let base = self.dep().await?.mock_base();
        Ok(MockControl::new(base, crate::deployment::plain_client()?))
    }

    pub fn last(&self) -> Result<&Answer> {
        self.last.as_ref().context("no answer yet")
    }

    pub fn set_last(&mut self, a: Answer) {
        self.answers.push(a.clone());
        self.last = Some(a);
    }

    // ── admin plane ────────────────────────────────────────────────────────────────────

    async fn admin(
        &mut self,
        method: reqwest::Method,
        path: &str,
        body: Option<Value>,
    ) -> Result<Answer> {
        let dep = self.dep().await?;
        let url = format!("{}{path}", dep.admin_base());
        let client = dep.admin_client()?;
        let mut req = client.request(method.clone(), url);
        if let Some(b) = body {
            req = req.json(&b);
        }
        let res = req
            .send()
            .await
            .with_context(|| format!("{method} {path} on the admin listener"))?;
        Answer::read(format!("{method} {path}"), res).await
    }

    pub async fn put_team_raw(&mut self, id: &str, body: Value) -> Result<Answer> {
        self.admin(
            reqwest::Method::PUT,
            &format!("/v1/admin/teams/{id}"),
            Some(body),
        )
        .await
    }

    /// Put a team and require 200 (`putTeam` is a fixture here; SLUICE-TEAMS itself is
    /// deferred to FEAT-2).
    pub async fn put_team(&mut self, spec: TeamSpec) -> Result<()> {
        let a = self.put_team_raw(&spec.id.clone(), spec.body()).await?;
        a.expect_status(200)
            .context("fixture: putTeam must create the team")?;
        self.teams.insert(spec.id.clone(), spec);
        Ok(())
    }

    /// The default team of a kind (`team-a` on the Anthropic mock, `team-o` on the OpenAI
    /// mock), put once.
    pub async fn ensure_team(&mut self, kind: Kind) -> Result<String> {
        let id = match kind {
            Kind::Anthropic => "team-a",
            Kind::OpenAi => "team-o",
        };
        if !self.teams.contains_key(id) {
            self.put_team(TeamSpec::new(id, kind)).await?;
        }
        Ok(id.to_string())
    }

    pub fn team(&self, id: &str) -> Result<&TeamSpec> {
        self.teams.get(id).with_context(|| format!("no team {id}"))
    }

    pub fn registration_body(team: &str, budget: Decimal, reserved_for: &str) -> Value {
        json!({"teamId": team, "budget": money(budget), "reservedFor": reserved_for})
    }

    pub async fn register_raw(&mut self, id: &str, body: Value) -> Result<Answer> {
        self.admin(
            reqwest::Method::PUT,
            &format!("/v1/admin/attempts/{id}"),
            Some(body),
        )
        .await
    }

    /// Register an attempt and require 201.
    pub async fn register(&mut self, id: &str, asked: Registration<'_>) -> Result<()> {
        let Registration {
            team,
            budget,
            reserved_for,
        } = asked;
        let body = Self::registration_body(team, budget, reserved_for);
        let a = self.register_raw(id, body).await?;
        a.expect_status(201)
            .context("fixture: registerAttempt must register the attempt")?;
        self.attempts.insert(
            id.to_string(),
            AttemptFixture {
                team: team.to_string(),
                budget,
                reserved_for: reserved_for.to_string(),
                holds_reservation: true,
                ticket: None,
            },
        );
        Ok(())
    }

    pub fn ticket_body(key_ttl: Duration, expires_in: Option<u64>) -> Value {
        let mut b = json!({
            "keyExpiresAt": rfc3339(OffsetDateTime::now_utc() + key_ttl),
            "edge": crate::pki::ATTEMPT_EDGE_NAME,
        });
        if let Some(e) = expires_in {
            b["expiresIn"] = json!(e);
        }
        b
    }

    pub async fn create_ticket_raw(&mut self, id: &str, body: Value) -> Result<Answer> {
        self.admin(
            reqwest::Method::POST,
            &format!("/v1/admin/attempts/{id}/ticket"),
            Some(body),
        )
        .await
    }

    /// Ask for a ticket and require 201; returns the ticket.
    pub async fn ticket(
        &mut self,
        id: &str,
        key_ttl: Duration,
        expires_in: Option<u64>,
    ) -> Result<String> {
        let a = self
            .create_ticket_raw(id, Self::ticket_body(key_ttl, expires_in))
            .await?;
        a.expect_status(201)
            .context("fixture: createTicket must issue a ticket")?;
        let t = a
            .json()?
            .get("ticket")
            .and_then(Value::as_str)
            .context("a Ticket without ticket")?
            .to_string();
        if let Some(f) = self.attempts.get_mut(id) {
            f.ticket = Some(t.clone());
        }
        Ok(t)
    }

    pub async fn spend_raw(&mut self, id: &str) -> Result<Answer> {
        self.admin(
            reqwest::Method::GET,
            &format!("/v1/admin/attempts/{id}/spend"),
            None,
        )
        .await
    }

    pub async fn spend(&mut self, id: &str) -> Result<Spend> {
        let a = self.spend_raw(id).await?;
        a.expect_status(200)
            .with_context(|| format!("getAttemptSpend of {id}"))?;
        Spend::parse(a.json()?)
    }

    pub async fn revoke_raw(&mut self, id: &str) -> Result<Answer> {
        self.admin(
            reqwest::Method::DELETE,
            &format!("/v1/admin/attempts/{id}/key"),
            None,
        )
        .await
    }

    pub async fn revoke(&mut self, id: &str) -> Result<()> {
        let a = self.revoke_raw(id).await?;
        a.expect_status(204)
            .context("fixture: revokeAttemptKey must revoke")?;
        if let Some(f) = self.attempts.get_mut(id) {
            f.holds_reservation = false;
        }
        Ok(())
    }

    /// Poll the attempt's spend until `pred` holds, for at most `secs` seconds. The caller says
    /// in the error's context what it waited for.
    pub async fn spend_until(
        &mut self,
        id: &str,
        secs: u64,
        pred: impl Fn(&Spend) -> bool,
    ) -> Result<Spend> {
        let deadline = tokio::time::Instant::now() + Duration::from_secs(secs);
        loop {
            let s = self.spend(id).await?;
            if pred(&s) {
                return Ok(s);
            }
            if tokio::time::Instant::now() > deadline {
                bail!(
                    "within {secs} s, the spend of {id} never showed it: {}",
                    s.raw
                );
            }
            tokio::time::sleep(Duration::from_millis(250)).await;
        }
    }

    /// Room left in a team's monthly budget, by the suite's own account of what it reserved:
    /// the budget less the whole budget of every attempt that still holds its reservation.
    pub fn expected_room(&self, team: &str) -> Result<Decimal> {
        let budget = self.team(team)?.budget;
        let held: Decimal = self
            .attempts
            .values()
            .filter(|a| a.team == team && a.holds_reservation)
            .map(|a| a.budget)
            .sum();
        Ok(budget - held)
    }

    /// Show, through `registerAttempt` alone, that the team has exactly `room` left to give:
    /// probes that add up to `room` are registered (201), and one cent more is refused (422).
    pub async fn assert_room(&mut self, team: &str, room: Decimal) -> Result<()> {
        let cap = self.team(team)?.attempt_budget;
        let mut left = room;
        while left > Decimal::ZERO {
            let chunk = left.min(cap);
            let id = self.next_id("probe");
            let body = Self::registration_body(team, chunk, "PT1H");
            let a = self.register_raw(&id, body).await?;
            a.expect_status(201).with_context(|| {
                format!("the team {team} should still have {room} to give, but a probe of {chunk} was refused")
            })?;
            self.attempts.insert(
                id,
                AttemptFixture {
                    team: team.to_string(),
                    budget: chunk,
                    reserved_for: "PT1H".into(),
                    holds_reservation: true,
                    ticket: None,
                },
            );
            left -= chunk;
        }
        let id = self.next_id("probe");
        let body = Self::registration_body(team, dec("0.01"), "PT1H");
        let a = self.register_raw(&id, body).await?;
        a.expect_error(422, "budget_exceeded").with_context(|| {
            format!("the team {team} should have exactly {room} to give, but more was granted")
        })?;
        Ok(())
    }

    // ── data plane ─────────────────────────────────────────────────────────────────────

    /// Register an attempt on the default team of `kind`, get its ticket, and put it in a VM.
    pub async fn new_agent(
        &mut self,
        kind: Kind,
        budget: Decimal,
        key_ttl: Duration,
    ) -> Result<Agent> {
        let team = self.ensure_team(kind).await?;
        self.new_agent_on(&team, budget, key_ttl).await
    }

    pub async fn new_agent_on(
        &mut self,
        team: &str,
        budget: Decimal,
        key_ttl: Duration,
    ) -> Result<Agent> {
        let kind = self.team(team)?.kind;
        let id = self.next_id("att");
        self.register(&id, Registration::new(team, budget, "PT30M"))
            .await?;
        let ticket = self.ticket(&id, key_ttl, None).await?;
        let agent = Agent {
            attempt: id.clone(),
            ticket,
            source: VM_ADDRESS,
            kind,
        };
        self.agent = Some(agent.clone());
        self.subjects = vec![id];
        Ok(agent)
    }

    /// The agent of this scenario, made on the Anthropic team if there is none yet.
    pub async fn agent(&mut self) -> Result<Agent> {
        match &self.agent {
            Some(a) => Ok(a.clone()),
            None => {
                self.new_agent(Kind::Anthropic, dec("1"), Duration::from_secs(1800))
                    .await
            }
        }
    }

    /// Send from a VM through the attempt edge.
    pub async fn vm_send(&mut self, sent: VmRequest<'_>) -> Result<reqwest::Response> {
        let VmRequest {
            source,
            ticket,
            method,
            path,
            body,
            headers,
        } = sent;
        let dep = self.dep().await?;
        let url = format!("{}{path}", dep.attempt_edge_base());
        let client = dep.vm_client(source)?;
        let mut req = client.request(method, url);
        if let Some(t) = ticket {
            if path.starts_with("/v1/responses") || path.starts_with("/v1/chat") {
                req = req.bearer_auth(t);
            } else {
                req = req.header("x-api-key", t);
            }
        }
        if path.starts_with("/v1/messages") {
            req = req.header("anthropic-version", "2023-06-01");
        }
        for (k, v) in headers {
            req = req.header(k, v);
        }
        if let Some(b) = body {
            req = req.header("content-type", "application/json").body(b);
        }
        Ok(req.send().await?)
    }

    /// Send one request as the agent and read the answer whole.
    pub async fn agent_send(&mut self, path: &str, body: &Value) -> Result<Answer> {
        let agent = self.agent().await?;
        let headers = self.pending_headers.clone();
        let res = self
            .vm_send(VmRequest {
                source: agent.source,
                ticket: Some(&agent.ticket),
                method: reqwest::Method::POST,
                path,
                body: Some(serde_json::to_vec(body)?),
                headers: &headers,
            })
            .await
            .with_context(|| format!("POST {path} through the attempt edge"))?;
        Answer::read(format!("POST {path} (attempt edge)"), res).await
    }

    pub async fn agent_get(&mut self, path: &str) -> Result<Answer> {
        let agent = self.agent().await?;
        let res = self
            .vm_send(VmRequest {
                source: agent.source,
                ticket: Some(&agent.ticket),
                method: reqwest::Method::GET,
                path,
                body: None,
                headers: &[],
            })
            .await
            .with_context(|| format!("GET {path} through the attempt edge"))?;
        Answer::read(format!("GET {path} (attempt edge)"), res).await
    }

    /// The plain request of `format` on the agent's team's first model.
    pub async fn standard_body(&mut self, format: Format) -> Result<Value> {
        let agent = self.agent().await?;
        let team = self.attempts.get(&agent.attempt).map(|a| a.team.clone());
        let model = match team.and_then(|t| self.teams.get(&t)) {
            Some(t) if t.kind == format.kind() => t.model().to_string(),
            _ => match format.kind() {
                Kind::Anthropic => "mock-claude-a".into(),
                Kind::OpenAi => "mock-gpt-a".into(),
            },
        };
        Ok(format.body(&model))
    }

    /// One standard request that must succeed: it exchanges the ticket for the key.
    pub async fn activate(&mut self) -> Result<()> {
        let agent = self.agent().await?;
        let format = match agent.kind {
            Kind::Anthropic => Format::Messages,
            Kind::OpenAi => Format::Chat,
        };
        let body = self.standard_body(format).await?;
        let a = self.agent_send(format.path(), &body).await?;
        a.expect_status(200)
            .context("fixture: the agent's first request must pass")?;
        Ok(())
    }

    /// Start a request as the agent that the mock holds open (a stream after its first event,
    /// a single answer before its first byte) until the script is released. Returns once the
    /// provider has received it and, for a stream, once the client has read the first event:
    /// sluice passes a stream on event by event, so it arrives while the rest is held.
    pub async fn start_held(
        &mut self,
        format: Format,
        stream: bool,
        body: Option<Value>,
    ) -> Result<()> {
        let mock = self.mock().await?;
        let before = mock.requests().await?.len();
        let script = mock
            .script(json!({
                "route": format.route(),
                "times": 1,
                "hold": if stream { "after_first_event" } else { "before_first_byte" },
            }))
            .await?;
        let mut body = match body {
            Some(b) => b,
            None => self.standard_body(format).await?,
        };
        if stream {
            body["stream"] = json!(true);
        }
        let agent = self.agent().await?;
        let dep = self.dep().await?;
        let url = format!("{}{}", dep.attempt_edge_base(), format.path());
        let client = dep.vm_client(agent.source)?;
        let req = format.sign(client.post(url).json(&body), &agent.ticket);
        let (first_event, first_event_read) = tokio::sync::oneshot::channel();
        let task = tokio::spawn(read_run_telling(req, stream.then_some(first_event)));
        self.held.push(Held {
            script: Some(script),
            task,
        });
        let deadline = tokio::time::Instant::now() + Duration::from_secs(10);
        loop {
            let n = mock
                .requests()
                .await?
                .iter()
                .skip(before)
                .filter(|r| r.is_inference())
                .count();
            if n > 0 {
                break;
            }
            if tokio::time::Instant::now() > deadline {
                bail!("fixture: the held request never reached the provider");
            }
            tokio::time::sleep(Duration::from_millis(100)).await;
        }
        if stream {
            tokio::time::timeout(Duration::from_secs(10), first_event_read)
                .await
                .context("the provider sent the first event and holds the rest, but within 10 s the client had read no event")?
                .context("the held stream ended before the client read its first event")?;
        }
        Ok(())
    }

    /// Release every held request and wait for each to end.
    pub async fn release_all(&mut self) -> Result<Vec<StreamRun>> {
        let mock = self.mock().await?;
        let mut out = Vec::new();
        for h in std::mem::take(&mut self.held) {
            if let Some(s) = &h.script {
                mock.release(s).await?;
            }
            let run = tokio::time::timeout(Duration::from_secs(20), h.task)
                .await
                .context("a released request did not end within 20 s")???;
            out.push(run);
        }
        Ok(out)
    }

    /// Note how many requests the provider has received, before the When step sends.
    pub async fn mark_provider(&mut self) {
        let r = match self.mock().await {
            Ok(m) => m.requests().await.map(|r| r.len()),
            Err(e) => Err(e),
        };
        self.mock_mark = Some(r.map_err(|e| format!("{e:#}")));
    }

    /// What the provider received since the When step began.
    pub async fn provider_received_since_mark(&mut self) -> Result<Vec<MockRequest>> {
        let mark = match self.mock_mark.clone() {
            Some(Ok(m)) => m,
            Some(Err(e)) => bail!("the provider's request count could not be read: {e}"),
            None => 0,
        };
        let all = self.mock().await?.requests().await?;
        Ok(all.into_iter().skip(mark).collect())
    }

    pub async fn snapshot_spend(&mut self) -> Result<()> {
        if let Some(a) = self.agent.clone() {
            self.spend_snapshot = Some(self.spend(&a.attempt).await?);
        }
        Ok(())
    }

    /// Cut the budget store off from sluice.
    pub async fn cut_store(&mut self) -> Result<()> {
        self.dep().await?.store.cut();
        Ok(())
    }

    pub async fn restore_store(&mut self) -> Result<()> {
        self.dep().await?.store.restore();
        Ok(())
    }

    /// Stop the scenario's deployment, if it started one.
    pub async fn stop(&mut self) {
        if let Some(dep) = self.dep.as_mut() {
            dep.stop().await;
        }
    }

    // ── trusted edge ───────────────────────────────────────────────────────────────────

    pub async fn trusted_send(
        &mut self,
        method: reqwest::Method,
        path: &str,
        body: Option<&Value>,
    ) -> Result<Answer> {
        let caller = self.caller.clone().context("no trusted caller")?;
        let dep = self.dep().await?;
        let client = dep.trusted_client(caller.identity.as_ref())?;
        let mut req = client.request(method.clone(), format!("{}{path}", dep.trusted_edge_base()));
        if let Some(t) = &caller.team {
            req = req.header("Sluice-Team", t);
        }
        if path.starts_with("/v1/messages") {
            req = req.header("anthropic-version", "2023-06-01");
        }
        if let Some(b) = body {
            req = req.json(b);
        }
        let res = req
            .send()
            .await
            .with_context(|| format!("{method} {path} through the trusted edge"))?;
        Answer::read(format!("{method} {path} (trusted edge)"), res).await
    }

    /// The models the trusted edge lists for a team, as plow's core.
    pub async fn trusted_models(&mut self, team: &str) -> Result<Vec<String>> {
        let saved = self.caller.clone();
        let identity = self.dep().await?.pki.plow_core_client.clone();
        self.caller = Some(Caller {
            identity: Some(identity),
            team: Some(team.to_string()),
        });
        let a = self
            .trusted_send(reqwest::Method::GET, "/v1/models", None)
            .await;
        self.caller = saved;
        let a = a?;
        a.expect_status(200)?;
        model_ids(&a.json()?)
    }

    pub fn default_count(&self) -> u64 {
        DEFAULT_COUNT
    }
}

pub fn model_ids(v: &Value) -> Result<Vec<String>> {
    let data = v
        .get("data")
        .and_then(Value::as_array)
        .context("a ModelList without data")?;
    let mut ids: Vec<String> = data
        .iter()
        .filter_map(|m| m.get("id").and_then(Value::as_str).map(str::to_string))
        .collect();
    ids.sort();
    Ok(ids)
}

/// Send a request and read its answer chunk by chunk, noting whether it ended cleanly.
pub async fn read_run(req: reqwest::RequestBuilder) -> Result<StreamRun> {
    read_run_telling(req, None).await
}

/// `read_run`, telling `first_event` as soon as one whole event of the stream has been read.
async fn read_run_telling(
    req: reqwest::RequestBuilder,
    mut first_event: Option<tokio::sync::oneshot::Sender<()>>,
) -> Result<StreamRun> {
    use futures::StreamExt;
    let res = req.send().await?;
    let status = res.status().as_u16();
    let headers = res
        .headers()
        .iter()
        .map(|(k, v)| {
            (
                k.as_str().to_string(),
                String::from_utf8_lossy(v.as_bytes()).into_owned(),
            )
        })
        .collect();
    let mut body = Vec::new();
    let mut cut = false;
    let mut stream = res.bytes_stream();
    while let Some(chunk) = stream.next().await {
        match chunk {
            Ok(c) => {
                body.extend_from_slice(&c);
                let whole_event = String::from_utf8_lossy(&body)
                    .replace("\r\n", "\n")
                    .contains("\n\n");
                if whole_event && let Some(tell) = first_event.take() {
                    #[expect(
                        clippy::let_underscore_must_use,
                        reason = "a step that no longer waits for the first event needs no word of it"
                    )]
                    let _ = tell.send(());
                }
            }
            Err(_) => {
                cut = true;
                break;
            }
        }
    }
    Ok(StreamRun {
        status,
        headers,
        body,
        cut,
    })
}

/// Fail unless `cond`, with the message the assertion makes.
pub fn check(cond: bool, msg: impl FnOnce() -> String) -> Result<()> {
    ensure!(cond, "{}", msg());
    Ok(())
}
