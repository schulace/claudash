//! Claude Code hooks (design §6.4). `claudash relay hook <EventName>` reads the
//! hook JSON from stdin, maps it to messages for the run
//! `claude-code/<session_id>`, and hands them to the daemon's queue or
//! straight to the server. It never fails the hook: every error is logged
//! to `<state>/hook-errors.log` and the exit code is 0. It prints nothing
//! on stdout, except at SessionStart: there it prints `additionalContext`
//! asking the agent to report a title and goal (`claudash relay describe`).
//!
//! Per-session state (tool call count, the task list) lives in
//! `<state>/claude/<session_id>.json`, locked while a hook updates it.

use crate::config::{Env, ProcessEnv};
use crate::context::{self, Ctx, enqueue};
use crate::ident;
use crate::rawhttp;
use crate::project::{self, Project};
use claudash_proto::api::{Command, Reply, Request, Response, attrs as keys, events};
use claudash_proto::ingest::{
    Batch, Body, Event, Level, Message, Record, ReportedState, RunMeta, Scalar, StateChange, StreamKind,
};
use claudash_proto::{Attrs, FieldName, PROTOCOL_VERSION, RunRef};
use serde::{Deserialize, Serialize};
use serde_json::Value;
use std::collections::{BTreeMap, BTreeSet};
use std::fs::{self, OpenOptions};
use std::io::{BufRead, BufReader, Read, Write};
use std::path::{Path, PathBuf};
use std::time::{Duration, SystemTime, UNIX_EPOCH};

pub const SOURCE: &str = "claude-code";
/// Time allowed for a direct POST when no daemon is running.
pub const DIRECT_BUDGET: Duration = Duration::from_millis(25);
const MAX_STDIN: u64 = 32 << 20;
/// After a failed direct POST, hooks queue without trying for this long.
const DOWN_MEMO: Duration = Duration::from_secs(5);
/// At most this many queued messages ride along with a direct POST.
const MAX_DIRECT_BACKLOG: usize = 500;
const SUMMARY_LEN: usize = 200;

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
    /// The session-link attrs last sent (`claude_url`, …).
    #[serde(default)]
    pub links: Attrs,
    /// The session has a title (from its first prompt, or from
    /// `relay describe`), so later prompts don't replace it.
    #[serde(default)]
    pub titled: bool,
    /// `relay describe --goal` ran for the session.
    #[serde(default)]
    pub goal_set: bool,
    /// The goal it set (shown back to it with each prompt, so it notices
    /// when the task moved on). `None` for states from before this existed.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub goal: Option<String>,
    /// Commands the session started in the background lately (newest last),
    /// for `relay run` to tell whether the agent awaits it.
    #[serde(default)]
    pub background: Vec<BackgroundLaunch>,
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
    /// so these are checked against their meta files ([`agent_updates`]).
    #[serde(default)]
    pub open_agents: BTreeSet<String>,
    /// Subagents described on the dashboard (title from their meta file):
    /// `true` once their goal was found too. Claude Code writes the meta
    /// file and transcript just after the agent starts, so until both were
    /// read, each of its events tries again.
    #[serde(default)]
    pub described_agents: BTreeMap<String, bool>,
}

fn s<'a>(v: &'a Value, key: &str) -> Option<&'a str> {
    v.get(key).and_then(Value::as_str).filter(|s| !s.is_empty())
}

fn truncate(s: &str, n: usize) -> String {
    let one_line: String = s.split_whitespace().collect::<Vec<_>>().join(" ");
    if one_line.chars().count() <= n {
        return one_line;
    }
    let mut t: String = one_line.chars().take(n).collect();
    t.push('…');
    t
}

fn state(st: ReportedState, reason: Option<String>) -> Body {
    Body::State(StateChange { state: st, reason })
}

/// How often agent sessions and subagents are expected to send something.
/// They send no heartbeats, and a long turn (thinking, a big edit) can go
/// minutes without a tool call, so `lost` waits 3x this.
const AGENT_EXPECT: Duration = Duration::from_secs(30 * 60);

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

impl SessionState {
    /// Remember a background launch; old ones (outside the window) go.
    pub fn note_background(&mut self, command: String, now: u64) {
        self.background.retain(|b| now.saturating_sub(b.at_ms) < BACKGROUND_WINDOW_MS);
        self.background.push(BackgroundLaunch { at_ms: now, command });
        let extra = self.background.len().saturating_sub(MAX_BACKGROUND);
        self.background.drain(..extra);
    }

    /// Where the session's goal stands (stored as `goal_set` and `goal`).
    pub fn goal_state(&self) -> Goal<'_> {
        match (self.goal_set, self.goal.as_deref()) {
            (false, _) => Goal::Unset,
            (true, text) => Goal::Set(text),
        }
    }

    /// `relay describe --goal` ran: Unset or Set → Set(goal).
    fn set_goal(&mut self, goal: &str) {
        self.goal_set = true;
        self.goal = Some(goal.to_owned());
    }
}

/// A session's goal on the dashboard.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Goal<'a> {
    /// `relay describe --goal` hasn't run: prompts ask for one.
    Unset,
    /// It has; the text is `None` for states stored before it was kept.
    /// Prompts show it back so the agent notices when the task moved on.
    Set(Option<&'a str>),
}

/// The command of a Bash/PowerShell call made with `run_in_background`.
fn background_command(p: &Value) -> Option<String> {
    let tool = s(p, "tool_name")?;
    let input = p.get("tool_input")?;
    let background = input.get("run_in_background").and_then(Value::as_bool) == Some(true);
    (matches!(tool, "Bash" | "PowerShell") && background)
        .then(|| s(input, "command").map(|c| truncate(c, BACKGROUND_COMMAND_LEN)))
        .flatten()
}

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
    /// Its goal: the first line of the task it was given (the first record of
    /// `agent-<id>.jsonl`), filled in by [`read_agent_meta`].
    #[serde(skip)]
    pub goal: Option<String>,
}

/// Agent ids are letters and digits (`a5e6a3c7…`); anything else isn't used
/// in a path or a run name.
fn is_agent_id(a: &str) -> bool {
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
fn agent_owner_of(st: &SessionState, session_id: &str, agent: &str) -> RunRef {
    match st.agent_parents.get(agent) {
        Some(parent) => ident::run_ref(SOURCE, &format!("{session_id}/{parent}")),
        None => ident::run_ref(SOURCE, session_id),
    }
}

/// The chat's title from the Claude app, when it's new or changed: before
/// [`map_hook`] (so the first-prompt title doesn't apply), sent after it.
/// `find` locates the app's file for the chat once; its title is re-read
/// only when the file's mtime changes. The user's rename on the dashboard
/// still wins (the server keeps it apart).
pub fn app_title_update(
    p: &Value,
    st: &mut SessionState,
    env_owner: Option<RunRef>,
    find: &mut dyn FnMut() -> Option<PathBuf>,
) -> Option<Message> {
    let session_id = s(p, "session_id")?;
    if st.app_file.is_none() {
        st.app_file = find().map(|f| f.display().to_string());
    }
    let file = PathBuf::from(st.app_file.as_deref()?);
    let m = crate::appsync::file_mtime_ms(&file)?;
    if st.app_mtime == Some(m) {
        return None;
    }
    st.app_mtime = Some(m);
    let title = crate::appsync::read_app_title(&file)?;
    st.titled = true;
    if st.app_title.as_deref() == Some(title.as_str()) {
        return None;
    }
    st.app_title = Some(title.clone());
    let session = ident::run_ref(SOURCE, session_id);
    let owner = env_owner.filter(|o| *o != session && !o.to_string().starts_with(&format!("{session}/")));
    let meta = RunMeta { title: Some(title), attrs: Attrs::new(), expect: None, silent_after: None };
    Some(ident::message(session, owner, Level::Info, Body::Run(meta)))
}

/// Longest subagent title taken from its description.
const AGENT_TITLE_LEN: usize = 80;

/// Subagent bookkeeping around [`map_hook`]: run it first (it records
/// parents, so [`map_hook`] files the agent under the right run), send its
/// messages after. A new agent gets its description as title and its parent
/// as owner. At SubagentStop, Stop and SessionEnd, agents still open whose
/// meta file says `finished` are marked done.
pub fn agent_updates(
    event: &str,
    p: &Value,
    st: &mut SessionState,
    read: &mut dyn FnMut(&str) -> Option<AgentMeta>,
) -> Vec<Message> {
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

/// Longest title taken from a prompt.
const PROMPT_TITLE_LEN: usize = 60;

/// The title a session gets from its first prompt until the agent describes
/// itself: the first non-empty line, shortened.
pub fn title_from_prompt(prompt: &str) -> Option<String> {
    let line = prompt.lines().map(str::trim).find(|l| !l.is_empty())?;
    Some(truncate(line, PROMPT_TITLE_LEN))
}

/// What SessionStart adds to the agent's context: how to give the session a
/// title and goal on the dashboard. `exe` is this binary's path.
pub fn describe_prompt(exe: &str) -> String {
    format!(
        "This Claude Code session reports to the claudash dashboard. As soon as you understand the user's task, \
         give the session a title and goal by running:\n\
         \"{exe}\" relay describe --title \"<3-6 word title>\" --goal \"<one sentence: what this session is working towards>\"\n\
         Run it again whenever the task changes. It takes no time and needs no follow-up.\n\
         Long jobs you start get the same: \"{exe}\" relay run --title \"<short title>\" --goal \"<one sentence>\" -- <command>. \
         Subagents get theirs from the task you give them: put a line `Goal: <one sentence>` in it."
    )
}

/// Longest goal shown back to the agent.
const GOAL_SHOWN_LEN: usize = 200;

/// Shows the agent its current goal and asks it to update a stale one. A new
/// message from the user is when the task tends to change.
fn goal_check(exe: &str, goal: Option<&str>) -> String {
    let current = goal.map_or_else(|| "set earlier".to_owned(), |g| format!("\"{}\"", truncate(g, GOAL_SHOWN_LEN)));
    format!(
        "This session's claudash goal: {current}. If this changes what you're working towards, update it \
         (it takes no time): \"{exe}\" relay describe --goal \"<one sentence>\". Otherwise ignore this."
    )
}

/// UserPromptSubmit's stdout: asks for a goal while there is none, and
/// otherwise shows the current one so the agent updates it when the task
/// moves on.
pub fn goal_reminder_output(exe: &str, st: &SessionState) -> String {
    let text = match st.goal_state() {
        Goal::Set(goal) => goal_check(exe, goal),
        Goal::Unset => format!(
            "This session has no goal on the claudash dashboard yet. Set one now (one sentence, what you're working towards):\n\
             \"{exe}\" relay describe --goal \"<one sentence>\"\n\
             Give long jobs one too: \"{exe}\" relay run --title \"<short title>\" --goal \"<one sentence>\" -- <command>."
        ),
    };
    serde_json::json!({"hookSpecificOutput": {"hookEventName": "UserPromptSubmit", "additionalContext": text}}).to_string()
}

/// SessionStart's stdout: `additionalContext` for the agent. A session that
/// already has a goal (resumed, or compacted) is also shown it: after a
/// compaction the agent has lost track of what it said.
pub fn session_start_output(exe: &str, st: &SessionState) -> String {
    let mut text = describe_prompt(exe);
    if let Goal::Set(goal) = st.goal_state() {
        text.push('\n');
        text.push_str(&goal_check(exe, goal));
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
    truncate(&parts.join(" "), SUMMARY_LEN)
}

fn now_ms() -> u64 {
    SystemTime::now().duration_since(UNIX_EPOCH).unwrap_or_default().as_millis() as u64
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

/// `export CLAUDASH_OWNER=…` in a form both bash and Claude Code's PowerShell
/// import accept (a plain assignment when the value is simple).
pub fn env_export(name: &str, value: &str) -> String {
    let simple = value.chars().all(|c| c.is_ascii_alphanumeric() || "._-/:@".contains(c));
    if simple { format!("export {name}={value}") } else { format!("export {name}='{}'", value.replace('\'', "'\\''")) }
}

/// A Notification's `notification_type`. Older versions have none: guessed
/// from the text.
fn notification_kind(p: &Value) -> String {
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
                "permission_prompt" | "elicitation_dialog" | "elicitation_url_dialog" | "agent_needs_input" => {
                    report(StateTo::Session, Level::Warn, R::NeedsInput, reason)
                }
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
    let owner = env_owner.filter(|o| *o != session && !o.to_string().starts_with(&format!("{session}/")));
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
    let here_run = agent_run.clone().unwrap_or_else(|| session.clone()).to_string();
    let ev = HookEvent::parse(event);
    let starting = ev == Some(HookEvent::SessionStart);
    let mut where_attrs = None;
    if let Some(cwd) = s(p, "cwd")
        && (starting || st.last_cwd.get(&here_run).map(String::as_str) != Some(cwd))
    {
        st.last_cwd.insert(here_run, cwd.to_owned());
        let mut a = project_of(cwd).map(|pr| pr.attrs()).unwrap_or_else(project::cleared_attrs);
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
            for k in ["cwd", "model", "transcript_path", "source", "permission_mode", "agent_type", "session_title"] {
                if let Some(v) = s(p, k) {
                    attrs.insert(k.into(), v.into());
                }
            }
            let title = s(p, "session_title").map(str::to_owned);
            st.titled |= title.is_some();
            // Waiting for you, not working: a fresh session hasn't been given
            // anything (no turn ended yet); a resumed one picks up where it was.
            let source = s(p, "source").unwrap_or("startup");
            if matches!(source, "startup" | "clear") {
                attrs.insert(keys::CLAUDE_TURN_ENDED.into(), false.into());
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
            // A command the agent runs in the background: Claude Code wakes the
            // agent when it exits, so a `relay run` it starts is awaited.
            if agent.is_none() && let Some(cmd) = background_command(p) {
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
            let mut attrs = Attrs::new();
            attrs.insert(keys::CLAUDE_TURN_ENDED.into(), true.into());
            msgs.push(to_session(Level::Info, Body::Run(RunMeta { title: None, attrs, expect: None, silent_after: None })));
        }
        HookEvent::SubagentStart => {
            if let Some(r) = &agent_run {
                let mut attrs = Attrs::new();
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

/// The only environment variables a hook reads for session links. The
/// environment also holds the user's email, account ids and tokens:
/// nothing outside this list is ever read for sending.
pub const LINK_ENV_VARS: [&str; 7] = [
    "CLAUDE_CODE_REMOTE",
    "CLAUDE_CODE_REMOTE_SESSION_ID",
    "CLAUDE_CODE_BRIDGE_SESSION_ID",
    "CLAUDE_CODE_ENTRYPOINT",
    "CLAUDE_CODE_HOST_SESSION_ID",
    // Where the CLI's session registry is (paths only; never sent).
    "CLAUDE_PID",
    "CLAUDE_CONFIG_DIR",
];

/// The two fields used from the CLI's live session registry entry,
/// `<claude dir>/sessions/<pid>.json` (undocumented). Serde reads only
/// these; the file's other fields aren't kept.
#[derive(Deserialize)]
struct SessionRegistry {
    #[serde(rename = "sessionId")]
    session_id: String,
    /// The Remote Control id, `session_…` (or `cse_…`); `null` while disconnected.
    #[serde(rename = "bridgeSessionId", default)]
    bridge: Option<String>,
}

/// Longest id suffix the Claude app accepts in a `claude.ai/code/` link.
const MAX_BRIDGE_ID: usize = 64;

/// A Remote Control id in URL form, `session_<id>`, from `session_…` or
/// `cse_…`, if it's well formed (`[A-Za-z0-9_]{1,64}` after the prefix).
pub fn bridge_url_id(raw: &str) -> Option<String> {
    let rest = raw.strip_prefix("session_").or_else(|| raw.strip_prefix("cse_"))?;
    let ok = (1..=MAX_BRIDGE_ID).contains(&rest.len()) && rest.chars().all(|c| c.is_ascii_alphanumeric() || c == '_');
    ok.then(|| format!("session_{rest}"))
}

/// This session's Remote Control id from the CLI's registry in
/// `sessions_dir`: the `$CLAUDE_PID` entry if it's this session's, else any
/// `*.json` entry that is. `None` if disconnected or not found.
pub fn registry_bridge(sessions_dir: &Path, pid: Option<&str>, session_id: &str) -> Option<String> {
    let read = |p: &Path| -> Option<SessionRegistry> { serde_json::from_slice(&fs::read(p).ok()?).ok() };
    let mine = |r: &SessionRegistry| r.session_id == session_id;
    let by_pid = pid
        .filter(|p| !p.is_empty() && p.bytes().all(|b| b.is_ascii_digit()))
        .and_then(|p| read(&sessions_dir.join(format!("{p}.json"))))
        .filter(mine);
    let entry = match by_pid {
        Some(e) => e,
        None => fs::read_dir(sessions_dir)
            .ok()?
            .filter_map(Result::ok)
            .map(|e| e.path())
            .filter(|p| p.extension().is_some_and(|x| x == "json"))
            .filter_map(|p| read(&p))
            .find(mine)?,
    };
    entry.bridge.as_deref().and_then(bridge_url_id)
}

/// What the allowlisted variables say about where the session runs.
#[derive(Debug, Clone, Default, PartialEq)]
pub struct LinkEnv {
    /// `CLAUDE_CODE_REMOTE=true`: a cloud session.
    pub remote: bool,
    /// `CLAUDE_CODE_REMOTE_SESSION_ID` (cloud, `cse_…`).
    pub remote_session: Option<String>,
    /// `CLAUDE_CODE_BRIDGE_SESSION_ID` (Remote Control, while connected).
    pub bridge_session: Option<String>,
    /// `CLAUDE_CODE_ENTRYPOINT` (undocumented): `cli`, `claude-desktop`, …
    pub entrypoint: Option<String>,
    /// `CLAUDE_CODE_HOST_SESSION_ID` (undocumented): the desktop app's own
    /// id for the session, `local_…`.
    pub host_session: Option<String>,
    /// `CLAUDE_PID`: names this session's registry entry.
    pub claude_pid: Option<String>,
    /// `CLAUDE_CONFIG_DIR`, if Claude Code's directory isn't `~/.claude`.
    pub config_dir: Option<String>,
    /// The Remote Control id from the CLI's registry ([`registry_bridge`]),
    /// for desktop sessions, where `CLAUDE_CODE_BRIDGE_SESSION_ID` isn't set.
    pub registry_bridge: Option<String>,
}

impl LinkEnv {
    pub fn from_env(env: &dyn Env) -> Self {
        let [remote, remote_session, bridge_session, entrypoint, host_session, claude_pid, config_dir] =
            LINK_ENV_VARS.map(|k| env.var(k));
        Self {
            remote: remote.is_some_and(|v| v.eq_ignore_ascii_case("true") || v == "1"),
            remote_session,
            bridge_session,
            entrypoint,
            host_session,
            claude_pid,
            config_dir,
            registry_bridge: None,
        }
    }

    /// Claude Code's session registry folder.
    pub fn sessions_dir(&self) -> Option<PathBuf> {
        let base = match &self.config_dir {
            Some(d) => PathBuf::from(d),
            None => dirs::home_dir()?.join(".claude"),
        };
        Some(base.join("sessions"))
    }

    /// Fill in [`Self::registry_bridge`] for `session_id` (about 0.1 ms).
    pub fn with_registry(mut self, session_id: &str) -> Self {
        self.registry_bridge =
            self.sessions_dir().and_then(|d| registry_bridge(&d, self.claude_pid.as_deref(), session_id));
        self
    }

    /// `claude://code/continue?session=local_…`: opens the session in the
    /// desktop app (the app accepts `local_` followed by letters, digits and `-`).
    pub fn app_url(&self) -> Option<String> {
        let id = self.host_session.as_deref()?;
        let rest = id.strip_prefix("local_")?;
        let safe = !rest.is_empty() && rest.chars().all(|c| c.is_ascii_alphanumeric() || c == '-');
        safe.then(|| format!("claude://code/continue?session={id}"))
    }

    /// `https://claude.ai/code/session_…`, if the session can be opened there.
    pub fn url(&self) -> Option<String> {
        let id = match (&self.remote_session, &self.bridge_session, &self.registry_bridge) {
            (Some(r), _, _) => match r.strip_prefix("cse_") {
                Some(rest) => format!("session_{rest}"),
                None => r.clone(),
            },
            (None, Some(b), _) => b.clone(),
            // Already checked and in `session_…` form.
            (None, None, Some(g)) => g.clone(),
            (None, None, None) => return None,
        };
        let safe = id.chars().all(|c| c.is_ascii_alphanumeric() || c == '_' || c == '-');
        safe.then(|| format!("https://claude.ai/code/{id}"))
    }

    pub fn surface(&self) -> Option<String> {
        if self.remote || self.remote_session.is_some() {
            Some("cloud".into())
        } else if self.bridge_session.is_some() || self.registry_bridge.is_some() {
            Some("remote_control".into())
        } else {
            self.entrypoint.clone()
        }
    }
}

/// `run` meta for the session when its link attrs (`claude_url`,
/// `claude_surface`, `claude_title`, `claude_resume`) changed since the
/// last hook. `claude_url` goes `null` when Remote Control disconnects.
pub fn link_update(p: &Value, st: &mut SessionState, link: &LinkEnv, env_owner: Option<RunRef>) -> Option<Message> {
    let session_id = s(p, "session_id")?;
    let session = ident::run_ref(SOURCE, session_id);
    let owner = env_owner.filter(|o| *o != session && !o.to_string().starts_with(&format!("{session}/")));
    let mut want = Attrs::new();
    want.insert(keys::CLAUDE_URL.into(), link.url().map_or(Value::Null, Value::from));
    want.insert(keys::CLAUDE_APP_URL.into(), link.app_url().map_or(Value::Null, Value::from));
    // Which machine the session is on: the app link only opens there.
    want.insert("host".into(), ident::host().into());
    if let Some(sfc) = link.surface() {
        want.insert(keys::CLAUDE_SURFACE.into(), sfc.into());
    }
    if let Some(t) = s(p, "session_title") {
        want.insert(keys::CLAUDE_TITLE.into(), t.into());
    }
    want.insert(keys::CLAUDE_RESUME.into(), format!("claude --resume {session_id}").into());
    let mut changed = Attrs::new();
    for (k, v) in want {
        // Never sent counts as null, so a missing url isn't sent as null first.
        let last = st.links.get(&k).cloned().unwrap_or(Value::Null);
        if last != v {
            st.links.insert(k.clone(), v.clone());
            changed.insert(k, v);
        }
    }
    if changed.is_empty() {
        return None;
    }
    Some(ident::message(session, owner, Level::Info, Body::Run(RunMeta { title: None, attrs: changed, expect: None, silent_after: None })))
}

fn state_path(state_dir: &Path, session: &str) -> PathBuf {
    let safe: String = session.chars().map(|c| if c.is_ascii_alphanumeric() || c == '-' || c == '_' { c } else { '_' }).collect();
    state_dir.join("claude").join(format!("{safe}.json"))
}

/// Runs `f` on the session's state with the state file locked.
fn with_session_state<T>(state_dir: &Path, session: &str, f: impl FnOnce(&mut SessionState) -> T) -> anyhow::Result<T> {
    let path = state_path(state_dir, session);
    fs::create_dir_all(path.parent().expect("parent"))?;
    let lock = OpenOptions::new().create(true).truncate(false).write(true).open(path.with_extension("lock"))?;
    lock.lock()?;
    let mut st: SessionState = fs::read(&path).ok().and_then(|b| serde_json::from_slice(&b).ok()).unwrap_or_default();
    let before = st.clone();
    let r = f(&mut st);
    if st != before {
        let tmp = path.with_extension("tmp");
        fs::write(&tmp, serde_json::to_vec(&st)?)?;
        fs::rename(&tmp, &path)?;
    }
    drop(lock);
    Ok(r)
}

/// `relay describe` gave the session a title: prompts no longer set it.
/// `relay describe` set the session's title and/or goal: prompts no longer
/// set the title, and the goal reminder stops.
pub fn mark_described(state_dir: &Path, session: &str, title: bool, goal: Option<&str>) -> anyhow::Result<()> {
    with_session_state(state_dir, session, |st| {
        st.titled |= title;
        if let Some(g) = goal {
            st.set_goal(g);
        }
    })
}

/// Did `session` start a background command in the last minute that ran
/// this one? `needles`: what such a command would contain (`relay run`,
/// the program or script name). Read without the lock (a quick look).
pub fn launched_in_background(state_dir: &Path, session: &str, needles: &[String], now: u64) -> bool {
    let Some(st) = fs::read(state_path(state_dir, session)).ok().and_then(|b| serde_json::from_slice::<SessionState>(&b).ok())
    else {
        return false;
    };
    st.background.iter().any(|b| {
        now.saturating_sub(b.at_ms) < BACKGROUND_WINDOW_MS && needles.iter().any(|n| !n.is_empty() && b.command.contains(n.as_str()))
    })
}

fn append_env_line(env_file: &Path, line: &str) -> std::io::Result<()> {
    let existing = fs::read_to_string(env_file).unwrap_or_default();
    if existing.lines().any(|l| l.trim() == line) {
        return Ok(());
    }
    let mut f = OpenOptions::new().create(true).append(true).open(env_file)?;
    let sep = if existing.is_empty() || existing.ends_with('\n') { "" } else { "\n" };
    writeln!(f, "{sep}{line}")
}

/// Tries a direct POST of the messages (no `seq`: a one-shot send needs no
/// dedupe). Returns whether the server accepted them.
fn post_direct(ctx: &Ctx, relay_id: &str, msgs: &[Message], budget: Duration) -> bool {
    let batch = Batch {
        v: PROTOCOL_VERSION,
        origin: Some(ident::origin(&format!("{relay_id}.direct"))),
        messages: msgs.to_vec(),
    };
    let Ok(body) = serde_json::to_vec(&Request::Command(Command::Ingest(batch))) else { return false };
    match rawhttp::post_json(&ctx.server, "/api/v1/rpc", ctx.token.as_deref(), &body, budget) {
        Ok((_, body)) => matches!(serde_json::from_slice(&body), Ok(Response::Ok(Reply::Ingested { .. }))),
        Err(_) => false,
    }
}

/// Delivers messages from a short-lived command: the daemon's queue if a
/// daemon is running, else a direct POST, else the queue (for a daemon
/// that starts later). Returns how they went.
pub fn deliver_quick(ctx: &Ctx, msgs: &[Message], budget: Duration) -> anyhow::Result<&'static str> {
    if msgs.is_empty() {
        return Ok("nothing to send");
    }
    let queue = ctx.queue_dir();
    if ctx.daemon_running() {
        enqueue(&queue, msgs)?;
        return Ok("queued for the daemon");
    }
    // The server just failed us: don't spend the budget again for a while.
    let memo = ctx.state_dir.join("direct-down");
    let recently_down = fs::metadata(&memo)
        .and_then(|m| m.modified())
        .is_ok_and(|t| t.elapsed().unwrap_or_default() < DOWN_MEMO);
    if recently_down {
        enqueue(&queue, msgs)?;
        return Ok("queued (the server was unreachable moments ago)");
    }
    // Queued messages go first, so states arrive in order.
    let Some(_lock) = context::try_lock_queue(&queue) else {
        enqueue(&queue, msgs)?;
        return Ok("queued (another process is sending the queue)");
    };
    let mut files = Vec::new();
    let mut all = Vec::new();
    for f in context::queued_files(&queue) {
        if all.len() >= MAX_DIRECT_BACKLOG {
            break;
        }
        if let Ok(text) = fs::read_to_string(&f) {
            all.extend(text.lines().filter_map(|l| serde_json::from_str::<Message>(l).ok()));
            files.push(f);
        }
    }
    all.extend_from_slice(msgs);
    let relay_id = ctx.relay_id()?;
    if post_direct(ctx, &relay_id, &all, budget) {
        for f in files {
            let _ = fs::remove_file(f);
        }
        let _ = fs::remove_file(&memo);
        return Ok("sent");
    }
    let _ = fs::write(&memo, b"");
    enqueue(&queue, msgs)?;
    Ok("queued (no daemon running and the server didn't answer in time)")
}

fn log_error(state_dir: &Path, event: &str, e: &anyhow::Error) {
    let _ = fs::create_dir_all(state_dir);
    if let Ok(mut f) = OpenOptions::new().create(true).append(true).open(state_dir.join("hook-errors.log")) {
        let _ = writeln!(f, "{} {event}: {e:#}", jiff::Timestamp::now());
    }
}

fn run_hook(ctx: &Ctx, event: &str, env: &dyn Env, stdin: &mut dyn Read) -> anyhow::Result<()> {
    let mut raw = Vec::new();
    stdin.take(MAX_STDIN).read_to_end(&mut raw)?;
    let payload: Value = serde_json::from_slice(&raw)?;
    let event = s(&payload, "hook_event_name").unwrap_or(event).to_owned();
    let Some(session) = s(&payload, "session_id").map(str::to_owned) else { return Ok(()) };
    let env_owner = env.var("CLAUDASH_OWNER").and_then(|o| o.parse().ok());
    let cache = ctx.state_dir.join("projects-v2.json");
    let project_dir = env.var("CLAUDE_PROJECT_DIR").map(PathBuf::from);
    let mut project_of = |cwd: &str| {
        project::for_session(Path::new(cwd), project_dir.as_deref(), &mut |d| project::detect_persisted(&cache, d))
    };
    let link = LinkEnv::from_env(env).with_registry(&session);
    let exe = || std::env::current_exe().map(|p| p.display().to_string().replace('\\', "/")).unwrap_or_else(|_| "claudash".into());
    let out = with_session_state(&ctx.state_dir, &session, |st| {
        let transcript = s(&payload, "transcript_path").map(PathBuf::from);
        let mut read_meta = |a: &str| transcript.as_deref().and_then(|t| read_agent_meta(t, a));
        let agents = agent_updates(&event, &payload, st, &mut read_meta);
        let mut find_app = || {
            link.host_session.as_deref().and_then(|h| {
                crate::appsync::app_session_file(h, dirs::data_local_dir().as_deref(), dirs::data_dir().as_deref())
            })
        };
        let app_title = app_title_update(&payload, st, env_owner.clone(), &mut find_app);
        let mut out = map_hook(&event, &payload, st, env_owner.clone(), &mut project_of);
        out.messages.extend(agents);
        out.messages.extend(app_title);
        out.messages.extend(link_update(&payload, st, &link, env_owner));
        // The session itself (not a subagent): ask for a goal, or show it
        // its goal so it notices when the task moved on.
        let reply = match HookEvent::parse(&event) {
            Some(HookEvent::SessionStart) => Some(session_start_output(&exe(), st)),
            Some(HookEvent::UserPromptSubmit) if s(&payload, "agent_id").is_none() => Some(goal_reminder_output(&exe(), st)),
            _ => None,
        };
        (out, reply)
    })?;
    let (out, reply) = out;
    if let (Some(line), Some(file)) = (&out.env_line, env.var("CLAUDE_ENV_FILE")) {
        append_env_line(Path::new(&file), line)?;
    }
    if let Some(reply) = reply {
        println!("{reply}");
    }
    deliver_quick(ctx, &out.messages, DIRECT_BUDGET)?;
    // Chats archived in the Claude app: archived on the dashboard too.
    if let Err(e) = crate::appsync::sync(ctx, dirs::data_local_dir().as_deref(), dirs::data_dir().as_deref()) {
        log_error(&ctx.state_dir, "app archive sync", &e);
    }
    if HookEvent::parse(&event) == Some(HookEvent::SessionEnd) {
        let _ = fs::remove_file(state_path(&ctx.state_dir, &session));
        let _ = fs::remove_file(state_path(&ctx.state_dir, &session).with_extension("lock"));
    }
    Ok(())
}

/// `claudash relay hook <EventName>`: always succeeds.
pub fn hook(g: &crate::GlobalOpts, event: &str, stdin: &mut dyn Read) {
    hook_with(g, event, &ProcessEnv, stdin)
}

/// [`hook`] with an explicit environment.
pub fn hook_with(g: &crate::GlobalOpts, event: &str, env: &dyn Env, stdin: &mut dyn Read) {
    let ctx = match Ctx::load(g, env) {
        Ok(c) => c,
        Err(e) => {
            let fallback = crate::config::state_dir(g.state_dir.as_deref(), env, &Default::default());
            log_error(&fallback, event, &e);
            return;
        }
    };
    if let Err(e) = run_hook(&ctx, event, env, stdin) {
        log_error(&ctx.state_dir, event, &e);
    }
}


#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    fn map(event: &str, p: Value, st: &mut SessionState) -> HookOutput {
        map_hook(event, &p, st, None, &mut |_| None)
    }

    fn states(out: &HookOutput) -> Vec<(String, ReportedState, Option<String>, Level)> {
        out.messages
            .iter()
            .filter_map(|m| match &m.body {
                Body::State(s) => Some((m.run.to_string(), s.state, s.reason.clone(), m.level)),
                _ => None,
            })
            .collect()
    }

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
        assert_eq!(note("permission_prompt"), Some((Session, R::NeedsInput, Level::Warn, Some("m".into()))));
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
    fn goal_states() {
        let mut st = SessionState::default();
        assert_eq!(st.goal_state(), Goal::Unset);
        st.goal_set = true;
        assert_eq!(st.goal_state(), Goal::Set(None), "set before the text was kept");
        st.set_goal("ship it");
        assert_eq!(st.goal_state(), Goal::Set(Some("ship it")));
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

    fn links(out: Option<Message>) -> Option<Attrs> {
        out.map(|m| match m.body {
            Body::Run(r) => r.attrs,
            _ => panic!(),
        })
    }

    fn link_env(pairs: &[(&str, &str)]) -> LinkEnv {
        LinkEnv::from_env(&crate::config::tests::MapEnv::new(pairs))
    }

    #[test]
    fn session_links_cloud() {
        let mut st = SessionState::default();
        let env = link_env(&[("CLAUDE_CODE_REMOTE", "true"), ("CLAUDE_CODE_REMOTE_SESSION_ID", "cse_01AbC"), ("CLAUDE_CODE_ENTRYPOINT", "remote")]);
        let p = json!({"session_id":"s1","session_title":"Fix the bug"});
        let a = links(link_update(&p, &mut st, &env, None)).unwrap();
        assert_eq!(a[keys::CLAUDE_URL], "https://claude.ai/code/session_01AbC");
        assert_eq!(a[keys::CLAUDE_SURFACE], "cloud");
        assert_eq!(a[keys::CLAUDE_TITLE], "Fix the bug");
        assert_eq!(a[keys::CLAUDE_RESUME], "claude --resume s1");
        // nothing changed: nothing sent
        assert!(link_update(&json!({"session_id":"s1"}), &mut st, &env, None).is_none());
        // a new title
        let a = links(link_update(&json!({"session_id":"s1","session_title":"Renamed"}), &mut st, &env, None)).unwrap();
        assert_eq!(a.len(), 1);
        assert_eq!(a[keys::CLAUDE_TITLE], "Renamed");
    }

    #[test]
    fn session_links_remote_control_connect_and_disconnect() {
        let mut st = SessionState::default();
        let p = json!({"session_id":"s2"});
        let local = link_env(&[("CLAUDE_CODE_ENTRYPOINT", "cli")]);
        let a = links(link_update(&p, &mut st, &local, None)).unwrap();
        assert!(!a.contains_key(keys::CLAUDE_URL), "no url and none before: not sent");
        assert_eq!(a[keys::CLAUDE_SURFACE], "cli");
        let rc = link_env(&[("CLAUDE_CODE_ENTRYPOINT", "cli"), ("CLAUDE_CODE_BRIDGE_SESSION_ID", "session_xyz")]);
        let a = links(link_update(&p, &mut st, &rc, None)).unwrap();
        assert_eq!(a[keys::CLAUDE_URL], "https://claude.ai/code/session_xyz");
        assert_eq!(a[keys::CLAUDE_SURFACE], "remote_control");
        assert!(link_update(&p, &mut st, &rc, None).is_none());
        let a = links(link_update(&p, &mut st, &local, None)).unwrap();
        assert!(a[keys::CLAUDE_URL].is_null(), "disconnected: url removed");
        assert_eq!(a[keys::CLAUDE_SURFACE], "cli");
    }

    #[test]
    fn session_links_desktop_and_plain_cli() {
        let mut st = SessionState::default();
        let a = links(link_update(&json!({"session_id":"d"}), &mut st, &link_env(&[("CLAUDE_CODE_ENTRYPOINT", "claude-desktop")]), None)).unwrap();
        assert_eq!(a[keys::CLAUDE_SURFACE], "claude-desktop");
        assert!(!a.contains_key(keys::CLAUDE_URL));
        let mut st = SessionState::default();
        let a = links(link_update(&json!({"session_id":"c"}), &mut st, &LinkEnv::default(), None)).unwrap();
        assert_eq!(a.len(), 2, "only the resume command and the host: {a:?}");
        assert_eq!(a[keys::CLAUDE_RESUME], "claude --resume c");
        assert_eq!(a["host"], ident::host(), "the app link only opens on this machine");
        // a malformed id never makes a URL
        assert_eq!(link_env(&[("CLAUDE_CODE_BRIDGE_SESSION_ID", "x/../evil")]).url(), None);
    }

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
        hook("SubagentStart", "a8", &mut st, &mut read);
        let msgs = hook("PreToolUse", "a5", &mut st, &mut read);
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
        let done: Vec<String> = msgs
            .iter()
            .filter(|m| matches!(&m.body, Body::State(s) if s.state == ReportedState::Done))
            .map(|m| m.run.to_string())
            .collect();
        assert_eq!(done, vec!["claude-code/s/a8", "claude-code/s/a5"]);
        assert!(st.open_agents.is_empty());
        // ids that aren't letters and digits never reach a path
        assert_eq!(agent_meta_path(&transcript, "../x"), None);
    }

    #[test]
    fn the_app_title_wins_and_follows_renames_in_the_app() {
        let d = tempfile::tempdir().unwrap();
        let f = d.path().join("local_x.json");
        fs::write(&f, r#"{"title":"Coding agent dashboard","titleSource":"auto"}"#).unwrap();
        let p = json!({"session_id":"s","prompt":"wyd rn"});
        let mut st = SessionState::default();
        let mut find = || Some(f.clone());
        let title = |m: Option<Message>| match m.map(|m| m.body) {
            Some(Body::Run(r)) => r.title,
            _ => None,
        };
        assert_eq!(title(app_title_update(&p, &mut st, None, &mut find)).as_deref(), Some("Coding agent dashboard"));
        // unchanged file: nothing, and the first prompt doesn't take over
        assert!(app_title_update(&p, &mut st, None, &mut find).is_none());
        let out = map("UserPromptSubmit", p.clone(), &mut st);
        assert!(!out.messages.iter().any(|m| matches!(&m.body, Body::Run(r) if r.title.is_some())));
        // renamed in the app: sent again
        fs::write(&f, r#"{"title":"Build claudash","titleSource":"user"}"#).unwrap();
        let later = std::time::SystemTime::now() + Duration::from_secs(5);
        fs::File::options().write(true).open(&f).unwrap().set_modified(later).unwrap();
        assert_eq!(title(app_title_update(&p, &mut st, None, &mut find)).as_deref(), Some("Build claudash"));
        // no app file (CLI sessions): nothing
        let mut none = || None;
        assert!(app_title_update(&p, &mut SessionState::default(), None, &mut none).is_none());
    }

    #[test]
    fn bridge_ids_are_checked_and_normalized() {
        assert_eq!(bridge_url_id("session_01BjCt").as_deref(), Some("session_01BjCt"));
        assert_eq!(bridge_url_id("cse_01BjCt").as_deref(), Some("session_01BjCt"));
        for bad in ["", "session_", "01BjCt", "session_a-b", "session_../x", "cse_a b", &format!("session_{}", "x".repeat(65))] {
            assert_eq!(bridge_url_id(bad), None, "{bad}");
        }
    }

    #[test]
    fn remote_control_link_from_the_session_registry() {
        let d = tempfile::tempdir().unwrap();
        let sessions = d.path().join("sessions");
        fs::create_dir_all(&sessions).unwrap();
        let entry = |sid: &str, bridge: Value| json!({"pid": 1, "sessionId": sid, "cwd": "c:/x", "bridgeSessionId": bridge}).to_string();
        fs::write(sessions.join("111.json"), entry("mine", json!("session_01Ab"))).unwrap();
        fs::write(sessions.join("222.json"), entry("other", json!("session_99Zz"))).unwrap();
        fs::write(sessions.join("111.deadbeef.key"), "{\"sessionId\":\"mine\",\"bridgeSessionId\":\"session_KEY\"}").unwrap();
        // by $CLAUDE_PID
        assert_eq!(registry_bridge(&sessions, Some("111"), "mine").as_deref(), Some("session_01Ab"));
        // a pid whose entry is another session's: found by scanning instead
        assert_eq!(registry_bridge(&sessions, Some("222"), "mine").as_deref(), Some("session_01Ab"));
        assert_eq!(registry_bridge(&sessions, None, "mine").as_deref(), Some("session_01Ab"));
        assert_eq!(registry_bridge(&sessions, Some("../111"), "other").as_deref(), Some("session_99Zz"), "pid must be digits");
        assert_eq!(registry_bridge(&sessions, None, "nobody"), None);
        // disconnected (null), raw cse_, malformed
        fs::write(sessions.join("111.json"), entry("mine", Value::Null)).unwrap();
        assert_eq!(registry_bridge(&sessions, Some("111"), "mine"), None, ".key files are never read");
        fs::write(sessions.join("111.json"), entry("mine", json!("cse_01Ab"))).unwrap();
        assert_eq!(registry_bridge(&sessions, Some("111"), "mine").as_deref(), Some("session_01Ab"));
        fs::write(sessions.join("111.json"), entry("mine", json!("session_x\"><script>"))).unwrap();
        assert_eq!(registry_bridge(&sessions, Some("111"), "mine"), None);

        // into the session's links
        fs::write(sessions.join("111.json"), entry("mine", json!("session_01Ab"))).unwrap();
        let env = link_env(&[
            ("CLAUDE_CODE_ENTRYPOINT", "claude-desktop"),
            ("CLAUDE_PID", "111"),
            ("CLAUDE_CONFIG_DIR", d.path().to_str().unwrap()),
        ])
        .with_registry("mine");
        let mut st = SessionState::default();
        let a = links(link_update(&json!({"session_id":"mine"}), &mut st, &env, None)).unwrap();
        assert_eq!(a[keys::CLAUDE_URL], "https://claude.ai/code/session_01Ab");
        assert_eq!(a[keys::CLAUDE_SURFACE], "remote_control");
        // Remote Control turned off: the link goes away
        fs::write(sessions.join("111.json"), entry("mine", Value::Null)).unwrap();
        let env = env.with_registry("mine");
        let a = links(link_update(&json!({"session_id":"mine"}), &mut st, &env, None)).unwrap();
        assert!(a[keys::CLAUDE_URL].is_null());
    }

    #[test]
    fn desktop_app_link() {
        let mut st = SessionState::default();
        let env = link_env(&[("CLAUDE_CODE_ENTRYPOINT", "claude-desktop"), ("CLAUDE_CODE_HOST_SESSION_ID", "local_3da0-95fe")]);
        let a = links(link_update(&json!({"session_id":"d"}), &mut st, &env, None)).unwrap();
        assert_eq!(a[keys::CLAUDE_APP_URL], "claude://code/continue?session=local_3da0-95fe");
        for bad in ["3da0", "local_", "local_x&y=1", "local_../x"] {
            assert_eq!(link_env(&[("CLAUDE_CODE_HOST_SESSION_ID", bad)]).app_url(), None, "{bad}");
        }
    }

    #[test]
    fn the_first_prompt_titles_the_session_until_it_describes_itself() {
        assert_eq!(title_from_prompt("\n  fix the login bug \nmore detail").as_deref(), Some("fix the login bug"));
        assert_eq!(title_from_prompt(" \n "), None);
        let long = "x".repeat(100);
        assert_eq!(title_from_prompt(&long).unwrap().chars().count(), PROMPT_TITLE_LEN + 1, "shortened with …");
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
            let out: Value = serde_json::from_str(&session_start_output("C:/bin/claudash.exe", st)).unwrap();
            assert_eq!(out["hookSpecificOutput"]["hookEventName"], "SessionStart");
            out["hookSpecificOutput"]["additionalContext"].as_str().unwrap().to_owned()
        };
        let ctx = context(&SessionState::default());
        assert!(ctx.contains("\"C:/bin/claudash.exe\" relay describe --title"), "{ctx}");
        assert!(ctx.contains("--goal"));
        assert!(ctx.contains("relay run --title"), "long jobs too: {ctx}");
        assert!(!ctx.contains("claudash goal:"), "no goal yet: {ctx}");
        // Resumed or compacted with a goal: it's shown, to check it still holds.
        let st = SessionState { goal_set: true, goal: Some("Ship the dismiss menu".into()), ..Default::default() };
        assert!(context(&st).contains("claudash goal: \"Ship the dismiss menu\""), "{}", context(&st));
    }

    #[test]
    fn every_prompt_asks_for_a_goal_or_shows_the_current_one() {
        let context = |st: &SessionState| {
            let out: Value = serde_json::from_str(&goal_reminder_output("C:/bin/claudash.exe", st)).unwrap();
            assert_eq!(out["hookSpecificOutput"]["hookEventName"], "UserPromptSubmit");
            out["hookSpecificOutput"]["additionalContext"].as_str().unwrap().to_owned()
        };
        let ctx = context(&SessionState::default());
        assert!(ctx.contains("has no goal") && ctx.contains("\"C:/bin/claudash.exe\" relay describe --goal"), "{ctx}");
        // describe with a goal stores it (and stops the first-prompt title only if titled)
        let d = tempfile::tempdir().unwrap();
        mark_described(d.path(), "s1", false, Some("Fix the duplicate events")).unwrap();
        let st: SessionState = serde_json::from_slice(&fs::read(state_path(d.path(), "s1")).unwrap()).unwrap();
        assert!(st.goal_set && !st.titled);
        // Later prompts show it, with how to change it.
        let ctx = context(&st);
        assert!(ctx.contains("claudash goal: \"Fix the duplicate events\"") && ctx.contains("relay describe --goal"), "{ctx}");
        assert!(!ctx.contains("has no goal"));
        // A title-only describe keeps the goal.
        mark_described(d.path(), "s1", true, None).unwrap();
        let st: SessionState = serde_json::from_slice(&fs::read(state_path(d.path(), "s1")).unwrap()).unwrap();
        assert_eq!(st.goal.as_deref(), Some("Fix the duplicate events"));
        // Set before goals were stored: still asked to update, without the text.
        let old = SessionState { goal_set: true, ..Default::default() };
        assert!(context(&old).contains("claudash goal: set earlier"));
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

    #[test]
    fn session_start() {
        let mut st = SessionState::default();
        let p = json!({"session_id":"abc123","transcript_path":"/t.jsonl","cwd":"/w","hook_event_name":"SessionStart","source":"startup","model":"claude-opus-5"});
        let out = map_hook("SessionStart", &p, &mut st, Some("train/x".parse().unwrap()), &mut |_| Some(Project::fixed("github.com/me/w")));
        assert_eq!(out.env_line.as_deref(), Some("export CLAUDASH_OWNER=claude-code/abc123"));
        let Body::Run(meta) = &out.messages[0].body else { panic!() };
        assert_eq!(meta.attrs["model"], "claude-opus-5");
        assert_eq!(meta.attrs["cwd"], "/w");
        assert_eq!(meta.attrs["transcript_path"], "/t.jsonl");
        assert_eq!(out.messages[0].owner.as_ref().unwrap().to_string(), "train/x");
        // Waiting for its first prompt: idle, no turn ended yet, and a long expect
        // (no heartbeats), so it never shows as lost while it waits.
        assert_eq!(states(&out)[0].1, ReportedState::Idle);
        assert_eq!(meta.attrs[keys::CLAUDE_TURN_ENDED], false);
        assert_eq!(meta.expect, Some(AGENT_EXPECT.into()));
        // resumed: idle too; compacted (mid-session): no state change
        let resume = json!({"session_id":"abc123","cwd":"/w","hook_event_name":"SessionStart","source":"resume"});
        assert_eq!(states(&map_hook("SessionStart", &resume, &mut st, None, &mut |_| None))[0].1, ReportedState::Idle);
        let compact = json!({"session_id":"abc123","cwd":"/w","hook_event_name":"SessionStart","source":"compact"});
        assert!(states(&map_hook("SessionStart", &compact, &mut st, None, &mut |_| None)).is_empty());
        // a turn ends: idle, and now it waits for you
        let out = map("Stop", json!({"session_id":"abc123"}), &mut st);
        assert!(out.messages.iter().any(|m| matches!(&m.body, Body::Run(r) if r.attrs[keys::CLAUDE_TURN_ENDED] == true)));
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
        assert_eq!(states(&map("Notification", n, &mut st))[0].1, ReportedState::NeedsInput);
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
        let c = |subject: &str, resp: Value| {
            json!({"session_id":"s","tool_name":"TaskCreate","tool_input":{"subject":subject,"description":"d","activeForm":format!("{subject}ing")},"tool_response":resp})
        };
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

    #[test]
    fn env_lines() {
        assert_eq!(env_export("CLAUDASH_OWNER", "claude-code/8c1e-x"), "export CLAUDASH_OWNER=claude-code/8c1e-x");
        assert_eq!(env_export("X", "a b'c"), "export X='a b'\\''c'");
        let d = tempfile::tempdir().unwrap();
        let f = d.path().join("env");
        fs::write(&f, "export A=1").unwrap();
        append_env_line(&f, "export CLAUDASH_OWNER=claude-code/s").unwrap();
        append_env_line(&f, "export CLAUDASH_OWNER=claude-code/s").unwrap();
        assert_eq!(fs::read_to_string(&f).unwrap(), "export A=1\nexport CLAUDASH_OWNER=claude-code/s\n");
    }

    #[test]
    fn state_file_round_trip() {
        let d = tempfile::tempdir().unwrap();
        with_session_state(d.path(), "s/../x", |st| st.tool_calls = 5).unwrap();
        let n = with_session_state(d.path(), "s/../x", |st| st.tool_calls).unwrap();
        assert_eq!(n, 5);
        assert!(state_path(d.path(), "s/../x").starts_with(d.path().join("claude")));
    }
}
