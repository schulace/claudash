//! dash server. Entry point: [`run`]. See `docs/design.md` §4 and §9–§12.

use clap::{Args, Subcommand};

#[derive(Subcommand)]
pub enum ServerCmd {
    /// Run the dashboard server.
    Serve(ServeArgs),
    /// Check that a server answers on /api/health (Docker healthcheck).
    Health(HealthArgs),
    /// Write a consistent snapshot of the data directory.
    Backup(BackupArgs),
}

#[derive(Args)]
pub struct ServeArgs {
    /// Path to dash.toml.
    #[arg(long, env = "DASH_CONFIG")]
    pub config: Option<std::path::PathBuf>,
}

#[derive(Args)]
pub struct HealthArgs {
    #[arg(long, default_value = "http://127.0.0.1:7700")]
    pub url: String,
}

#[derive(Args)]
pub struct BackupArgs {
    pub dest: std::path::PathBuf,
    #[arg(long, env = "DASH_CONFIG")]
    pub config: Option<std::path::PathBuf>,
}

pub async fn run(cmd: ServerCmd) -> anyhow::Result<()> {
    match cmd {
        ServerCmd::Serve(_) | ServerCmd::Health(_) | ServerCmd::Backup(_) => {
            anyhow::bail!("not implemented yet")
        }
    }
}
