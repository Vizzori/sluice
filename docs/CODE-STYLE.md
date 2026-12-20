# Rust in this repository

loam's house rules ([`docs/CODE-STYLE.md`](https://github.com/Vizzori/loam/blob/main/docs/CODE-STYLE.md)
there) carried over to Rust. A rule whose cost you cannot picture is one somebody will trade away,
so each has its reason. What a tool can hold, a tool holds: the lints in `Cargo.toml` and
`clippy.toml`, and `crates/sluice/tests/architecture.rs`. The rest is for whoever writes and
whoever reviews.

## Limits

A file has at most **400 lines**, its unit tests not counted. A package, which is a directory, has
at most **5 files**, its `mod.rs` not counted. A function takes at most **4 parameters**, `self`
included. The first two hold in `crates/sluice/src/` only, because a test file is one suite about
one subject; the third holds everywhere.

Nobody decides that a file should reach two thousand lines; nothing asks. A limit asks, on every
run. It says **when** to split and never **where**:

- Split on a seam that is already there: another shape of data, another phase (read, do, answer),
  another kind of document. Name each half after its subject. `store/teams.rs` and
  `store/attempts.rs` are seams; `helpers.rs`, `utils.rs`, `common.rs` and anything with a number
  in its name are where the limit fell.
- Carry each comment with the line it explains, and correct what it says about its neighbours.
- A move is a move: `git mv`, in a commit that does nothing else, so that `git log --follow` still
  reaches the history.
- Values that are only ever passed together are one value. The record has to be a thing with a
  name (`Received`, `Registration`), not four parameters in braces.

## Types

**A checked identifier says so in its type.** `TeamId` and `AttemptId` (`kernel/ids.rs`) have one
constructor, the check, and a private field, so text nobody has checked cannot reach a lock or a
row. Before they existed, "was this checked?" was answered by reading three call sites. The next
kind of identifier gets the same.

**What was not checked keeps another type.** `RegistrationRequest::team_id` is a `String`, because
plow may send what is no identifier at all, and the answer is then that no such team exists. Do
not widen the checked type to hold both.

**Data from outside is read once, into a type, by something that checks all of it**: serde with
`deny_unknown_fields`, then the ranges. A row of the store is outside too: an identifier in it
goes through `parse` again, and damage fails the call.

**Variants, not fields that are only sometimes set.** Two or three `Option`s that go together are
an `enum`. `Asked` is one, so no branch asks for a ticket request that is not there.

**A `match` names every variant** (`wildcard_enum_match_arm`), so a new one is a compile error and
does not fall into somebody else's branch.

**Numbers do not change silently.** No `as` (`as_conversions`): `try_from`, and an answer for the
number that does not fit. No bare arithmetic (`arithmetic_side_effects`): in a release build an
overflow wraps, and here it would be somebody's budget. `checked_add`, and fail closed.

## Failures

**Fail closed.** When a check cannot reach a verdict, it refuses. Silence is never the way
through: an `unwrap_or` with a permissive default on a limit, a budget or a lookup is a defect.

**What is expected is a return value.** A refusal is a `Refusal` with a `Code`; callers look at
the code, never at the message. `anyhow::Error` is for what should not happen, and carries with
`context` what was being done.

**No panic on the way of a request.** `unwrap`, `expect`, `panic!`, indexing and slicing are
crashes the compiler offered to prevent. In a test they are fine: a test that panics has failed.

**A failure nobody will hear about has a reason beside it.** `let _ =` on a `Result`
(`let_underscore_must_use`) and `map_err(|_| …)` (`map_err_ignore`) do not pass: either put the
cause in the message, or say in an `#[expect]` which failure this is and why it changes nothing.
If you cannot write that sentence, you are swallowing something.

**An exception is `#[expect(lint, reason = "…")]`** on the smallest piece of code that needs it,
never `#[allow]`. It fails the build once the code no longer needs it, so exceptions cannot
outlive their reason. The reason makes the proof visible: "the view above is a JSON object", not
"safe".

## Waiting

**Every wait for something outside has an end**: a connection, a handshake, the store, a provider,
a client that is slow to send. Name the limit (`STORE_WITHIN`) and decide what the caller hears
when it passes.

**Independent waits run together** (`tokio::join!`), up to a bound where there may be many. Where
the order matters, a comment says why, or the next reader turns it into a race.

**A task that was started has an owner** that sees how it ended. `async` that waits for nothing is
no `async` (`unused_async`).

## Modules

**Packages stand in layers, and no two modules use each other.** Two that do are one subject, or
share something that belongs lower. When the helper you need lives in a module far heavier than
itself, move the helper and do not import the weight: the operator commands used to depend on the
whole admin plane for one function that formats a time, which is now `kernel/timestamp.rs`.

**No re-exports.** They hide the real edge from a reader and from the check.

**A shared format has one home.** The admin log is written and read in `store/admin_log.rs`; a
reader elsewhere would be the one nobody remembers when a column changes.

**`pub` only for what another module uses.** A field or function that loses its last caller loses
its `pub`, or goes.

**No state in a `static`.** What lives as long as the process is made in `parts/` and passed on.

## Duplication

**Three strikes.** Two similar blocks are a coincidence; extract at the third. Earlier usually
invents the wrong seam, and code moves because it has a second caller or has passed a limit, not
because it would look cleaner.

**A repeated literal is worse than repeated code**: one copy gets the fix.

**Compare near-duplicates before merging them.** If one function needs a `bool` to do the work of
both, they are two functions.

## Comments

Names say what, comments say **why**: the failure a line prevents, the rule it keeps, the
alternative that does not work. When the behaviour moves, correct the comment; do not delete it. A
comment that names another module makes a claim, and a false one is how the next reader stops
looking.

## Not a finding

Renaming for taste. A framework, a trait with one implementation, a layer "for later". A new
dependency to express structure. Anything a tool above already holds: report a bad seam, never the
count.
