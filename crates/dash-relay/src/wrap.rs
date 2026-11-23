//! `dash relay run`: wrap a process. Its stdout and stderr pass through to
//! the terminal unchanged while being parsed (§6.5); the run gets `run`
//! metadata, `state: running`, heartbeats, and `done` / `error` on exit.

use crate::context::Session;
use crate::input::{Input, InputSpec};
use crate::parse::ParseOpts;
use dash_proto::ingest::{Body, Event, Heartbeat, Level, ReportedState, RunMeta, StateChange, StreamKind};
use dash_proto::{Attrs, Duration as WireDuration, RunRef};
use std::path::Path;
use std::process::{ExitStatus, Stdio};
use std::time::{Duration, Instant};
use tokio::io::{AsyncRead, AsyncReadExt, AsyncWrite, AsyncWriteExt};
use tokio::process::Command;
use tokio::sync::watch;

/// Lines of stderr kept for the exit event.
pub const STDERR_TAIL: usize = 50;
/// After the child exits, how long to wait for its pipes to close (a
/// grandchild may keep them open).
const PIPE_GRACE: Duration = Duration::from_secs(2);

/// Interpreters whose script name makes a better default source.
const INTERPRETERS: &[&str] =
    &["python", "python3", "py", "node", "bash", "sh", "zsh", "pwsh", "powershell", "ruby", "perl", "deno", "bun", "uv", "uvx"];

fn stem(s: &str) -> String {
    Path::new(s).file_stem().map(|x| x.to_string_lossy().into_owned()).unwrap_or_else(|| s.to_owned())
}

/// Default source for a command: the program's name, or the script's for
/// interpreters (`python train.py` → `train`).
pub fn default_source(cmd: &[String]) -> String {
    let prog = cmd.first().map(|c| stem(c)).unwrap_or_default();
    if INTERPRETERS.contains(&prog.to_ascii_lowercase().as_str())
        && let Some(script) = cmd.iter().skip(1).find(|a| !a.starts_with('-') && *a != "run")
    {
        return crate::ident::sanitize_source(&stem(script));
    }
    crate::ident::sanitize_source(&prog)
}

/// Default run name: local start time plus a random suffix.
pub fn default_run_name() -> String {
    let now = jiff::Zoned::now();
    format!("{}-{}", now.strftime("%Y%m%d-%H%M%S"), crate::ident::random_hex(4))
}

async fn git_commit(cwd: &Path) -> Option<String> {
    let out = Command::new("git")
        .args(["rev-parse", "HEAD"])
        .current_dir(cwd)
        .stdin(Stdio::null())
        .stderr(Stdio::null())
        .output();
    let out = tokio::time::timeout(Duration::from_secs(2), out).await.ok()?.ok()?;
    if !out.status.success() {
        return None;
    }
    let s = String::from_utf8_lossy(&out.stdout).trim().to_owned();
    (!s.is_empty()).then_some(s)
}

/// Sends `run` metadata, `state: running` and a first heartbeat.
pub async fn announce(session: &Session, cmd: &[String], expect: Duration, extra: Attrs) {
    let cwd = std::env::current_dir().unwrap_or_default();
    let mut attrs = Attrs::new();
    attrs.insert("cmdline".into(), cmd.to_vec().into());
    attrs.insert("cwd".into(), cwd.display().to_string().into());
    attrs.insert("host".into(), crate::ident::host().into());
    if let Some(c) = git_commit(&cwd).await {
        attrs.insert("git_commit".into(), c.into());
    }
    attrs.extend(extra);
    let expect = WireDuration::from(expect);
    session.push(
        Level::Info,
        Body::Run(RunMeta { title: Some(cmd.join(" ")), attrs, expect: Some(expect), silent_after: None }),
    );
    session.push(Level::Info, Body::State(StateChange { state: ReportedState::Running, reason: None }));
    session.push(Level::Trace, Body::Heartbeat(Heartbeat { expect: Some(expect), alive: Some(true) }));
}

/// Copies a child's stream to our terminal unchanged and parses it.
async fn pump<R, W>(mut r: R, mut w: W, mut input: Input, session: &Session) -> Input
where
    R: AsyncRead + Unpin,
    W: AsyncWrite + Unpin,
{
    let mut buf = vec![0u8; 64 * 1024];
    let mut out = Vec::new();
    loop {
        let sleep = async {
            match input.deadline() {
                Some(d) => tokio::time::sleep_until(d.into()).await,
                None => std::future::pending().await,
            }
        };
        tokio::select! {
            n = r.read(&mut buf) => {
                let n: usize = n.unwrap_or_default();
                if n == 0 {
                    input.finish(Instant::now(), &session.errors, &mut out);
                    session.pipeline.push_all(out.drain(..));
                    let _ = w.flush().await;
                    return input;
                }
                // Pass through first, so the terminal never waits on parsing.
                let _ = w.write_all(&buf[..n]).await;
                let _ = w.flush().await;
                input.feed(&buf[..n], Instant::now(), &session.errors, &mut out);
            }
            _ = sleep => input.tick(Instant::now(), &mut out),
        }
        session.pipeline.push_all(out.drain(..));
    }
}

fn exit_code(status: &ExitStatus) -> (i32, Option<String>) {
    if let Some(c) = status.code() {
        return (c, None);
    }
    #[cfg(unix)]
    {
        use std::os::unix::process::ExitStatusExt;
        if let Some(sig) = status.signal() {
            return (128 + sig, Some(format!("killed by signal {sig}")));
        }
    }
    (1, Some("terminated".into()))
}

/// How a wrapped command is run.
pub struct ExecOpts {
    pub cmd: Vec<String>,
    pub expect: Duration,
    pub parse: ParseOpts,
    pub relay_id: String,
    /// Becomes `Some(reason)` if the command must be stopped (lease lost).
    pub stop: Option<watch::Receiver<Option<String>>>,
}

/// Runs the command to completion and reports it. Returns its exit code.
pub async fn exec(session: &Session, opts: ExecOpts) -> anyhow::Result<i32> {
    let run: &RunRef = &session.run;
    let mut command = Command::new(&opts.cmd[0]);
    command
        .args(&opts.cmd[1..])
        .stdin(Stdio::inherit())
        .stdout(Stdio::piped())
        .stderr(Stdio::piped())
        .env("DASH_OWNER", run.to_string())
        .env("DASH_RUN", run.to_string())
        .env("DASH_RELAY", &opts.relay_id);
    if std::env::var_os("PYTHONUNBUFFERED").is_none() {
        command.env("PYTHONUNBUFFERED", "1");
    }
    let mut child = match command.spawn() {
        Ok(c) => c,
        Err(e) => {
            let reason = format!("couldn't start {}: {e}", opts.cmd[0]);
            eprintln!("dash relay: {reason}");
            session.push(Level::Error, Body::State(StateChange { state: ReportedState::Error, reason: Some(reason) }));
            return Ok(127);
        }
    };
    let pid = child.id();
    let spec = |stream: StreamKind, what: &str| InputSpec {
        name: format!("{what} of {run}"),
        run: run.clone(),
        owner: session.owner.clone(),
        stream: Some(stream),
        opts: opts.parse.clone(),
        allow_override: false,
    };
    let stdout = child.stdout.take().expect("piped stdout");
    let stderr = child.stderr.take().expect("piped stderr");
    let out_pump = pump(stdout, tokio::io::stdout(), Input::new(spec(StreamKind::Stdout, "stdout")), session);
    let err_pump = pump(stderr, tokio::io::stderr(), Input::new(spec(StreamKind::Stderr, "stderr")).keep_tail(STDERR_TAIL), session);
    let pumps = async { tokio::join!(out_pump, err_pump) };
    tokio::pin!(pumps);

    let expect = WireDuration::from(opts.expect);
    let mut heartbeat = tokio::time::interval(opts.expect.max(Duration::from_millis(100)));
    heartbeat.tick().await;
    let mut stop = opts.stop;
    let mut stop_reason: Option<String> = None;
    let mut interrupts = 0;
    let mut pumped = None;
    let status = loop {
        let stop_changed = async {
            match stop.as_mut() {
                Some(rx) => {
                    if rx.changed().await.is_err() {
                        std::future::pending::<()>().await;
                    }
                }
                None => std::future::pending().await,
            }
        };
        let mut kill = false;
        tokio::select! {
            s = child.wait() => break s?,
            p = &mut pumps, if pumped.is_none() => pumped = Some(p),
            _ = heartbeat.tick() => {
                session.push(Level::Trace, Body::Heartbeat(Heartbeat { expect: Some(expect), alive: Some(true) }));
            }
            _ = tokio::signal::ctrl_c() => {
                // The terminal already sent Ctrl-C to the child (same process
                // group / console); we stay up to report how it ends.
                interrupts += 1;
                if interrupts >= 2 {
                    eprintln!("dash relay: stopping {} (pid {pid:?})", opts.cmd[0]);
                    kill = true;
                }
            }
            _ = stop_changed => {
                if let Some(reason) = stop.as_ref().and_then(|rx| rx.borrow().clone()) {
                    eprintln!("dash relay: {reason}; stopping {}", opts.cmd[0]);
                    stop_reason = Some(reason);
                    kill = true;
                }
            }
        }
        if kill {
            let _ = child.start_kill();
        }
    };
    let (_, err_input) = match pumped {
        Some(p) => p,
        None => match tokio::time::timeout(PIPE_GRACE, &mut pumps).await {
            Ok(p) => p,
            Err(_) => {
                tracing::debug!("child's pipes still open after exit; not waiting further");
                return Ok(finish_report(session, &status, expect, Vec::new(), stop_reason));
            }
        },
    };
    Ok(finish_report(session, &status, expect, err_input.tail(), stop_reason))
}

fn finish_report(
    session: &Session,
    status: &ExitStatus,
    expect: WireDuration,
    tail: Vec<String>,
    stop_reason: Option<String>,
) -> i32 {
    let (code, signal) = exit_code(status);
    let ok = code == 0 && stop_reason.is_none();
    let reason = stop_reason.or(signal).unwrap_or_else(|| format!("exit code {code}"));
    let mut attrs = Attrs::new();
    attrs.insert("code".into(), code.into());
    attrs.insert("stderr_tail".into(), tail.into());
    let level = if ok { Level::Info } else { Level::Error };
    session.push(level, Body::Event(Event { name: Some("exit".into()), msg: Some(reason.clone()), attrs }));
    session.push(Level::Trace, Body::Heartbeat(Heartbeat { expect: Some(expect), alive: Some(false) }));
    let state = if ok { ReportedState::Done } else { ReportedState::Error };
    session.push(level, Body::State(StateChange { state, reason: Some(reason) }));
    if code == 0 && !ok { 1 } else { code }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn v(s: &[&str]) -> Vec<String> {
        s.iter().map(|x| x.to_string()).collect()
    }

    #[test]
    fn sources() {
        assert_eq!(default_source(&v(&["python", "-u", "scripts/train.py", "--lr", "1"])), "train");
        assert_eq!(default_source(&v(&["/usr/bin/cargo", "bench"])), "cargo");
        assert_eq!(default_source(&v(&["C:/tools/bench.exe"])), "bench");
        assert_eq!(default_source(&v(&["uv", "run", "eval.py"])), "eval");
        assert_eq!(default_source(&v(&["bash"])), "bash");
        assert!(default_run_name().len() > 15);
    }
}
