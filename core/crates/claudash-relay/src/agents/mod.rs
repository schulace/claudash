//! Agent adapters. An adapter maps one coding agent's own events (hooks,
//! notifications, logs) to claudash messages for a run per session (and per
//! subagent):
//!
//! - run meta: `agent` (`true` or the agent's model), `session_url`,
//!   `session_title`, `resume`, `goal` (from `relay describe`), title, cwd
//!   and project;
//! - state reports: `running`, `idle` (with `turn_ended` once a turn ended),
//!   `needs_input`, `done`, `error`;
//! - `tool_use` events, one per tool call.
//!
//! Adapters live in their own crates (`adapters/<agent>/` in the repo;
//! `adapters/claude-code` is the reference one) and are linked into the
//! `claudash` binary, which [`register`]s them and adds their commands. What
//! lives here is shared by adapters: per-session state files, quick delivery
//! from a short-lived hook process, the goal reminder and first-prompt
//! titles; and [`Adapter`], what the rest of the relay asks of them.
//!
//! One adapter lives here, since it names no agent: [`http_inbox`], nudges
//! for any harness whose plugin listens on loopback HTTP.

pub mod http_inbox;

use crate::context::{self, Ctx, enqueue};
use crate::ident;
use crate::rawhttp;
use claudash_proto::api::{Command, Reply, Request, Response};
use claudash_proto::ingest::{Batch, Body, Message, ReportedState, StateChange};
use claudash_proto::{PROTOCOL_VERSION, RunRef};
use serde::de::DeserializeOwned;
use serde::{Deserialize, Serialize};
use std::fs::{self, OpenOptions};
use std::io::Write;
use std::path::{Path, PathBuf};
use std::sync::OnceLock;
use std::time::{Duration, SystemTime, UNIX_EPOCH};

/// What the relay asks of an agent adapter, beyond its own commands.
pub trait Adapter: Sync {
  /// The agent session whose shell this process runs in, from the
  /// environment the agent gives its commands (e.g. a session id variable).
  fn session_from_env(&self, env: &dyn crate::config::Env) -> Option<RunRef>;
  /// Did that session just start one of `needles` (`relay run`, the
  /// program's name) as a background task it will wait for?
  fn launched_in_background(&self, _env: &dyn crate::config::Env, _state_dir: &Path, _needles: &[String], _now_ms: u64) -> bool {
    false
  }
  /// Is the agent session whose shell this runs in waiting, right now, on a
  /// foreground call that started this (all of `needles` in its command,
  /// begun by `started_ms`)? Then it sees how the job ends in that call's
  /// result, and a failure needs no nudge.
  fn watching(&self, _env: &dyn crate::config::Env, _state_dir: &Path, _needles: &[String], _started_ms: u64) -> bool {
    false
  }
  /// The session has a title in the agent's own app, which wins over
  /// `relay describe --title`.
  fn has_app_title(&self, _env: &dyn crate::config::Env) -> bool {
    false
  }
  /// `relay describe` set these on `run` (any run: an adapter picks its own).
  fn described(&self, _state_dir: &Path, _run: &RunRef, _d: &Described) -> anyhow::Result<()> {
    Ok(())
  }
  /// The adapter's name, as its sessions' inboxes name it
  /// ([`crate::nudge::Inbox::adapter`]).
  fn name(&self) -> &'static str {
    ""
  }
  /// Puts `text` in front of the agent session whose inbox is at `address`
  /// (one the adapter registered). Blocking; may take up to a second or so.
  fn deliver(&self, _address: &serde_json::Value, _text: &str) -> anyhow::Result<()> {
    anyhow::bail!("this agent takes no messages")
  }
}

/// What `relay describe` set on a run.
#[derive(Debug, Clone, Copy, Default)]
pub struct Described<'a> {
  pub title: bool,
  pub goal: Option<&'a str>,
  pub agent: bool,
}

static ADAPTERS: OnceLock<&'static [&'static dyn Adapter]> = OnceLock::new();

/// Sets the adapters this binary has (once, at startup; later calls are ignored).
pub fn register(adapters: &'static [&'static dyn Adapter]) {
  let _ = ADAPTERS.set(adapters);
}

/// The registered adapters.
pub fn adapters() -> &'static [&'static dyn Adapter] {
  ADAPTERS.get().copied().unwrap_or(&[])
}

/// The agent session this process runs in, if any adapter knows it.
pub fn session_from_env(env: &dyn crate::config::Env) -> Option<RunRef> {
  adapters().iter().find_map(|a| a.session_from_env(env))
}

/// Time allowed for a direct POST when no daemon is running.
pub const DIRECT_BUDGET: Duration = Duration::from_millis(25);
/// After a failed direct POST, hooks queue without trying for this long.
const DOWN_MEMO: Duration = Duration::from_secs(5);
/// At most this many queued messages ride along with a direct POST.
const MAX_DIRECT_BACKLOG: usize = 500;

/// How often agent sessions and subagents are expected to send something.
/// They send no heartbeats, and a long turn (thinking, a big edit) can go
/// minutes without a tool call, so `lost` waits 3x this.
pub const AGENT_EXPECT: Duration = Duration::from_secs(30 * 60);

/// `s` on one line, at most `n` characters (then `…`).
pub fn truncate(s: &str, n: usize) -> String {
  let one_line: String = s.split_whitespace().collect::<Vec<_>>().join(" ");
  if one_line.chars().count() <= n {
    return one_line;
  }
  let mut t: String = one_line.chars().take(n).collect();
  t.push('…');
  t
}

pub fn state(st: ReportedState, reason: Option<String>) -> Body {
  Body::State(StateChange { state: st, reason })
}

pub fn now_ms() -> u64 {
  SystemTime::now().duration_since(UNIX_EPOCH).unwrap_or_default().as_millis() as u64
}

/// This binary's path, for commands shown to the agent.
pub fn exe() -> String {
  std::env::current_exe().map(|p| p.display().to_string().replace('\\', "/")).unwrap_or_else(|_| "claudash".into())
}

/// The owner for a session's messages: `$CLAUDASH_OWNER`, unless that is
/// the session itself or one of its subagents (the agent exports it for
/// its own shells).
pub fn owner_for(env_owner: Option<RunRef>, session: &RunRef) -> Option<RunRef> {
  env_owner.filter(|o| o != session && !o.to_string().starts_with(&format!("{session}/")))
}

/// Longest title taken from a prompt.
pub const PROMPT_TITLE_LEN: usize = 60;

/// The title a session gets from its first prompt until the agent describes
/// itself: the first non-empty line, shortened.
pub fn title_from_prompt(prompt: &str) -> Option<String> {
  let line = prompt.lines().map(str::trim).find(|l| !l.is_empty())?;
  Some(truncate(line, PROMPT_TITLE_LEN))
}

/// `<state>/<agent>/<session>.json`, with anything but letters, digits, `-`
/// and `_` in the session id replaced.
pub fn state_path(state_dir: &Path, agent: &str, session: &str) -> PathBuf {
  let safe: String = session.chars().map(|c| if c.is_ascii_alphanumeric() || c == '-' || c == '_' { c } else { '_' }).collect();
  state_dir.join(agent).join(format!("{safe}.json"))
}

/// Runs `f` on a session's state with its file ([`state_path`]) locked;
/// writes it back atomically if it changed.
pub fn with_state<S, T>(state_dir: &Path, agent: &str, session: &str, f: impl FnOnce(&mut S) -> T) -> anyhow::Result<T>
where
  S: Default + Clone + PartialEq + Serialize + DeserializeOwned,
{
  let path = state_path(state_dir, agent, session);
  fs::create_dir_all(path.parent().expect("parent"))?;
  let lock = OpenOptions::new().create(true).truncate(false).write(true).open(path.with_extension("lock"))?;
  lock.lock()?;
  let mut st: S = fs::read(&path).ok().and_then(|b| serde_json::from_slice(&b).ok()).unwrap_or_default();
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

/// Removes a session's state file and its lock.
pub fn remove_state(state_dir: &Path, agent: &str, session: &str) {
  let path = state_path(state_dir, agent, session);
  let _ = fs::remove_file(&path);
  let _ = fs::remove_file(path.with_extension("lock"));
}

/// Appends an error to `<state>/hook-errors.log` (hooks never fail).
pub fn log_error(state_dir: &Path, event: &str, e: &anyhow::Error) {
  let _ = fs::create_dir_all(state_dir);
  if let Ok(mut f) = OpenOptions::new().create(true).append(true).open(state_dir.join("hook-errors.log")) {
    let _ = writeln!(f, "{} {event}: {e:#}", jiff::Timestamp::now());
  }
}

/// Tries a direct POST of the messages (no `seq`: a one-shot send needs no
/// dedupe). Returns whether the server accepted them.
fn post_direct(ctx: &Ctx, relay_id: &str, msgs: &[Message], budget: Duration) -> bool {
  let batch = Batch { v: PROTOCOL_VERSION, origin: Some(ident::origin(&format!("{relay_id}.direct"))), messages: msgs.to_vec() };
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
  let recently_down = fs::metadata(&memo).and_then(|m| m.modified()).is_ok_and(|t| t.elapsed().unwrap_or_default() < DOWN_MEMO);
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

/// A session's goal on the dashboard.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Goal<'a> {
  /// `relay describe --goal` hasn't run: prompts ask for one.
  Unset,
  /// It has; the text is `None` for states stored before it was kept.
  /// Prompts show it back so the agent notices when the task moved on.
  Set(Option<&'a str>),
}

/// What a session's state file remembers about its goal (the field names
/// are those of the state files from before adapters).
#[derive(Debug, Clone, Default, PartialEq, Serialize, Deserialize)]
pub struct GoalTrack {
  /// `relay describe --goal` ran for the session.
  #[serde(rename = "goal_set", default)]
  pub set: bool,
  /// The goal it set (shown back to it with each prompt, so it notices
  /// when the task moved on). `None` for states from before this existed.
  #[serde(rename = "goal", default, skip_serializing_if = "Option::is_none")]
  pub text: Option<String>,
  /// When the goal was last set (unix ms). `None` for states from before
  /// this existed: the reminder then leaves out how old it is.
  #[serde(rename = "goal_at_ms", default, skip_serializing_if = "Option::is_none")]
  pub at_ms: Option<u64>,
  /// The user's prompts since the goal was last set. Shown in the
  /// reminder: a goal unchanged for many prompts is likely stale.
  #[serde(rename = "prompts_since_goal", default)]
  pub prompts: u32,
}

/// Longest goal shown back to the agent.
const GOAL_SHOWN_LEN: usize = 200;

/// "3 min", "2 h 5 min", "4 days": how long ago, for the goal reminder.
fn ago(ms: u64) -> String {
  let min = ms / 60_000;
  match min {
    0 => "under a minute".to_owned(),
    1..60 => format!("{min} min"),
    60..1440 if min.is_multiple_of(60) => format!("{} h", min / 60),
    60..1440 => format!("{} h {} min", min / 60, min % 60),
    1440..2880 => "1 day".to_owned(),
    _ => format!("{} days", min / 1440),
  }
}

impl GoalTrack {
  pub fn state(&self) -> Goal<'_> {
    match (self.set, self.text.as_deref()) {
      (false, _) => Goal::Unset,
      (true, text) => Goal::Set(text),
    }
  }

  /// `relay describe --goal` ran at `now`: Unset or Set → Set(goal), and
  /// its age starts over.
  pub fn set_to(&mut self, goal: &str, now: u64) {
    self.set = true;
    self.text = Some(goal.to_owned());
    self.at_ms = Some(now);
    self.prompts = 0;
  }

  /// A prompt from the user (not a subagent's): one more since the goal.
  pub fn note_user_prompt(&mut self) {
    self.prompts = self.prompts.saturating_add(1);
  }

  /// How old the goal is: "set 2 h 5 min ago; 6 user messages since". The
  /// count makes a stale goal hard to miss; a state from before goal ages
  /// were kept has no time.
  fn age(&self, now: u64) -> String {
    let n = self.prompts;
    let msgs = format!("{n} user message{} since", if n == 1 { "" } else { "s" });
    match self.at_ms {
      Some(at) => format!("set {} ago; {msgs}", ago(now.saturating_sub(at))),
      None => msgs,
    }
  }

  /// Once a goal is set: shows it, how long it has gone unchanged, and
  /// asks to update a stale one. A new message from the user is when the
  /// task tends to change.
  pub fn check(&self, exe: &str, now: u64) -> Option<String> {
    let Goal::Set(goal) = self.state() else { return None };
    let current = goal.map_or_else(|| "set earlier".to_owned(), |g| format!("\"{}\"", truncate(g, GOAL_SHOWN_LEN)));
    let age = self.age(now);
    Some(format!(
      "This session's claudash goal ({age}): {current}. If the task has moved on since then, update it \
       (it takes no time): \"{exe}\" relay describe --goal \"<one sentence>\". Otherwise ignore this."
    ))
  }

  /// With each user prompt: asks for a goal while there is none, else
  /// [`Self::check`].
  pub fn reminder(&self, exe: &str, now: u64) -> String {
    self.check(exe, now).unwrap_or_else(|| {
      format!(
        "This session has no goal on the claudash dashboard yet. Set one now (one sentence, what you're working towards):\n\
         \"{exe}\" relay describe --goal \"<one sentence>\" (add --agent \"<your model>\" --effort <level> if you know them)\n\
         Give long jobs one too: \"{exe}\" relay run --title \"<short title>\" --goal \"<one sentence>\" -- <command>."
      )
    })
  }
}

#[cfg(test)]
mod tests {
  use super::*;

  #[test]
  fn goal_states() {
    let mut g = GoalTrack::default();
    assert_eq!(g.state(), Goal::Unset);
    g.set = true;
    assert_eq!(g.state(), Goal::Set(None), "set before the text was kept");
    g.note_user_prompt();
    g.set_to("ship it", 5_000);
    assert_eq!(g.state(), Goal::Set(Some("ship it")));
    assert_eq!((g.at_ms, g.prompts), (Some(5_000), 0), "setting it restarts its age");
  }

  #[test]
  fn goal_ages_read_naturally() {
    assert_eq!(ago(30_000), "under a minute");
    assert_eq!(ago(3 * 60_000), "3 min");
    assert_eq!(ago(120 * 60_000), "2 h");
    assert_eq!(ago(125 * 60_000), "2 h 5 min");
    assert_eq!(ago(30 * 3_600_000), "1 day");
    assert_eq!(ago(4 * 86_400_000), "4 days");
  }

  #[test]
  fn first_prompt_titles() {
    assert_eq!(title_from_prompt("\n  fix the login bug \nmore detail").as_deref(), Some("fix the login bug"));
    assert_eq!(title_from_prompt(" \n "), None);
    let long = "x".repeat(100);
    assert_eq!(title_from_prompt(&long).unwrap().chars().count(), PROMPT_TITLE_LEN + 1, "shortened with …");
  }

  #[test]
  fn state_file_round_trip() {
    #[derive(Debug, Clone, Default, PartialEq, Serialize, Deserialize)]
    struct St {
      n: u32,
    }
    let d = tempfile::tempdir().unwrap();
    with_state(d.path(), "x", "s/../x", |st: &mut St| st.n = 5).unwrap();
    assert_eq!(with_state(d.path(), "x", "s/../x", |st: &mut St| st.n).unwrap(), 5);
    let path = state_path(d.path(), "x", "s/../x");
    assert!(path.starts_with(d.path().join("x")) && path.exists());
    remove_state(d.path(), "x", "s/../x");
    assert!(!path.exists());
  }
}
