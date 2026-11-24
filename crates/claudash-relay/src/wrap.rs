//! `claudash relay run`: wrap a process. Its stdout and stderr pass through to
//! the terminal unchanged while being parsed (§6.5); the run gets `run`
//! metadata, `state: running`, heartbeats, and `done` / `error` on exit.

use crate::context::Session;
use crate::input::{Input, InputSpec};
use crate::parse::ParseOpts;
use crate::stats::TreeSampler;
use claudash_proto::api::{attrs as keys, events};
use claudash_proto::ingest::{Body, Event, Heartbeat, Level, ReportedState, RunMeta, StateChange, StreamKind};
use claudash_proto::{Attrs, Duration as WireDuration, RunRef};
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

const INTERPRETERS: &[&str] = &[
    "python", "python3", "py", "node", "bash", "sh", "zsh", "pwsh", "powershell", "ruby", "perl", "deno", "bun", "uv", "uvx",
];
/// Runners whose `run` subcommand comes before the script.
const RUN_SUBCOMMAND: &[&str] = &["bun", "deno", "uv", "uvx"];
/// Interpreter flags after which comes inline code, not a script.
const INLINE_CODE: &[&str] = &["-c", "-e", "--eval", "-p", "--print", "-Command", "-command", "-EncodedCommand"];
/// Default titles are cut to about this many characters.
pub const TITLE_MAX: usize = 80;

fn stem(s: &str) -> String {
    Path::new(s).file_stem().map(|x| x.to_string_lossy().into_owned()).unwrap_or_else(|| s.to_owned())
}

/// `C:/long/path/train.py` → `train.py`; other arguments unchanged.
fn strip_dirs(a: &str) -> &str {
    if a.contains("://") || !a.contains(['/', '\\']) {
        return a;
    }
    match a.rsplit(['/', '\\']).next() {
        Some(last) if !last.is_empty() => last,
        _ => a,
    }
}

fn is_interpreter(prog: &str) -> bool {
    INTERPRETERS.contains(&prog) || prog.starts_with("python")
}

/// What an interpreter runs: a script (`python -u x.py`) or a module
/// (`python -m pkg.mod`), as an index into the command line.
enum Target {
    Script(usize),
    Module(usize),
}

fn interpreted_target(cmd: &[String]) -> Option<Target> {
    let prog = stem(cmd.first()?).to_ascii_lowercase();
    if !is_interpreter(&prog) {
        return None;
    }
    let mut i = 1;
    while let Some(a) = cmd.get(i) {
        if a == "-m" {
            return (i + 1 < cmd.len()).then_some(Target::Module(i + 1));
        }
        if INLINE_CODE.contains(&a.as_str()) {
            return None;
        }
        let is_run = i == 1 && a == "run" && RUN_SUBCOMMAND.contains(&prog.as_str());
        if !a.starts_with('-') && !is_run {
            return Some(Target::Script(i));
        }
        i += 1;
    }
    None
}

/// Default source for a command: the program's name, or the script's for
/// interpreters (`python train.py` → `train`, `python -m pkg.eval` → `eval`).
pub fn default_source(cmd: &[String]) -> String {
    let name = match interpreted_target(cmd) {
        Some(Target::Script(i)) => stem(&cmd[i]),
        Some(Target::Module(i)) => cmd[i].rsplit('.').next().unwrap_or(&cmd[i]).to_owned(),
        None => cmd.first().map(|c| stem(c)).unwrap_or_default(),
    };
    crate::ident::sanitize_source(&name)
}

/// Default run title: the script (or module, or program) and its
/// arguments, without directories: `python C:/x/train.py 40` → `train.py 40`.
pub fn default_title(cmd: &[String]) -> String {
    let (head, rest) = match interpreted_target(cmd) {
        Some(Target::Script(i)) => (strip_dirs(&cmd[i]).to_owned(), &cmd[i + 1..]),
        Some(Target::Module(i)) => (cmd[i].clone(), &cmd[i + 1..]),
        None => (cmd.first().map(|c| stem(c)).unwrap_or_default(), cmd.get(1..).unwrap_or(&[])),
    };
    let mut t = head;
    for a in rest {
        t.push(' ');
        t.push_str(strip_dirs(a));
    }
    if t.chars().count() > TITLE_MAX {
        t = t.chars().take(TITLE_MAX - 1).collect::<String>().trim_end().to_owned();
        t.push('…');
    }
    t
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
pub async fn announce(session: &Session, cmd: &[String], title: Option<&str>, expect: Duration, extra: Attrs) {
    let cwd = std::env::current_dir().unwrap_or_default();
    let mut attrs = Attrs::new();
    attrs.insert("cmdline".into(), cmd.to_vec().into());
    attrs.insert(keys::CWD.into(), cwd.display().to_string().into());
    if let Some(p) = crate::project::detect(&cwd) {
        attrs.extend(p.attrs());
    }
    attrs.insert("host".into(), crate::ident::host().into());
    if let Some(c) = git_commit(&cwd).await {
        attrs.insert("git_commit".into(), c.into());
    }
    attrs.extend(extra);
    let expect = WireDuration::from(expect);
    session.push(
        Level::Info,
        Body::Run(RunMeta {
            title: Some(title.map(str::trim).filter(|t| !t.is_empty()).map_or_else(|| default_title(cmd), str::to_owned)),
            attrs,
            expect: Some(expect),
            silent_after: None,
        }),
    );
    session.push(Level::Info, Body::State(StateChange { state: ReportedState::Running, reason: None }));
    session.push(Level::Trace, Body::Heartbeat(Heartbeat { expect: Some(expect), alive: Some(true), stats: Default::default() }));
}

/// The environment variable through which a `relay run` tells the commands
/// under it its capture token. A `relay run` started under another one marks
/// each line of its command's output with that token, so the outer relay
/// passes those lines through without parsing them again: they belong to the
/// inner (child) run.
///
/// Each line carries its own mark (not a begin and an end around the whole
/// output), so it holds up when the output is filtered (`| grep` keeps or
/// drops a line with its mark) or mixed with other writers' lines.
pub const CAPTURE_ENV: &str = "CLAUDASH_CAPTURE";

/// A nesting mark: an OSC escape sequence, which terminals ignore. The outer
/// relay removes it before passing output on. `line` marks the line it
/// starts; `begin` / `end` are what older relays wrote around all of their
/// output (a `begin` now marks only its own line, an `end` nothing).
fn marker(token: &str, edge: &str) -> Vec<u8> {
    format!("\x1b]7700;claudash:{token}:{edge}\x07").into_bytes()
}

/// A piece of a stream: its bytes, and whether a nested relay already
/// captured them.
type Piece = (Vec<u8>, bool);

/// Finds this relay's nesting marks in a byte stream: removes them, and
/// tells which lines a nested relay marked as its own. The state lasts only
/// to the end of the line, so a lost or filtered mark can't leave the rest
/// of the stream unparsed. A mark split across reads is held back until
/// it's complete.
pub struct NestFilter {
    /// Each mark, and whether it marks its line as nested.
    marks: [(Vec<u8>, bool); 3],
    /// The current line carries a mark.
    nested_line: bool,
    carry: Vec<u8>,
}

impl NestFilter {
    pub fn new(token: &str) -> Self {
        Self {
            marks: [(marker(token, "line"), true), (marker(token, "begin"), true), (marker(token, "end"), false)],
            nested_line: false,
            carry: Vec::new(),
        }
    }

    fn push_piece(out: &mut Vec<Piece>, bytes: &[u8], nested: bool) {
        if !bytes.is_empty() {
            out.push((bytes.to_vec(), nested));
        }
    }

    /// The pieces of `chunk`, marks removed, in order.
    pub fn split(&mut self, chunk: &[u8]) -> Vec<Piece> {
        let mut data = std::mem::take(&mut self.carry);
        data.extend_from_slice(chunk);
        let mut out = Vec::new();
        let (mut start, mut i) = (0, 0);
        while let Some(off) = data[i..].iter().position(|&b| b == 0x1b || b == b'\n') {
            let p = i + off;
            if data[p] == b'\n' {
                // The line ends here, and its mark with it.
                Self::push_piece(&mut out, &data[start..=p], self.nested_line);
                self.nested_line = false;
                i = p + 1;
                start = i;
                continue;
            }
            let rest = &data[p..];
            if let Some((m, marks_line)) = self.marks.iter().find(|(m, _)| rest.starts_with(m)) {
                Self::push_piece(&mut out, &data[start..p], self.nested_line);
                self.nested_line |= *marks_line;
                i = p + m.len();
                start = i;
                continue;
            }
            if self.marks.iter().any(|(m, _)| m.starts_with(rest)) {
                // Maybe a mark cut off by the read: wait for the rest.
                Self::push_piece(&mut out, &data[start..p], self.nested_line);
                self.carry = rest.to_vec();
                return out;
            }
            i = p + 1;
        }
        Self::push_piece(&mut out, &data[start..], self.nested_line);
        out
    }

    /// At the end of the stream: whatever was held back.
    pub fn finish(&mut self) -> Vec<Piece> {
        let mut out = Vec::new();
        Self::push_piece(&mut out, &std::mem::take(&mut self.carry), self.nested_line);
        out
    }
}

/// Under another `relay run`: puts the outer relay's mark at the start of
/// every line we pass through, so it knows these lines are ours.
pub struct LineMarker {
    mark: Option<Vec<u8>>,
    at_line_start: bool,
}

impl LineMarker {
    /// Marks lines with `outer`'s token; with `None`, passes bytes unchanged.
    pub fn new(outer: Option<&str>) -> Self {
        Self { mark: outer.map(|t| marker(t, "line")), at_line_start: true }
    }

    /// `bytes` with a mark before each line that starts in them.
    pub fn mark<'a>(&mut self, bytes: &'a [u8]) -> std::borrow::Cow<'a, [u8]> {
        let Some(mark) = &self.mark else { return bytes.into() };
        let mut out = Vec::with_capacity(bytes.len() + mark.len());
        for line in bytes.split_inclusive(|&b| b == b'\n') {
            if self.at_line_start {
                out.extend_from_slice(mark);
            }
            out.extend_from_slice(line);
            self.at_line_start = line.ends_with(b"\n");
        }
        out.into()
    }
}

/// Copies a child's stream to our terminal unchanged (except for nesting
/// markers) and parses it, apart from what a nested relay already parsed.
async fn pump<R, W>(mut r: R, mut w: W, mut input: Input, mut nest: NestFilter, mut lines: LineMarker, session: &Session) -> Input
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
                let pieces = if n == 0 { nest.finish() } else { nest.split(&buf[..n]) };
                // Pass through first, so the terminal never waits on parsing.
                for (bytes, _) in &pieces {
                    let _ = w.write_all(&lines.mark(bytes)).await;
                }
                let _ = w.flush().await;
                for (bytes, nested) in &pieces {
                    if !nested {
                        input.feed(bytes, Instant::now(), &session.errors, &mut out);
                    }
                }
                if n == 0 {
                    input.finish(Instant::now(), &session.errors, &mut out);
                    session.pipeline.push_all(out.drain(..));
                    return input;
                }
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

/// How a wrapped command ended, by precedence: stopped by the relay (a
/// lost lease), else killed by a signal, else its exit code.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Ending {
    /// The relay stopped it; `code` is what it then exited with.
    Stopped { code: i32, reason: String },
    /// Killed by a signal, or terminated without a code.
    Killed { code: i32, signal: String },
    Exited(i32),
}

/// What the relay reports for an [`Ending`].
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Outcome {
    pub state: ReportedState,
    pub level: Level,
    pub reason: String,
    /// The code `relay run` exits with.
    pub code: i32,
}

impl Ending {
    pub fn of(code: i32, signal: Option<String>, stop_reason: Option<String>) -> Ending {
        match (stop_reason, signal) {
            (Some(reason), _) => Ending::Stopped { code, reason },
            (None, Some(signal)) => Ending::Killed { code, signal },
            (None, None) => Ending::Exited(code),
        }
    }

    /// The outcome table: only a clean exit is `done`. A stopped command
    /// that exited 0 still fails, with code 1.
    pub fn outcome(self) -> Outcome {
        let ok = |code: i32| if code == 0 { (ReportedState::Done, Level::Info) } else { (ReportedState::Error, Level::Error) };
        let (state, level, reason, code) = match self {
            Ending::Stopped { code, reason } => (ReportedState::Error, Level::Error, reason, if code == 0 { 1 } else { code }),
            Ending::Killed { code, signal } => {
                let (state, level) = ok(code);
                (state, level, signal, code)
            }
            Ending::Exited(code) => {
                let (state, level) = ok(code);
                (state, level, format!("exit code {code}"), code)
            }
        };
        Outcome { state, level, reason, code }
    }
}

/// How a wrapped command is run.
pub struct ExecOpts {
    pub cmd: Vec<String>,
    pub expect: Duration,
    pub parse: ParseOpts,
    pub relay_id: String,
    /// Becomes `Some(reason)` if the command must be stopped (lease lost).
    pub stop: Option<watch::Receiver<Option<String>>>,
    /// Process metrics every this long (`None`: off).
    pub sample: Option<Duration>,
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
        .env("CLAUDASH_OWNER", run.to_string())
        .env("CLAUDASH_RUN", run.to_string())
        .env("CLAUDASH_RELAY", &opts.relay_id);
    if std::env::var_os("PYTHONUNBUFFERED").is_none() {
        command.env("PYTHONUNBUFFERED", "1");
    }
    // Our own token for the commands under us; the outer relay's (if any) for our markers.
    let token = crate::ident::random_hex(16);
    command.env(CAPTURE_ENV, &token);
    let outer = std::env::var(CAPTURE_ENV).ok().filter(|t| !t.is_empty() && t.chars().all(|c| c.is_ascii_alphanumeric()));
    let child = match command.spawn() {
        Ok(c) => c,
        Err(e) => {
            let reason = format!("couldn't start {}: {e}", opts.cmd[0]);
            eprintln!("claudash relay: {reason}");
            session.push(Level::Error, Body::State(StateChange { state: ReportedState::Error, reason: Some(reason) }));
            return Ok(127);
        }
    };
    supervise(session, opts, child, &token, outer.as_deref()).await
}

/// Pumps, samples and stops a started command; reports how it ended.
async fn supervise(
    session: &Session,
    opts: ExecOpts,
    mut child: tokio::process::Child,
    token: &str,
    outer: Option<&str>,
) -> anyhow::Result<i32> {
    let run: &RunRef = &session.run;
    let pid = child.id();
    if let Some(p) = pid {
        let mut a = Attrs::new();
        a.insert(keys::PID.into(), p.into());
        session.push(Level::Info, Body::Run(RunMeta { title: None, attrs: a, expect: None, silent_after: None }));
    }
    let mut sampler = opts.sample.zip(pid).map(|(_, p)| TreeSampler::new(p));
    let mut last_sample: Option<Instant> = None;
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
    let out_input = Input::new(spec(StreamKind::Stdout, "stdout"));
    let err_input = Input::new(spec(StreamKind::Stderr, "stderr")).keep_tail(STDERR_TAIL);
    let out_pump = pump(stdout, tokio::io::stdout(), out_input, NestFilter::new(token), LineMarker::new(outer), session);
    let err_pump = pump(stderr, tokio::io::stderr(), err_input, NestFilter::new(token), LineMarker::new(outer), session);
    let pumps = async { tokio::join!(out_pump, err_pump) };
    tokio::pin!(pumps);

    let expect = WireDuration::from(opts.expect);
    // Heartbeats at min(expect, sample); `expect` keeps its meaning.
    let every = match (opts.sample, &sampler) {
        (Some(s), Some(_)) => s.min(opts.expect),
        _ => opts.expect,
    };
    let mut heartbeat = tokio::time::interval(every.max(Duration::from_millis(100)));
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
                let mut stats = Default::default();
                if let (Some(s), Some(period)) = (sampler.as_mut(), opts.sample) {
                    // Slack, so a tick that lands a hair early still samples.
                    let due = last_sample.is_none_or(|t: Instant| t.elapsed() + Duration::from_millis(50) >= period);
                    if due {
                        stats = s.sample();
                        last_sample = Some(Instant::now());
                    }
                }
                session.push(Level::Trace, Body::Heartbeat(Heartbeat { expect: Some(expect), alive: Some(true), stats }));
            }
            _ = tokio::signal::ctrl_c() => {
                // The terminal already sent Ctrl-C to the child (same process
                // group / console); we stay up to report how it ends.
                interrupts += 1;
                if interrupts >= 2 {
                    eprintln!("claudash relay: stopping {} (pid {pid:?})", opts.cmd[0]);
                    kill = true;
                }
            }
            _ = stop_changed => {
                if let Some(reason) = stop.as_ref().and_then(|rx| rx.borrow().clone()) {
                    eprintln!("claudash relay: {reason}; stopping {}", opts.cmd[0]);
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
    let o = Ending::of(code, signal, stop_reason).outcome();
    let mut attrs = Attrs::new();
    // The process's own code (not the one `relay run` exits with).
    attrs.insert("code".into(), code.into());
    attrs.insert("stderr_tail".into(), tail.into());
    session.push(o.level, Body::Event(Event { name: Some(events::EXIT.into()), msg: Some(o.reason.clone()), attrs }));
    session.push(Level::Trace, Body::Heartbeat(Heartbeat { expect: Some(expect), alive: Some(false), stats: Default::default() }));
    session.push(o.level, Body::State(StateChange { state: o.state, reason: Some(o.reason) }));
    o.code
}

#[cfg(test)]
mod tests {
    use super::*;

    fn v(s: &[&str]) -> Vec<String> {
        s.iter().map(|x| x.to_string()).collect()
    }

    #[test]
    fn ending_precedence_and_outcomes() {
        let row = |code, signal: Option<&str>, stop: Option<&str>| {
            let o = Ending::of(code, signal.map(str::to_owned), stop.map(str::to_owned)).outcome();
            (o.state, o.level, o.reason, o.code)
        };
        let (done, error) = (ReportedState::Done, ReportedState::Error);
        assert_eq!(row(0, None, None), (done, Level::Info, "exit code 0".into(), 0));
        assert_eq!(row(3, None, None), (error, Level::Error, "exit code 3".into(), 3));
        assert_eq!(row(137, Some("killed by signal 9"), None), (error, Level::Error, "killed by signal 9".into(), 137));
        // Stopped wins over a signal and a clean exit, and never exits 0.
        assert_eq!(row(0, None, Some("lease lost")), (error, Level::Error, "lease lost".into(), 1));
        assert_eq!(row(143, Some("killed by signal 15"), Some("lease lost")), (error, Level::Error, "lease lost".into(), 143));
    }

    /// Pieces as (text, nested) for readable asserts.
    fn pieces(p: Vec<Piece>) -> Vec<(String, bool)> {
        p.into_iter().map(|(b, n)| (String::from_utf8(b).unwrap(), n)).collect()
    }

    #[test]
    fn nest_filter_separates_nested_output() {
        let mut f = NestFilter::new("t0k");
        let l = String::from_utf8(marker("t0k", "line")).unwrap();
        let input = format!("own=1\n{l}inner=2\nown=3\n{l}inner=4\n");
        assert_eq!(pieces(f.split(input.as_bytes())), vec![
            ("own=1\n".into(), false),
            ("inner=2\n".into(), true),
            ("own=3\n".into(), false),
            ("inner=4\n".into(), true)
        ]);
        // colour codes and other escapes pass through as ours
        assert_eq!(pieces(f.split(b"\x1b[31mred\x1b[0m\n")), vec![("\x1b[31mred\x1b[0m\n".into(), false)]);
        // another relay's token isn't ours: plain output
        let other = String::from_utf8(marker("zzz", "begin")).unwrap();
        assert_eq!(pieces(f.split(other.as_bytes())), vec![(other.clone(), false)]);
    }

    #[test]
    fn nest_filter_handles_split_marks_and_long_lines() {
        let mut f = NestFilter::new("t0k");
        let l = marker("t0k", "line");
        // a mark cut in two by the read
        let (l1, l2) = l.split_at(5);
        assert_eq!(pieces(f.split(&[b"x\n".as_slice(), l1].concat())), vec![("x\n".into(), false)]);
        assert_eq!(pieces(f.split(&[l2, b"in".as_slice()].concat())), vec![("in".into(), true)]);
        // the line goes on in the next read, still nested, until its newline
        assert_eq!(pieces(f.split(b"ner\rmore\nown")), vec![("ner\rmore\n".into(), true), ("own".into(), false)]);
        // a lone ESC at the end of a read is held, then released at the end of the stream
        assert_eq!(pieces(f.split(b"\ny\x1b")), vec![("\n".into(), false), ("y".into(), false)]);
        assert_eq!(pieces(f.finish()), vec![("\x1b".into(), false)]);
    }

    #[test]
    fn a_lost_or_filtered_mark_costs_one_line_at_most() {
        // What broke a job: an older relay's `begin` reached us late (a
        // buffering `tr`) and its `end` never did (`grep` dropped it). Only
        // the line a `begin` starts is nested now; the job's own lines after
        // it still parse.
        let mut f = NestFilter::new("t0k");
        let b = String::from_utf8(marker("t0k", "begin")).unwrap();
        let input = format!("{b}warm-up 27 s\nvideo=121 video_total=153\nvideo=122 video_total=153\n");
        assert_eq!(pieces(f.split(input.as_bytes())), vec![
            ("warm-up 27 s\n".into(), true),
            ("video=121 video_total=153\n".into(), false),
            ("video=122 video_total=153\n".into(), false)
        ]);
        // an `end` alone changes nothing
        let e = String::from_utf8(marker("t0k", "end")).unwrap();
        assert_eq!(pieces(f.split(format!("{e}own\n").as_bytes())), vec![("own\n".into(), false)]);
    }

    #[test]
    fn line_marker_marks_every_line_once() {
        let l = String::from_utf8(marker("out", "line")).unwrap();
        let mut m = LineMarker::new(Some("out"));
        let text = |c: std::borrow::Cow<[u8]>| String::from_utf8(c.into_owned()).unwrap();
        assert_eq!(text(m.mark(b"a\nb")), format!("{l}a\n{l}b"));
        // `b` goes on in the next write: no second mark until a new line starts
        assert_eq!(text(m.mark(b"c\n")), "c\n");
        assert_eq!(text(m.mark(b"")), "");
        assert_eq!(text(m.mark(b"d\n")), format!("{l}d\n"));
        // not under another relay: unchanged
        assert_eq!(text(LineMarker::new(None).mark(b"a\nb")), "a\nb");
        // what we mark, the outer relay reads back as nested, mark removed
        let mut f = NestFilter::new("out");
        let marked = LineMarker::new(Some("out")).mark(b"x=1\ny=2\n").into_owned();
        assert_eq!(pieces(f.split(&marked)), vec![("x=1\n".into(), true), ("y=2\n".into(), true)]);
    }

    #[test]
    fn sources() {
        assert_eq!(default_source(&v(&["python", "-u", "scripts/train.py", "--lr", "1"])), "train");
        assert_eq!(default_source(&v(&["/usr/bin/cargo", "bench"])), "cargo");
        assert_eq!(default_source(&v(&["C:/tools/bench.exe"])), "bench");
        assert_eq!(default_source(&v(&["uv", "run", "eval.py"])), "eval");
        assert_eq!(default_source(&v(&["bash"])), "bash");
        assert_eq!(default_source(&v(&["python", "-m", "pkg.eval", "x"])), "eval");
        assert_eq!(default_source(&v(&["bun", "run", "mock/server.ts"])), "server");
        assert!(default_run_name().len() > 15);
    }

    #[test]
    fn titles() {
        let t = |s: &[&str]| default_title(&v(s));
        assert_eq!(t(&["python", "C:/long/path/train.py", "40"]), "train.py 40");
        assert_eq!(t(&["C:\\Python312\\python.exe", "-u", "C:\\x\\y\\train.py", "--data", "D:/d/set.csv"]), "train.py --data set.csv");
        assert_eq!(t(&["cargo", "bench", "--bench", "x"]), "cargo bench --bench x");
        assert_eq!(t(&["C:/Users/me/.cargo/bin/cargo.exe", "bench"]), "cargo bench");
        assert_eq!(t(&["bun", "run", "mock/server.ts"]), "server.ts");
        assert_eq!(t(&["deno", "run", "-A", "srv/main.ts", "--port", "1"]), "main.ts --port 1");
        assert_eq!(t(&["python3", "-m", "pkg.train", "--lr", "1e-4"]), "pkg.train --lr 1e-4");
        assert_eq!(t(&["node", "--inspect", "app.js"]), "app.js");
        assert_eq!(t(&["bash", "-c", "echo hi"]), "bash -c echo hi");
        assert_eq!(t(&["pwsh", "-File", "scripts/go.ps1"]), "go.ps1");
        assert_eq!(t(&["curl", "https://x.y/a/b"]), "curl https://x.y/a/b");
        let long = t(&["python", "train.py", &"x".repeat(200)]);
        assert_eq!(long.chars().count(), TITLE_MAX);
        assert!(long.ends_with('…'));
    }
}
