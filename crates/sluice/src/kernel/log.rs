//! The log of a part: one JSON object per line on stderr.

use std::io::Write;

use serde_json::{Map, Value};
use time::{OffsetDateTime, format_description::well_known::Rfc3339};

pub fn info(message: &str, fields: Value) {
    write("info", message, fields);
}

pub fn warn(message: &str, fields: Value) {
    write("warn", message, fields);
}

pub fn error(message: &str, fields: Value) {
    write("error", message, fields);
}

fn write(level: &str, message: &str, fields: Value) {
    let mut line = Map::new();
    let now = OffsetDateTime::now_utc();
    line.insert("time".into(), now.format(&Rfc3339).ok().into());
    line.insert("level".into(), level.into());
    line.insert("message".into(), message.into());
    if let Value::Object(fields) = fields {
        line.extend(fields);
    }
    #[expect(
        clippy::let_underscore_must_use,
        clippy::disallowed_methods,
        reason = "this is the log, and one that cannot be written must not stop the part"
    )]
    let _ = writeln!(std::io::stderr().lock(), "{}", Value::Object(line));
}
