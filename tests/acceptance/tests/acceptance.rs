//! Runs loam's generated Gherkin for sluice, and sluice's own beside it, against the built binary.
//!
//! `cargo build -p sluice && cargo test -p sluice-acceptance --test acceptance`
//!
//! Environment: `SLUICE_BIN` (the binary, default `target/debug/sluice`),
//! `SLUICE_TEST_DATABASE_URL` (a Postgres superuser URL; without it a container is started),
//! `SLUICE_ACCEPTANCE_REPORT` (the JUnit report, default `target/acceptance/report.xml`; the
//! Cucumber JSON report that `loam verify --results` reads lies beside it, as `.json`),
//! `SLUICE_ACCEPTANCE_CONCURRENCY` (scenarios at once, default 4), `SLUICE_FEATURES` (another
//! feature file or directory, to run a subset).

#![expect(
    clippy::disallowed_methods,
    clippy::expect_used,
    clippy::print_stderr,
    clippy::print_stdout,
    reason = "the suite's entry point: it speaks to whoever ran it, and stops when it cannot start"
)]

use std::{fs::File, path::PathBuf};

use cucumber::{World as _, WriterExt as _, writer, writer::Stats as _};
use futures::FutureExt as _;
use sluice_acceptance::{
    SluiceWorld, deployment::workspace_root, expected, scope, store::PgServer,
};

#[tokio::main]
async fn main() {
    #[expect(
        clippy::let_underscore_must_use,
        reason = "it fails only when a provider is installed already"
    )]
    let _ = rustls::crypto::aws_lc_rs::default_provider().install_default();
    let features = std::env::var("SLUICE_FEATURES")
        .map(PathBuf::from)
        .unwrap_or_else(|_| workspace_root().join("tests/acceptance/features"));
    if !features.exists()
        || !workspace_root()
            .join("tests/acceptance/features/loam")
            .exists()
    {
        eprintln!(
            "no generated Gherkin at {}: run `npx loam gherkin FEAT-0 --service sluice` first",
            features.display()
        );
        std::process::exit(2);
    }
    let report: PathBuf = std::env::var("SLUICE_ACCEPTANCE_REPORT")
        .map(PathBuf::from)
        .unwrap_or_else(|_| workspace_root().join("target/acceptance/report.xml"));
    if let Some(dir) = report.parent() {
        std::fs::create_dir_all(dir).expect("report directory");
    }
    let concurrency = std::env::var("SLUICE_ACCEPTANCE_CONCURRENCY")
        .ok()
        .and_then(|v| v.parse().ok())
        .unwrap_or(4);
    scope::print();

    let junit = File::create(&report).expect("report file");
    let json = File::create(report.with_extension("json")).expect("JSON report file");
    let writer = SluiceWorld::cucumber()
        .max_concurrent_scenarios(concurrency)
        // An orderly stop, so that every part writes its coverage counters.
        .after(|_, _, _, _, world| {
            async move {
                if let Some(w) = world {
                    w.stop().await;
                }
            }
            .boxed_local()
        })
        .with_writer(
            writer::Basic::raw(std::io::stdout(), writer::Coloring::Auto, 0)
                .summarized()
                .tee::<SluiceWorld, _>(writer::JUnit::for_tee(junit, 0))
                .tee::<SluiceWorld, _>(writer::Json::for_tee(json))
                .normalized(),
        )
        .fail_on_skipped()
        .filter_run(features, |_, _, scenario| {
            scope::runs(&scenario.name, &scenario.tags)
        })
        .await;
    PgServer::shutdown();
    println!("JUnit report: {}", report.display());
    let json = std::fs::read_to_string(report.with_extension("json")).expect("JSON report");
    let ran = expected::ran(&json).expect("a report of what ran");
    let list = workspace_root().join("tests/acceptance/expected-failures.txt");
    let listed = expected::listed(&std::fs::read_to_string(list).expect("expected-failures.txt"));
    let whole = std::env::var_os("SLUICE_FEATURES").is_none();
    let surprises = expected::surprises(&ran, &listed, whole);
    let failed = ran.iter().filter(|r| r.failure.is_some()).count();
    let passed = ran.iter().filter(|r| r.failure.is_none()).count();
    println!(
        "{passed} scenarios pass, {failed} fail, {} are listed to fail",
        listed.len()
    );
    for surprise in &surprises {
        eprintln!("{surprise}");
    }
    // A failure the report does not show is one all the same.
    let unseen = writer.execution_has_failed() && failed == 0;
    if unseen || writer.parsing_errors() > 0 || !surprises.is_empty() {
        std::process::exit(1);
    }
}
