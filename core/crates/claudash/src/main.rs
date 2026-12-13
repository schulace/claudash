//! The `claudash` binary: only argument parsing and dispatch. Server commands
//! live in `claudash-server`, relay commands in `claudash-relay`, and each
//! agent adapter (`adapters/` in the repo) brings its own relay commands.

mod configure;

use anyhow::Context;
use clap::{Args, Parser, Subcommand};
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
  Relay(Relay),
  /// Open the relay or server config file in $EDITOR.
  Configure(configure::ConfigureArgs),
}

/// The agent adapters linked into this binary. pi comes first: pi started
/// from a Claude Code shell inherits its session id, and the innermost agent
/// owns the command. `http-inbox` (nudges for harnesses with no crate here,
/// e.g. OpenClaw) reads no environment, so its place doesn't matter.
static ADAPTERS: &[&dyn claudash_relay::agents::Adapter] =
  &[&claudash_pi::Pi, &claudash_claude_code::ClaudeCode, &claudash_relay::agents::http_inbox::HttpInbox];

#[derive(Args)]
struct Relay {
  #[command(flatten)]
  global: claudash_relay::GlobalOpts,
  #[command(subcommand)]
  cmd: RelayCmd,
}

/// The relay's own commands, then each adapter's.
#[derive(Subcommand)]
#[allow(clippy::large_enum_variant, reason = "built once per process by clap")]
enum RelayCmd {
  #[command(flatten)]
  Core(claudash_relay::RelayCmd),
  #[command(flatten)]
  ClaudeCode(claudash_claude_code::Cmd),
}

async fn relay(r: Relay) -> anyhow::Result<()> {
  claudash_relay::agents::register(ADAPTERS);
  match r.cmd {
    RelayCmd::Core(cmd) => claudash_relay::run(claudash_relay::RelayArgs { global: r.global, cmd }).await,
    RelayCmd::ClaudeCode(cmd) => match claudash_claude_code::execute(&r.global, cmd)? {
      0 => Ok(()),
      code => std::process::exit(code),
    },
  }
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

/// The server at normal CPU priority. Windows Task Scheduler starts tasks
/// (the boot task) below normal, so any build or training job took the CPU
/// first and requests queued for seconds. Never above normal: it shouldn't
/// slow down the jobs it watches either.
#[cfg(windows)]
fn normal_priority() {
  use windows_sys::Win32::System::Threading::{
    BELOW_NORMAL_PRIORITY_CLASS, GetCurrentProcess, GetPriorityClass, IDLE_PRIORITY_CLASS, NORMAL_PRIORITY_CLASS, SetPriorityClass,
  };
  // SAFETY: the pseudo-handle of this process is always valid.
  unsafe {
    let me = GetCurrentProcess();
    let class = GetPriorityClass(me);
    if (class == BELOW_NORMAL_PRIORITY_CLASS || class == IDLE_PRIORITY_CLASS) && SetPriorityClass(me, NORMAL_PRIORITY_CLASS) != 0 {
      eprintln!("claudash: raised the server to normal CPU priority (it was started below normal)");
    }
  }
}

#[cfg(not(windows))]
fn normal_priority() {}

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
  if matches!(cli.cmd, Cmd::Server(claudash_server::ServerCmd::Serve(_))) {
    normal_priority();
  }
  tracing_subscriber::fmt()
    .with_env_filter(EnvFilter::try_from_env("CLAUDASH_LOG").unwrap_or_else(|_| EnvFilter::new("info")))
    .with_ansi(log_file.is_none())
    .with_writer(std::io::stderr)
    .init();
  match cli.cmd {
    Cmd::Server(cmd) => claudash_server::run(cmd).await,
    Cmd::Relay(r) => relay(r).await,
    Cmd::Configure(args) => configure::run(args),
  }
}
