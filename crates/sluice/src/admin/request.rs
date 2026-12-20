//! The admin plane's request bodies, as `openapi.yaml` has them, read and checked into what the
//! calls work with. A field the contract does not have is refused, so that a misspelt `expiresIn`
//! is an answer and not a default.

use rust_decimal::Decimal;
use serde::{Deserialize, de::IgnoredAny};
use serde_json::Value;
use time::{OffsetDateTime, format_description::well_known::Rfc3339};

use crate::{
    config::CoreConfig,
    kernel::ids::{AttemptId, MAX_ATTEMPT_ID_BYTES, TeamId},
    net::http::{Code, Refusal},
    prices::PriceTable,
    store::{
        attempts::Registration,
        teams::{Limits, Team},
    },
};

/// The default and the longest lifetime of an unused ticket (OQ-21).
const TICKET_SECONDS: i64 = 300;
const MAX_TICKET_SECONDS: i64 = 900;
/// The longest waiting time of a registration: a hundred years, which the store can add to any
/// date it will see. The contract sets no limit.
const MAX_RESERVED_SECONDS: i64 = 36_525 * 86_400;

fn refused(message: impl Into<String>) -> Refusal {
    Refusal::new(Code::RequestRefused, message)
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct MoneyBody {
    amount: String,
    currency: String,
}

#[derive(Deserialize)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
struct TeamBody {
    budget: MoneyBody,
    models: Vec<String>,
    limits: LimitsBody,
    provider_key_ref: String,
    /// Read-only, so a client may send back what it was given.
    team_id: Option<String>,
    #[serde(rename = "spent")]
    _spent: Option<IgnoredAny>,
}

#[derive(Deserialize)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
struct LimitsBody {
    concurrency_per_key: i64,
    tokens_per_minute: i64,
    requests_per_minute: i64,
    max_tokens: i64,
    attempt_budget: MoneyBody,
}

#[derive(Deserialize)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
struct RegistrationBody {
    team_id: String,
    budget: MoneyBody,
    reserved_for: String,
    /// plow's own; the admin log keeps it with the rest of the request.
    #[serde(rename = "reference")]
    _reference: Option<String>,
}

#[derive(Deserialize)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
struct TicketBody {
    expires_in: Option<i64>,
    key_expires_at: String,
    edge: Option<String>,
}

/// A registration plow asks for. Its team is what was sent, and may be no identifier at all:
/// that is an unknown team, and only for an attempt that is not registered yet.
#[derive(Debug, PartialEq)]
pub struct RegistrationRequest {
    pub team_id: String,
    pub budget: Decimal,
    pub reserved_for_seconds: i64,
}

impl RegistrationRequest {
    /// Whether `held` is what is asked for, which makes the request a repeated one.
    pub fn is_for(&self, held: &Registration) -> bool {
        self.team_id == held.team_id.as_str()
            && self.budget == held.budget
            && self.reserved_for_seconds == held.reserved_for_seconds
    }
}

/// A ticket plow asks for.
#[derive(Debug, PartialEq)]
pub struct TicketRequest {
    pub lives_seconds: i64,
    pub key_lapses_at: OffsetDateTime,
    pub edge: String,
}

fn body<'a, T: Deserialize<'a>>(body: &'a Value) -> Result<T, Refusal> {
    T::deserialize(body)
        .map_err(|e| refused(format!("the body is not what the contract asks: {e}")))
}

fn amount(money: &MoneyBody, field: &str, currency: &str) -> Result<Decimal, Refusal> {
    if money.currency != currency {
        return Err(refused(format!(
            "{field} is in {:?}; sluice reckons in {currency}",
            money.currency
        )));
    }
    let (whole, fraction) = money.amount.split_once('.').unwrap_or((&money.amount, "0"));
    let digits = |s: &str| !s.is_empty() && s.bytes().all(|b| b.is_ascii_digit());
    if !digits(whole) || !digits(fraction) {
        return Err(refused(format!(
            "{field} has the amount {:?}, which is no decimal amount",
            money.amount
        )));
    }
    Decimal::from_str_exact(&money.amount).map_err(|e| {
        refused(format!(
            "{field} has more digits than sluice keeps exactly: {e}"
        ))
    })
}

/// The identifier of an attempt to register, from the path: `None` if what was sent is no text.
pub fn new_attempt_id(id: Option<&str>) -> Result<AttemptId, Refusal> {
    id.and_then(AttemptId::parse).ok_or_else(|| {
        refused(format!(
            "an attempt's identifier is at most {MAX_ATTEMPT_ID_BYTES} bytes of UTF-8, with no control character"
        ))
    })
}

/// The identifier of an attempt that should be registered. What is no identifier cannot be; the
/// answer then names what was `sent`.
pub fn known_attempt_id(id: Option<&str>, sent: &str) -> Result<AttemptId, Refusal> {
    id.and_then(AttemptId::parse)
        .ok_or_else(|| attempt_unknown(sent))
}

pub fn attempt_unknown(id: &str) -> Refusal {
    Refusal::new(
        Code::AttemptUnknown,
        format!("sluice has not registered the attempt {id:?}"),
    )
}

pub fn team(
    id: Option<&str>,
    request: &Value,
    config: &CoreConfig,
    prices: &PriceTable,
) -> Result<Team, Refusal> {
    let team_id = id.and_then(TeamId::parse).ok_or_else(|| {
        refused(
            "a team's identifier is 1 to 63 lower-case letters, digits and hyphens, and starts with no hyphen",
        )
    })?;
    let asked: TeamBody = body(request)?;
    if asked.team_id.is_some_and(|t| t != team_id.as_str()) {
        return Err(refused("teamId is not the team the path names"));
    }
    let key_ref = asked.provider_key_ref;
    let provider = config
        .provider_keys
        .get(&key_ref)
        .and_then(|k| config.providers.get(&k.provider))
        .ok_or_else(|| {
            refused(format!(
                "providerKeyRef {key_ref:?} names no provider key the core holds"
            ))
        })?;
    if asked.models.is_empty() {
        return Err(refused("a team needs at least one model"));
    }
    let mut models: Vec<String> = Vec::new();
    for name in asked.models {
        let model = prices
            .model(&name, config.mock.enabled)
            .ok_or_else(|| refused(format!("the model {name:?} has no price")))?;
        // The key could never pay for it: sluice converts no format.
        if model.format != provider.format {
            return Err(refused(format!(
                "the provider of {key_ref:?} does not speak the format of the model {name:?}"
            )));
        }
        if !models.contains(&name) {
            models.push(name);
        }
    }
    let l = asked.limits;
    for (name, value) in [
        ("concurrencyPerKey", l.concurrency_per_key),
        ("tokensPerMinute", l.tokens_per_minute),
        ("requestsPerMinute", l.requests_per_minute),
        ("maxTokens", l.max_tokens),
    ] {
        if value < 1 {
            return Err(refused(format!("limits.{name} must be at least 1")));
        }
    }
    let currency = &prices.currency;
    Ok(Team {
        id: team_id,
        budget: amount(&asked.budget, "budget", currency)?,
        models,
        limits: Limits {
            concurrency_per_key: l.concurrency_per_key,
            tokens_per_minute: l.tokens_per_minute,
            requests_per_minute: l.requests_per_minute,
            max_tokens: l.max_tokens,
            attempt_budget: amount(&l.attempt_budget, "limits.attemptBudget", currency)?,
        },
        provider_key_ref: key_ref,
    })
}

pub fn registration(request: &Value, currency: &str) -> Result<RegistrationRequest, Refusal> {
    let asked: RegistrationBody = body(request)?;
    let reserved_for_seconds = duration_seconds(&asked.reserved_for)
        .filter(|s| *s <= MAX_RESERVED_SECONDS)
        .ok_or_else(|| {
            refused(format!(
                "reservedFor is {:?}, not an ISO 8601 duration of weeks, days, hours, minutes and \
                 seconds above zero, such as PT45M",
                asked.reserved_for
            ))
        })?;
    Ok(RegistrationRequest {
        team_id: asked.team_id,
        budget: amount(&asked.budget, "budget", currency)?,
        reserved_for_seconds,
    })
}

pub fn ticket(request: &Value, config: &CoreConfig) -> Result<TicketRequest, Refusal> {
    let asked: TicketBody = body(request)?;
    let lives_seconds = asked.expires_in.unwrap_or(TICKET_SECONDS);
    if !(1..=MAX_TICKET_SECONDS).contains(&lives_seconds) {
        return Err(refused(format!(
            "expiresIn is {lives_seconds}; a ticket lives 1 to {MAX_TICKET_SECONDS} seconds"
        )));
    }
    let key_lapses_at = OffsetDateTime::parse(&asked.key_expires_at, &Rfc3339)
        .map_err(|e| refused(format!("keyExpiresAt is no RFC 3339 date and time: {e}")))?;
    let mut edges = config.attempt_edges.keys();
    let edge = match (asked.edge, edges.next(), edges.next()) {
        (Some(edge), ..) if config.attempt_edges.contains_key(&edge) => edge,
        (Some(edge), ..) => {
            return Err(refused(format!(
                "the deployment has no attempt edge {edge:?}"
            )));
        }
        (None, Some(only), None) => only.clone(),
        (None, None, _) => return Err(refused("the deployment has no attempt edge")),
        (None, Some(_), Some(_)) => {
            return Err(refused(
                "the deployment has more than one attempt edge: name the one the ticket is for",
            ));
        }
    };
    Ok(TicketRequest {
        lives_seconds,
        key_lapses_at,
        edge,
    })
}

/// The seconds in an ISO 8601 duration of whole weeks, days, hours, minutes and seconds, if it is
/// one and above zero. Years and months are refused: they have no fixed length.
fn duration_seconds(text: &str) -> Option<i64> {
    let rest = text.strip_prefix('P')?;
    let (date, time) = match rest.split_once('T') {
        Some((_, "")) => return None,
        Some(parts) => parts,
        None => (rest, ""),
    };
    let mut total: i64 = 0;
    for (mut part, units) in [
        (date, &[('W', 604_800), ('D', 86_400)][..]),
        (time, &[('H', 3_600), ('M', 60), ('S', 1)][..]),
    ] {
        // Each unit at most once, the larger first.
        let mut units = units.iter();
        while !part.is_empty() {
            let digits = part.find(|c: char| !c.is_ascii_digit())?;
            let (count, rest) = part.split_at_checked(digits)?;
            let count: i64 = count.parse().ok()?;
            let mut rest = rest.chars();
            let unit = rest.next()?;
            let (_, seconds) = units.find(|(u, _)| *u == unit)?;
            total = total.checked_add(count.checked_mul(*seconds)?)?;
            part = rest.as_str();
        }
    }
    (total > 0).then_some(total)
}

#[cfg(test)]
mod tests {
    use serde_json::json;

    use super::*;
    use crate::{
        admin::view::team_view,
        store::{attempts::tests::attempt_at, teams::TeamNow},
    };

    fn config(edges: &str) -> CoreConfig {
        let text = format!(
            r#"
            mode = "test"
            mock.enabled = true
            admin = {{ listen = "", cert = "", key = "", client_ca = "", clients = ["plow-admin"] }}
            internal = {{ listen = "", cert = "", key = "", client_ca = "" }}
            store.url = ""
            deployment.request_log_retention_days = 30
            providers.a = {{ format = "anthropic", base_url = "http://a" }}
            provider_keys.key-a = {{ provider = "a", secret_file = "" }}
            {edges}
            "#
        );
        toml::from_str(&text).expect("a configuration")
    }

    fn one_edge() -> CoreConfig {
        config(r#"attempt_edges.edge-1.client_cn = "attempt-edge:edge-1""#)
    }

    fn team_body() -> Value {
        json!({
            "budget": {"amount": "20", "currency": "USD"},
            "models": ["mock-claude-a", "mock-claude-b"],
            "limits": {
                "concurrencyPerKey": 2, "tokensPerMinute": 1000, "requestsPerMinute": 10,
                "maxTokens": 500, "attemptBudget": {"amount": "1.50", "currency": "USD"},
            },
            "providerKeyRef": "key-a",
        })
    }

    fn read_team(body: &Value) -> Result<Team, Refusal> {
        let prices = PriceTable::built_in().expect("prices");
        team(Some("team-a"), body, &one_edge(), &prices)
    }

    #[test]
    fn a_team_reads_back_as_it_was_put() {
        let team = read_team(&team_body()).expect("a team");
        let now = TeamNow {
            team: team.clone(),
            spent: Decimal::ZERO,
        };
        let view = team_view(&now, "USD");
        for (field, value) in team_body().as_object().expect("an object") {
            assert_eq!(&view[field], value, "{field}");
        }
        // What sluice answered can be sent back as it is.
        assert_eq!(read_team(&view), Ok(team));
    }

    #[test]
    fn a_team_sluice_cannot_hold_is_refused() {
        for (pointer, value) in [
            ("/providerKeyRef", json!("key-nobody-holds")),
            ("/models", json!([])),
            ("/models/1", json!("a-model-with-no-price")),
            ("/models/1", json!("mock-gpt-a")),
            ("/budget/amount", json!("-1")),
            ("/budget/amount", json!(20)),
            ("/budget/currency", json!("EUR")),
            ("/limits/concurrencyPerKey", json!(0)),
            ("/limits/tokensPerMinute", json!(0)),
            ("/limits/requestsPerMinute", json!(-1)),
            ("/limits/maxTokens", json!(0)),
            ("/limits/attemptBudget", Value::Null),
        ] {
            let mut body = team_body();
            *body.pointer_mut(pointer).expect(pointer) = value.clone();
            let refusal = read_team(&body).expect_err(&format!("{pointer} = {value}"));
            assert_eq!(refusal.code, Code::RequestRefused);
        }
        for (field, value) in [("teamId", json!("team-b")), ("budgt", json!(1))] {
            let mut body = team_body();
            body[field] = value;
            assert!(read_team(&body).is_err(), "{field}");
        }
    }

    #[test]
    fn a_model_named_twice_is_held_once() {
        let mut body = team_body();
        body["models"] = json!(["mock-claude-a", "mock-claude-b", "mock-claude-a"]);
        let team = read_team(&body).expect("a team");
        assert_eq!(team.models, ["mock-claude-a", "mock-claude-b"]);
    }

    #[test]
    fn amounts_are_kept_exactly_or_refused() {
        let read = |text: &str| {
            let money = MoneyBody {
                amount: text.into(),
                currency: "USD".into(),
            };
            amount(&money, "budget", "USD").map(|d| d.to_string())
        };
        for exact in ["0", "0.00375", "12.50", "7922816251426433759354395033"] {
            assert_eq!(read(exact).as_deref(), Ok(exact));
        }
        for text in [
            "",
            ".",
            "1.",
            ".5",
            "+1",
            "-1",
            "1e3",
            "1_000",
            "1,5",
            " 1",
            "NaN",
            "1.2.3",
            "0.00000000000000000000000000001",
            "99999999999999999999999999999999",
        ] {
            assert!(read(text).is_err(), "{text:?}");
        }
    }

    #[test]
    fn durations_are_whole_and_above_zero() {
        for (text, seconds) in [
            ("PT2S", 2),
            ("PT45M", 2_700),
            ("PT1H", 3_600),
            ("PT1H30M5S", 5_405),
            ("PT90M", 5_400),
            ("P1D", 86_400),
            ("P1DT1H", 90_000),
            ("P2W", 1_209_600),
        ] {
            assert_eq!(duration_seconds(text), Some(seconds), "{text}");
        }
        for text in [
            "",
            "P",
            "PT",
            "P1DT",
            "1H",
            "PT1",
            "PTH",
            "PT0S",
            "PT-1S",
            "PT1.5S",
            "P1M",
            "P1Y",
            "PT1M1H",
            "PT1S1S",
            "pt1h",
            "PT1H ",
            "P1H",
            "PT9223372036854775807H",
            "PT1É",
        ] {
            assert_eq!(duration_seconds(text), None, "{text:?}");
        }
    }

    #[test]
    fn a_registration_is_the_same_however_it_is_written() {
        let read = |amount: &str, reserved_for: &str, reference: &str| {
            let body = json!({
                "teamId": "team-a", "budget": {"amount": amount, "currency": "USD"},
                "reservedFor": reserved_for, "reference": reference,
            });
            registration(&body, "USD").expect("a registration")
        };
        assert_eq!(read("1", "PT60M", "x"), read("1.00", "PT1H", "y"));
        assert_ne!(read("1", "PT60M", "x"), read("1", "PT61M", "x"));
        assert_ne!(read("1", "PT60M", "x"), read("1.01", "PT60M", "x"));
    }

    #[test]
    fn a_repeated_registration_is_told_from_another_one() {
        let held = attempt_at(0).registration;
        let read = |team: &str, amount: &str, reserved_for: &str| {
            let body = json!({
                "teamId": team, "budget": {"amount": amount, "currency": "USD"},
                "reservedFor": reserved_for,
            });
            registration(&body, "USD").expect("a registration")
        };
        assert!(read("team-a", "1.00", "PT1M").is_for(&held));
        for other in [
            read("team-b", "1", "PT1M"),
            read("no team!", "1", "PT1M"),
            read("team-a", "2", "PT1M"),
            read("team-a", "1", "PT2M"),
        ] {
            assert!(!other.is_for(&held), "{other:?}");
        }
    }

    #[test]
    fn a_registration_waits_no_longer_than_the_store_can_reckon() {
        let body = |reserved_for: &str| {
            json!({
                "teamId": "team-a", "budget": {"amount": "1", "currency": "USD"},
                "reservedFor": reserved_for,
            })
        };
        assert!(registration(&body("P36525D"), "USD").is_ok());
        assert!(registration(&body("P36526D"), "USD").is_err());
    }

    #[test]
    fn a_ticket_lives_300_seconds_unless_asked_and_never_above_900() {
        let read = |expires_in: Value| {
            let body = json!({"keyExpiresAt": "2026-12-20T12:00:00Z", "expiresIn": expires_in});
            ticket(&body, &one_edge()).map(|t| t.lives_seconds)
        };
        assert_eq!(read(Value::Null), Ok(300));
        assert_eq!(read(json!(1)), Ok(1));
        assert_eq!(read(json!(900)), Ok(900));
        for outside in [json!(0), json!(-1), json!(901), json!("300")] {
            assert!(read(outside).is_err());
        }
    }

    #[test]
    fn a_ticket_names_its_edge_where_there_is_more_than_one() {
        let read = |edge: Value, config: &CoreConfig| {
            let body = json!({"keyExpiresAt": "2026-12-20T12:00:00Z", "edge": edge});
            ticket(&body, config).map(|t| t.edge).ok()
        };
        let two = config(
            r#"attempt_edges = { edge-1 = { client_cn = "1" }, edge-2 = { client_cn = "2" } }"#,
        );
        assert_eq!(read(Value::Null, &one_edge()).as_deref(), Some("edge-1"));
        assert_eq!(read(json!("edge-2"), &two).as_deref(), Some("edge-2"));
        assert_eq!(read(Value::Null, &two), None);
        assert_eq!(read(json!("edge-2"), &one_edge()), None);
        assert_eq!(read(Value::Null, &config("")), None);
    }

    #[test]
    fn a_misspelt_ticket_field_is_refused() {
        let body = json!({"keyExpiresAt": "2026-12-20T12:00:00Z", "expires_in": 5});
        assert!(ticket(&body, &one_edge()).is_err());
        let body = json!({"keyExpiresAt": "tomorrow"});
        assert!(ticket(&body, &one_edge()).is_err());
    }
}
