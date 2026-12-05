//! The machine's Tailscale name ("enclave" for `enclave.tail1234.ts.net`),
//! which is what the user calls their machines, unlike OS host names such
//! as `DESKTOP-M448PS5`. Asked of the `tailscale` CLI (`status --json`)
//! at most once per process, and kept in a cache file for an hour if the
//! caller gives one (the relay does: hooks must stay fast); "no Tailscale"
//! is cached too. Shared by the relay (run hosts) and the server (its own
//! host), so the dashboard compares like with like.

use serde::{Deserialize, Serialize};
use std::io::Read;
use std::path::{Path, PathBuf};
use std::process::{Command, Stdio};
use std::sync::OnceLock;
use std::time::{Duration, Instant, SystemTime, UNIX_EPOCH};

/// How long an answer is kept.
const KEEP: Duration = Duration::from_secs(3600);
/// The CLI gets this long to answer.
const TIMEOUT: Duration = Duration::from_secs(2);

#[derive(Debug, Serialize, Deserialize)]
struct Cached {
  name: Option<String>,
  /// Unix seconds.
  checked: u64,
}

/// The name from `tailscale status --json`: the first label of the
/// machine's MagicDNS name, while Tailscale is running.
pub fn name_from_status(json: &str) -> Option<String> {
  let v: serde_json::Value = serde_json::from_str(json).ok()?;
  if v.get("BackendState").and_then(|s| s.as_str()) != Some("Running") {
    return None;
  }
  let dns = v.get("Self")?.get("DNSName")?.as_str()?;
  let label = dns.trim_end_matches('.').split('.').next()?.trim();
  (!label.is_empty() && label.chars().all(|c| c.is_ascii_alphanumeric() || c == '-')).then(|| label.to_owned())
}

/// Where the `tailscale` CLI may be: on PATH, else where the installers put it.
fn candidates() -> Vec<PathBuf> {
  let mut c = vec![PathBuf::from("tailscale")];
  if cfg!(windows) {
    c.push(PathBuf::from(r"C:\Program Files\Tailscale\tailscale.exe"));
  }
  if cfg!(target_os = "macos") {
    c.push(PathBuf::from("/Applications/Tailscale.app/Contents/MacOS/Tailscale"));
    c.push(PathBuf::from("/usr/local/bin/tailscale"));
    c.push(PathBuf::from("/opt/homebrew/bin/tailscale"));
  }
  c
}

/// `tailscale status --json` from the first CLI that answers in time.
fn ask() -> Option<String> {
  candidates().into_iter().find_map(|exe| run(&exe))
}

fn run(exe: &Path) -> Option<String> {
  let mut cmd = Command::new(exe);
  cmd.args(["status", "--json", "--peers=false"]).stdin(Stdio::null()).stdout(Stdio::piped()).stderr(Stdio::null());
  #[cfg(windows)]
  {
    use std::os::windows::process::CommandExt;
    const CREATE_NO_WINDOW: u32 = 0x0800_0000;
    cmd.creation_flags(CREATE_NO_WINDOW);
  }
  let mut child = cmd.spawn().ok()?;
  let mut out = child.stdout.take()?;
  let reader = std::thread::spawn(move || {
    let mut s = String::new();
    let _ = out.read_to_string(&mut s);
    s
  });
  let start = Instant::now();
  loop {
    match child.try_wait() {
      Ok(Some(_)) => break,
      Ok(None) if start.elapsed() < TIMEOUT => std::thread::sleep(Duration::from_millis(20)),
      _ => {
        let _ = child.kill();
        let _ = child.wait();
        return None;
      }
    }
  }
  reader.join().ok()
}

fn now_s() -> u64 {
  SystemTime::now().duration_since(UNIX_EPOCH).unwrap_or_default().as_secs()
}

/// The cached answer at `path` if it is fresh, else asks `fetch` and keeps
/// its answer there.
fn cached_or(path: Option<&Path>, now: u64, fetch: impl FnOnce() -> Option<String>) -> Option<String> {
  if let Some(c) = path.and_then(|p| std::fs::read(p).ok()).and_then(|b| serde_json::from_slice::<Cached>(&b).ok())
    && now.saturating_sub(c.checked) < KEEP.as_secs()
  {
    return c.name;
  }
  let name = fetch().as_deref().and_then(name_from_status);
  if let Some(p) = path {
    let _ = std::fs::create_dir_all(p.parent().unwrap_or(Path::new(".")));
    if let Ok(b) = serde_json::to_vec(&Cached { name: name.clone(), checked: now }) {
      let tmp = p.with_extension(format!("tmp{}", std::process::id()));
      if std::fs::write(&tmp, b).is_ok() {
        let _ = std::fs::rename(&tmp, p);
      }
    }
  }
  name
}

/// This machine's Tailscale name, if Tailscale runs here. Looked up once
/// per process; `cache`: a file to keep the answer in for an hour (the
/// first call's is used).
pub fn name(cache: Option<&Path>) -> Option<String> {
  static NAME: OnceLock<Option<String>> = OnceLock::new();
  NAME.get_or_init(|| cached_or(cache, now_s(), ask)).clone()
}

#[cfg(test)]
mod tests {
  use super::*;

  #[test]
  fn the_first_label_of_the_magicdns_name_while_running() {
    let up = r#"{"BackendState":"Running","Self":{"HostName":"DESKTOP-M448PS5","DNSName":"enclave.mahi-morpho.ts.net."}}"#;
    assert_eq!(name_from_status(up).as_deref(), Some("enclave"));
    let down = r#"{"BackendState":"Stopped","Self":{"DNSName":"enclave.mahi-morpho.ts.net."}}"#;
    assert_eq!(name_from_status(down), None);
    assert_eq!(name_from_status(r#"{"BackendState":"Running","Self":{"DNSName":""}}"#), None);
    assert_eq!(name_from_status("not json"), None);
  }

  #[test]
  fn answers_are_cached_for_an_hour() {
    let p = std::env::temp_dir().join(format!("claudash-tailnet-test-{}", std::process::id())).join("ts.json");
    let _ = std::fs::remove_file(&p);
    let status = r#"{"BackendState":"Running","Self":{"DNSName":"clamshell.example.ts.net."}}"#;
    assert_eq!(cached_or(Some(&p), 1000, || Some(status.into())).as_deref(), Some("clamshell"));
    assert_eq!(cached_or(Some(&p), 1000 + 60, || panic!("cached")).as_deref(), Some("clamshell"));
    // No Tailscale is remembered too, then asked again after an hour.
    assert_eq!(cached_or(Some(&p), 10_000, || None), None);
    assert_eq!(cached_or(Some(&p), 10_100, || panic!("cached")), None);
    assert_eq!(cached_or(Some(&p), 20_000, || Some(status.into())).as_deref(), Some("clamshell"));
    let _ = std::fs::remove_dir_all(p.parent().unwrap());
  }
}
