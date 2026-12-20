//! Times as the contracts and the logs write them.

use serde_json::Value;
use time::{OffsetDateTime, format_description::well_known::Rfc3339};

pub fn rfc3339(time: OffsetDateTime) -> Value {
    time.format(&Rfc3339).ok().into()
}
