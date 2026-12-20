//! The admin plane's answers, as `openapi.yaml` has them.

use rust_decimal::Decimal;
use serde_json::{Value, json};

use crate::{
    kernel::timestamp::rfc3339,
    store::{attempts::Attempt, teams::TeamNow},
};

fn money(amount: Decimal, currency: &str) -> Value {
    json!({"amount": amount.to_string(), "currency": currency})
}

/// The contract's `Team`.
pub fn team_view(now: &TeamNow, currency: &str) -> Value {
    let t = &now.team;
    json!({
        "teamId": t.id.as_str(),
        "budget": money(t.budget, currency),
        "models": t.models,
        "limits": {
            "concurrencyPerKey": t.limits.concurrency_per_key,
            "tokensPerMinute": t.limits.tokens_per_minute,
            "requestsPerMinute": t.limits.requests_per_minute,
            "maxTokens": t.limits.max_tokens,
            "attemptBudget": money(t.limits.attempt_budget, currency),
        },
        "providerKeyRef": t.provider_key_ref,
        "spent": money(now.spent, currency),
    })
}

/// The contract's `AttemptSpend`.
pub fn attempt_view(a: &Attempt, currency: &str) -> Value {
    let mut view = json!({
        "attemptId": a.id.as_str(),
        "teamId": a.registration.team_id.as_str(),
        "state": a.state().as_str(),
        "budget": money(a.registration.budget, currency),
        "spent": money(a.spent, currency),
        // No request can be in flight yet: nothing sends one.
        "reserved": money(Decimal::ZERO, currency),
        "final": a.is_closed(),
        "requests": a.requests,
        "tokens": {
            "input": a.tokens.input,
            "output": a.tokens.output,
            "cacheRead": a.tokens.cache_read,
            "cacheWrite": a.tokens.cache_write,
        },
    });
    if let Some(t) = a.expires_at() {
        #[expect(
            clippy::indexing_slicing,
            reason = "the view above is a JSON object, and assigning to a new key adds it"
        )]
        {
            view["expiresAt"] = rfc3339(t);
        }
    }
    view
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::store::attempts::tests::attempt_at;

    #[test]
    fn the_spend_is_final_only_when_the_attempt_is_over() {
        let open = attempt_view(&attempt_at(59), "USD");
        assert_eq!(open["final"], json!(false));
        assert_eq!(open["state"], json!("registered"));
        assert_eq!(open["expiresAt"], json!("1970-01-01T00:01:00Z"));
        let lapsed = attempt_view(&attempt_at(60), "USD");
        assert_eq!(lapsed["final"], json!(true));
        assert_eq!(lapsed["state"], json!("expired"));
    }
}
