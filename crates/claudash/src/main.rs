//! The `claudash` binary: only argument parsing and dispatch. Server commands
//! live in `claudash-server`, relay commands in `claudash-relay`.

mod configure;

use anyhow::Context;
use clap::{Parser, Subcommand};
use std::fs::{self, File};
use std::path::Path;
use tracing_subscriber::EnvFilter;

#[derive(Parser)]
#[command(name = "claudash", version, about = "Dashboard for coding agents and the programs they spawn")]
struct Cli {
  #[command(subcommand)]
  cmd: Cmd,
}

#[derive(Subcommand)]
#[allow(clippy::large_enum_variant, reason = "built once per process by clap")]
enum Cmd {
  /// Server commands: serve, health, backup.
  #[command(flatten)]
  Server(claudash_server::ServerCmd),
  /// Relay: move lines from scripts, files and agents to the dashboard.
  Relay(claudash_relay::RelayArgs),
  /// Open the relay or server config file in $EDITOR.
  Configure(configure::ConfigureArgs),
}

/// Opens a fresh log file, keeping the previous one as `<file>.1`.
fn open_log(path: &Path) -> anyhow::Result<File> {
  if let Some(dir) = path.parent().filter(|d| !d.as_os_str().is_empty()) {
    fs::create_dir_all(dir).with_context(|| format!("creating {}", dir.display()))?;
  }
  let mut old = path.as_os_str().to_owned();
  old.push(".1");
  if path.exists() {
    fs::rename(path, &old).with_context(|| format!("keeping the previous log as {}", Path::new(&old).display()))?;
  }
  File::create(path).with_context(|| format!("creating {}", path.display()))
}

/// Makes `f` this process's stderr, so the log, `eprintln!` (the startup
/// banner) and panics all land in it. Rust's stderr looks the handle up on
/// every write, so this takes effect at once.
#[cfg(windows)]
fn stderr_to(f: File) -> anyhow::Result<()> {
  use std::os::windows::io::IntoRawHandle;
  use windows_sys::Win32::System::Console::{STD_ERROR_HANDLE, SetStdHandle};
  // The handle stays open for the life of the process.
  let h = f.into_raw_handle();
  // SAFETY: `h` is a valid, owned file handle that is never closed.
  anyhow::ensure!(unsafe { SetStdHandle(STD_ERROR_HANDLE, h) } != 0, "redirecting stderr: {}", std::io::Error::last_os_error());
  Ok(())
}

#[cfg(unix)]
fn stderr_to(f: File) -> anyhow::Result<()> {
  use std::os::fd::AsRawFd;
  // SAFETY: both descriptors are valid; fd 2 is replaced, `f` is closed after.
  anyhow::ensure!(unsafe { libc_dup2(f.as_raw_fd(), 2) } != -1, "redirecting stderr: {}", std::io::Error::last_os_error());
  Ok(())
}

#[cfg(unix)]
unsafe extern "C" {
  #[link_name = "dup2"]
  fn libc_dup2(old: i32, new: i32) -> i32;
}

#[tokio::main]
async fn main() -> anyhow::Result<()> {
  let cli = Cli::parse();
  let log_file = match &cli.cmd {
    Cmd::Server(claudash_server::ServerCmd::Serve(a)) => a.log_file.as_deref(),
    _ => None,
  };
  if let Some(path) = log_file {
    stderr_to(open_log(path)?)?;
  }
  tracing_subscriber::fmt()
    .with_env_filter(EnvFilter::try_from_env("CLAUDASH_LOG").unwrap_or_else(|_| EnvFilter::new("info")))
    .with_ansi(log_file.is_none())
    .with_writer(std::io::stderr)
    .init();
  match cli.cmd {
    Cmd::Server(cmd) => claudash_server::run(cmd).await,
    Cmd::Relay(args) => claudash_relay::run(args).await,
    Cmd::Configure(args) => configure::run(args),
  }
}
