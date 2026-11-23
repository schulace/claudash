//! The `claudash` binary: only argument parsing and dispatch. Server commands
//! live in `claudash-server`, relay commands in `claudash-relay`.

use clap::{Parser, Subcommand};
use tracing_subscriber::EnvFilter;

#[derive(Parser)]
#[command(name = "claudash", version, about = "Dashboard for coding agents and the programs they spawn")]
struct Cli {
    #[command(subcommand)]
    cmd: Cmd,
}

#[derive(Subcommand)]
enum Cmd {
    /// Server commands: serve, health, backup.
    #[command(flatten)]
    Server(claudash_server::ServerCmd),
    /// Relay: move lines from scripts, files and agents to the dashboard.
    Relay(claudash_relay::RelayArgs),
}

#[tokio::main]
async fn main() -> anyhow::Result<()> {
    tracing_subscriber::fmt()
        .with_env_filter(EnvFilter::try_from_env("CLAUDASH_LOG").unwrap_or_else(|_| EnvFilter::new("info")))
        .with_writer(std::io::stderr)
        .init();
    match Cli::parse().cmd {
        Cmd::Server(cmd) => claudash_server::run(cmd).await,
        Cmd::Relay(args) => claudash_relay::run(args).await,
    }
}
