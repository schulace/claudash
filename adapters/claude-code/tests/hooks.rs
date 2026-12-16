//! The Claude Code adapter end to end: hooks against a fake server, and the
//! relay commands that look at the session they run in.

use clap::Parser;
use claudash_proto::FieldName;
use claudash_proto::ingest::{Body, Message, ReportedState, Scalar};
use claudash_relay::testkit::{Fake, TestEnv, for_run};
use claudash_relay::{GlobalOpts, RelayArgs};
use std::path::Path;
use std::time::{Duration, Instant};

fn hook_with(g: &GlobalOpts, event: &str, env: &TestEnv, stdin: &mut &[u8]) {
  claudash_claude_code::hook_with(g, event, env, stdin);
}

#[derive(Parser)]
struct Cli {
  #[command(flatten)]
  relay: RelayArgs,
}

fn global(state: &Path, server: &str) -> GlobalOpts {
  GlobalOpts { server: Some(server.into()), config: Some(state.join("relay.toml")), state_dir: Some(state.to_owned()) }
}

fn args(state: &Path, server: &str, rest: &[&str]) -> RelayArgs {
  let cfg = state.join("relay.toml").display().to_string();
  let st = state.display().to_string();
  let mut v = vec!["relay", "--server", server, "--state-dir", st.as_str(), "--config", cfg.as_str()];
  v.extend_from_slice(rest);
  Cli::parse_from(v).relay
}

/// The command line that runs one `child_*` test as a child program.
fn child(name: &str) -> Vec<String> {
  let exe = std::env::current_exe().unwrap().display().to_string();
  vec![exe, name.into(), "--exact".into(), "--nocapture".into(), "--test-threads=1".into(), "-q".into()]
}

fn field<'a>(m: &'a Message, k: &str) -> Option<&'a Scalar> {
  match &m.body {
    Body::Record(r) => r.fields.get(&FieldName::new(k).unwrap()),
    _ => None,
  }
}

fn states(msgs: &[&Message]) -> Vec<ReportedState> {
  msgs
    .iter()
    .filter_map(|m| match &m.body {
      Body::State(s) => Some(s.state),
      _ => None,
    })
    .collect()
}

fn dead_url() -> String {
  let l = std::net::TcpListener::bind("127.0.0.1:0").unwrap();
  let url = format!("http://{}", l.local_addr().unwrap());
  drop(l);
  url
}

/// A job for `relay run` (this test binary, run as a child under the relay).
#[test]
fn child_job() {
  if std::env::var_os("CLAUDASH_RELAY").is_none() {
    return;
  }
  println!("step=1");
  std::process::exit(0);
}

#[tokio::test(flavor = "multi_thread")]
async fn a_job_the_agent_started_in_the_background_is_awaited() {
  let fake = Fake::start().await;
  let d = tempfile::tempdir().unwrap();
  let g = global(d.path(), &fake.url);
  claudash_relay::agents::register(&[&claudash_claude_code::ClaudeCode]);
  // The agent runs `claudash relay run … -- train.py` as a background Bash command.
  let pre = serde_json::json!({"session_id": "s1", "hook_event_name": "PreToolUse", "tool_name": "Bash", "tool_use_id": "t1",
        "tool_input": {"command": "claudash relay run --title Train -- child", "run_in_background": true}})
  .to_string();
  hook_with(&g, "PreToolUse", &TestEnv::new(&[]), &mut pre.as_bytes());
  let awaited_attr = |name: &str| {
    let all = fake.accepted();
    for_run(&all, name).iter().find_map(|m| match &m.body {
      Body::Run(r) => r.attrs.get("awaited").cloned(),
      _ => None,
    })
  };
  let run = |name: &'static str, extra: &'static [&'static str], env: TestEnv| {
    let d = d.path().to_owned();
    let url = fake.url.clone();
    async move {
      let mut rest = vec!["run", "--source", "demo", "--run", name];
      rest.extend_from_slice(extra);
      rest.push("--");
      let cmd = child("child_job");
      rest.extend(cmd.iter().map(String::as_str));
      claudash_relay::execute(args(&d, &url, &rest), &env).await.unwrap()
    }
  };
  // In that session's shell, right after: awaited.
  run("bg", &[], TestEnv::new(&[("CLAUDE_CODE_SESSION_ID", "s1")])).await;
  assert_eq!(awaited_attr("demo/bg"), Some(serde_json::json!(true)));
  // A service never is; outside the session (no session id) nothing is said.
  run("svc", &["--service"], TestEnv::new(&[("CLAUDE_CODE_SESSION_ID", "s1")])).await;
  assert_eq!(awaited_attr("demo/svc"), Some(serde_json::json!(false)));
  run("plain", &[], TestEnv::new(&[])).await;
  assert_eq!(awaited_attr("demo/plain"), None);
  // A step inside another relay run isn't the agent's job.
  run("step", &[], TestEnv::new(&[("CLAUDE_CODE_SESSION_ID", "s1"), ("CLAUDASH_RUN", "demo/bg")])).await;
  assert_eq!(awaited_attr("demo/step"), None);
  // --awaited for a detached launch (no background task seen).
  run("detached", &["--awaited"], TestEnv::new(&[("CLAUDE_CODE_SESSION_ID", "s2")])).await;
  assert_eq!(awaited_attr("demo/detached"), Some(serde_json::json!(true)));
}

#[tokio::test(flavor = "multi_thread")]
async fn hook_posts_directly_and_fast() {
  let fake = Fake::start().await;
  let d = tempfile::tempdir().unwrap();
  let env_file = d.path().join("claude-env");
  let env = TestEnv::new(&[("CLAUDE_ENV_FILE", env_file.to_str().unwrap())]);
  let g = global(d.path(), &fake.url);
  // the session works in a checkout (no git binary: just the files)
  let repo = d.path().join("work").join("proj");
  std::fs::create_dir_all(repo.join(".git")).unwrap();
  std::fs::create_dir_all(repo.join("src")).unwrap();
  std::fs::write(repo.join(".git").join("config"), "[remote \"origin\"]\n\turl = git@github.com:Me/Proj.git\n").unwrap();
  let cwd = repo.join("src").display().to_string();
  let start = serde_json::json!({"session_id":"abc","transcript_path":"/t.jsonl","cwd":cwd,"hook_event_name":"SessionStart","source":"resume","model":"claude-opus-5"}).to_string();
  // warm up (first use creates the relay id, state dirs and project cache)
  hook_with(&g, "SessionStart", &env, &mut start.as_bytes());
  assert!(d.path().join("projects-v3.json").exists());
  let t = Instant::now();
  hook_with(&g, "SessionStart", &env, &mut start.as_bytes());
  let took = t.elapsed();
  eprintln!("hook took {took:?}");
  {
    use claudash_proto::api::attrs as keys;
    let msgs = fake.accepted();
    let meta = msgs
      .iter()
      .find_map(|m| match &m.body {
        Body::Run(r) if m.run.to_string() == "claude-code/abc" => Some(r.clone()),
        _ => None,
      })
      .expect("session meta");
    assert_eq!(meta.attrs[keys::PROJECT], "github.com/me/proj");
    assert_eq!(meta.attrs[keys::PROJECT_NAME], "proj");
    assert_eq!(meta.attrs[keys::PROJECT_ROOT], repo.display().to_string());
    assert_eq!(meta.attrs[keys::CWD], cwd);
  }
  assert!(took < Duration::from_millis(200), "hook took {took:?}");
  let todo = r#"{"session_id":"abc","hook_event_name":"PostToolUse","tool_name":"TodoWrite","tool_input":{"todos":[
        {"content":"a","status":"completed","activeForm":"Doing a"},{"content":"b","status":"in_progress","activeForm":"Doing b"}]},"tool_response":{}}"#;
  hook_with(&g, "PostToolUse", &env, &mut todo.as_bytes());
  let msgs = fake.accepted();
  let run = for_run(&msgs, "claude-code/abc");
  assert!(states(&run).contains(&ReportedState::Running));
  let t = run.iter().find(|m| field(m, "todo.total").is_some()).expect("todo record");
  assert_eq!(field(t, "todo.done"), Some(&Scalar::Num(1.0)));
  assert_eq!(field(t, "todo.current"), Some(&Scalar::Str("Doing b".into())));
  let envs = std::fs::read_to_string(&env_file).unwrap();
  assert_eq!(envs, "export CLAUDASH_OWNER=claude-code/abc\n");
  // garbage in: still fine, logged
  hook_with(&g, "Stop", &env, &mut "not json".as_bytes());
  assert!(std::fs::read_to_string(d.path().join("hook-errors.log")).unwrap().contains("Stop"));
}

/// Remote Control and the desktop app start sessions nobody types into:
/// those never reach the dashboard. The first prompt brings the run, with
/// what was known at the start.
#[tokio::test(flavor = "multi_thread")]
async fn a_session_without_a_prompt_sends_nothing() {
  let fake = Fake::start().await;
  let d = tempfile::tempdir().unwrap();
  let g = global(d.path(), &fake.url);
  let env = TestEnv::new(&[("CLAUDE_CODE_ENTRYPOINT", "cli")]);
  let hook = |session: &str, event: &str, extra: serde_json::Value| {
    let mut p = serde_json::json!({"session_id": session, "cwd": "/w", "hook_event_name": event});
    p.as_object_mut().unwrap().extend(extra.as_object().unwrap().clone());
    hook_with(&g, event, &env, &mut p.to_string().as_bytes());
  };
  for source in ["startup", "clear"] {
    hook(source, "SessionStart", serde_json::json!({"source": source, "model": "m"}));
    hook(source, "Notification", serde_json::json!({"notification_type": "idle_prompt", "message": "Claude is waiting for your input"}));
    hook(source, "SessionEnd", serde_json::json!({"reason": "other"}));
  }
  // an end with no start before it (seen live) has nothing to show either
  hook("ghost", "SessionEnd", serde_json::json!({"reason": "other"}));
  assert!(fake.accepted().is_empty(), "{:?}", fake.accepted());

  hook("used", "SessionStart", serde_json::json!({"source": "startup", "model": "m"}));
  assert!(fake.accepted().is_empty());
  hook("used", "UserPromptSubmit", serde_json::json!({"prompt": "Fix the login"}));
  let msgs = fake.accepted();
  let run = for_run(&msgs, "claude-code/used");
  assert_eq!(states(&run), vec![ReportedState::Idle, ReportedState::Running]);
  let Body::Run(first) = &run[0].body else { panic!("the start's metadata goes first: {:?}", run[0]) };
  assert_eq!(first.attrs[claudash_proto::api::attrs::AGENT], "m");
  assert!(run.iter().any(|m| matches!(&m.body, Body::Run(r) if r.title.as_deref() == Some("Fix the login"))));
  // sent once, and from here on as usual
  hook("used", "Stop", serde_json::json!({}));
  hook("used", "SessionEnd", serde_json::json!({"reason": "other"}));
  let msgs = fake.accepted();
  let want = vec![ReportedState::Idle, ReportedState::Running, ReportedState::Idle, ReportedState::Done];
  assert_eq!(states(&for_run(&msgs, "claude-code/used")), want);

  // resumed: it was used before
  hook("old", "SessionStart", serde_json::json!({"source": "resume"}));
  assert_eq!(states(&for_run(&fake.accepted(), "claude-code/old")), vec![ReportedState::Idle]);
}

#[tokio::test(flavor = "multi_thread")]
async fn hooks_send_their_backlog_first() {
  let fake = Fake::start().await;
  let d = tempfile::tempdir().unwrap();
  let env = TestEnv::new(&[]);
  let down = dead_url();
  let perm = r#"{"session_id":"o","hook_event_name":"PermissionRequest","tool_name":"Bash","tool_input":{"command":"rm x"}}"#;
  hook_with(&global(d.path(), &down), "PermissionRequest", &env, &mut perm.as_bytes());
  assert!(d.path().join("direct-down").exists());
  // within the memo window: queued without trying the server
  let t = Instant::now();
  let pre = r#"{"session_id":"o","hook_event_name":"PreToolUse","tool_name":"Bash","tool_input":{"command":"rm x"}}"#;
  hook_with(&global(d.path(), &fake.url), "PreToolUse", &env, &mut pre.as_bytes());
  assert!(t.elapsed() < Duration::from_millis(500), "{:?}", t.elapsed());
  assert!(fake.accepted().is_empty());
  assert_eq!(claudash_relay::context::queued_files(&d.path().join("queue")).len(), 2);
  // memo expired (simulated): the next hook sends the backlog first, in order
  std::fs::remove_file(d.path().join("direct-down")).unwrap();
  let stop = r#"{"session_id":"o","hook_event_name":"Stop"}"#;
  hook_with(&global(d.path(), &fake.url), "Stop", &env, &mut stop.as_bytes());
  let msgs = fake.accepted();
  assert_eq!(states(&for_run(&msgs, "claude-code/o")), vec![ReportedState::NeedsInput, ReportedState::Running, ReportedState::Idle]);
  assert!(claudash_relay::context::queued_files(&d.path().join("queue")).is_empty());
}

#[tokio::test(flavor = "multi_thread")]
async fn hooks_send_session_links_and_nothing_else_from_the_env() {
  let fake = Fake::start().await;
  let d = tempfile::tempdir().unwrap();
  let g = global(d.path(), &fake.url);
  let secrets = [
    ("CLAUDE_CODE_USER_EMAIL", "someone@example.invalid"),
    ("ANTHROPIC_API_KEY", "sk-ant-fake-0123456789"),
    ("CLAUDE_CODE_OAUTH_TOKEN", "oat-fake-token-abcdef"),
    ("CLAUDE_CODE_ORGANIZATION_UUID", "org-uuid-fake-42"),
  ];
  let mut pairs = vec![("CLAUDE_CODE_ENTRYPOINT", "cli"), ("CLAUDE_CODE_BRIDGE_SESSION_ID", "session_rc1")];
  pairs.extend(secrets);
  let env = TestEnv::new(&pairs);
  let start = r#"{"session_id":"link1","cwd":"/w","hook_event_name":"SessionStart","source":"startup","session_title":"Ship it"}"#;
  hook_with(&g, "SessionStart", &env, &mut start.as_bytes());
  // Remote Control disconnects
  let mut pairs: Vec<_> = pairs.into_iter().filter(|(k, _)| *k != "CLAUDE_CODE_BRIDGE_SESSION_ID").collect();
  pairs.push(("UNRELATED", "x"));
  let env = TestEnv::new(&pairs);
  let stop = r#"{"session_id":"link1","hook_event_name":"Stop"}"#;
  hook_with(&g, "Stop", &env, &mut stop.as_bytes());
  let msgs = fake.accepted();
  let metas: Vec<_> = for_run(&msgs, "claude-code/link1")
    .into_iter()
    .filter_map(|m| match &m.body {
      Body::Run(r) if r.attrs.contains_key("resume") || r.attrs.contains_key("session_url") => Some(r.attrs.clone()),
      _ => None,
    })
    .collect();
  assert_eq!(metas[0]["session_url"], "https://claude.ai/code/session_rc1");
  assert_eq!(metas[0]["surface"], "remote control");
  assert_eq!(metas[0]["session_title"], "Ship it");
  assert_eq!(metas[0]["resume"], "claude --resume link1");
  assert!(metas[1]["session_url"].is_null());
  assert_eq!(metas[1]["surface"], "cli");
  // nothing else from the environment, anywhere in what went out
  let wire = serde_json::to_string(&fake.state.lock().unwrap().requests).unwrap();
  for (k, v) in secrets {
    assert!(!wire.contains(v) && !wire.contains(k), "{k} leaked");
  }
}
