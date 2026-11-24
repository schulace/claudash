//! End-to-end tests of the relay commands against a fake server.
//!
//! Wrapped child processes are this test binary itself: the `child_*`
//! tests do nothing in a normal run and act as a child program when
//! `CLAUDASH_RELAY` is set (which `claudash relay run` / `lock` export).

mod common;

use clap::Parser;
use common::{Fake, TestEnv, for_run, is_kind, summarize};
use claudash_proto::api::{Command, Request};
use claudash_proto::ingest::{Body, Level, Message, ReportedState, Scalar, StreamKind};
use claudash_proto::FieldName;
use claudash_relay::{GlobalOpts, RelayArgs};
use std::io::Write;
use std::path::{Path, PathBuf};
use std::time::{Duration, Instant};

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

fn exe() -> String {
    std::env::current_exe().unwrap().display().to_string()
}

/// The command line that runs one `child_*` test as a child program.
fn child(name: &str) -> Vec<String> {
    vec![exe(), name.into(), "--exact".into(), "--nocapture".into(), "--test-threads=1".into(), "-q".into()]
}

fn under_relay() -> bool {
    std::env::var_os("CLAUDASH_RELAY").is_some()
}

fn field<'a>(m: &'a Message, k: &str) -> Option<&'a Scalar> {
    match &m.body {
        Body::Record(r) => r.fields.get(&FieldName::new(k).unwrap()),
        _ => None,
    }
}

fn states(msgs: &[&Message]) -> Vec<ReportedState> {
    msgs.iter()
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

// ---------------------------------------------------------------- children

/// Under the outer relay: a line of its own, then a nested `relay run`
/// (in-process, the same code `claudash relay run` uses), then another line.
/// The fake server's url and the state dir come as extra (non-matching)
/// test-name filters, since the env is shared with parallel tests.
#[test]
fn child_nested_relay() {
    if !under_relay() {
        return;
    }
    let argv: Vec<String> = std::env::args().collect();
    let url = argv.iter().find(|a| a.starts_with("http://")).unwrap().clone();
    let state = PathBuf::from(argv.iter().find_map(|a| a.strip_prefix("state=")).unwrap());
    println!();
    println!("outer_before=1");
    let rt = tokio::runtime::Runtime::new().unwrap();
    let mut rest = vec!["run", "--source", "demo", "--run", "inner", "--expect", "1s", "--flush-timeout", "20s", "--"];
    let cmd = child("child_inner_loss");
    rest.extend(cmd.iter().map(String::as_str));
    // As `claudash relay run` would see it: the owner the outer relay exported.
    let owner = std::env::var("CLAUDASH_OWNER").unwrap();
    let env = TestEnv::new(&[("CLAUDASH_OWNER", owner.as_str())]);
    let code = rt.block_on(claudash_relay::execute(args(&state, &url, &rest), &env)).unwrap();
    println!("outer_after={code}");
    std::process::exit(0);
}

#[test]
fn child_inner_loss() {
    if !under_relay() {
        return;
    }
    println!();
    println!("inner_loss=0.5");
    std::process::exit(0);
}

#[test]
fn child_run_demo() {
    if !under_relay() {
        return;
    }
    let mut out = std::io::stdout();
    let mut err = std::io::stderr();
    // libtest may have printed "test … " without a newline.
    writeln!(out).unwrap();
    writeln!(out, "step=1 loss=0.5 owner_env={}", std::env::var("CLAUDASH_OWNER").unwrap_or_default()).unwrap();
    out.flush().unwrap();
    for i in 1..=10 {
        write!(err, "\rtrain: {:3}%|{:<10}| {i}/10 [00:00<00:01, 9.5it/s]", i * 10, "#".repeat(i)).unwrap();
        err.flush().unwrap();
        std::thread::sleep(Duration::from_millis(40));
    }
    writeln!(err).unwrap();
    writeln!(err, "ERROR boom").unwrap();
    writeln!(out, "done=true").unwrap();
    out.flush().unwrap();
    err.flush().unwrap();
    std::process::exit(3);
}

#[test]
fn child_lock_hold() {
    if !under_relay() {
        return;
    }
    println!();
    println!("phase=start");
    std::thread::sleep(Duration::from_millis(400));
    println!("phase=end");
    std::process::exit(0);
}

#[test]
fn child_sleep_long() {
    if !under_relay() {
        return;
    }
    println!();
    println!("phase=start");
    std::thread::sleep(Duration::from_secs(20));
    std::process::exit(0);
}

// ---------------------------------------------------------------- tests

#[tokio::test]
async fn send_goes_straight_to_the_server() {
    let fake = Fake::start().await;
    let d = tempfile::tempdir().unwrap();
    let env = TestEnv::new(&[("CLAUDASH_OWNER", "claude-code/s9")]);
    let code = claudash_relay::execute(args(d.path(), &fake.url, &["send", "--run", "t/a", "step=10", "loss=0.3", "msg=saved ckpt"]), &env).await.unwrap();
    assert_eq!(code, 0);
    let msgs = fake.accepted();
    assert_eq!(msgs.len(), 1, "{:#?}", summarize(&msgs));
    let m = &msgs[0];
    assert_eq!(m.run.to_string(), "t/a");
    assert_eq!(m.owner.as_ref().unwrap().to_string(), "claude-code/s9");
    assert_eq!(field(m, "step"), Some(&Scalar::Num(10.0)));
    let Body::Record(r) = &m.body else { panic!() };
    assert_eq!(r.msg.as_deref(), Some("saved ckpt"));
    assert_eq!(r.stream, Some(StreamKind::Cli));
    let reqs = fake.state.lock().unwrap().requests.clone();
    let Request::Command(Command::Ingest(b)) = &reqs[0] else { panic!() };
    assert!(b.origin.as_ref().unwrap().relay.ends_with(".direct"));
    assert_eq!(b.messages[0].seq, None, "one-shot sends carry no seq");
    // default run from CLAUDASH_RUN; missing run is an error
    let env = TestEnv::new(&[("CLAUDASH_RUN", "t/b")]);
    claudash_relay::execute(args(d.path(), &fake.url, &["send", "hello"]), &env).await.unwrap();
    assert_eq!(fake.accepted()[1].run.to_string(), "t/b");
    assert!(claudash_relay::execute(args(d.path(), &fake.url, &["send", "x=1"]), &TestEnv::new(&[])).await.is_err());
}

#[tokio::test(flavor = "multi_thread")]
async fn a_nested_relay_run_owns_its_output() {
    let fake = Fake::start().await;
    let d = tempfile::tempdir().unwrap();
    let inner_state = tempfile::tempdir().unwrap();
    let mut rest = vec!["run", "--source", "demo", "--run", "outer", "--expect", "1s", "--flush-timeout", "20s", "--"];
    let mut cmd = child("child_nested_relay");
    cmd.push(fake.url.clone());
    cmd.push(format!("state={}", inner_state.path().display()));
    rest.extend(cmd.iter().map(String::as_str));
    let code = claudash_relay::execute(args(d.path(), &fake.url, &rest), &TestEnv::new(&[])).await.unwrap();
    assert_eq!(code, 0);
    let all = fake.accepted();
    let dump = || summarize(&all);
    let outer = for_run(&all, "demo/outer");
    let inner = for_run(&all, "demo/inner");
    let has = |msgs: &[&Message], k: &str| msgs.iter().any(|m| field(m, k).is_some());
    assert!(has(&inner, "inner_loss"), "the inner run parses its command: {:#?}", dump());
    assert!(!has(&outer, "inner_loss"), "the outer run doesn't parse it again: {:#?}", dump());
    assert!(has(&outer, "outer_before") && has(&outer, "outer_after"), "the outer run's own lines: {:#?}", dump());
    assert!(inner.iter().all(|m| m.owner.as_ref().map(ToString::to_string).as_deref() == Some("demo/outer")), "nested under the outer run");
    // no marker bytes leak into anything recorded
    assert!(!format!("{:?}", outer).contains("claudash:"), "{:#?}", dump());
}

#[tokio::test(flavor = "multi_thread")]
async fn a_step_named_like_its_job_reports_as_its_child() {
    // A script named its GPU step after the minute, as the job was: the
    // step's exit used to end the job on the dashboard.
    let fake = Fake::start().await;
    let d = tempfile::tempdir().unwrap();
    let mut rest = vec!["run", "--source", "demo", "--run", "job-1123-2022", "--expect", "1s", "--flush-timeout", "20s", "--"];
    let cmd = child("child_inner_loss");
    rest.extend(cmd.iter().map(String::as_str));
    let env = TestEnv::new(&[("CLAUDASH_RUN", "demo/job-1123-2022"), ("CLAUDASH_OWNER", "demo/job-1123-2022")]);
    let code = claudash_relay::execute(args(d.path(), &fake.url, &rest), &env).await.unwrap();
    assert_eq!(code, 0);
    let all = fake.accepted();
    assert!(for_run(&all, "demo/job-1123-2022").is_empty(), "nothing reported as the job itself: {:#?}", summarize(&all));
    let step = for_run(&all, "demo/job-1123-2022/step");
    assert!(step.iter().any(|m| field(m, "inner_loss").is_some()), "{:#?}", summarize(&all));
    assert!(step.iter().all(|m| m.owner.as_ref().map(ToString::to_string).as_deref() == Some("demo/job-1123-2022")));
}

#[tokio::test(flavor = "multi_thread")]
async fn a_job_the_agent_started_in_the_background_is_awaited() {
    let fake = Fake::start().await;
    let d = tempfile::tempdir().unwrap();
    let g = global(d.path(), &fake.url);
    // The agent runs `claudash relay run … -- train.py` as a background Bash command.
    let pre = serde_json::json!({"session_id": "s1", "hook_event_name": "PreToolUse", "tool_name": "Bash", "tool_use_id": "t1",
        "tool_input": {"command": "claudash relay run --title Train -- child", "run_in_background": true}})
    .to_string();
    claudash_relay::hook::hook_with(&g, "PreToolUse", &TestEnv::new(&[]), &mut pre.as_bytes());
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
            let cmd = child("child_inner_loss");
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

#[tokio::test]
async fn run_takes_a_title_and_goal() {
    let fake = Fake::start().await;
    let d = tempfile::tempdir().unwrap();
    let mut rest = vec!["run", "--source", "demo", "--run", "g1", "--title", "Train v2", "--goal", "Beat the v1 F1 on the hard set", "--"];
    let cmd = child("child_inner_loss");
    rest.extend(cmd.iter().map(String::as_str));
    assert_eq!(claudash_relay::execute(args(d.path(), &fake.url, &rest), &TestEnv::new(&[])).await.unwrap(), 0);
    let all = fake.accepted();
    let msgs = for_run(&all, "demo/g1");
    let Body::Run(meta) = &msgs[0].body else { panic!("{:#?}", summarize(&all)) };
    assert_eq!(meta.title.as_deref(), Some("Train v2"));
    assert_eq!(meta.attrs["goal"], "Beat the v1 F1 on the hard set");
}

#[tokio::test]
async fn run_wraps_a_child() {
    let fake = Fake::start().await;
    let d = tempfile::tempdir().unwrap();
    let mut rest = vec!["run", "--source", "demo", "--run", "r1", "--owner", "claude-code/s1", "--expect", "1s", "--flush-timeout", "20s", "--"];
    let cmd = child("child_run_demo");
    rest.extend(cmd.iter().map(String::as_str));
    let code = claudash_relay::execute(args(d.path(), &fake.url, &rest), &TestEnv::new(&[])).await.unwrap();
    assert_eq!(code, 3, "the child's exit code");
    let all = fake.accepted();
    let msgs = for_run(&all, "demo/r1");
    let dump = || summarize(&all);
    assert!(msgs.iter().all(|m| m.owner.as_ref().map(|o| o.to_string()).as_deref() == Some("claude-code/s1")), "{:#?}", dump());
    // run meta
    let Body::Run(meta) = &msgs[0].body else { panic!("first is run meta: {:#?}", dump()) };
    assert_eq!(meta.attrs["cmdline"][0], exe());
    assert!(meta.attrs.contains_key("cwd") && meta.attrs.contains_key("host"));
    // the project of the relay's cwd (this crate, inside the claudash checkout)
    let here = claudash_relay::project::detect(&std::env::current_dir().unwrap());
    assert_eq!(meta.attrs.get("project").and_then(|v| v.as_str()), here.as_ref().map(|p| p.id.as_str()));
    assert_eq!(meta.title.as_deref(), Some(format!("{} child_run_demo --exact --nocapture --test-threads=1 -q", std::path::Path::new(&exe()).file_stem().unwrap().to_string_lossy()).as_str()));
    assert_eq!(states(&msgs), vec![ReportedState::Running, ReportedState::Error]);
    // stdout logfmt
    let step = msgs.iter().find(|m| field(m, "step").is_some()).expect("step record");
    assert_eq!(step.level, Level::Info);
    assert_eq!(field(step, "owner_env"), Some(&Scalar::Str("demo/r1".into())), "CLAUDASH_OWNER exported to the child");
    let Body::Record(r) = &step.body else { panic!() };
    assert_eq!(r.stream, Some(StreamKind::Stdout));
    // tqdm on stderr, throttled, ending at 10/10
    let bars: Vec<f64> = msgs
        .iter()
        .filter_map(|m| match field(m, "train.n") {
            Some(Scalar::Num(n)) => Some(*n),
            _ => None,
        })
        .collect();
    assert!(!bars.is_empty() && bars.len() < 10, "throttled updates: {bars:?}");
    assert_eq!(*bars.last().unwrap(), 10.0);
    let bar = msgs.iter().find(|m| field(m, "train.n").is_some()).unwrap();
    assert_eq!(bar.level, Level::Trace);
    assert_eq!(field(bar, "train.total"), Some(&Scalar::Num(10.0)));
    // ERROR prefix on stderr
    let boom = msgs.iter().find(|m| matches!(&m.body, Body::Record(r) if r.msg.as_deref() == Some("ERROR boom"))).expect("boom");
    assert_eq!(boom.level, Level::Error);
    // exit event with the stderr tail
    let exit = msgs.iter().find(|m| matches!(&m.body, Body::Event(e) if e.name.as_deref() == Some(claudash_proto::api::events::EXIT))).expect("exit event");
    let Body::Event(ev) = &exit.body else { panic!() };
    assert_eq!(ev.attrs["code"], 3);
    assert!(ev.attrs["stderr_tail"].as_array().unwrap().iter().any(|l| l == "ERROR boom"), "{:?}", ev.attrs);
    assert_eq!(exit.level, Level::Error);
    // heartbeats, the last with alive=false
    let hb: Vec<_> = msgs.iter().filter(|m| is_kind(m, "heartbeat")).collect();
    assert!(matches!(&hb.last().unwrap().body, Body::Heartbeat(h) if h.alive == Some(false)));
    // seqs strictly increasing; spool cleaned up
    let seqs: Vec<u64> = msgs.iter().map(|m| m.seq.unwrap()).collect();
    assert!(seqs.windows(2).all(|w| w[0] < w[1]), "{seqs:?}");
    let left = std::fs::read_dir(d.path().join("spools")).map(|r| r.count()).unwrap_or(0);
    assert_eq!(left, 0, "delivered spool removed");
}

#[tokio::test]
async fn retries_and_duplicates() {
    let fake = Fake::start().await;
    {
        let mut s = fake.state.lock().unwrap();
        s.fail_next = 2;
        s.fail_after_accept = 1;
    }
    let d = tempfile::tempdir().unwrap();
    let mut rest = vec!["run", "--source", "demo", "--run", "retry", "--flush-timeout", "30s", "--"];
    let cmd = child("child_run_demo");
    rest.extend(cmd.iter().map(String::as_str));
    let code = claudash_relay::execute(args(d.path(), &fake.url, &rest), &TestEnv::new(&[])).await.unwrap();
    assert_eq!(code, 3);
    let s = fake.state.lock().unwrap();
    assert!(s.duplicates > 0, "the batch whose answer was lost came again and was dropped");
    let seqs: Vec<u64> = s.accepted.iter().filter_map(|m| m.seq).collect();
    assert_eq!(seqs, (1..=seqs.len() as u64).collect::<Vec<_>>(), "every seq exactly once, in order");
    assert!(states(&s.accepted.iter().collect::<Vec<_>>()).contains(&ReportedState::Error));
    assert!(s.requests.len() >= 4);
}

#[tokio::test]
async fn run_without_a_server_leaves_a_spool() {
    let d = tempfile::tempdir().unwrap();
    let mut rest = vec!["run", "--source", "demo", "--run", "offline", "--flush-timeout", "300ms", "--"];
    let cmd = child("child_lock_hold");
    rest.extend(cmd.iter().map(String::as_str));
    let t = Instant::now();
    let code = claudash_relay::execute(args(d.path(), &dead_url(), &rest), &TestEnv::new(&[])).await.unwrap();
    assert_eq!(code, 0, "works without a server");
    assert!(t.elapsed() < Duration::from_millis(2500), "a dead server doesn't hold up the exit: {:?}", t.elapsed());
    let spools: Vec<PathBuf> = std::fs::read_dir(d.path().join("spools")).unwrap().map(|e| e.unwrap().path()).collect();
    assert_eq!(spools.len(), 1, "undelivered messages kept for the daemon");
}

#[tokio::test]
async fn watch_follows_a_growing_file() {
    let fake = Fake::start().await;
    let d = tempfile::tempdir().unwrap();
    let logdir = d.path().join("runs").join("seg-a");
    std::fs::create_dir_all(&logdir).unwrap();
    let log = logdir.join("metrics.log");
    std::fs::write(&log, "step=1 loss=0.9\n").unwrap();
    // the runs dir is a checkout without a remote: a path project
    std::fs::create_dir_all(d.path().join("runs").join(".git")).unwrap();
    std::fs::write(d.path().join("runs").join(".git").join("config"), "[core]\n\tbare = false\n").unwrap();
    let ctx = claudash_relay::context::Ctx::load(&global(d.path(), &fake.url), &TestEnv::new(&[])).unwrap();
    let spec = claudash_relay::watch::WatchSpec {
        pattern: claudash_relay::watch::normalize_pattern(&format!("{}/runs/*/metrics.log", d.path().display())),
        source: "train-seg".into(),
        run: "{parent_dir}".into(),
        owner: None,
        opts: Default::default(),
        allow_override: false,
        start: claudash_relay::config::StartAt::Beginning,
        project: None,
    };
    let (tx, rx) = tokio::sync::watch::channel(false);
    let task = tokio::spawn(async move { claudash_relay::watch_foreground(&ctx, vec![spec], Duration::from_millis(200), Some(rx)).await });
    let has_step = |n: f64| move |m: &[Message]| m.iter().any(|m| field(m, "step") == Some(&Scalar::Num(n)));
    fake.wait_for("first line", Duration::from_secs(10), has_step(1.0)).await;
    let mut f = std::fs::OpenOptions::new().append(true).open(&log).unwrap();
    write!(f, "step=2 loss=0.8\nstep=3 lo").unwrap();
    f.flush().unwrap();
    fake.wait_for("appended line", Duration::from_secs(10), has_step(2.0)).await;
    writeln!(f, "ss=0.7").unwrap();
    f.flush().unwrap();
    let msgs = fake.wait_for("completed partial line", Duration::from_secs(10), has_step(3.0)).await;
    let three = msgs.iter().find(|m| field(m, "step") == Some(&Scalar::Num(3.0))).unwrap();
    assert_eq!(field(three, "loss"), Some(&Scalar::Num(0.7)));
    assert_eq!(three.run.to_string(), "train-seg/seg-a");
    let root = d.path().join("runs").display().to_string();
    let meta = msgs
        .iter()
        .find_map(|m| match &m.body {
            Body::Run(r) if m.run.to_string() == "train-seg/seg-a" => Some(r.clone()),
            _ => None,
        })
        .expect("project meta for the watched file");
    let loc = claudash_proto::project::location(&claudash_relay::ident::host(), &root);
    assert_eq!(meta.attrs["project"], loc);
    assert_eq!(meta.attrs["project_loc"], loc);
    assert_eq!(meta.attrs["project_name"], "runs");
    // a new file matching the glob
    let other = d.path().join("runs").join("seg-b");
    std::fs::create_dir_all(&other).unwrap();
    std::fs::write(other.join("metrics.log"), "step=100\n").unwrap();
    let msgs = fake.wait_for("new file", Duration::from_secs(10), has_step(100.0)).await;
    assert!(msgs.iter().any(|m| m.run.to_string() == "train-seg/seg-b"));
    // truncation: starts over
    drop(f);
    std::fs::write(&log, "step=4\n").unwrap();
    fake.wait_for("after truncation", Duration::from_secs(10), has_step(4.0)).await;
    tx.send(true).unwrap();
    task.await.unwrap().unwrap();
    let cursors = std::fs::read_to_string(d.path().join("watch-cursors.json")).unwrap();
    assert!(cursors.contains("seg-a") && cursors.contains("seg-b"), "{cursors}");
    // no line twice
    let steps: Vec<_> = fake.accepted().iter().filter_map(|m| field(m, "step").cloned()).collect();
    assert_eq!(steps.len(), 5, "{steps:?}");
}

async fn lock_run(d: PathBuf, url: String, name: &'static str) -> i32 {
    let mut rest = vec!["lock", "gpu0", "--exclusive", "--timeout", "30s", "--source", "bench", "--run", name, "--"];
    let cmd = child("child_lock_hold");
    rest.extend(cmd.iter().map(String::as_str));
    claudash_relay::execute(args(&d, &url, &rest), &TestEnv::new(&[])).await.unwrap()
}

#[tokio::test]
async fn lock_takes_turns() {
    let fake = Fake::start().await;
    let d1 = tempfile::tempdir().unwrap();
    let d2 = tempfile::tempdir().unwrap();
    let (a, b) = tokio::join!(
        lock_run(d1.path().to_owned(), fake.url.clone(), "a"),
        lock_run(d2.path().to_owned(), fake.url.clone(), "b")
    );
    assert_eq!((a, b), (0, 0));
    let s = fake.state.lock().unwrap();
    // grants alternate with releases: never two holders at once
    let mut held = None;
    for (id, res, what) in &s.leases.log {
        assert_eq!(res, "gpu0");
        match *what {
            "granted" => {
                assert!(held.is_none(), "{:?}", s.leases.log);
                held = Some(*id);
            }
            "released" if held == Some(*id) => held = None,
            _ => {}
        }
    }
    assert_eq!(s.leases.log.iter().filter(|e| e.2 == "granted").count(), 2);
    // and the commands' own output agrees
    let phase = |run: &str, p: &str| {
        s.accepted
            .iter()
            .find(|m| m.run.to_string() == run && field(m, "phase") == Some(&Scalar::Str(p.into())))
            .and_then(|m| m.ts)
            .unwrap_or_else(|| panic!("{run} {p}"))
    };
    let (a0, a1, b0, b1) = (phase("bench/a", "start"), phase("bench/a", "end"), phase("bench/b", "start"), phase("bench/b", "end"));
    assert!(a1 <= b0 || b1 <= a0, "overlap: a {a0}..{a1}, b {b0}..{b1}");
    // holder is the wrapped run
    let holders: Vec<String> = s.leases.all.values().map(|l| l.holder.to_string()).collect();
    assert!(holders.contains(&"bench/a".to_string()) && holders.contains(&"bench/b".to_string()));
}

#[tokio::test]
async fn lock_lost_stops_the_command() {
    let fake = Fake::start().await;
    fake.state.lock().unwrap().expire_on_renew = true;
    let d = tempfile::tempdir().unwrap();
    let mut rest = vec!["lock", "gpu1", "--exclusive", "--ttl", "900ms", "--source", "bench", "--run", "lost", "--"];
    let cmd = child("child_sleep_long");
    rest.extend(cmd.iter().map(String::as_str));
    let t = Instant::now();
    let code = claudash_relay::execute(args(d.path(), &fake.url, &rest), &TestEnv::new(&[])).await.unwrap();
    assert_ne!(code, 0);
    assert!(t.elapsed() < Duration::from_secs(10), "stopped early: {:?}", t.elapsed());
    let msgs = fake.accepted();
    let last_state = for_run(&msgs, "bench/lost")
        .into_iter()
        .rev()
        .find_map(|m| match &m.body {
            Body::State(s) => Some(s.clone()),
            _ => None,
        })
        .unwrap();
    assert_eq!(last_state.state, ReportedState::Error);
    assert!(last_state.reason.unwrap().contains("lease"));
}

#[tokio::test]
async fn lock_fails_clearly_or_opens() {
    let d = tempfile::tempdir().unwrap();
    let mut rest = vec!["lock", "gpu0", "--flush-timeout", "100ms", "--"];
    let cmd = child("child_lock_hold");
    rest.extend(cmd.iter().map(String::as_str));
    let code = claudash_relay::execute(args(d.path(), &dead_url(), &rest), &TestEnv::new(&[])).await.unwrap();
    assert_eq!(code, 1, "no server, no lock, no run");
    let mut rest = vec!["lock", "gpu0", "--fail-open", "--flush-timeout", "100ms", "--"];
    rest.extend(cmd.iter().map(String::as_str));
    let code = claudash_relay::execute(args(d.path(), &dead_url(), &rest), &TestEnv::new(&[])).await.unwrap();
    assert_eq!(code, 0, "--fail-open runs anyway");
}

#[tokio::test]
async fn acquire_and_release() {
    let fake = Fake::start().await;
    let d = tempfile::tempdir().unwrap();
    let env = TestEnv::new(&[("CLAUDASH_OWNER", "claude-code/s1")]);
    let code = claudash_relay::execute(args(d.path(), &fake.url, &["acquire", "gpu0", "--exclusive"]), &env).await.unwrap();
    assert_eq!(code, 0);
    let id = *fake.state.lock().unwrap().leases.all.keys().next().unwrap();
    assert_eq!(fake.state.lock().unwrap().leases.all[&id].holder.to_string(), "claude-code/s1");
    // a second acquire times out while the first holds it
    let code = claudash_relay::execute(args(d.path(), &fake.url, &["acquire", "gpu0", "--timeout", "200ms"]), &env).await.unwrap();
    assert_eq!(code, 1);
    {
        // the timed-out request came back queued and was cancelled by id
        let s = fake.state.lock().unwrap();
        let second = s.leases.all.keys().copied().find(|k| *k != id).unwrap();
        assert!(s.leases.log.iter().any(|e| e.0 == second && e.2 == "released"), "{:?}", s.leases.log);
        assert!(s.leases.queues["gpu0"].is_empty());
    }
    // `lock` timing out: cancelled, non-zero exit, the command never runs
    let mut rest = vec!["lock", "gpu0", "--timeout", "300ms", "--source", "bench", "--run", "waited", "--flush-timeout", "5s", "--"];
    let cmd = child("child_lock_hold");
    rest.extend(cmd.iter().map(String::as_str));
    let code = claudash_relay::execute(args(d.path(), &fake.url, &rest), &TestEnv::new(&[])).await.unwrap();
    assert_eq!(code, 1);
    {
        let s = fake.state.lock().unwrap();
        assert!(s.leases.queues["gpu0"].is_empty(), "queued request cancelled");
        let run = for_run(&s.accepted, "bench/waited");
        assert!(!run.iter().any(|m| field(m, "phase").is_some()), "command not run");
        let last = run.iter().rev().find_map(|m| match &m.body {
            Body::State(st) => Some((st.clone(), m.level)),
            _ => None,
        });
        let (last, level) = last.unwrap();
        assert_eq!(level, Level::Error);
        assert_eq!(last.state, ReportedState::Error);
        let reason = last.reason.unwrap();
        assert!(reason.contains("timed out waiting for gpu0 after 300ms (position 1)"), "{reason}");
    }
    let code = claudash_relay::execute(args(d.path(), &fake.url, &["release", &id.to_string()]), &env).await.unwrap();
    assert_eq!(code, 0);
    assert!(fake.state.lock().unwrap().leases.log.iter().any(|e| e.0 == id && e.2 == "released"));
    assert!(claudash_relay::execute(args(d.path(), &fake.url, &["acquire", "gpu0"]), &TestEnv::new(&[])).await.is_err(), "needs a holder");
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
    let start = serde_json::json!({"session_id":"abc","transcript_path":"/t.jsonl","cwd":cwd,"hook_event_name":"SessionStart","source":"startup","model":"claude-opus-5"}).to_string();
    // warm up (first use creates the relay id, state dirs and project cache)
    claudash_relay::hook::hook_with(&g, "SessionStart", &env, &mut start.as_bytes());
    assert!(d.path().join("projects-v2.json").exists());
    let t = Instant::now();
    claudash_relay::hook::hook_with(&g, "SessionStart", &env, &mut start.as_bytes());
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
    claudash_relay::hook::hook_with(&g, "PostToolUse", &env, &mut todo.as_bytes());
    let msgs = fake.accepted();
    let run = for_run(&msgs, "claude-code/abc");
    assert!(states(&run).contains(&ReportedState::Running));
    let t = run.iter().find(|m| field(m, "todo.total").is_some()).expect("todo record");
    assert_eq!(field(t, "todo.done"), Some(&Scalar::Num(1.0)));
    assert_eq!(field(t, "todo.current"), Some(&Scalar::Str("Doing b".into())));
    let envs = std::fs::read_to_string(&env_file).unwrap();
    assert_eq!(envs, "export CLAUDASH_OWNER=claude-code/abc\n");
    // garbage in: still fine, logged
    claudash_relay::hook::hook_with(&g, "Stop", &env, &mut "not json".as_bytes());
    assert!(std::fs::read_to_string(d.path().join("hook-errors.log")).unwrap().contains("Stop"));
}

#[tokio::test(flavor = "multi_thread")]
async fn daemon_takes_queue_http_udp_and_leftover_spools() {
    let fake = Fake::start().await;
    let d = tempfile::tempdir().unwrap();
    std::fs::write(d.path().join("relay.toml"), "udp = \"127.0.0.1:0\"\nhttp = \"127.0.0.1:0\"\n").unwrap();
    // Before the daemon: a send and a hook with the server down are queued,
    // and a `run` left a spool behind.
    let down = dead_url();
    claudash_relay::execute(args(d.path(), &down, &["send", "--run", "q/send", "n=1"]), &TestEnv::new(&[])).await.unwrap();
    let hook_in = r#"{"session_id":"queued","hook_event_name":"Stop"}"#;
    claudash_relay::hook::hook_with(&global(d.path(), &down), "Stop", &TestEnv::new(&[]), &mut hook_in.as_bytes());
    assert_eq!(claudash_relay::context::queued_files(&d.path().join("queue")).len(), 2);
    {
        let dir = d.path().join("spools").join("r-old.1234");
        let mut s = claudash_relay::spool::Spool::open(&dir, "r-old.1234", 1 << 30).unwrap();
        let m = claudash_relay::ident::message("left/over".parse().unwrap(), None, Level::Info, Body::State(claudash_proto::ingest::StateChange { state: ReportedState::Done, reason: None }));
        s.append(vec![m]).unwrap();
    }
    let ctx = claudash_relay::context::Ctx::load(&global(d.path(), &fake.url), &TestEnv::new(&[])).unwrap();
    let (tx, rx) = tokio::sync::watch::channel(false);
    let task = tokio::spawn(async move { claudash_relay::daemon::daemon(&ctx, &TestEnv::new(&[]), Some(rx)).await });
    // wait for daemon.json with the bound ports
    let info_path = d.path().join("daemon.json");
    let deadline = Instant::now() + Duration::from_secs(10);
    let info: serde_json::Value = loop {
        if let Ok(t) = std::fs::read_to_string(&info_path)
            && let Ok(v) = serde_json::from_str::<serde_json::Value>(&t)
        {
            break v;
        }
        assert!(Instant::now() < deadline, "daemon didn't start");
        tokio::time::sleep(Duration::from_millis(20)).await;
    };
    // a second daemon refuses
    let ctx2 = claudash_relay::context::Ctx::load(&global(d.path(), &fake.url), &TestEnv::new(&[])).unwrap();
    let err = claudash_relay::daemon::daemon(&ctx2, &TestEnv::new(&[]), Some(tokio::sync::watch::channel(true).1)).await.unwrap_err();
    assert!(err.to_string().contains("already running"), "{err}");
    // HTTP and UDP
    let http = info["http"].as_str().unwrap().to_owned();
    let resp = reqwest::Client::new().post(format!("http://{http}/ingest")).body("run=net/http step=5\nno run here\n").send().await.unwrap();
    assert_eq!(resp.status(), 200);
    let body: serde_json::Value = resp.json().await.unwrap();
    assert_eq!(body["accepted"], 1);
    assert_eq!(body["rejected"][0]["line"], 2);
    let udp = std::net::UdpSocket::bind("127.0.0.1:0").unwrap();
    udp.send_to(b"run=net/udp step=6", info["udp"].as_str().unwrap()).unwrap();
    // a hook while the daemon runs goes through its queue
    let live = r#"{"session_id":"live","hook_event_name":"UserPromptSubmit","prompt":"hi"}"#;
    claudash_relay::hook::hook_with(&global(d.path(), &fake.url), "UserPromptSubmit", &TestEnv::new(&[]), &mut live.as_bytes());
    let want = ["q/send", "claude-code/queued", "left/over", "net/http", "net/udp", "claude-code/live"];
    let host_stats = |m: &Message| m.run.source.as_str() == "claudash-relay" && stat(m, claudash_proto::ingest::stats::HOST_MEM_TOTAL_BYTES).is_some();
    let msgs = fake
        .wait_for("daemon inputs", Duration::from_secs(15), |m| {
            want.iter().all(|r| m.iter().any(|x| x.run.to_string() == *r)) && m.iter().any(host_stats)
        })
        .await;
    assert_eq!(field(for_run(&msgs, "net/udp")[0], "step"), Some(&Scalar::Num(6.0)));
    assert!(matches!(&for_run(&msgs, "net/http")[0].body, Body::Record(r) if r.stream == Some(StreamKind::Http)));
    assert!(matches!(&for_run(&msgs, "net/udp")[0].body, Body::Record(r) if r.stream == Some(StreamKind::Udp)));
    let host = msgs.iter().find(|m| m.run.source.as_str() == "claudash-relay" && stat(m, claudash_proto::ingest::stats::HOST_MEM_TOTAL_BYTES).is_some());
    assert!(host.is_some(), "host stats on the relay run");
    assert!(for_run(&msgs, "claude-code/queued").iter().any(|m| matches!(&m.body, Body::State(s) if s.state == ReportedState::Idle)));
    // the leftover spool went out under its own relay id, then was removed
    let reqs = fake.state.lock().unwrap().requests.clone();
    assert!(reqs.iter().any(|r| matches!(r, Request::Command(Command::Ingest(b)) if b.origin.as_ref().unwrap().relay == "r-old.1234")));
    let leftover = d.path().join("spools").join("r-old.1234");
    let deadline = Instant::now() + Duration::from_secs(10);
    while leftover.exists() && Instant::now() < deadline {
        tokio::time::sleep(Duration::from_millis(50)).await;
    }
    tx.send(true).unwrap();
    task.await.unwrap().unwrap();
    assert_eq!(std::fs::read_dir(d.path().join("queue")).unwrap().filter(|e| e.as_ref().unwrap().path().extension().is_some_and(|x| x == "ndjson")).count(), 0);
    assert!(!d.path().join("spools").join("r-old.1234").exists());
    // the relay's own run
    let msgs = fake.accepted();
    assert!(msgs.iter().any(|m| m.run.source.as_str() == "claudash-relay" && is_kind(m, "run")));
}

#[tokio::test(flavor = "multi_thread")]
async fn hooks_send_their_backlog_first() {
    let fake = Fake::start().await;
    let d = tempfile::tempdir().unwrap();
    let env = TestEnv::new(&[]);
    let down = dead_url();
    let perm = r#"{"session_id":"o","hook_event_name":"PermissionRequest","tool_name":"Bash","tool_input":{"command":"rm x"}}"#;
    claudash_relay::hook::hook_with(&global(d.path(), &down), "PermissionRequest", &env, &mut perm.as_bytes());
    assert!(d.path().join("direct-down").exists());
    // within the memo window: queued without trying the server
    let t = Instant::now();
    let pre = r#"{"session_id":"o","hook_event_name":"PreToolUse","tool_name":"Bash","tool_input":{"command":"rm x"}}"#;
    claudash_relay::hook::hook_with(&global(d.path(), &fake.url), "PreToolUse", &env, &mut pre.as_bytes());
    assert!(t.elapsed() < Duration::from_millis(500), "{:?}", t.elapsed());
    assert!(fake.accepted().is_empty());
    assert_eq!(claudash_relay::context::queued_files(&d.path().join("queue")).len(), 2);
    // memo expired (simulated): the next hook sends the backlog first, in order
    std::fs::remove_file(d.path().join("direct-down")).unwrap();
    let stop = r#"{"session_id":"o","hook_event_name":"Stop"}"#;
    claudash_relay::hook::hook_with(&global(d.path(), &fake.url), "Stop", &env, &mut stop.as_bytes());
    let msgs = fake.accepted();
    assert_eq!(states(&for_run(&msgs, "claude-code/o")), vec![ReportedState::NeedsInput, ReportedState::Running, ReportedState::Idle]);
    assert!(claudash_relay::context::queued_files(&d.path().join("queue")).is_empty());
}

#[tokio::test]
async fn project_subcommand() {
    let d = tempfile::tempdir().unwrap();
    let dir = d.path().display().to_string();
    let code = claudash_relay::execute(args(d.path(), &dead_url(), &["project", &dir]), &TestEnv::new(&[])).await.unwrap();
    assert_eq!(code, 0, "prints 'no project' outside a checkout");
    let code = claudash_relay::execute(args(d.path(), &dead_url(), &["project"]), &TestEnv::new(&[])).await.unwrap();
    assert_eq!(code, 0);
}

#[test]
fn child_tree_alloc() {
    if !under_relay() {
        return;
    }
    println!();
    let mut kid = std::process::Command::new(exe()).args(child_args("child_grandchild")).spawn().unwrap();
    // ~50 MB, every page touched so it is resident
    let block = vec![1u8; 50 << 20];
    std::hint::black_box(&block);
    println!("phase=allocated");
    std::thread::sleep(Duration::from_millis(2500));
    let _ = kid.kill();
    let _ = kid.wait();
    std::hint::black_box(&block);
    std::process::exit(0);
}

#[test]
fn child_grandchild() {
    if !under_relay() {
        return;
    }
    std::thread::sleep(Duration::from_secs(10));
    std::process::exit(0);
}

fn child_args(name: &str) -> Vec<String> {
    child(name).into_iter().skip(1).collect()
}

fn stat(m: &Message, k: &str) -> Option<f64> {
    match &m.body {
        Body::Heartbeat(h) => h.stats.get(&claudash_proto::MetricName::new(k).unwrap()).map(|v| v.as_f64()),
        _ => None,
    }
}

#[tokio::test]
async fn run_samples_the_process_tree() {
    use claudash_proto::ingest::stats as names;
    let fake = Fake::start().await;
    let d = tempfile::tempdir().unwrap();
    let mut rest = vec!["run", "--source", "demo", "--run", "tree", "--sample", "400ms", "--expect", "30s", "--"];
    let cmd = child("child_tree_alloc");
    rest.extend(cmd.iter().map(String::as_str));
    let code = claudash_relay::execute(args(d.path(), &fake.url, &rest), &TestEnv::new(&[])).await.unwrap();
    assert_eq!(code, 0);
    let all = fake.accepted();
    let msgs = for_run(&all, "demo/tree");
    let hb: Vec<&&Message> = msgs.iter().filter(|m| stat(m, names::PROC_RSS_BYTES).is_some()).collect();
    assert!(hb.len() >= 3, "heartbeats with stats every 400ms: {}", hb.len());
    let max_rss = hb.iter().filter_map(|m| stat(m, names::PROC_RSS_BYTES)).fold(0.0, f64::max);
    let max_count = hb.iter().filter_map(|m| stat(m, names::PROC_COUNT)).fold(0.0, f64::max);
    let peak = hb.iter().filter_map(|m| stat(m, names::PROC_RSS_PEAK_BYTES)).fold(0.0, f64::max);
    eprintln!("tree stats: rss max {:.1} MB, peak {:.1} MB, count max {max_count}", max_rss / 1e6, peak / 1e6);
    assert!(max_rss >= 50.0 * 1024.0 * 1024.0, "rss covers the 50 MB block: {max_rss}");
    assert!(max_count >= 2.0, "child and grandchild: {max_count}");
    assert!(peak >= max_rss);
    assert_eq!(stat(hb[0], names::PROC_CPU_CORES), None, "no CPU baseline on the first sample");
    assert!(hb.iter().skip(1).any(|m| stat(m, names::PROC_CPU_CORES).is_some()));
    assert!(hb.iter().all(|m| matches!(&m.body, Body::Heartbeat(h) if h.alive == Some(true) && h.expect.is_some())));
    // pid in the run attrs
    assert!(msgs.iter().any(|m| matches!(&m.body, Body::Run(r) if r.attrs.get("pid").is_some_and(|p| p.as_u64().is_some()))));
}

#[tokio::test]
async fn no_stats_turns_sampling_off() {
    let fake = Fake::start().await;
    let d = tempfile::tempdir().unwrap();
    let mut rest = vec!["run", "--source", "demo", "--run", "nostats", "--no-stats", "--sample", "100ms", "--expect", "200ms", "--"];
    let cmd = child("child_lock_hold");
    rest.extend(cmd.iter().map(String::as_str));
    let code = claudash_relay::execute(args(d.path(), &fake.url, &rest), &TestEnv::new(&[])).await.unwrap();
    assert_eq!(code, 0);
    let all = fake.accepted();
    let hb: Vec<_> = for_run(&all, "demo/nostats").into_iter().filter(|m| is_kind(m, "heartbeat")).collect();
    assert!(hb.len() >= 3, "heartbeats still go out at --expect: {}", hb.len());
    assert!(hb.iter().all(|m| matches!(&m.body, Body::Heartbeat(h) if h.stats.is_empty())));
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
    claudash_relay::hook::hook_with(&g, "SessionStart", &env, &mut start.as_bytes());
    // Remote Control disconnects
    let mut pairs: Vec<_> = pairs.into_iter().filter(|(k, _)| *k != "CLAUDE_CODE_BRIDGE_SESSION_ID").collect();
    pairs.push(("UNRELATED", "x"));
    let env = TestEnv::new(&pairs);
    let stop = r#"{"session_id":"link1","hook_event_name":"Stop"}"#;
    claudash_relay::hook::hook_with(&g, "Stop", &env, &mut stop.as_bytes());
    let msgs = fake.accepted();
    let metas: Vec<_> = for_run(&msgs, "claude-code/link1")
        .into_iter()
        .filter_map(|m| match &m.body {
            Body::Run(r) if r.attrs.contains_key("claude_resume") || r.attrs.contains_key("claude_url") => Some(r.attrs.clone()),
            _ => None,
        })
        .collect();
    assert_eq!(metas[0]["claude_url"], "https://claude.ai/code/session_rc1");
    assert_eq!(metas[0]["claude_surface"], "remote_control");
    assert_eq!(metas[0]["claude_title"], "Ship it");
    assert_eq!(metas[0]["claude_resume"], "claude --resume link1");
    assert!(metas[1]["claude_url"].is_null());
    assert_eq!(metas[1]["claude_surface"], "cli");
    // nothing else from the environment, anywhere in what went out
    let wire = serde_json::to_string(&fake.state.lock().unwrap().requests).unwrap();
    for (k, v) in secrets {
        assert!(!wire.contains(v) && !wire.contains(k), "{k} leaked");
    }
}
