//! `claudash configure <relay|server>`: open the config file in `$VISUAL` /
//! `$EDITOR` (else notepad on Windows, vi elsewhere).

use anyhow::{Context, bail};
use clap::{Args, ValueEnum};
use claudash_relay::config::{ProcessEnv, config_path};
use std::path::{Path, PathBuf};

#[derive(Clone, Copy, ValueEnum)]
pub enum Which {
  /// relay.toml: the server URL and ingest token this machine reports with.
  Relay,
  /// claudash.toml: the dashboard server's bind address, data dir, public URL.
  Server,
}

#[derive(Args)]
pub struct ConfigureArgs {
  which: Which,
  /// The file to edit. Default for relay: $CLAUDASH_RELAY_CONFIG, then
  /// <config dir>/claudash/relay.toml. For server: $CLAUDASH_CONFIG, then
  /// ./claudash.toml if it exists, then <config dir>/claudash/claudash.toml.
  #[arg(long, value_name = "FILE")]
  config: Option<PathBuf>,
}

/// Where `serve` doesn't look on its own: it needs `--config` for this one.
fn server_default() -> PathBuf {
  dirs::config_dir().unwrap_or_else(|| PathBuf::from(".")).join("claudash").join("claudash.toml")
}

fn server_path(flag: Option<PathBuf>, env: Option<PathBuf>) -> PathBuf {
  let local = Some(PathBuf::from("claudash.toml")).filter(|p| p.exists());
  flag.or(env).or(local).unwrap_or_else(server_default)
}

/// `$VISUAL`, `$EDITOR` (may carry arguments, e.g. `code --wait`), else the platform default.
fn editor() -> Vec<String> {
  let set = ["VISUAL", "EDITOR"].iter().find_map(|v| std::env::var(v).ok().filter(|e| !e.trim().is_empty()));
  let default = if cfg!(windows) { "notepad" } else { "vi" };
  set.unwrap_or_else(|| default.to_owned()).split_whitespace().map(str::to_owned).collect()
}

fn edit(path: &Path) -> anyhow::Result<()> {
  if let Some(dir) = path.parent().filter(|d| !d.as_os_str().is_empty()) {
    std::fs::create_dir_all(dir).with_context(|| format!("creating {}", dir.display()))?;
  }
  let cmd = editor();
  eprintln!("claudash: editing {}", path.display());
  let status = std::process::Command::new(&cmd[0])
    .args(&cmd[1..])
    .arg(path)
    .status()
    .with_context(|| format!("starting the editor {:?} (set $EDITOR)", cmd[0]))?;
  if !status.success() {
    bail!("{} exited with {status}", cmd[0]);
  }
  Ok(())
}

pub fn run(a: ConfigureArgs) -> anyhow::Result<()> {
  let path = match a.which {
    Which::Relay => config_path(a.config.as_deref(), &ProcessEnv),
    Which::Server => server_path(a.config, std::env::var_os("CLAUDASH_CONFIG").filter(|v| !v.is_empty()).map(PathBuf::from)),
  };
  edit(&path)?;
  if path == server_default() {
    eprintln!("claudash: the server reads this file with `claudash serve --config {}`; restart it to apply", path.display());
  }
  Ok(())
}

#[cfg(test)]
mod tests {
  use super::*;

  #[test]
  fn server_path_order() {
    let (flag, env) = (Some(PathBuf::from("f.toml")), Some(PathBuf::from("e.toml")));
    assert_eq!(server_path(flag, env.clone()), PathBuf::from("f.toml"));
    assert_eq!(server_path(None, env), PathBuf::from("e.toml"));
    assert!(server_path(None, None).ends_with("claudash.toml"));
  }
}
