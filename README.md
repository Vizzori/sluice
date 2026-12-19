# sluice
A narrow model gateway for AI coding agents: provider keys never leave it, every call is budgeted and metered, and it fails closed.

## Status

Phase 1: the acceptance tests and the quality gate, before any implementation. The `sluice`
binary is a stub that starts every part and answers every operation with `501 not_implemented`,
so the acceptance suite is red by design. The requirements live in the family docs
(`Vizzori/docs`, FEAT-0, `specs/sluice/`); see [the skeleton](docs/design/skeleton.md) for the
parts, the scenario map and what is deferred, and [the test seams](docs/design/test-seams.md).

## Running the tests

Needs the Rust toolchain pinned in `rust-toolchain.toml`, Docker (or a Postgres superuser URL in
`SLUICE_TEST_DATABASE_URL`), and Node.js for loam.

```sh
scripts/docs-checkout.sh                                  # the pinned family docs, into .loam-docs
npx -y @ybotok/loam@0.2.0-alpha.22 gherkin FEAT-0 --service sluice   # never edit its output
cargo build -p sluice
cargo test -p sluice-acceptance --test acceptance         # JUnit report: target/acceptance/report.xml
```

The quality gate (`.github/workflows/ci.yml`): `cargo fmt --check`, `cargo clippy --all-targets
-- -D warnings`, unit tests, a check that the committed Gherkin is what loam generates, the
acceptance suite with its JUnit report, and line coverage of at least 80 % once the suite is
green.
