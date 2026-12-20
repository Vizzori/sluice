//! The budget store: teams, attempt registrations with their tickets, and the admin log, in
//! PostgreSQL. Every function here that changes something runs in its caller's transaction, so a
//! change and its entry in the admin log are written together or not at all.
//!
//! Two rules keep the money right when calls meet. A call that reads a team's or an attempt's row
//! to change it takes its lock first, the attempt's before the team's, in a transaction that
//! `connection::begin` began. And time is always the database's: every state follows from the times
//! in the row and `statement_timestamp()`.

pub mod admin_log;
pub mod attempts;
pub mod connection;
pub mod schema;
pub mod teams;
