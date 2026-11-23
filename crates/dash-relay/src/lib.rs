//! dash relay. Entry point: [`run`]. See `docs/design.md` §3.3–§3.6 and §6.

use clap::{Args, Subcommand};

#[derive(Args)]
pub struct RelayArgs {
    #[command(subcommand)]
    pub cmd: RelayCmd,
}

#[derive(Subcommand)]
pub enum RelayCmd {
    /// Long-running relay for this machine.
    Daemon,
}

pub async fn run(args: RelayArgs) -> anyhow::Result<()> {
    match args.cmd {
        RelayCmd::Daemon => anyhow::bail!("not implemented yet"),
    }
}
