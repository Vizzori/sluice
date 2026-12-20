# sluice
A narrow model gateway for AI coding agents: provider keys never leave it, every call is budgeted and metered, and it fails closed.

## Status

FEAT-0 is being implemented slice by slice, behind acceptance tests written first. Done: the
core's admin plane (teams, attempt registrations, tickets, spend, revocation and the admin log) on
the Postgres budget store. The edges, the key broker and the mock provider are still stubs that
answer `501 not_implemented`, and say so in their log when they start: nothing can spend yet, and
this is no working gateway. The scenarios that fail for that reason alone are listed in
[expected-failures.txt](tests/acceptance/expected-failures.txt); a run is green when exactly those
fail. The requirements live in the family docs (`Vizzori/docs`, FEAT-0, `specs/sluice/`); see
[the skeleton](docs/design/skeleton.md) for the parts, the scenario map and what is deferred, and
[the test seams](docs/design/test-seams.md).

## Running the tests

Needs the Rust toolchain pinned in `rust-toolchain.toml`, Docker (or a Postgres superuser URL in
`SLUICE_TEST_DATABASE_URL`), and Node.js for loam.

```sh
scripts/docs-checkout.sh                                  # the pinned family docs, into .loam-docs
npx -y @ybotok/loam@0.2.0-alpha.22 gherkin FEAT-0 --service sluice   # never edit its output
cargo build -p sluice
cargo test -p sluice-acceptance --test acceptance         # reports: target/acceptance/report.{xml,json}
```

## Changing it

[AGENTS.md](AGENTS.md) says how to work here and [docs/CODE-STYLE.md](docs/CODE-STYLE.md) has the
rules the code keeps. `bash scripts/gate.sh` runs what CI runs: formatting, clippy, the unit tests
with the check of the code's limits and layers, and the acceptance suite. CI also checks that the
committed Gherkin is what loam generates, and that the tests cover at least 80 % of sluice's
lines.
