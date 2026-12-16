//! What each Claude Code hook sends ([`map_hook`]), the per-session state
//! it keeps between hooks ([`SessionState`]), and the text the hooks show
//! the agent (asking for a title and goal).

use super::events::{HookEvent, SUMMARY_LEN, StateTo, input_summary, notification_kind, state_report};
use super::subagents::agent_owner_of;
use super::{SOURCE, env_export, s};
use claudash_proto::api::{attrs as keys, events};
use claudash_proto::ingest::{Body, Event, Level, Message, Record, RunMeta, Scalar, StreamKind};
use claudash_proto::{Attrs, FieldName, RunRef};
use claudash_relay::agents::{AGENT_EXPECT, GoalTrack, now_ms, owner_for, state, title_from_prompt, truncate};
use claudash_relay::ident;
use claudash_relay::project::{self, Project};
use serde::{Deserialize, Serialize};
use serde_json::Value;
use std::collections::{BTreeMap, BTreeSet};

#[derive(Debug, Clone, Default, PartialEq, Serialize, Deserialize)]
pub struct Task {
  pub subject: String,
  pub status: String,
  #[serde(default, skip_serializing_if = "Option::is_none")]
  pub active_form: Option<String>,
}

/// A command a session started in the background (Bash/PowerShell with
/// `run_in_background`), as `PreToolUse` saw it.
#[derive(Debug, Clone, Default, PartialEq, Serialize, Deserialize)]
pub struct BackgroundLaunch {
  pub at_ms: u64,
  pub command: String,
}

/// How long after a background launch a `relay run` it started may appear.
pub const BACKGROUND_WINDOW_MS: u64 = 60_000;
/// Background launches remembered per session.
const MAX_BACKGROUND: usize = 8;
/// Longest command kept for matching.
const BACKGROUND_COMMAND_LEN: usize = 400;

/// What the hooks of one session remember between calls.
#[derive(Debug, Clone, Default, PartialEq, Serialize, Deserialize)]
pub struct SessionState {
  #[serde(default)]
  pub tool_calls: u64,
  /// The latest `TodoWrite` list.
  #[serde(default)]
  pub todos: Vec<Task>,
  /// Tasks from `TaskCreate` / `TaskUpdate` / `TaskCreated` / `TaskCompleted`, by id.
  #[serde(default)]
  pub tasks: BTreeMap<String, Task>,
  /// PreToolUse times (unix ms) by tool_use_id, for durations when
  /// PostToolUse has no `duration_ms`.
  #[serde(default)]
  pub started: BTreeMap<String, u64>,
  /// The last `cwd` sent, per run (project attrs follow it).
  #[serde(default)]
  pub last_cwd: BTreeMap<String, String>,
  /// The session-link attrs last sent (`session_url`, …).
  #[serde(default)]
  pub links: Attrs,
  /// The session has a title (from its first prompt, or from
  /// `relay describe`), so later prompts don't replace it.
  #[serde(default)]
  pub titled: bool,
  /// The goal from `relay describe --goal`, and how old it is.
  #[serde(flatten)]
  pub goal: GoalTrack,
  /// `relay describe --agent` named the agent: a SessionStart without a
  /// `model` doesn't reset it to `true`.
  #[serde(default)]
  pub agent_named: bool,
  /// Commands the session started in the background lately (newest last),
  /// for `relay run` to tell whether the agent awaits it.
  #[serde(default)]
  pub background: Vec<BackgroundLaunch>,
  /// Bash/PowerShell calls running in the foreground now, by tool_use_id:
  /// the agent waits on them and sees how a job they ran ended, so a
  /// failure there needs no nudge (`relay run` asks, see `watching`).
  #[serde(default)]
  pub foreground: BTreeMap<String, BackgroundLaunch>,
  /// The Claude app's file for this chat (found once) and the mtime its
  /// title was last read at, and that title.
  #[serde(default)]
  pub app_file: Option<String>,
  #[serde(default)]
  pub app_mtime: Option<u64>,
  #[serde(default)]
  pub app_title: Option<String>,
  /// Subagent → the agent that spawned it (from its meta file).
  #[serde(default)]
  pub agent_parents: BTreeMap<String, String>,
  /// Subagents seen and not known to be finished. Claude Code doesn't send
  /// SubagentStop for every agent (not for one spawned by another agent),
  /// so these are checked against their meta files ([`super::subagents::agent_updates`]).
  #[serde(default)]
  pub open_agents: BTreeSet<String>,
  /// Subagents described on the dashboard (title from their meta file):
  /// `true` once their goal was found too. Claude Code writes the meta
  /// file and transcript just after the agent starts, so until both were
  /// read, each of its events tries again.
  #[serde(default)]
  pub described_agents: BTreeMap<String, bool>,
  /// The messages of a session nobody has used yet, kept until its first
  /// prompt; `None` once they were sent ([`SessionState::hold_back`]).
  #[serde(default)]
  pub unsent: Option<Vec<Message>>,
}

impl SessionState {
  /// What to send of `msgs`. A session without a prompt has nothing to show
  /// (Remote Control and the desktop app start them by themselves), so its
  /// messages wait here, and go out ahead of its first activity's. One that
  /// ends unused never reaches the dashboard. `unseen`: there was no state
  /// for this session before this hook.
  pub fn hold_back(&mut self, ev: Option<HookEvent>, p: &Value, unseen: bool, msgs: Vec<Message>) -> Vec<Message> {
    if unseen && ev == Some(HookEvent::SessionEnd) {
      return Vec::new();
    }
    if unseen && ev == Some(HookEvent::SessionStart) && matches!(s(p, "source").unwrap_or("startup"), "startup" | "clear") {
      self.unsent = Some(Vec::new());
    }
    let Some(mut held) = self.unsent.take() else { return msgs };
    held.extend(msgs);
    if matches!(ev, None | Some(HookEvent::SessionStart | HookEvent::SessionEnd | HookEvent::Notification)) {
      self.unsent = Some(held);
      return Vec::new();
    }
    held
  }

  /// Remember a background launch; old ones (outside the window) go.
  pub fn note_background(&mut self, command: String, now: u64) {
    self.background.retain(|b| now.saturating_sub(b.at_ms) < BACKGROUND_WINDOW_MS);
    self.background.push(BackgroundLaunch { at_ms: now, command });
    let extra = self.background.len().saturating_sub(MAX_BACKGROUND);
    self.background.drain(..extra);
  }
}

/// Foreground calls remembered per session (the rest are dropped oldest first).
const MAX_FOREGROUND: usize = 32;

/// The command of a Bash/PowerShell call made without `run_in_background`.
fn foreground_command(p: &Value) -> Option<String> {
  let tool = s(p, "tool_name")?;
  let input = p.get("tool_input")?;
  let background = input.get("run_in_background").and_then(Value::as_bool) == Some(true);
  (matches!(tool, "Bash" | "PowerShell") && !background).then(|| s(input, "command").map(|c| truncate(c, BACKGROUND_COMMAND_LEN))).flatten()
}

/// The command of a Bash/PowerShell call made with `run_in_background`.
fn background_command(p: &Value) -> Option<String> {
  let tool = s(p, "tool_name")?;
  let input = p.get("tool_input")?;
  let background = input.get("run_in_background").and_then(Value::as_bool) == Some(true);
  (matches!(tool, "Bash" | "PowerShell") && background).then(|| s(input, "command").map(|c| truncate(c, BACKGROUND_COMMAND_LEN))).flatten()
}

/// What SessionStart adds to the agent's context: how to give the session a
/// title and goal on the dashboard. `exe` is this binary's path.
pub fn describe_prompt(exe: &str) -> String {
  format!(
    "This Claude Code session reports to the claudash dashboard. As soon as you understand the user's task, \
         give the session a title and goal by running:\n\
         \"{exe}\" relay describe --title \"<3-6 word title>\" --goal \"<one sentence: what this session is working towards>\"\n\
         Run it again whenever the task changes. It takes no time and needs no follow-up. \
         If you know your model and effort level, add --agent \"<model>\" --effort <level>.\n\
         Long jobs you start get the same: \"{exe}\" relay run --title \"<short title>\" --goal \"<one sentence>\" -- <command>. \
         Subagents get theirs from the task you give them: put a line `Goal: <one sentence>` in it."
  )
}

/// UserPromptSubmit's stdout: asks for a goal while there is none, and
/// otherwise shows the current one so the agent updates it when the task
/// moves on. The hook counts the prompt ([`GoalTrack::note_user_prompt`])
/// before calling this, so the count includes it.
pub fn goal_reminder_output(exe: &str, st: &SessionState, now: u64) -> String {
  let text = st.goal.reminder(exe, now);
  serde_json::json!({"hookSpecificOutput": {"hookEventName": "UserPromptSubmit", "additionalContext": text}}).to_string()
}

/// SessionStart's stdout: `additionalContext` for the agent. A session that
/// already has a goal (resumed, or compacted) is also shown it: after a
/// compaction the agent has lost track of what it said.
pub fn session_start_output(exe: &str, st: &SessionState, now: u64) -> String {
  let mut text = describe_prompt(exe);
  if let Some(check) = st.goal.check(exe, now) {
    text.push('\n');
    text.push_str(&check);
  }
  serde_json::json!({"hookSpecificOutput": {"hookEventName": "SessionStart", "additionalContext": text}}).to_string()
}

/// What a hook call produces.
#[derive(Debug, Default)]
pub struct HookOutput {
  pub messages: Vec<Message>,
  /// A line to append to `$CLAUDE_ENV_FILE`.
  pub env_line: Option<String>,
}

fn field(fields: &mut BTreeMap<FieldName, Scalar>, k: &str, v: Scalar) {
  if let Ok(n) = FieldName::new(k) {
    fields.insert(n, v);
  }
}

fn task_from(v: &Value) -> Option<(Option<String>, Task)> {
  let subject = s(v, "subject").or_else(|| s(v, "content")).or_else(|| s(v, "title"))?;
  let id = match v.get("id").or_else(|| v.get("taskId")) {
    Some(Value::String(s)) => Some(s.clone()),
    Some(Value::Number(n)) => Some(n.to_string()),
    _ => None,
  };
  let task = Task {
    subject: subject.to_owned(),
    status: s(v, "status").unwrap_or("pending").to_owned(),
    active_form: s(v, "activeForm").map(str::to_owned),
  };
  Some((id, task))
}

/// The task id in a TaskCreate tool response (shape not documented: tries
/// `task.id`, `id`, `taskId`, then "#12" / "Task 12" in text).
fn created_id(resp: &Value) -> Option<String> {
  for v in [resp.get("task").and_then(|t| t.get("id")), resp.get("id"), resp.get("taskId")].into_iter().flatten() {
    match v {
      Value::String(s) => return Some(s.clone()),
      Value::Number(n) => return Some(n.to_string()),
      _ => {}
    }
  }
  let text = match resp {
    Value::String(s) => s.clone(),
    other => other.to_string(),
  };
  let re = regex::Regex::new(r"(?i)(?:#|task\s+#?)(\d+)").ok()?;
  re.captures(&text).map(|c| c[1].to_owned())
}

impl SessionState {
  fn upsert_task(&mut self, id: Option<String>, t: Task) {
    let key = id.unwrap_or_else(|| format!("subject:{}", t.subject));
    // The same task can arrive from TaskCreated (documented id) and the
    // TaskCreate tool response (guessed id): match by subject.
    if !self.tasks.contains_key(&key)
      && let Some(dup) = self.tasks.iter().find(|(_, v)| v.subject == t.subject).map(|(k, _)| k.clone())
    {
      let old = self.tasks.remove(&dup).unwrap_or_default();
      let merged = Task { active_form: t.active_form.or(old.active_form), ..t };
      let key = if dup.starts_with("subject:") { key } else { dup };
      self.tasks.insert(key, merged);
      return;
    }
    let entry = self.tasks.entry(key).or_default();
    entry.subject = t.subject;
    entry.status = t.status;
    if t.active_form.is_some() {
      entry.active_form = t.active_form;
    }
  }

  fn set_status(&mut self, id: &str, status: &str) {
    if status == "deleted" {
      self.tasks.remove(id);
    } else if let Some(t) = self.tasks.get_mut(id) {
      t.status = status.to_owned();
    }
  }

  /// Applies a task or todo tool call. Returns whether the list changed.
  fn apply_tool(&mut self, tool: &str, input: &Value, resp: &Value) -> bool {
    match tool {
      "TodoWrite" => {
        let Some(items) = input.get("todos").and_then(Value::as_array) else { return false };
        self.todos = items.iter().filter_map(task_from).map(|(_, t)| t).collect();
        true
      }
      "TaskCreate" => {
        let Some((_, t)) = task_from(input) else { return false };
        self.upsert_task(created_id(resp), t);
        true
      }
      "TaskUpdate" => {
        let id = match input.get("taskId").or_else(|| input.get("id")) {
          Some(Value::String(s)) => s.clone(),
          Some(Value::Number(n)) => n.to_string(),
          _ => return false,
        };
        if let Some(st) = s(input, "status") {
          self.set_status(&id, st);
        }
        if let Some(t) = self.tasks.get_mut(&id) {
          if let Some(subj) = s(input, "subject") {
            t.subject = subj.to_owned();
          }
          if let Some(af) = s(input, "activeForm") {
            t.active_form = Some(af.to_owned());
          }
        }
        true
      }
      "TaskList" => {
        let list = resp.get("tasks").or(Some(resp)).and_then(Value::as_array);
        let Some(list) = list else { return false };
        let parsed: Vec<_> = list.iter().filter_map(task_from).collect();
        if parsed.is_empty() || parsed.iter().any(|(id, _)| id.is_none()) {
          return false;
        }
        self.tasks = parsed.into_iter().map(|(id, t)| (id.unwrap_or_default(), t)).collect();
        true
      }
      _ => false,
    }
  }

  /// `todo.total`, `todo.done`, `todo.in_progress`, `todo.current`.
  pub fn todo_record(&self) -> Record {
    let list: Vec<&Task> = if self.todos.is_empty() { self.tasks.values().collect() } else { self.todos.iter().collect() };
    let done = list.iter().filter(|t| t.status == "completed").count();
    let active: Vec<&&Task> = list.iter().filter(|t| t.status == "in_progress").collect();
    let current = active.first().map(|t| t.active_form.clone().unwrap_or_else(|| t.subject.clone())).unwrap_or_default();
    let mut fields = BTreeMap::new();
    field(&mut fields, "todo.total", Scalar::Num(list.len() as f64));
    field(&mut fields, "todo.done", Scalar::Num(done as f64));
    field(&mut fields, "todo.in_progress", Scalar::Num(active.len() as f64));
    field(&mut fields, "todo.current", Scalar::Str(current));
    Record { stream: Some(StreamKind::Hook), msg: None, fields }
  }
}

/// Maps one hook call to messages (pure, apart from `state`).
pub fn map_hook(
  event: &str,
  p: &Value,
  st: &mut SessionState,
  env_owner: Option<RunRef>,
  project_of: &mut dyn FnMut(&str) -> Option<Project>,
) -> HookOutput {
  let mut out = HookOutput::default();
  let Some(session_id) = s(p, "session_id") else { return out };
  let session = ident::run_ref(SOURCE, session_id);
  let owner = owner_for(env_owner, &session);
  let agent = s(p, "agent_id");
  let agent_run = agent.map(|a| ident::run_ref(SOURCE, &format!("{session_id}/{a}")));
  // A subagent's owner: the agent that spawned it, else the session.
  let agent_owner = agent.map(|a| agent_owner_of(st, session_id, a)).unwrap_or_else(|| session.clone());
  // Messages about the session itself, and about the (sub)agent this hook ran in.
  let to_session = |lvl: Level, body: Body| ident::message(session.clone(), owner.clone(), lvl, body);
  let here = |lvl: Level, body: Body| match &agent_run {
    Some(r) => ident::message(r.clone(), Some(agent_owner.clone()), lvl, body),
    None => ident::message(session.clone(), owner.clone(), lvl, body),
  };
  // The project follows the cwd: sent on SessionStart and whenever it changes.
  // Only the session's own cwd picks a project. A subagent sends its cwd
  // but no project of its own (the keys cleared), so the server files it
  // under its session's project, nested under the session, wherever it
  // works (a worktree, another repo, a folder outside git), and it moves
  // with the session when the session's cwd moves to another project.
  let here_run = agent_run.clone().unwrap_or_else(|| session.clone()).to_string();
  let ev = HookEvent::parse(event);
  let starting = ev == Some(HookEvent::SessionStart);
  let mut where_attrs = None;
  if let Some(cwd) = s(p, "cwd")
    && (starting || st.last_cwd.get(&here_run).map(String::as_str) != Some(cwd))
  {
    st.last_cwd.insert(here_run, cwd.to_owned());
    let own = if agent_run.is_some() { None } else { project_of(cwd) };
    let mut a = own.map(|pr| pr.attrs()).unwrap_or_else(project::cleared_attrs);
    a.insert(keys::CWD.into(), cwd.into());
    where_attrs = Some(a);
  }
  let msgs = &mut out.messages;
  if !starting && let Some(attrs) = where_attrs.take() {
    msgs.push(here(Level::Info, Body::Run(RunMeta { title: None, attrs, expect: None, silent_after: None })));
  }
  let Some(ev) = ev else { return out };
  // What each event sends besides its state ([`state_report`], sent last).
  match ev {
    HookEvent::SessionStart => {
      let mut attrs = where_attrs.take().unwrap_or_default();
      for k in ["cwd", "transcript_path", "source", "permission_mode", "agent_type", "session_title"] {
        if let Some(v) = s(p, k) {
          attrs.insert(k.into(), v.into());
        }
      }
      // The agent, named by its model; `relay describe --agent` wins over a bare `true`.
      match s(p, "model") {
        Some(m) => {
          attrs.insert(keys::AGENT.into(), m.into());
        }
        None if !st.agent_named => {
          attrs.insert(keys::AGENT.into(), true.into());
        }
        None => {}
      }
      let title = s(p, "session_title").map(str::to_owned);
      st.titled |= title.is_some();
      // Waiting for you, not working: a fresh session hasn't been given
      // anything (no turn ended yet); a resumed one picks up where it was.
      let source = s(p, "source").unwrap_or("startup");
      if matches!(source, "startup" | "clear") {
        attrs.insert(keys::TURN_ENDED.into(), false.into());
      }
      let meta = RunMeta { title, attrs, expect: Some(AGENT_EXPECT.into()), silent_after: None };
      msgs.push(to_session(Level::Info, Body::Run(meta)));
      out.env_line = Some(env_export("CLAUDASH_OWNER", &session.to_string()));
    }
    HookEvent::UserPromptSubmit => {
      if agent_run.is_none()
        && !st.titled
        && let Some(title) = s(p, "prompt").and_then(title_from_prompt)
      {
        st.titled = true;
        let meta = RunMeta { title: Some(title), attrs: Attrs::new(), expect: None, silent_after: None };
        msgs.push(to_session(Level::Info, Body::Run(meta)));
      }
    }
    HookEvent::PreToolUse => {
      if let Some(id) = s(p, "tool_use_id") {
        st.started.insert(id.to_owned(), now_ms());
        // Don't let abandoned entries pile up.
        while st.started.len() > 256 {
          let k = st.started.keys().next().cloned().unwrap_or_default();
          st.started.remove(&k);
        }
      }
      // A command the agent waits on: how a job it runs ends shows in the
      // call's result, until PostToolUse.
      if let (Some(id), Some(cmd)) = (s(p, "tool_use_id"), foreground_command(p)) {
        st.foreground.insert(id.to_owned(), BackgroundLaunch { at_ms: now_ms(), command: cmd });
        while st.foreground.len() > MAX_FOREGROUND {
          let oldest = st.foreground.iter().min_by_key(|(_, l)| l.at_ms).map(|(k, _)| k.clone()).unwrap_or_default();
          st.foreground.remove(&oldest);
        }
      }
      // A command the agent runs in the background: Claude Code wakes the
      // agent when it exits, so a `relay run` it starts is awaited.
      if agent.is_none()
        && let Some(cmd) = background_command(p)
      {
        st.note_background(cmd, now_ms());
      }
    }
    HookEvent::PostToolUse | HookEvent::PostToolUseFailure => {
      let failed = ev == HookEvent::PostToolUseFailure;
      let tool = s(p, "tool_name").unwrap_or("?");
      let input = p.get("tool_input").cloned().unwrap_or(Value::Null);
      let resp = p.get("tool_response").cloned().unwrap_or(Value::Null);
      let summary = input_summary(tool, &input);
      let started = s(p, "tool_use_id").and_then(|id| st.started.remove(id));
      if let Some(id) = s(p, "tool_use_id") {
        st.foreground.remove(id);
      }
      let duration_ms = p.get("duration_ms").and_then(Value::as_u64).or_else(|| started.map(|t| now_ms().saturating_sub(t)));
      st.tool_calls += 1;
      let mut attrs = Attrs::new();
      attrs.insert("tool".into(), tool.into());
      attrs.insert("input".into(), summary.clone().into());
      if let Some(d) = duration_ms {
        attrs.insert("duration_ms".into(), d.into());
      }
      if let Some(id) = s(p, "tool_use_id") {
        attrs.insert("tool_use_id".into(), id.into());
      }
      if failed {
        attrs.insert("failed".into(), true.into());
        if let Some(e) = p.get("error").or(p.get("tool_response")) {
          let e = e.as_str().map(str::to_owned).unwrap_or_else(|| e.to_string());
          attrs.insert("error".into(), truncate(&e, SUMMARY_LEN).into());
        }
      }
      let msg = if summary.is_empty() { tool.to_owned() } else { format!("{tool}: {summary}") };
      let level = if failed { Level::Warn } else { Level::Debug };
      msgs.push(here(level, Body::Event(Event { name: Some(events::TOOL_USE.into()), msg: Some(msg), attrs })));
      let mut fields = BTreeMap::new();
      field(&mut fields, "tools.calls", Scalar::Num(st.tool_calls as f64));
      msgs.push(here(Level::Debug, Body::Record(Record { stream: Some(StreamKind::Hook), msg: None, fields })));
      if !failed && st.apply_tool(tool, &input, &resp) {
        msgs.push(to_session(Level::Info, Body::Record(st.todo_record())));
      }
    }
    HookEvent::TaskCreated => {
      if let (Some(id), Some(subject)) = (s(p, "task_id"), s(p, "task_subject")) {
        st.upsert_task(Some(id.to_owned()), Task { subject: subject.to_owned(), status: "pending".into(), active_form: None });
        msgs.push(to_session(Level::Info, Body::Record(st.todo_record())));
      }
    }
    HookEvent::TaskCompleted => {
      if let Some(id) = s(p, "task_id") {
        if !st.tasks.contains_key(id)
          && let Some(subject) = s(p, "task_subject")
        {
          st.upsert_task(Some(id.to_owned()), Task { subject: subject.to_owned(), status: "pending".into(), active_form: None });
        }
        st.set_status(id, "completed");
        msgs.push(to_session(Level::Info, Body::Record(st.todo_record())));
      }
    }
    HookEvent::Notification => {
      let kind = notification_kind(p);
      let needs_state = state_report(ev, p).is_some();
      if !needs_state {
        let mut attrs = Attrs::new();
        attrs.insert("notification_type".into(), kind.into());
        if let Some(t) = s(p, "title") {
          attrs.insert("title".into(), t.into());
        }
        let msg = s(p, "message").map(str::to_owned);
        msgs.push(to_session(Level::Info, Body::Event(Event { name: Some("notification".into()), msg, attrs })));
      }
    }
    HookEvent::Stop => {
      // The turn is over: nothing of the main agent's is still running
      // in the foreground (an interrupted call never gets its PostToolUse).
      if agent.is_none() {
        st.foreground.clear();
      }
      let mut attrs = Attrs::new();
      attrs.insert(keys::TURN_ENDED.into(), true.into());
      msgs.push(to_session(Level::Info, Body::Run(RunMeta { title: None, attrs, expect: None, silent_after: None })));
    }
    HookEvent::SubagentStart => {
      if let Some(r) = &agent_run {
        let mut attrs = Attrs::new();
        attrs.insert(keys::AGENT.into(), true.into());
        if let Some(t) = s(p, "agent_type") {
          attrs.insert("agent_type".into(), t.into());
        }
        let title = s(p, "agent_type").map(|t| format!("subagent {t}"));
        let meta = RunMeta { title, attrs, expect: Some(AGENT_EXPECT.into()), silent_after: None };
        msgs.push(ident::message(r.clone(), Some(agent_owner.clone()), Level::Info, Body::Run(meta)));
      }
    }
    HookEvent::SubagentStop => {
      if let Some(r) = &agent_run
        && let Some(t) = s(p, "agent_transcript_path")
      {
        let mut attrs = Attrs::new();
        attrs.insert("agent_transcript_path".into(), t.into());
        let meta = RunMeta { title: None, attrs, expect: None, silent_after: None };
        msgs.push(ident::message(r.clone(), Some(agent_owner.clone()), Level::Info, Body::Run(meta)));
      }
    }
    HookEvent::ElicitationResult
    | HookEvent::PermissionRequest
    | HookEvent::Elicitation
    | HookEvent::StopFailure
    | HookEvent::SessionEnd => {}
  }
  if let Some(r) = state_report(ev, p) {
    let body = state(r.state, r.reason);
    let m = match (r.to, &agent_run) {
      (StateTo::Here, _) => Some(here(r.level, body)),
      (StateTo::Session, _) => Some(to_session(r.level, body)),
      (StateTo::Agent, Some(a)) => Some(ident::message(a.clone(), Some(agent_owner.clone()), r.level, body)),
      (StateTo::Agent, None) => None,
    };
    msgs.extend(m);
  }
  out
}

#[cfg(test)]
mod tests {
  use super::*;
  use claudash_proto::ingest::ReportedState;
  use serde_json::json;

  fn map(event: &str, p: Value, st: &mut SessionState) -> HookOutput {
    map_hook(event, &p, st, None, &mut |_| None)
  }

  fn states(out: &HookOutput) -> Vec<(String, ReportedState, Option<String>, Level)> {
    out
      .messages
      .iter()
      .filter_map(|m| match &m.body {
        Body::State(s) => Some((m.run.to_string(), s.state, s.reason.clone(), m.level)),
        _ => None,
      })
      .collect()
  }

  #[test]
  fn the_state_is_the_last_message() {
    let mut st = SessionState::default();
    let p = json!({"session_id": "s1", "cwd": "/x", "tool_name": "TodoWrite",
            "tool_input": {"todos": [{"content": "a", "status": "pending"}]}});
    let out = map("PostToolUse", p, &mut st);
    assert!(out.messages.len() > 2);
    assert!(matches!(out.messages.last().map(|m| &m.body), Some(Body::State(_))));
    // Without a subagent, subagent events report nothing.
    assert!(states(&map("SubagentStop", json!({"session_id": "s1"}), &mut st)).is_empty());
  }

  #[test]
  fn the_reminder_says_how_long_the_goal_went_unchanged() {
    let context = |st: &SessionState, now: u64| {
      let out: Value = serde_json::from_str(&goal_reminder_output("C:/bin/claudash.exe", st, now)).unwrap();
      out["hookSpecificOutput"]["additionalContext"].as_str().unwrap().to_owned()
    };
    let mut st = SessionState::default();
    st.goal.set_to("Move Windows to the NVMe", 0);
    st.goal.note_user_prompt();
    let ctx = context(&st, 25 * 60_000);
    assert!(ctx.contains("claudash goal (set 25 min ago; 1 user message since): \"Move Windows to the NVMe\""), "{ctx}");
    for _ in 0..5 {
      st.goal.note_user_prompt();
    }
    let ctx = context(&st, 125 * 60_000);
    assert!(ctx.contains("(set 2 h 5 min ago; 6 user messages since)"), "{ctx}");
    // Kept from before goal ages existed: only the count.
    let old = SessionState { goal: GoalTrack { set: true, text: Some("x".into()), prompts: 2, at_ms: None }, ..Default::default() };
    assert!(context(&old, 9).contains("claudash goal (2 user messages since): \"x\""), "{}", context(&old, 9));
    // Resumed or compacted: SessionStart shows the age too, without counting a prompt.
    let out: Value = serde_json::from_str(&session_start_output("C:/bin/claudash.exe", &st, 125 * 60_000)).unwrap();
    assert!(out["hookSpecificOutput"]["additionalContext"].as_str().unwrap().contains("6 user messages since"));
  }

  fn todo(out: &HookOutput) -> Option<(f64, f64, f64, String)> {
    out.messages.iter().find_map(|m| match &m.body {
      Body::Record(r) if r.fields.contains_key(&FieldName::new("todo.total").unwrap()) => {
        let num = |k: &str| match r.fields[&FieldName::new(k).unwrap()] {
          Scalar::Num(x) => x,
          _ => panic!(),
        };
        let cur = match &r.fields[&FieldName::new("todo.current").unwrap()] {
          Scalar::Str(s) => s.clone(),
          _ => panic!(),
        };
        Some((num("todo.total"), num("todo.done"), num("todo.in_progress"), cur))
      }
      _ => None,
    })
  }

  #[test]
  fn the_first_prompt_titles_the_session_until_it_describes_itself() {
    let title = |out: &HookOutput| {
      out.messages.iter().find_map(|m| match &m.body {
        Body::Run(r) => r.title.clone(),
        _ => None,
      })
    };
    let mut st = SessionState::default();
    let out = map("UserPromptSubmit", json!({"session_id":"s","prompt":"Make the theme button cycle"}), &mut st);
    assert_eq!(title(&out).as_deref(), Some("Make the theme button cycle"));
    let out = map("UserPromptSubmit", json!({"session_id":"s","prompt":"also fix the tests"}), &mut st);
    assert_eq!(title(&out), None, "only the first prompt");
    // subagent prompts never title the session
    let mut st = SessionState::default();
    let out = map("UserPromptSubmit", json!({"session_id":"s","agent_id":"a1","prompt":"sub task"}), &mut st);
    assert_eq!(title(&out), None);
    // after `relay describe` (titled), prompts don't either
    let mut st = SessionState { titled: true, ..Default::default() };
    assert_eq!(title(&map("UserPromptSubmit", json!({"session_id":"s","prompt":"x"}), &mut st)), None);
  }

  #[test]
  fn session_start_asks_for_a_title_and_goal() {
    let context = |st: &SessionState| {
      let out: Value = serde_json::from_str(&session_start_output("C:/bin/claudash.exe", st, 0)).unwrap();
      assert_eq!(out["hookSpecificOutput"]["hookEventName"], "SessionStart");
      out["hookSpecificOutput"]["additionalContext"].as_str().unwrap().to_owned()
    };
    let ctx = context(&SessionState::default());
    assert!(ctx.contains("\"C:/bin/claudash.exe\" relay describe --title"), "{ctx}");
    assert!(ctx.contains("--goal"));
    assert!(ctx.contains("relay run --title"), "long jobs too: {ctx}");
    assert!(ctx.contains("--agent \"<model>\" --effort <level>"), "the agent can name itself: {ctx}");
    assert!(!ctx.contains("claudash goal:"), "no goal yet: {ctx}");
    // Resumed or compacted with a goal: it's shown, to check it still holds.
    let mut st = SessionState::default();
    st.goal.set_to("Ship the dismiss menu", 0);
    assert!(context(&st).contains("): \"Ship the dismiss menu\""), "{}", context(&st));
  }

  #[test]
  fn every_prompt_asks_for_a_goal_or_shows_the_current_one() {
    let context = |st: &SessionState| {
      let out: Value = serde_json::from_str(&goal_reminder_output("C:/bin/claudash.exe", st, 0)).unwrap();
      assert_eq!(out["hookSpecificOutput"]["hookEventName"], "UserPromptSubmit");
      out["hookSpecificOutput"]["additionalContext"].as_str().unwrap().to_owned()
    };
    let ctx = context(&SessionState::default());
    assert!(ctx.contains("has no goal") && ctx.contains("\"C:/bin/claudash.exe\" relay describe --goal"), "{ctx}");
    assert!(ctx.contains("--agent"), "{ctx}");
    // Once set, prompts show it, with how to change it.
    let mut st = SessionState::default();
    st.goal.set_to("Fix the duplicate events", 0);
    let ctx = context(&st);
    assert!(ctx.contains("0 user messages since): \"Fix the duplicate events\"") && ctx.contains("relay describe --goal"), "{ctx}");
    assert!(!ctx.contains("has no goal"));
    // Set before goals were stored: still asked to update, without the text.
    let old: SessionState = serde_json::from_value(json!({"goal_set": true, "titled": true})).unwrap();
    assert!(old.goal.set && old.titled, "state files from before adapters still read");
    assert!(context(&old).contains("claudash goal (0 user messages since): set earlier"), "{}", context(&old));
  }

  #[test]
  fn project_follows_cwd() {
    let mut st = SessionState::default();
    let mut calls = Vec::new();
    let mut lookup = |cwd: &str| {
      calls.push(cwd.to_owned());
      (cwd != "/tmp").then(|| Project { id: format!("h/{cwd}"), name: "w".into(), root: cwd.into(), loc: format!("pc:{cwd}") })
    };
    let start = json!({"session_id":"s","cwd":"/w","hook_event_name":"SessionStart","source":"startup"});
    let out = map_hook("SessionStart", &start, &mut st, None, &mut lookup);
    let Body::Run(meta) = &out.messages[0].body else { panic!() };
    assert_eq!(meta.attrs[keys::PROJECT], "h//w");
    assert_eq!(meta.attrs[keys::PROJECT_ROOT], "/w");
    assert_eq!(meta.attrs[keys::PROJECT_LOC], "pc:/w");
    assert_eq!(meta.attrs[keys::CWD], "/w");
    // same cwd: nothing extra
    let pre = json!({"session_id":"s","cwd":"/w","tool_name":"Bash","tool_input":{}});
    let out = map_hook("PreToolUse", &pre, &mut st, None, &mut lookup);
    assert!(!out.messages.iter().any(|m| matches!(m.body, Body::Run(_))));
    // moved out of the repo: project cleared (inherit from the owner)
    let pre = json!({"session_id":"s","cwd":"/tmp","tool_name":"Bash","tool_input":{}});
    let out = map_hook("PreToolUse", &pre, &mut st, None, &mut lookup);
    let Body::Run(meta) = &out.messages[0].body else { panic!("{:?}", out.messages) };
    assert!(meta.attrs[keys::PROJECT].is_null());
    assert!(meta.attrs[keys::PROJECT_LOC].is_null());
    assert_eq!(meta.attrs[keys::CWD], "/tmp");
    assert_eq!(calls, vec!["/w", "/tmp"]);
  }

  /// A subagent in another checkout (an isolated worktree, another repo)
  /// reports its cwd but no project: it inherits its session's, so it
  /// stays nested under the session in the session's project.
  #[test]
  fn subagents_follow_the_session_project() {
    let mut st = SessionState::default();
    let mut calls = Vec::new();
    let mut lookup = |cwd: &str| {
      calls.push(cwd.to_owned());
      Some(Project { id: format!("h/{cwd}"), name: "w".into(), root: cwd.into(), loc: format!("pc:{cwd}") })
    };
    let start = json!({"session_id":"s","cwd":"/w","hook_event_name":"SessionStart","source":"startup"});
    map_hook("SessionStart", &start, &mut st, None, &mut lookup);
    let wt = "/w/.claude/worktrees/agent-a1";
    let pre = json!({"session_id":"s","agent_id":"a1","cwd":wt,"tool_name":"Bash","tool_input":{}});
    let out = map_hook("PreToolUse", &pre, &mut st, None, &mut lookup);
    let m = out.messages.iter().find(|m| matches!(m.body, Body::Run(_))).expect("the subagent's cwd");
    assert_eq!(m.run.to_string(), "claude-code/s/a1");
    let Body::Run(meta) = &m.body else { unreachable!() };
    assert_eq!(meta.attrs[keys::CWD], wt);
    for k in [keys::PROJECT, keys::PROJECT_NAME, keys::PROJECT_ROOT, keys::PROJECT_LOC] {
      assert!(meta.attrs[k].is_null(), "{k} cleared: {:?}", meta.attrs);
    }
    // the session still follows its own cwd
    let pre = json!({"session_id":"s","cwd":"/other","tool_name":"Bash","tool_input":{}});
    let out = map_hook("PreToolUse", &pre, &mut st, None, &mut lookup);
    let Body::Run(meta) = &out.messages[0].body else { panic!() };
    assert_eq!(out.messages[0].run.to_string(), "claude-code/s");
    assert_eq!(meta.attrs[keys::PROJECT], "h//other");
    assert_eq!(calls, vec!["/w", "/other"], "no lookup for the subagent's cwd");
  }

  #[test]
  fn session_start() {
    let mut st = SessionState::default();
    let p = json!({"session_id":"abc123","transcript_path":"/t.jsonl","cwd":"/w","hook_event_name":"SessionStart","source":"startup","model":"claude-opus-5"});
    let out = map_hook("SessionStart", &p, &mut st, Some("train/x".parse().unwrap()), &mut |_| Some(Project::fixed("github.com/me/w")));
    assert_eq!(out.env_line.as_deref(), Some("export CLAUDASH_OWNER=claude-code/abc123"));
    let Body::Run(meta) = &out.messages[0].body else { panic!() };
    assert_eq!(meta.attrs[keys::AGENT], "claude-opus-5", "the agent, by its model");
    assert_eq!(meta.attrs["cwd"], "/w");
    assert_eq!(meta.attrs["transcript_path"], "/t.jsonl");
    assert_eq!(out.messages[0].owner.as_ref().unwrap().to_string(), "train/x");
    // Waiting for its first prompt: idle, no turn ended yet, and a long expect
    // (no heartbeats), so it never shows as lost while it waits.
    assert_eq!(states(&out)[0].1, ReportedState::Idle);
    assert_eq!(meta.attrs[keys::TURN_ENDED], false);
    assert_eq!(meta.expect, Some(AGENT_EXPECT.into()));
    // resumed: idle too; compacted (mid-session): no state change
    let resume = json!({"session_id":"abc123","cwd":"/w","hook_event_name":"SessionStart","source":"resume"});
    let out = map_hook("SessionStart", &resume, &mut st, None, &mut |_| None);
    assert_eq!(states(&out)[0].1, ReportedState::Idle);
    let agent = |out: &HookOutput| match &out.messages[0].body {
      Body::Run(r) => r.attrs.get(keys::AGENT).cloned(),
      _ => None,
    };
    assert_eq!(agent(&out), Some(json!(true)), "no model in the payload");
    // named with `relay describe --agent`: a bare `true` doesn't replace it
    st.agent_named = true;
    assert_eq!(agent(&map_hook("SessionStart", &resume, &mut st, None, &mut |_| None)), None);
    let compact = json!({"session_id":"abc123","cwd":"/w","hook_event_name":"SessionStart","source":"compact"});
    assert!(states(&map_hook("SessionStart", &compact, &mut st, None, &mut |_| None)).is_empty());
    // a turn ends: idle, and now it waits for you
    let out = map("Stop", json!({"session_id":"abc123"}), &mut st);
    assert!(out.messages.iter().any(|m| matches!(&m.body, Body::Run(r) if r.attrs[keys::TURN_ENDED] == true)));
    // Our own CLAUDASH_OWNER (from CLAUDE_ENV_FILE) is not an owner.
    let out = map_hook("SessionStart", &p, &mut st, Some("claude-code/abc123".parse().unwrap()), &mut |_| None);
    assert!(out.messages.iter().all(|m| m.owner.is_none()));
  }

  #[test]
  fn tool_use_and_states() {
    let mut st = SessionState::default();
    let pre = json!({"session_id":"s","hook_event_name":"PreToolUse","tool_name":"Bash","tool_input":{"command":"cargo build","description":"build"},"tool_use_id":"toolu_1"});
    let out = map("PreToolUse", pre, &mut st);
    assert_eq!(states(&out), vec![("claude-code/s".into(), ReportedState::Running, None, Level::Info)]);
    assert!(st.started.contains_key("toolu_1"));
    let post = json!({"session_id":"s","hook_event_name":"PostToolUse","tool_name":"Bash","tool_input":{"command":"cargo build"},"tool_response":{"stdout":"ok"},"tool_use_id":"toolu_1","duration_ms":1234});
    let out = map("PostToolUse", post, &mut st);
    let Body::Event(ev) = &out.messages[0].body else { panic!() };
    assert_eq!(ev.name.as_deref(), Some(events::TOOL_USE));
    assert_eq!(ev.msg.as_deref(), Some("Bash: cargo build"));
    assert_eq!(ev.attrs["duration_ms"], 1234);
    let Body::Record(r) = &out.messages[1].body else { panic!() };
    assert_eq!(r.fields[&FieldName::new("tools.calls").unwrap()], Scalar::Num(1.0));
    assert!(st.started.is_empty());
    let fail = json!({"session_id":"s","tool_name":"Read","tool_input":{"file_path":"/x"},"error":"not found","tool_use_id":"t2"});
    let out = map("PostToolUseFailure", fail, &mut st);
    assert_eq!(out.messages[0].level, Level::Warn);
    assert_eq!(st.tool_calls, 2);

    let perm = json!({"session_id":"s","tool_name":"Bash","tool_input":{"command":"rm -rf node_modules"}});
    let out = map("PermissionRequest", perm, &mut st);
    assert_eq!(
      states(&out),
      vec![("claude-code/s".into(), ReportedState::NeedsInput, Some("Permission: Bash(rm -rf node_modules)".into()), Level::Warn)]
    );
    let n = json!({"session_id":"s","message":"Claude needs your permission","notification_type":"permission_prompt"});
    assert!(states(&map("Notification", n, &mut st)).is_empty(), "the PermissionRequest above reported it");
    let n = json!({"session_id":"s","message":"Claude is waiting for your input","notification_type":"idle_prompt"});
    assert_eq!(states(&map("Notification", n, &mut st))[0].1, ReportedState::Idle);
    let n = json!({"session_id":"s","message":"Claude is waiting for your input"});
    assert_eq!(states(&map("Notification", n, &mut st))[0].1, ReportedState::Idle, "guessed without a type");
    let n = json!({"session_id":"s","message":"Logged in","notification_type":"auth_success"});
    let out = map("Notification", n, &mut st);
    assert!(states(&out).is_empty());
    assert!(matches!(out.messages[0].body, Body::Event(_)));
    assert_eq!(states(&map("Stop", json!({"session_id":"s","stop_hook_active":false}), &mut st))[0].1, ReportedState::Idle);
    assert_eq!(states(&map("UserPromptSubmit", json!({"session_id":"s","prompt":"hi"}), &mut st))[0].1, ReportedState::Running);
    let end = states(&map("SessionEnd", json!({"session_id":"s","reason":"prompt_input_exit"}), &mut st));
    assert_eq!(end[0].1, ReportedState::Done);
    assert_eq!(end[0].2.as_deref(), Some("prompt_input_exit"));
    assert!(map("Bogus", json!({"session_id":"s"}), &mut st).messages.is_empty());
    assert!(map("Stop", json!({"no_session": 1}), &mut st).messages.is_empty());
  }

  #[test]
  fn subagents() {
    let mut st = SessionState::default();
    let out = map("SubagentStart", json!({"session_id":"s","agent_id":"agent-1","agent_type":"Explore"}), &mut st);
    assert_eq!(out.messages[0].run.to_string(), "claude-code/s/agent-1");
    assert_eq!(out.messages[0].owner.as_ref().unwrap().to_string(), "claude-code/s");
    // a tool call inside the subagent goes to the subagent's run
    let out = map("PreToolUse", json!({"session_id":"s","agent_id":"agent-1","tool_name":"Grep","tool_input":{"pattern":"x"}}), &mut st);
    assert_eq!(out.messages[0].run.to_string(), "claude-code/s/agent-1");
    let out = map(
      "SubagentStop",
      json!({"session_id":"s","agent_id":"agent-1","agent_type":"Explore","agent_transcript_path":"/a.jsonl","stop_hook_active":false}),
      &mut st,
    );
    assert_eq!(states(&out), vec![("claude-code/s/agent-1".into(), ReportedState::Done, None, Level::Info)]);
  }

  #[test]
  fn todo_write_list() {
    let mut st = SessionState::default();
    let p = json!({"session_id":"s","tool_name":"TodoWrite","tool_input":{"todos":[
            {"content":"Read the code","status":"completed","activeForm":"Reading the code"},
            {"content":"Write the migration","status":"in_progress","activeForm":"Writing the migration"},
            {"content":"Test","status":"pending","activeForm":"Testing"}]},"tool_response":{}});
    let out = map("PostToolUse", p, &mut st);
    assert_eq!(todo(&out), Some((3.0, 1.0, 1.0, "Writing the migration".into())));
    let t = out.messages.iter().find(|m| matches!(&m.body, Body::Record(r) if r.fields.len() == 4)).unwrap();
    assert_eq!(t.level, Level::Info);
    assert_eq!(t.run.to_string(), "claude-code/s");
  }

  #[test]
  fn task_tools_and_events() {
    let mut st = SessionState::default();
    // TaskCreate tool; the id comes from the response (shape guessed)
    let c = |subject: &str, resp: Value| json!({"session_id":"s","tool_name":"TaskCreate","tool_input":{"subject":subject,"description":"d","activeForm":format!("{subject}ing")},"tool_response":resp});
    map("PostToolUse", c("Write", json!({"task":{"id":"1","subject":"Write"}})), &mut st);
    map("PostToolUse", c("Test", json!("Task #2 created successfully: Test")), &mut st);
    // TaskCreated hook for the same task: merged by subject, not counted twice
    let out = map("TaskCreated", json!({"session_id":"s","task_id":"2","task_subject":"Test"}), &mut st);
    assert_eq!(todo(&out), Some((2.0, 0.0, 0.0, "".into())));
    let out = map("TaskCreated", json!({"session_id":"s","task_id":"3","task_subject":"Ship"}), &mut st);
    assert_eq!(todo(&out).unwrap().0, 3.0);
    let u = json!({"session_id":"s","tool_name":"TaskUpdate","tool_input":{"taskId":"1","status":"in_progress"},"tool_response":{}});
    assert_eq!(todo(&map("PostToolUse", u, &mut st)), Some((3.0, 0.0, 1.0, "Writeing".into())));
    let out = map("TaskCompleted", json!({"session_id":"s","task_id":"1","task_subject":"Write"}), &mut st);
    assert_eq!(todo(&out), Some((3.0, 1.0, 0.0, "".into())));
    let del = json!({"session_id":"s","tool_name":"TaskUpdate","tool_input":{"taskId":"3","status":"deleted"},"tool_response":{}});
    assert_eq!(todo(&map("PostToolUse", del, &mut st)).unwrap().0, 2.0);
    // TaskList replaces the list when its response has ids
    let list = json!({"session_id":"s","tool_name":"TaskList","tool_input":{},"tool_response":{"tasks":[
            {"id":"1","subject":"Write","status":"completed"},{"id":"2","subject":"Test","status":"in_progress"},{"id":"4","subject":"Docs","status":"pending"}]}});
    assert_eq!(todo(&map("PostToolUse", list, &mut st)), Some((3.0, 1.0, 1.0, "Test".into())));
    // TaskCompleted for a task we never saw
    let out = map("TaskCompleted", json!({"session_id":"s","task_id":"9","task_subject":"Extra"}), &mut st);
    assert_eq!(todo(&out).unwrap().1, 2.0);
  }
}
