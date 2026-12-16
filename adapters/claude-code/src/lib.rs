//! The Claude Code adapter (design §6.4), the reference one. `claudash
//! relay hook <EventName>` reads the hook JSON from stdin, maps it to
//! messages for the run `claude-code/<session_id>` (subagents:
//! `claude-code/<session_id>/<agent_id>`), and hands them to the daemon's
//! queue or straight to the server. It never fails the hook: every error
//! is logged to `<state>/hook-errors.log` and the exit code is 0. It prints
//! nothing on stdout, except at SessionStart and UserPromptSubmit: there it
//! prints `additionalContext` asking the agent to report a title and goal
//! (`claudash relay describe`).
//!
//! Per-session state (tool call count, the task list) lives in
//! `<state>/claude/<session_id>.json`, locked while a hook updates it.
//!
//! - [`events`]: the hook events and the hook → state table;
//! - [`hook`]: what each hook sends ([`hook::map_hook`]), and the text shown to the agent;
//! - [`subagents`]: subagent runs, from Claude Code's meta files;
//! - [`inbox`]: the session's inbox, registered for nudges from the relay daemon;
//! - [`links`]: where the session can be opened (claude.ai, the desktop app) and its title there;
//! - [`appsync`]: archiving chats archived in the Claude desktop app;
//! - [`install`]: `relay install-hooks`.

pub mod appsync;
pub mod events;
pub mod hook;
pub mod inbox;
pub mod install;
pub mod links;
pub mod subagents;

use claudash_proto::RunRef;
use claudash_relay::agents::{
  Adapter, DIRECT_BUDGET, Described, deliver_quick, exe, log_error, now_ms, remove_state, state_path, with_state,
};
use claudash_relay::config::{Env, ProcessEnv};
use claudash_relay::context::Ctx;
use claudash_relay::ident;
use claudash_relay::project;
use events::HookEvent;
use hook::{BACKGROUND_WINDOW_MS, SessionState, goal_reminder_output, map_hook, session_start_output};
use links::{LinkEnv, app_title_update, link_update};
use serde_json::Value;
use std::fs::{self, OpenOptions};
use std::io::{Read, Write};
use std::path::{Path, PathBuf};
use subagents::{agent_updates, read_agent_meta};

pub const SOURCE: &str = "claude-code";
/// The folder under the relay's state dir for session state files.
const STATE_DIR: &str = "claude";
const MAX_STDIN: u64 = 32 << 20;

fn s<'a>(v: &'a Value, key: &str) -> Option<&'a str> {
  v.get(key).and_then(Value::as_str).filter(|s| !s.is_empty())
}

/// The Claude Code session whose shell this runs in (`CLAUDE_CODE_SESSION_ID`).
pub fn session_from_env(env: &dyn Env) -> Option<RunRef> {
  env.var("CLAUDE_CODE_SESSION_ID").map(|id| ident::run_ref(SOURCE, &id))
}

/// Whether the chat this runs in has a title in the Claude desktop app
/// (`CLAUDE_CODE_HOST_SESSION_ID`): that one is shown, not `relay describe`'s.
pub fn has_app_title(env: &dyn Env) -> bool {
  env.var("CLAUDE_CODE_HOST_SESSION_ID").is_some_and(|h| {
    appsync::app_session_file(&h, dirs::data_local_dir().as_deref(), dirs::data_dir().as_deref())
      .and_then(|f| appsync::read_app_title(&f))
      .is_some()
  })
}

/// `relay describe` set the title, goal or agent name of `run`. For a
/// Claude Code session (not a subagent): prompts no longer set the title,
/// the goal reminder shows the new goal, and a SessionStart without a model
/// keeps the agent name. Other runs: nothing to do.
pub fn mark_described(state_dir: &Path, run: &RunRef, d: &Described) -> anyhow::Result<()> {
  if run.source.as_str() != SOURCE || run.run.as_str().contains('/') {
    return Ok(());
  }
  with_state(state_dir, STATE_DIR, run.run.as_str(), |st: &mut SessionState| {
    st.titled |= d.title;
    st.agent_named |= d.agent;
    if let Some(g) = d.goal {
      st.goal.set_to(g, now_ms());
    }
  })
}

/// Did the Claude Code session this runs in start a background command in
/// the last minute that ran this one? `needles`: what such a command would
/// contain (`relay run`, the program or script name). Read without the
/// lock (a quick look).
pub fn launched_in_background(env: &dyn Env, state_dir: &Path, needles: &[String], now: u64) -> bool {
  let Some(session) = env.var("CLAUDE_CODE_SESSION_ID") else { return false };
  let path = state_path(state_dir, STATE_DIR, &session);
  let Some(st) = fs::read(path).ok().and_then(|b| serde_json::from_slice::<SessionState>(&b).ok()) else {
    return false;
  };
  st.background
    .iter()
    .any(|b| now.saturating_sub(b.at_ms) < BACKGROUND_WINDOW_MS && needles.iter().any(|n| !n.is_empty() && b.command.contains(n.as_str())))
}

/// Is the Claude Code session this runs in still inside a foreground
/// Bash/PowerShell call that started this job (it contains all of
/// `needles` and began by `started_ms`)? Then the call's result shows the
/// agent how the job ended. Read without the lock (a quick look).
pub fn watching(env: &dyn Env, state_dir: &Path, needles: &[String], started_ms: u64) -> bool {
  let Some(session) = env.var("CLAUDE_CODE_SESSION_ID") else { return false };
  let path = state_path(state_dir, STATE_DIR, &session);
  let Some(st) = fs::read(path).ok().and_then(|b| serde_json::from_slice::<SessionState>(&b).ok()) else {
    return false;
  };
  st.foreground.values().any(|c| c.at_ms <= started_ms && !needles.is_empty() && needles.iter().all(|n| c.command.contains(n.as_str())))
}

/// `export CLAUDASH_OWNER=…` in a form both bash and Claude Code's PowerShell
/// import accept (a plain assignment when the value is simple).
pub fn env_export(name: &str, value: &str) -> String {
  let simple = value.chars().all(|c| c.is_ascii_alphanumeric() || "._-/:@".contains(c));
  if simple { format!("export {name}={value}") } else { format!("export {name}='{}'", value.replace('\'', "'\\''")) }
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

fn run_hook(ctx: &Ctx, event: &str, env: &dyn Env, stdin: &mut dyn Read) -> anyhow::Result<()> {
  let mut raw = Vec::new();
  stdin.take(MAX_STDIN).read_to_end(&mut raw)?;
  let payload: Value = serde_json::from_slice(&raw)?;
  let event = s(&payload, "hook_event_name").unwrap_or(event).to_owned();
  let Some(session) = s(&payload, "session_id").map(str::to_owned) else { return Ok(()) };
  let env_owner = env.var("CLAUDASH_OWNER").and_then(|o| o.parse().ok());
  // v3: worktrees without a remote resolve to their main checkout, so
  // answers cached by v2 (keyed by an unchanged config mtime) are stale.
  let cache = ctx.state_dir.join("projects-v3.json");
  let project_dir = env.var("CLAUDE_PROJECT_DIR").map(PathBuf::from);
  let mut project_of =
    |cwd: &str| project::for_session(Path::new(cwd), project_dir.as_deref(), &mut |d| project::detect_persisted(&cache, d));
  let link = LinkEnv::from_env(env).with_registry(&session);
  let out = with_state(&ctx.state_dir, STATE_DIR, &session, |st: &mut SessionState| {
    let unseen = *st == SessionState::default();
    let transcript = s(&payload, "transcript_path").map(PathBuf::from);
    let mut read_meta = |a: &str| transcript.as_deref().and_then(|t| read_agent_meta(t, a));
    let agents = agent_updates(&event, &payload, st, &mut read_meta);
    let mut find_app = || {
      link
        .host_session
        .as_deref()
        .and_then(|h| appsync::app_session_file(h, dirs::data_local_dir().as_deref(), dirs::data_dir().as_deref()))
    };
    let app_title = app_title_update(&payload, st, env_owner.clone(), &mut find_app);
    let mut out = map_hook(&event, &payload, st, env_owner.clone(), &mut project_of);
    out.messages.extend(agents);
    out.messages.extend(app_title);
    out.messages.extend(link_update(&payload, st, &link, env_owner));
    out.messages = st.hold_back(HookEvent::parse(&event), &payload, unseen, out.messages);
    // The session itself (not a subagent): ask for a goal, or show it
    // its goal so it notices when the task moved on.
    let reply = match HookEvent::parse(&event) {
      Some(HookEvent::SessionStart) => Some(session_start_output(&exe(), st, now_ms())),
      Some(HookEvent::UserPromptSubmit) if s(&payload, "agent_id").is_none() => {
        st.goal.note_user_prompt();
        Some(goal_reminder_output(&exe(), st, now_ms()))
      }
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
  // The session's inbox, for the daemon's nudges about its jobs.
  let run = claudash_relay::ident::run_ref(SOURCE, &session);
  if HookEvent::parse(&event) == Some(HookEvent::SessionEnd) {
    claudash_relay::nudge::unregister(&ctx.state_dir, &run);
  } else if let Some(address) = inbox::address(env) {
    claudash_relay::nudge::register(&ctx.state_dir, &run, SOURCE, address)?;
  }
  // Chats archived in the Claude app: archived on the dashboard too.
  if let Err(e) = appsync::sync(ctx, dirs::data_local_dir().as_deref(), dirs::data_dir().as_deref()) {
    log_error(&ctx.state_dir, "app archive sync", &e);
  }
  if HookEvent::parse(&event) == Some(HookEvent::SessionEnd) {
    remove_state(&ctx.state_dir, STATE_DIR, &session);
  }
  Ok(())
}

/// The adapter, as the relay sees it ([`claudash_relay::agents::register`]).
pub struct ClaudeCode;

impl Adapter for ClaudeCode {
  fn session_from_env(&self, env: &dyn Env) -> Option<RunRef> {
    session_from_env(env)
  }
  fn launched_in_background(&self, env: &dyn Env, state_dir: &Path, needles: &[String], now_ms: u64) -> bool {
    launched_in_background(env, state_dir, needles, now_ms)
  }
  fn watching(&self, env: &dyn Env, state_dir: &Path, needles: &[String], started_ms: u64) -> bool {
    watching(env, state_dir, needles, started_ms)
  }
  fn has_app_title(&self, env: &dyn Env) -> bool {
    has_app_title(env)
  }
  fn described(&self, state_dir: &Path, run: &RunRef, d: &Described) -> anyhow::Result<()> {
    mark_described(state_dir, run, d)
  }
  fn name(&self) -> &'static str {
    SOURCE
  }
  fn deliver(&self, address: &Value, text: &str) -> anyhow::Result<()> {
    inbox::deliver(address, text)
  }
}

/// Claude Code's `claudash relay` commands.
#[derive(clap::Subcommand, Debug)]
pub enum Cmd {
  /// Claude Code hook entry point: reads the hook JSON on stdin. Never fails.
  Hook {
    /// The hook event name, e.g. PreToolUse.
    event: String,
  },
  /// Add the claudash hooks to Claude Code's settings.json (shows a diff; writes with --yes).
  InstallHooks {
    /// Project directory (its .claude/settings.json). Default: the current directory.
    #[arg(long, conflicts_with = "user")]
    project: Option<PathBuf>,
    /// ~/.claude/settings.json instead.
    #[arg(long)]
    user: bool,
    /// Write the change.
    #[arg(long)]
    yes: bool,
    /// Command prefix for the hook entries. Default: this executable's path.
    #[arg(long)]
    command: Option<String>,
    /// Remove the claudash hooks instead (e.g. once the claudash plugin is
    /// installed, which brings its own).
    #[arg(long)]
    remove: bool,
  },
}

/// Runs one of [`Cmd`]; returns the exit code.
pub fn execute(g: &claudash_relay::GlobalOpts, cmd: Cmd) -> anyhow::Result<i32> {
  match cmd {
    Cmd::Hook { event } => {
      // Never fail the hook, not even on a bug.
      let _ = std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| hook(g, &event, &mut std::io::stdin().lock())));
      Ok(0)
    }
    Cmd::InstallHooks { project, user, yes, command, remove } => {
      install::install(project.as_deref(), user, yes, command.as_deref(), remove)?;
      Ok(0)
    }
  }
}

/// `claudash relay hook <EventName>`: always succeeds.
pub fn hook(g: &claudash_relay::GlobalOpts, event: &str, stdin: &mut dyn Read) {
  hook_with(g, event, &ProcessEnv, stdin)
}

/// [`hook`] with an explicit environment.
pub fn hook_with(g: &claudash_relay::GlobalOpts, event: &str, env: &dyn Env, stdin: &mut dyn Read) {
  let ctx = match Ctx::load(g, env) {
    Ok(c) => c,
    Err(e) => {
      let fallback = claudash_relay::config::state_dir(g.state_dir.as_deref(), env, &Default::default());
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
  fn describe_marks_only_claude_code_sessions() {
    let d = tempfile::tempdir().unwrap();
    let read = |s: &str| -> SessionState { serde_json::from_slice(&fs::read(state_path(d.path(), STATE_DIR, s)).unwrap()).unwrap() };
    let run = |r: &str| r.parse::<RunRef>().unwrap();
    mark_described(d.path(), &run("claude-code/s1"), &Described { goal: Some("Fix the duplicate events"), ..Default::default() }).unwrap();
    let st = read("s1");
    assert!(st.goal.set && !st.titled && !st.agent_named);
    // A title-only describe keeps the goal.
    mark_described(d.path(), &run("claude-code/s1"), &Described { title: true, agent: true, ..Default::default() }).unwrap();
    let st = read("s1");
    assert_eq!((st.goal.text.as_deref(), st.titled, st.agent_named), (Some("Fix the duplicate events"), true, true));
    // Subagents and other runs keep no state.
    mark_described(d.path(), &run("claude-code/s1/a1"), &Described { title: true, ..Default::default() }).unwrap();
    mark_described(d.path(), &run("train/x"), &Described { title: true, ..Default::default() }).unwrap();
    assert!(!state_path(d.path(), STATE_DIR, "s1_a1").exists() && !state_path(d.path(), STATE_DIR, "x").exists());
  }

  /// A job knows the agent saw it end while the foreground call that ran it
  /// is still open; not for a background call, nor once the call returned
  /// or the turn ended.
  #[test]
  fn a_foreground_call_watches_the_job_it_runs() {
    let d = tempfile::tempdir().unwrap();
    let env = claudash_relay::testkit::TestEnv::new(&[("CLAUDE_CODE_SESSION_ID", "s1")]);
    let mut st = SessionState::default();
    let call = |ev: &str, id: &str, cmd: &str, bg: bool| {
      serde_json::json!({"session_id":"s1","hook_event_name":ev,"tool_name":"Bash","tool_use_id":id,
        "tool_input":{"command":cmd,"run_in_background":bg}})
    };
    let hook = |st: &mut SessionState, p: Value| {
      let ev = p["hook_event_name"].as_str().unwrap().to_owned();
      map_hook(&ev, &p, st, None, &mut |_| None);
      fs::create_dir_all(d.path().join(STATE_DIR)).unwrap();
      fs::write(state_path(d.path(), STATE_DIR, "s1"), serde_json::to_vec(st).unwrap()).unwrap();
    };
    let needles = |t: &str| vec!["relay run".to_owned(), t.to_owned()];
    let later = now_ms() + 60_000;
    hook(&mut st, call("PreToolUse", "t1", "claudash relay run --title \"Train UNet\" -- python train.py", false));
    hook(&mut st, call("PreToolUse", "t2", "claudash relay run --title \"Eval\" -- python eval.py", true));
    assert!(watching(&env, d.path(), &needles("Train UNet"), later), "in the foreground, still running");
    assert!(!watching(&env, d.path(), &needles("Eval"), later), "a background call isn't waited on");
    assert!(!watching(&env, d.path(), &needles("Other job"), later), "another job");
    assert!(!watching(&env, d.path(), &needles("Train UNet"), 0), "a job older than the call");
    hook(&mut st, call("PostToolUse", "t1", "claudash relay run --title \"Train UNet\" -- python train.py", false));
    assert!(!watching(&env, d.path(), &needles("Train UNet"), later), "the call returned");
    hook(&mut st, call("PreToolUse", "t3", "claudash relay run --title \"Train UNet\" -- python train.py", false));
    hook(&mut st, serde_json::json!({"session_id":"s1","hook_event_name":"Stop"}));
    assert!(!watching(&env, d.path(), &needles("Train UNet"), later), "the turn ended");
  }

  #[test]
  fn session_from_the_environment() {
    let env = claudash_relay::testkit::TestEnv::new(&[("CLAUDE_CODE_SESSION_ID", "abc")]);
    assert_eq!(session_from_env(&env).map(|r| r.to_string()).as_deref(), Some("claude-code/abc"));
    assert_eq!(session_from_env(&claudash_relay::testkit::TestEnv::new(&[])), None);
  }
}
