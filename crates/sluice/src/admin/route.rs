//! The admin plane's operations, and the requests that ask for them.

use hyper::Method;

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Operation {
    PutTeam,
    RegisterAttempt,
    CreateTicket,
    GetAttemptSpend,
    RevokeAttemptKey,
}

impl Operation {
    /// The operation's `operationId`.
    pub fn as_str(self) -> &'static str {
        match self {
            Operation::PutTeam => "putTeam",
            Operation::RegisterAttempt => "registerAttempt",
            Operation::CreateTicket => "createTicket",
            Operation::GetAttemptSpend => "getAttemptSpend",
            Operation::RevokeAttemptKey => "revokeAttemptKey",
        }
    }

    pub fn has_body(self) -> bool {
        matches!(
            self,
            Operation::PutTeam | Operation::RegisterAttempt | Operation::CreateTicket
        )
    }
}

/// The operation a request asks for, and the identifier in its path as it was sent.
pub fn route<'a>(method: &Method, path: &'a str) -> Option<(Operation, &'a str)> {
    let mut segments = path.strip_prefix("/v1/admin/")?.split('/');
    let (kind, id) = (segments.next()?, segments.next()?);
    let (what, end) = (segments.next(), segments.next());
    if id.is_empty() || end.is_some() {
        return None;
    }
    let operation = match (method, kind, what) {
        (&Method::PUT, "teams", None) => Operation::PutTeam,
        (&Method::PUT, "attempts", None) => Operation::RegisterAttempt,
        (&Method::POST, "attempts", Some("ticket")) => Operation::CreateTicket,
        (&Method::GET, "attempts", Some("spend")) => Operation::GetAttemptSpend,
        (&Method::DELETE, "attempts", Some("key")) => Operation::RevokeAttemptKey,
        _ => return None,
    };
    Some((operation, id))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn the_admin_plane_has_five_operations() {
        for (method, path, want) in [
            (Method::PUT, "/v1/admin/teams/t", Operation::PutTeam),
            (
                Method::PUT,
                "/v1/admin/attempts/a",
                Operation::RegisterAttempt,
            ),
            (
                Method::POST,
                "/v1/admin/attempts/a/ticket",
                Operation::CreateTicket,
            ),
            (
                Method::GET,
                "/v1/admin/attempts/a/spend",
                Operation::GetAttemptSpend,
            ),
            (
                Method::DELETE,
                "/v1/admin/attempts/a/key",
                Operation::RevokeAttemptKey,
            ),
        ] {
            assert_eq!(route(&method, path).map(|(o, _)| o), Some(want), "{path}");
        }
    }

    #[test]
    fn everything_else_is_no_route() {
        for (method, path) in [
            (Method::GET, "/v1/admin/teams/t"),
            (Method::PUT, "/v1/admin/teams/"),
            (Method::PUT, "/v1/admin/teams"),
            (Method::PUT, "/v1/admin/teams/t/"),
            (Method::PUT, "/v1/admin/teams/t/key"),
            (Method::GET, "/v1/admin/attempts//spend"),
            (Method::GET, "/v1/admin/attempts/a/spend/b"),
            (Method::POST, "/v1/admin/attempts/a/key"),
            (Method::POST, "/v1/messages"),
            (Method::GET, "/v1/models"),
            (Method::PUT, "/V1/admin/teams/t"),
            (Method::PUT, "//v1/admin/teams/t"),
        ] {
            assert_eq!(route(&method, path), None, "{method} {path}");
        }
    }

    #[test]
    fn an_identifier_may_hold_an_encoded_slash() {
        let routed = route(&Method::GET, "/v1/admin/attempts/plow%2F42/spend");
        assert_eq!(routed, Some((Operation::GetAttemptSpend, "plow%2F42")));
    }
}
