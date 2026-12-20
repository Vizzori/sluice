//! The identifiers sluice keeps money under. Each is a type whose only constructor is the check,
//! so text nobody has checked cannot reach a lock or a row: the compiler refuses it. What was
//! sent and may be no identifier at all stays a `String`.

/// The longest attempt identifier the store indexes. The contract sets no limit.
pub const MAX_ATTEMPT_ID_BYTES: usize = 1024;

/// A team's identifier, as the contract allows one.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct TeamId(String);

impl TeamId {
    /// 1 to 63 lower-case letters, digits and hyphens, and no hyphen at the start.
    pub fn parse(raw: &str) -> Option<Self> {
        let allowed = |b: u8| b.is_ascii_lowercase() || b.is_ascii_digit();
        let is_one = raw.len() <= 63
            && raw.bytes().next().is_some_and(allowed)
            && raw.bytes().all(|b| allowed(b) || b == b'-');
        is_one.then(|| Self(raw.into()))
    }

    pub fn as_str(&self) -> &str {
        &self.0
    }
}

/// An attempt's identifier, which is plow's to choose: anything the store can hold.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct AttemptId(String);

impl AttemptId {
    pub fn parse(raw: &str) -> Option<Self> {
        fits_the_store(raw).then(|| Self(raw.into()))
    }

    pub fn as_str(&self) -> &str {
        &self.0
    }
}

/// Whether the store can keep `text` in an indexed column.
pub fn fits_the_store(text: &str) -> bool {
    !text.is_empty() && text.len() <= MAX_ATTEMPT_ID_BYTES && !text.contains(char::is_control)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn team_identifiers_are_the_contracts() {
        let longest = "a".repeat(63);
        for id in ["a", "0", "team-a", "a-", &longest] {
            assert_eq!(TeamId::parse(id).expect(id).as_str(), id);
        }
        let too_long = "a".repeat(64);
        for id in ["", "-a", "Team", "a_b", "a/b", "é", &too_long] {
            assert_eq!(TeamId::parse(id), None, "{id:?}");
        }
    }

    #[test]
    fn attempt_identifiers_are_what_the_store_can_hold() {
        for id in ["1", "plow/42 é", &"a".repeat(MAX_ATTEMPT_ID_BYTES)] {
            assert_eq!(AttemptId::parse(id).expect(id).as_str(), id);
        }
        for id in ["", "a\0b", "a\nb", &"a".repeat(MAX_ATTEMPT_ID_BYTES + 1)] {
            assert_eq!(AttemptId::parse(id), None, "{id:?}");
        }
    }
}
