//! Claude Code's hook events, and the hook → reported state table.

use super::s;
use claudash_proto::ingest::{Level, ReportedState};
use serde_json::Value;

/// Longest tool input summary or error kept.
pub const SUMMARY_LEN: usize = 200;

/// The hook events `install-hooks` registers.
pub const EVENTS: &[&str] = &[
  "SessionStart",
  "UserPromptSubmit",
  "PreToolUse",
  "PostToolUse",
  "PostToolUseFailure",
  "PermissionRequest",
  "Notification",
  "Stop",
  "StopFailure",
  "SubagentStart",
  "SubagentStop",
  "TaskCreated",
  "TaskCompleted",
  "Elicitation",
  "ElicitationResult",
  "SessionEnd",
];

/// A Claude Code hook event (the ones in [`EVENTS`]).
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum HookEvent {
  SessionStart,
  UserPromptSubmit,
  PreToolUse,
  PostToolUse,
  PostToolUseFailure,
  PermissionRequest,
  Notification,
  Stop,
  StopFailure,
  SubagentStart,
  SubagentStop,
  TaskCreated,
  TaskCompleted,
  Elicitation,
  ElicitationResult,
  SessionEnd,
}

impl HookEvent {
  pub const ALL: [HookEvent; 16] = [
    HookEvent::SessionStart,
    HookEvent::UserPromptSubmit,
    HookEvent::PreToolUse,
    HookEvent::PostToolUse,
    HookEvent::PostToolUseFailure,
    HookEvent::PermissionRequest,
    HookEvent::Notification,
    HookEvent::Stop,
    HookEvent::StopFailure,
    HookEvent::SubagentStart,
    HookEvent::SubagentStop,
    HookEvent::TaskCreated,
    HookEvent::TaskCompleted,
    HookEvent::Elicitation,
    HookEvent::ElicitationResult,
    HookEvent::SessionEnd,
  ];

  pub fn name(self) -> &'static str {
    match self {
      HookEvent::SessionStart => "SessionStart",
      HookEvent::UserPromptSubmit => "UserPromptSubmit",
      HookEvent::PreToolUse => "PreToolUse",
      HookEvent::PostToolUse => "PostToolUse",
      HookEvent::PostToolUseFailure => "PostToolUseFailure",
      HookEvent::PermissionRequest => "PermissionRequest",
      HookEvent::Notification => "Notification",
      HookEvent::Stop => "Stop",
      HookEvent::StopFailure => "StopFailure",
      HookEvent::SubagentStart => "SubagentStart",
      HookEvent::SubagentStop => "SubagentStop",
      HookEvent::TaskCreated => "TaskCreated",
      HookEvent::TaskCompleted => "TaskCompleted",
      HookEvent::Elicitation => "Elicitation",
      HookEvent::ElicitationResult => "ElicitationResult",
      HookEvent::SessionEnd => "SessionEnd",
    }
  }

  /// `None` for an event this relay doesn't know (it's ignored).
  pub fn parse(name: &str) -> Option<HookEvent> {
    HookEvent::ALL.into_iter().find(|e| e.name() == name)
  }
}

/// The state reason at SessionStart, by `source`; `None` for `compact`
/// (mid-session: the state stays as it was).
fn session_start_reason(source: &str) -> Option<&'static str> {
  match source {
    "compact" => None,
    "resume" => Some("resumed: waiting for you"),
    "startup" | "clear" => Some("waiting for your first prompt"),
    _ => Some("session started"),
  }
}

/// A short, human-readable summary of a tool's input.
pub fn input_summary(tool: &str, input: &Value) -> String {
  let keys: &[&str] = match tool {
    "Bash" | "PowerShell" | "Monitor" => &["command"],
    "Read" | "Write" | "Edit" | "MultiEdit" | "NotebookEdit" => &["file_path", "notebook_path"],
    "Grep" | "Glob" => &["pattern"],
    "WebFetch" => &["url"],
    "WebSearch" => &["query"],
    "Agent" | "Task" => &["description", "subagent_type"],
    "TaskCreate" => &["subject"],
    "TaskUpdate" => &["taskId", "status"],
    _ => &[],
  };
  let mut parts: Vec<String> = keys.iter().filter_map(|k| s(input, k)).map(str::to_owned).collect();
  if parts.is_empty()
    && let Some(obj) = input.as_object()
  {
    parts.extend(obj.values().filter_map(Value::as_str).take(1).map(str::to_owned));
  }
  claudash_relay::agents::truncate(&parts.join(" "), SUMMARY_LEN)
}

/// A Notification's `notification_type`. Older versions have none: guessed
/// from the text.
pub(super) fn notification_kind(p: &Value) -> String {
  s(p, "notification_type").map(str::to_owned).unwrap_or_else(|| {
    let m = s(p, "message").unwrap_or("").to_ascii_lowercase();
    if m.contains("permission") {
      "permission_prompt".into()
    } else if m.contains("waiting for your input") {
      "idle_prompt".into()
    } else {
      "other".into()
    }
  })
}

/// Which run a hook's reported state is about.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum StateTo {
  /// The (sub)agent the hook ran in: the subagent if there is one, else the session.
  Here,
  /// The session itself.
  Session,
  /// The subagent only (nothing is reported without one).
  Agent,
}

/// The state a hook reports, and for which run.
#[derive(Debug, Clone, PartialEq)]
pub struct StateReport {
  pub to: StateTo,
  pub level: Level,
  pub state: ReportedState,
  pub reason: Option<String>,
}

/// The hook → reported state table. Every hook event is listed; `None`
/// leaves the run's state as it was. The state is always the last message
/// a hook sends, after its metadata, events and records.
pub fn state_report(ev: HookEvent, p: &Value) -> Option<StateReport> {
  use ReportedState as R;
  let report = |to, level, state, reason| Some(StateReport { to, level, state, reason });
  match ev {
    // Waiting for you, not working: a fresh session hasn't been given
    // anything; a resumed one picks up where it was; `compact` is mid-session.
    HookEvent::SessionStart => session_start_reason(s(p, "source").unwrap_or("startup"))
      .and_then(|reason| report(StateTo::Session, Level::Info, R::Idle, Some(reason.to_owned()))),
    HookEvent::UserPromptSubmit
    | HookEvent::ElicitationResult
    | HookEvent::PreToolUse
    | HookEvent::PostToolUse
    | HookEvent::PostToolUseFailure => report(StateTo::Here, Level::Info, R::Running, None),
    HookEvent::PermissionRequest => {
      let tool = s(p, "tool_name").unwrap_or("?");
      let summary = p.get("tool_input").map(|i| input_summary(tool, i)).unwrap_or_default();
      report(StateTo::Here, Level::Warn, R::NeedsInput, Some(format!("Permission: {tool}({summary})")))
    }
    HookEvent::Elicitation => {
      let reason = s(p, "message").map(str::to_owned).unwrap_or_else(|| "an MCP server asks for input".into());
      report(StateTo::Here, Level::Warn, R::NeedsInput, Some(reason))
    }
    HookEvent::Notification => {
      let reason = s(p, "message").map(str::to_owned);
      match notification_kind(p).as_str() {
        // Permission prompts and elicitations aren't states here:
        // PermissionRequest and Elicitation report them to the run that
        // asked, and the tool hooks clear them. This one names no run and
        // can land after the answer, leaving the session stuck on it.
        "agent_needs_input" => report(StateTo::Session, Level::Warn, R::NeedsInput, reason),
        "idle_prompt" => report(StateTo::Session, Level::Info, R::Idle, reason),
        _ => None,
      }
    }
    HookEvent::Stop => report(StateTo::Session, Level::Info, R::Idle, None),
    HookEvent::StopFailure => {
      let reason = s(p, "error").or_else(|| s(p, "reason")).or_else(|| s(p, "message")).unwrap_or("the turn ended with an error");
      report(StateTo::Session, Level::Error, R::Error, Some(reason.to_owned()))
    }
    HookEvent::SubagentStart => report(StateTo::Agent, Level::Info, R::Running, None),
    HookEvent::SubagentStop => report(StateTo::Agent, Level::Info, R::Done, None),
    HookEvent::SessionEnd => report(StateTo::Session, Level::Info, R::Done, s(p, "reason").map(str::to_owned)),
    HookEvent::TaskCreated | HookEvent::TaskCompleted => None,
  }
}

#[cfg(test)]
mod tests {
  use super::*;
  use serde_json::json;

  #[test]
  fn hook_events_are_the_registered_ones() {
    let names: Vec<&str> = HookEvent::ALL.iter().map(|e| e.name()).collect();
    assert_eq!(names, EVENTS);
    assert!(HookEvent::ALL.iter().all(|e| HookEvent::parse(e.name()) == Some(*e)));
    assert_eq!(HookEvent::parse("SomethingNew"), None);
  }

  #[test]
  fn hook_state_table() {
    use ReportedState as R;
    use StateTo::*;
    let row = |ev: HookEvent, p: Value| state_report(ev, &p).map(|r| (r.to, r.state, r.level, r.reason));
    let none = json!({});
    assert_eq!(row(HookEvent::SessionStart, json!({"source": "startup"})).map(|r| r.1), Some(R::Idle));
    assert_eq!(row(HookEvent::SessionStart, json!({"source": "compact"})), None, "mid-session: as it was");
    for ev in [
      HookEvent::UserPromptSubmit,
      HookEvent::ElicitationResult,
      HookEvent::PreToolUse,
      HookEvent::PostToolUse,
      HookEvent::PostToolUseFailure,
    ] {
      assert_eq!(row(ev, none.clone()), Some((Here, R::Running, Level::Info, None)), "{ev:?}");
    }
    let perm = row(HookEvent::PermissionRequest, json!({"tool_name": "Bash", "tool_input": {"command": "ls"}}));
    assert_eq!(perm, Some((Here, R::NeedsInput, Level::Warn, Some("Permission: Bash(ls)".into()))));
    assert_eq!(row(HookEvent::Elicitation, none.clone()).map(|r| (r.0, r.1)), Some((Here, R::NeedsInput)));
    let note = |kind: &str| row(HookEvent::Notification, json!({"notification_type": kind, "message": "m"}));
    assert_eq!(note("agent_needs_input"), Some((Session, R::NeedsInput, Level::Warn, Some("m".into()))));
    assert_eq!(note("permission_prompt"), None, "PermissionRequest reports it, to the run that asked");
    assert_eq!(note("elicitation_dialog"), None, "Elicitation reports it");
    assert_eq!(note("idle_prompt"), Some((Session, R::Idle, Level::Info, Some("m".into()))));
    assert_eq!(note("auth_success"), None, "other notifications are events");
    let guessed = row(HookEvent::Notification, json!({"message": "Claude is waiting for your input"}));
    assert_eq!(guessed.map(|r| r.1), Some(R::Idle));
    assert_eq!(row(HookEvent::Stop, none.clone()), Some((Session, R::Idle, Level::Info, None)));
    assert_eq!(row(HookEvent::StopFailure, none.clone()).map(|r| (r.0, r.1, r.2)), Some((Session, R::Error, Level::Error)));
    assert_eq!(row(HookEvent::SubagentStart, none.clone()).map(|r| (r.0, r.1)), Some((Agent, R::Running)));
    assert_eq!(row(HookEvent::SubagentStop, none.clone()).map(|r| (r.0, r.1)), Some((Agent, R::Done)));
    assert_eq!(row(HookEvent::SessionEnd, json!({"reason": "exit"})), Some((Session, R::Done, Level::Info, Some("exit".into()))));
    assert_eq!(row(HookEvent::TaskCreated, none.clone()), None);
    assert_eq!(row(HookEvent::TaskCompleted, none), None);
  }
}
