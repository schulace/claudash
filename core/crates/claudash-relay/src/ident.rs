//! Who this relay is: host name, the stable relay id, the origin of batches,
//! and small helpers for building messages.

use crate::spool::write_atomic;
use claudash_proto::ingest::{Body, Level, Message, Origin};
use claudash_proto::{RunName, RunRef, Source, Timestamp};
use std::path::Path;

pub const VERSION: &str = env!("CARGO_PKG_VERSION");

/// The machine's host name, cleaned to printable characters.
pub fn host() -> String {
  let h = gethostname::gethostname().to_string_lossy().into_owned();
  let h: String = h.chars().filter(|c| !c.is_control()).collect();
  if h.trim().is_empty() { "localhost".into() } else { h.trim().to_owned() }
}

/// The machine's name as shown on the dashboard: `$CLAUDASH_HOST` if set,
/// else its Tailscale name while Tailscale runs ([`claudash_proto::tailnet`]), else
/// [`host`]. Only for showing: ids made from the host (project locations,
/// the relay's run, watch templates) keep [`host`], so they don't change
/// when Tailscale starts or stops.
pub fn display_host() -> String {
  if let Ok(h) = std::env::var("CLAUDASH_HOST")
    && !h.trim().is_empty()
  {
    return h.trim().to_owned();
  }
  let cache = dirs::cache_dir().map(|d| d.join("claudash").join("tailscale-name.json"));
  claudash_proto::tailnet::name(cache.as_deref()).unwrap_or_else(host)
}

/// Random lowercase hex.
pub fn random_hex(n: usize) -> String {
  (0..n).map(|_| char::from_digit(fastrand::u32(0..16), 16).unwrap_or('0')).collect()
}

/// The stable id of this machine's relay, created on first use in
/// `<state_dir>/relay-id`.
pub fn relay_id(state_dir: &Path) -> anyhow::Result<String> {
  let p = state_dir.join("relay-id");
  if let Ok(s) = std::fs::read_to_string(&p)
    && !s.trim().is_empty()
  {
    return Ok(s.trim().to_owned());
  }
  std::fs::create_dir_all(state_dir)?;
  let id = format!("r-{}", random_hex(16));
  write_atomic(&p, id.as_bytes())?;
  Ok(id)
}

pub fn origin(relay: &str) -> Origin {
  Origin { relay: relay.to_owned(), host: display_host(), pid: Some(std::process::id()), version: Some(VERSION.to_owned()) }
}

/// The relay's own run: `claudash-relay/<host>`.
pub fn relay_run() -> RunRef {
  let name = RunName::new(host()).unwrap_or_else(|_| RunName::new("localhost").expect("valid"));
  RunRef::new(Source::new("claudash-relay").expect("valid"), name)
}

/// A message stamped now.
pub fn message(run: RunRef, owner: Option<RunRef>, level: Level, body: Body) -> Message {
  Message { seq: None, id: Some(random_hex(16)), ts: Some(Timestamp::now()), run, owner, level, body }
}

/// Cleans text into a valid source name: invalid characters become `-`.
pub fn sanitize_source(s: &str) -> String {
  let cleaned: String = s
    .chars()
    .map(|c| if c.is_ascii_alphanumeric() || matches!(c, '.' | '_' | '-') { c } else { '-' })
    .take(claudash_proto::names::MAX_SOURCE_LEN)
    .collect();
  let t = cleaned.trim_matches('-');
  if t.is_empty() { "run".into() } else { t.to_owned() }
}

/// Cleans text into a valid run name (no control characters, length cap).
pub fn sanitize_run_name(s: &str) -> String {
  let mut out: String = s.chars().filter(|c| !c.is_control()).collect();
  while out.len() > claudash_proto::names::MAX_RUN_NAME_LEN {
    out.pop();
  }
  if out.trim().is_empty() { "run".into() } else { out }
}

pub fn run_ref(source: &str, name: &str) -> RunRef {
  RunRef::new(
    Source::new(sanitize_source(source)).expect("sanitized source"),
    RunName::new(sanitize_run_name(name)).expect("sanitized run name"),
  )
}

#[cfg(test)]
mod tests {
  use super::*;

  #[test]
  fn messages_carry_an_id_that_survives_the_queue() {
    use claudash_proto::ingest::{ReportedState, StateChange};
    let run: RunRef = "claude-code/s".parse().unwrap();
    let a = message(run.clone(), None, Level::Info, Body::State(StateChange { state: ReportedState::Running, reason: None }));
    let b = message(run, None, Level::Info, Body::State(StateChange { state: ReportedState::Running, reason: None }));
    let id = a.id.clone().unwrap();
    assert_eq!(id.len(), 16);
    assert_ne!(a.id, b.id, "one per message");
    // The queue stores messages as JSON lines: a resend carries the same id.
    let back: Message = serde_json::from_str(&serde_json::to_string(&a).unwrap()).unwrap();
    assert_eq!(back.id.as_deref(), Some(id.as_str()));
  }

  #[test]
  fn relay_id_is_stable() {
    let d = tempfile::tempdir().unwrap();
    let a = relay_id(d.path()).unwrap();
    assert_eq!(a, relay_id(d.path()).unwrap());
    assert!(a.starts_with("r-") && a.len() == 18);
  }

  #[test]
  fn sanitizing() {
    assert_eq!(sanitize_source("my script.py"), "my-script.py");
    assert_eq!(sanitize_source("///"), "run");
    assert_eq!(sanitize_run_name("a\nb/c"), "ab/c");
    assert_eq!(run_ref("x y", "z").to_string(), "x-y/z");
    assert!(relay_run().to_string().starts_with("claudash-relay/"));
  }
}
