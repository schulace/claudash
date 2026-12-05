//! "Needs you" (§10): which runs are waiting on the user. The rule lives
//! here and nowhere else. The engine works it out for every run and keeps
//! the answer on the run (`RunDoc.needs_you`, also a column), so project
//! counts, the UI's strip, nav badge, chips and group headers, and the MCP
//! tools all count the same flag.

use claudash_proto::api::RunStatus;
use jiff::Timestamp;

/// What the rule looks at for one run.
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct Facts {
  pub status: RunStatus,
  pub status_since: Timestamp,
  /// An agent session ([`claudash_proto::api::attrs::is_agent`]).
  pub agent: bool,
  /// An agent finished a turn ([`claudash_proto::api::attrs::turn_ended`]).
  pub turn_ended: bool,
  /// Archived itself or by its project.
  pub archived: bool,
  /// Dismissed until its status changes.
  pub dismissed: bool,
  /// Known only as an owner or lease holder (the server's own run too).
  pub implicit: bool,
  /// It has an open (pending or firing) alert nobody acknowledged.
  pub alerted: bool,
}

/// Does a run in this status want a person, leaving alerts aside? `age`:
/// how long it has had the status; `max_age`: how long a failure counts
/// (`ServerSettings::needs_you_for`).
pub fn wants_you(status: RunStatus, agent: bool, turn_ended: bool, age: std::time::Duration, max_age: std::time::Duration) -> bool {
  match status {
    RunStatus::NeedsInput | RunStatus::Silent => true,
    // An agent only once a turn ended: a session just opened or resumed and
    // not yet given anything waits quietly. Idle elsewhere is just idle.
    RunStatus::Idle => agent && turn_ended,
    // Recent failures only: an old one is history, not a to-do.
    RunStatus::Error | RunStatus::Lost => age < max_age,
    // Waiting on its own job, or for a lock: nothing for you until that ends.
    RunStatus::Running | RunStatus::Done | RunStatus::Waiting | RunStatus::Queued => false,
  }
}

/// Is the run in "needs you"? Never when archived, dismissed or implicit;
/// otherwise when its status wants you or an alert on it is open.
pub fn needs_you(f: &Facts, now: Timestamp, max_age: std::time::Duration) -> bool {
  let age = now.duration_since(f.status_since).try_into().unwrap_or(std::time::Duration::ZERO);
  !f.implicit && !f.archived && !f.dismissed && (f.alerted || wants_you(f.status, f.agent, f.turn_ended, age, max_age))
}

#[cfg(test)]
mod tests {
  use super::*;
  use serde::Deserialize;

  /// One case of `tests/needs_cases.json`, which the web mock checks too.
  #[derive(Deserialize)]
  struct Case {
    name: String,
    status: RunStatus,
    age_h: f64,
    max_h: f64,
    #[serde(default)]
    agent: bool,
    #[serde(default)]
    turn_ended: bool,
    #[serde(default)]
    archived: bool,
    #[serde(default)]
    dismissed: bool,
    #[serde(default)]
    implicit: bool,
    #[serde(default)]
    alerted: bool,
    needs_you: bool,
  }

  #[test]
  fn the_shared_cases() {
    #[derive(Deserialize)]
    struct File {
      cases: Vec<Case>,
    }
    let text = std::fs::read_to_string(concat!(env!("CARGO_MANIFEST_DIR"), "/tests/needs_cases.json")).unwrap();
    let file: File = serde_json::from_str(&text).unwrap();
    let since = Timestamp::from_second(1_000_000).unwrap();
    let mut seen = std::collections::BTreeSet::new();
    for c in file.cases {
      let f = Facts {
        status: c.status,
        status_since: since,
        agent: c.agent,
        turn_ended: c.turn_ended,
        archived: c.archived,
        dismissed: c.dismissed,
        implicit: c.implicit,
        alerted: c.alerted,
      };
      let now = since + jiff::SignedDuration::from_secs_f64(c.age_h * 3600.0);
      let max_age = std::time::Duration::from_secs_f64(c.max_h * 3600.0);
      assert_eq!(needs_you(&f, now, max_age), c.needs_you, "{}", c.name);
      seen.insert(serde_json::to_string(&c.status).unwrap());
    }
    assert_eq!(seen.len(), RunStatus::ALL.len(), "a case for every status");
  }
}
