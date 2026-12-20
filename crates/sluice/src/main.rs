//! sluice, a narrow model gateway: provider keys stay in its core, every call is paid for before
//! it is sent, and when sluice cannot check or cannot reserve, it refuses.
//!
//! One binary runs every part (`sluice <part> --config <file>`). The core serves the admin plane;
//! the other parts are still stubs. The command line, the configuration and the logs are the
//! seams `docs/design/test-seams.md` describes.

mod admin;
mod config;
mod kernel;
mod net;
mod ops;
mod parts;
mod prices;
mod store;

use std::{path::PathBuf, process::ExitCode};

use anyhow::{Result, bail};
use clap::{Parser, Subcommand};
use serde_json::json;

use crate::{
    kernel::log,
    parts::{core, stub},
};

#[derive(Parser)]
#[command(name = "sluice", about = "The narrow model gateway")]
struct Cli {
    #[command(subcommand)]
    command: Command,
}

#[derive(Subcommand)]
enum Command {
    /// The core: provider keys, reservations, metering, the admin listener.
    Core(PartArgs),
    /// The key broker, on the core's side.
    Broker(PartArgs),
    /// The attempt edge, in the network of attempt VMs.
    AttemptEdge(PartArgs),
    /// The trusted edge, for plumb's review service and plow's validator.
    TrustedEdge(PartArgs),
    /// The mock provider, for tests and the rig; never in production.
    MockProvider(PartArgs),
    /// Operator commands that read the budget store.
    Ops {
        #[command(subcommand)]
        command: OpsCommand,
    },
}

#[derive(clap::Args)]
struct PartArgs {
    /// The part's configuration file (TOML).
    #[arg(long)]
    config: PathBuf,
}

#[derive(Subcommand)]
enum OpsCommand {
    /// Print the admin log as JSON lines.
    AdminLog(PartArgs),
    /// Print the request log as JSON lines.
    RequestLog(PartArgs),
    /// Run the request log retention job once.
    Retention(PartArgs),
}

#[tokio::main]
#[expect(
    clippy::print_stderr,
    reason = "an operator command tells its failure to the person who ran it"
)]
async fn main() -> ExitCode {
    let result = match Cli::parse().command {
        Command::Ops { command } => {
            if let Err(e) = run_ops(command).await {
                eprintln!("sluice ops: {e:#}");
                return ExitCode::FAILURE;
            }
            return ExitCode::SUCCESS;
        }
        Command::Core(a) => core::run(&a.config).await,
        Command::Broker(a)
        | Command::AttemptEdge(a)
        | Command::TrustedEdge(a)
        | Command::MockProvider(a) => stub::run(&a.config).await,
    };
    match result {
        Ok(()) => ExitCode::SUCCESS,
        Err(e) => {
            log::error("cannot run", json!({"error": format!("{e:#}")}));
            ExitCode::FAILURE
        }
    }
}

async fn run_ops(command: OpsCommand) -> Result<()> {
    match command {
        OpsCommand::AdminLog(a) => ops::admin_log(&a.config).await,
        OpsCommand::RequestLog(_) | OpsCommand::Retention(_) => bail!("not implemented"),
    }
}
