//! Subagent runs (`claude-code/<session>/<agent>`). Claude Code sends
//! SubagentStart/Stop only for agents the session spawns, so the rest is
//! read from its (undocumented) meta files next to the transcript.

use super::events::HookEvent;
use super::hook::SessionState;
use super::{SOURCE, s};
use claudash_proto::api::attrs as keys;
use claudash_proto::ingest::{Body, Level, Message, ReportedState, RunMeta};
use claudash_proto::{Attrs, RunRef};
use claudash_relay::agents::{AGENT_EXPECT, state, truncate};
use claudash_relay::ident;
use serde::Deserialize;
use serde_json::Value;
use std::fs;
use std::io::{BufRead, BufReader, Read};
use std::path::{Path, PathBuf};

/// The fields used from Claude Code's `<session>/subagents/agent-<id>.meta.json`
/// (undocumented). Serde reads only these.
#[derive(Debug, Clone, Default, Deserialize)]
pub struct AgentMeta {
  #[serde(rename = "agentType", default)]
  pub agent_type: Option<String>,
  #[serde(default)]
  pub description: Option<String>,
  #[serde(rename = "parentAgentId", default)]
  pub parent: Option<String>,
  #[serde(default)]
  pub finished: bool,
  /// The model it runs on, if the meta file says.
  #[serde(default)]
  pub model: Option<String>,
  /// Its goal: the first line of the task it was given (the first record of
  /// `agent-<id>.jsonl`), filled in by [`read_agent_meta`].
  #[serde(skip)]
  pub goal: Option<String>,
}

/// Agent ids are letters and digits (`a5e6a3c7…`); anything else isn't used
/// in a path or a run name.
pub(super) fn is_agent_id(a: &str) -> bool {
  !a.is_empty() && a.len() <= 64 && a.chars().all(|c| c.is_ascii_alphanumeric())
}

/// `<dir>/<session>.jsonl` → `<dir>/<session>/subagents/agent-<id>.meta.json`.
pub fn agent_meta_path(transcript: &Path, agent: &str) -> Option<PathBuf> {
  if !is_agent_id(agent) {
    return None;
  }
  let stem = transcript.file_stem()?;
  Some(transcript.with_file_name(stem).join("subagents").join(format!("agent-{agent}.meta.json")))
}

/// Longest goal taken from a subagent's task.
const AGENT_GOAL_LEN: usize = 200;
/// Most of a subagent transcript read to find its task (the first line).
const AGENT_TASK_MAX: u64 = 256 << 10;

/// The first non-empty line of the task a subagent was given: the text of
/// its transcript's first record (a user message), shortened.
pub fn read_agent_goal(agent_transcript: &Path) -> Option<String> {
  let mut first = String::new();
  BufReader::new(fs::File::open(agent_transcript).ok()?.take(AGENT_TASK_MAX)).read_line(&mut first).ok()?;
  let record: Value = serde_json::from_str(&first).ok()?;
  let task = record.get("message")?.get("content")?;
  let text = match task {
    Value::String(s) => s.as_str(),
    Value::Array(parts) => parts.iter().find_map(|p| p.get("text").and_then(Value::as_str))?,
    _ => return None,
  };
  let lines: Vec<&str> = text.lines().map(str::trim).filter(|l| !l.is_empty()).collect();
  // A `Goal:` line says it outright; else the task's first line.
  let goal = lines
    .iter()
    .find_map(|l| l.strip_prefix("Goal:").or_else(|| l.strip_prefix("**Goal:**")).map(str::trim))
    .filter(|g| !g.is_empty())
    .or_else(|| lines.first().copied())?;
  Some(truncate(goal, AGENT_GOAL_LEN))
}

pub fn read_agent_meta(transcript: &Path, agent: &str) -> Option<AgentMeta> {
  let meta_path = agent_meta_path(transcript, agent)?;
  let mut meta: AgentMeta = serde_json::from_slice(&fs::read(&meta_path).ok()?).ok()?;
  meta.goal = read_agent_goal(&meta_path.with_file_name(format!("agent-{agent}.jsonl")));
  Some(meta)
}

/// The run that owns subagent `agent`: the agent that spawned it, else the session.
pub(super) fn agent_owner_of(st: &SessionState, session_id: &str, agent: &str) -> RunRef {
  match st.agent_parents.get(agent) {
    Some(parent) => ident::run_ref(SOURCE, &format!("{session_id}/{parent}")),
    None => ident::run_ref(SOURCE, session_id),
  }
}

/// Longest subagent title taken from its description.
const AGENT_TITLE_LEN: usize = 80;

/// Subagent bookkeeping around [`map_hook`]: run it first (it records
/// parents, so [`map_hook`] files the agent under the right run), send its
/// messages after. A new agent gets its description as title and its parent
/// as owner. At SubagentStop, Stop and SessionEnd, agents still open whose
/// meta file says `finished` are marked done.
pub fn agent_updates(event: &str, p: &Value, st: &mut SessionState, read: &mut dyn FnMut(&str) -> Option<AgentMeta>) -> Vec<Message> {
  let Some(session_id) = s(p, "session_id") else { return vec![] };
  let run_of = |a: &str| ident::run_ref(SOURCE, &format!("{session_id}/{a}"));
  let ev = HookEvent::parse(event);
  let stopping = ev == Some(HookEvent::SubagentStop);
  let mut out = Vec::new();
  if let Some(a) = s(p, "agent_id").filter(|a| is_agent_id(a)) {
    if !stopping {
      st.open_agents.insert(a.to_owned());
    }
    // Until its meta and goal were read (they're written just after it starts).
    let had_goal = st.described_agents.get(a).copied();
    if !stopping
      && had_goal != Some(true)
      && let Some(m) = read(a)
      && (had_goal.is_none() || m.goal.is_some())
    {
      st.described_agents.insert(a.to_owned(), m.goal.is_some());
      if let Some(parent) = m.parent.filter(|x| is_agent_id(x) && x != a) {
        st.agent_parents.insert(a.to_owned(), parent);
      }
      let mut attrs = Attrs::new();
      attrs.insert(keys::AGENT.into(), m.model.clone().filter(|x| !x.is_empty()).map_or(Value::Bool(true), Value::from));
      if let Some(t) = &m.agent_type {
        attrs.insert("agent_type".into(), t.clone().into());
      }
      if let Some(g) = &m.goal {
        attrs.insert(keys::GOAL.into(), g.clone().into());
      }
      let title = m.description.as_deref().map(|d| truncate(d, AGENT_TITLE_LEN)).filter(|t| !t.is_empty());
      let meta = RunMeta { title, attrs, expect: Some(AGENT_EXPECT.into()), silent_after: None };
      out.push(ident::message(run_of(a), Some(agent_owner_of(st, session_id, a)), Level::Info, Body::Run(meta)));
    }
    if stopping {
      st.open_agents.remove(a);
    }
  }
  if matches!(ev, Some(HookEvent::SubagentStop | HookEvent::Stop | HookEvent::SessionEnd)) {
    let open: Vec<String> = st.open_agents.iter().cloned().collect();
    for a in open {
      if read(&a).is_some_and(|m| m.finished) {
        st.open_agents.remove(&a);
        let done = state(ReportedState::Done, Some("finished".into()));
        out.push(ident::message(run_of(&a), Some(agent_owner_of(st, session_id, &a)), Level::Info, done));
      }
    }
  }
  out
}

#[cfg(test)]
mod tests {
  use super::*;
  use crate::hook::map_hook;
  use serde_json::json;

  #[test]
  fn a_subagent_is_described_once_its_files_appear() {
    // Claude Code writes the meta file and transcript just after
    // SubagentStart: the first look finds neither.
    let d = tempfile::tempdir().unwrap();
    let transcript = d.path().join("sess.jsonl");
    let subagents = d.path().join("sess").join("subagents");
    fs::create_dir_all(&subagents).unwrap();
    let mut st = SessionState::default();
    let mut read = |a: &str| read_agent_meta(&transcript, a);
    let p = |event: &str| json!({"session_id": "s", "agent_id": "a9", "hook_event_name": event, "tool_name": "Bash", "tool_input": {}});
    let described = |msgs: &[Message]| {
      msgs.iter().find_map(|m| match &m.body {
        Body::Run(r) => Some((r.title.clone(), r.attrs.get(keys::GOAL).cloned())),
        _ => None,
      })
    };
    assert_eq!(described(&agent_updates("SubagentStart", &p("SubagentStart"), &mut st, &mut read)), None);
    // The meta file appears: titled now, no goal yet.
    let meta = json!({"agentType": "general-purpose", "description": "Make state machines explicit"});
    fs::write(subagents.join("agent-a9.meta.json"), meta.to_string()).unwrap();
    let first = described(&agent_updates("PreToolUse", &p("PreToolUse"), &mut st, &mut read));
    assert_eq!(first, Some((Some("Make state machines explicit".into()), None)));
    // Nothing new: nothing sent.
    assert_eq!(described(&agent_updates("PreToolUse", &p("PreToolUse"), &mut st, &mut read)), None);
    // The transcript appears; a `Goal:` line wins over the first line.
    let prompt = "You are working on claudash, a dashboard.\n\nGoal: Rewrite the implicit state machines as explicit ones.\nMore.";
    let task = json!({"type": "user", "message": {"role": "user", "content": prompt}});
    fs::write(subagents.join("agent-a9.jsonl"), format!("{task}\n")).unwrap();
    let goal = described(&agent_updates("PostToolUse", &p("PostToolUse"), &mut st, &mut read)).and_then(|(_, g)| g);
    assert_eq!(goal, Some(json!("Rewrite the implicit state machines as explicit ones.")));
    // Described for good: later events don't send it again.
    assert_eq!(described(&agent_updates("PreToolUse", &p("PreToolUse"), &mut st, &mut read)), None);
  }

  #[test]
  fn nested_subagents_get_their_parent_and_end_without_a_stop_hook() {
    // A research agent (a8) spawns a fetch agent (a5). Claude Code sends
    // SubagentStart/Stop for a8 only; a5 is seen through its tool hooks.
    let d = tempfile::tempdir().unwrap();
    let transcript = d.path().join("sess.jsonl");
    let subagents = d.path().join("sess").join("subagents");
    fs::create_dir_all(&subagents).unwrap();
    let meta = |id: &str, v: Value| fs::write(subagents.join(format!("agent-{id}.meta.json")), v.to_string()).unwrap();
    meta("a8", json!({"agentType": "general-purpose", "description": "Research links", "finished": false, "model": "x"}));
    meta("a5", json!({"agentType": "web-fetch", "description": "Fetch docs", "parentAgentId": "a8", "finished": false}));
    let prompt = "\n  Fetch the Remote Control docs and summarise them.\nMore detail here.";
    let task = json!({"type": "user", "message": {"role": "user", "content": prompt}});
    let attachment = json!({"type": "attachment"});
    fs::write(subagents.join("agent-a5.jsonl"), format!("{task}\n{attachment}\n")).unwrap();
    let mut st = SessionState::default();
    let mut read = |a: &str| read_agent_meta(&transcript, a);
    let hook = |event: &str, agent: &str, st: &mut SessionState, read: &mut dyn FnMut(&str) -> Option<AgentMeta>| {
      let p = json!({"session_id": "s", "agent_id": agent, "hook_event_name": event, "tool_name": "WebFetch", "tool_input": {}});
      let mut msgs = agent_updates(event, &p, st, read);
      let out = map_hook(event, &p, st, None, &mut |_| None);
      msgs.splice(0..0, out.messages);
      msgs
    };
    // The last one sent wins: SubagentStart's `true`, then its model.
    let agent = |msgs: &[Message]| {
      msgs.iter().rev().find_map(|m| match &m.body {
        Body::Run(r) => r.attrs.get(keys::AGENT).cloned(),
        _ => None,
      })
    };
    assert_eq!(agent(&hook("SubagentStart", "a8", &mut st, &mut read)), Some(json!("x")), "its model");
    let msgs = hook("PreToolUse", "a5", &mut st, &mut read);
    assert_eq!(agent(&msgs), Some(json!(true)), "no model in its meta file");
    // filed under the agent that spawned it, titled by its description
    assert!(msgs.iter().all(|m| m.owner.as_ref().map(ToString::to_string).as_deref() == Some("claude-code/s/a8")), "{msgs:?}");
    let titled = msgs.iter().find_map(|m| match &m.body {
      Body::Run(r) => r.title.clone(),
      _ => None,
    });
    assert_eq!(titled.as_deref(), Some("Fetch docs"));
    let goal = msgs.iter().find_map(|m| match &m.body {
      Body::Run(r) => r.attrs.get(keys::GOAL).cloned(),
      _ => None,
    });
    assert_eq!(goal, Some(json!("Fetch the Remote Control docs and summarise them.")), "its task's first line");
    // both finish; only a8 gets SubagentStop: a5 is ended by the sweep
    meta("a5", json!({"agentType": "web-fetch", "parentAgentId": "a8", "finished": true}));
    meta("a8", json!({"finished": true}));
    let msgs = hook("SubagentStop", "a8", &mut st, &mut read);
    let done: Vec<String> =
      msgs.iter().filter(|m| matches!(&m.body, Body::State(s) if s.state == ReportedState::Done)).map(|m| m.run.to_string()).collect();
    assert_eq!(done, vec!["claude-code/s/a8", "claude-code/s/a5"]);
    assert!(st.open_agents.is_empty());
    // ids that aren't letters and digits never reach a path
    assert_eq!(agent_meta_path(&transcript, "../x"), None);
  }
}
