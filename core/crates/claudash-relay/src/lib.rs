//! claudash relay. Entry point: [`run`]. See `docs/design.md` §3.3–§3.6 and §6.
//!
//! Commands: `daemon`, `run`, `watch`, `send`, `lock`, `acquire`, `renew`,
//! `release`, `hook`, `install-hooks`. Everything a short-lived command
//! can't deliver right away stays on disk (a spool or the queue directory)
//! for the daemon.

pub mod agents;
pub mod client;
pub mod config;
pub mod context;
pub mod daemon;
pub mod ident;
pub mod input;
pub mod level;
pub mod lock;
pub mod nudge;
pub mod parse;
pub mod project;
pub mod rawhttp;
pub mod send;
pub mod ship;
pub mod spool;
pub mod stats;
#[doc(hidden)]
pub mod testkit;
pub mod watch;
pub mod wrap;

use crate::config::{Env, ProcessEnv};
use crate::context::{Ctx, Session};
use crate::parse::{Format, ParseOpts};
use anyhow::{Context as _, bail};
use clap::{Args, Subcommand};
use claudash_proto::api::{AcquireReq, DEFAULT_LEASE_TTL, LockMode, LockScope};
use claudash_proto::ingest::{Body, Event, Level, ReportedState, RunMeta, StateChange};
use claudash_proto::{Attrs, Duration as WireDuration, ResourceName, RunRef};
use std::path::{Path, PathBuf};
use std::time::{Duration, SystemTime, UNIX_EPOCH};

fn parse_duration(s: &str) -> Result<Duration, String> {
  humantime::parse_duration(s.trim()).map_err(|e| format!("{e} (use units, e.g. 30s, 5m, 1h 30m)"))
}

/// Options for every relay command.
#[derive(Args, Clone, Debug, Default)]
pub struct GlobalOpts {
  /// Server URL, or a bare host[:port] (http, port 7700). Default: $CLAUDASH_URL,
  /// then `server` in relay.toml, then http://127.0.0.1:7700.
  #[arg(long, global = true, value_name = "URL")]
  pub server: Option<String>,
  /// relay.toml to read. Default: $CLAUDASH_RELAY_CONFIG, then <config dir>/claudash/relay.toml.
  #[arg(long, global = true, value_name = "FILE")]
  pub config: Option<PathBuf>,
  /// State dir (spool, cursors, relay id, queue). Default: $CLAUDASH_RELAY_STATE,
  /// then `state_dir` in relay.toml, then <local data dir>/claudash/relay.
  #[arg(long, global = true, value_name = "DIR")]
  pub state_dir: Option<PathBuf>,
}

#[derive(Args)]
pub struct RelayArgs {
  #[command(flatten)]
  pub global: GlobalOpts,
  #[command(subcommand)]
  pub cmd: RelayCmd,
}

/// Which run a wrapped command reports as.
#[derive(Args, Clone, Debug, Default)]
pub struct RunIdOpts {
  /// Source name. Default: the program's (or the script's) name.
  #[arg(long, value_name = "S")]
  pub source: Option<String>,
  /// Run name. Default: start time plus a random suffix.
  #[arg(long, value_name = "R")]
  pub run: Option<String>,
  /// Owner run (source/run). Default: $CLAUDASH_OWNER, then `owner` in relay.toml.
  #[arg(long, value_name = "S/R")]
  pub owner: Option<String>,
  /// Heartbeat interval; the server marks the run lost after 3x this.
  #[arg(long, default_value = "30s", value_parser = parse_duration)]
  pub expect: Duration,
  /// How lines are parsed.
  #[arg(long, value_enum, default_value = "auto")]
  pub format: Format,
  /// Process metrics (memory, CPU, disk, GPU of the command and its
  /// children) every this long, sent with heartbeats.
  #[arg(long, default_value = "10s", value_parser = parse_duration)]
  pub sample: Duration,
  /// No process metrics.
  #[arg(long)]
  pub no_stats: bool,
  /// After the command exits, how long to keep trying to deliver.
  #[arg(long, default_value = "5s", value_parser = parse_duration)]
  pub flush_timeout: Duration,
  /// Title on the dashboard. Default: the command line, shortened.
  #[arg(long)]
  pub title: Option<String>,
  /// What the job is working towards, in one sentence (shown under its title).
  #[arg(long)]
  pub goal: Option<String>,
  /// The agent that started this can't go on until it ends (while it runs, the
  /// agent shows as waiting, not as needing you). Automatic for a job the
  /// session started as a background task; use this for detached launches.
  #[arg(long, conflicts_with = "service")]
  pub awaited: bool,
  /// A long-lived service (dev server, watcher): never awaited.
  #[arg(long)]
  pub service: bool,
}

impl RunIdOpts {
  /// Whether the agent that started this job waits for it: `--service` /
  /// `--awaited`, else true if the agent session whose shell runs it
  /// just started it as a background task. Only for a job right under the
  /// session, not a step inside another relay run.
  fn awaited_by_agent(&self, env: &dyn Env, state_dir: &Path, cmd: &[String]) -> Option<bool> {
    if self.service {
      return Some(false);
    }
    if self.awaited {
      return Some(true);
    }
    if env.var("CLAUDASH_RUN").is_some() {
      return None;
    }
    let needles = ["relay run".to_owned(), "relay lock".to_owned(), wrap::default_source(cmd)];
    let now = SystemTime::now().duration_since(UNIX_EPOCH).unwrap_or_default().as_millis() as u64;
    agents::adapters().iter().any(|a| a.launched_in_background(env, state_dir, &needles, now)).then_some(true)
  }

  /// `--goal`, whether the agent awaits it, and whether the agent hears of
  /// its end anyway (a background task: not `--awaited`, which detaches), as
  /// run attrs added to `extra`.
  fn job_attrs(&self, env: &dyn Env, state_dir: &Path, cmd: &[String], mut extra: Attrs) -> Attrs {
    if let Some(g) = self.goal.as_deref().map(str::trim).filter(|g| !g.is_empty()) {
      extra.insert(claudash_proto::api::attrs::GOAL.into(), g.into());
    }
    if let Some(a) = self.awaited_by_agent(env, state_dir, cmd) {
      extra.insert(claudash_proto::api::attrs::AWAITED.into(), a.into());
      if a && !self.awaited {
        extra.insert(claudash_proto::api::attrs::WAKES_AGENT.into(), true.into());
      }
    }
    extra
  }
}

#[derive(Args, Clone, Debug)]
pub struct LeaseOpts {
  /// Resource name, e.g. gpu0.
  pub resource: String,
  /// Exclusive lease (no other holders). Default: shared.
  #[arg(long)]
  pub exclusive: bool,
  /// How long to wait for the grant.
  #[arg(long, default_value = "30m", value_parser = parse_duration)]
  pub timeout: Duration,
  /// Higher goes first.
  #[arg(long, default_value_t = 0, allow_negative_numbers = true)]
  pub priority: i32,
  /// Lease lifetime without renewal. Default 5m (DEFAULT_LEASE_TTL).
  #[arg(long, value_parser = parse_duration)]
  pub ttl: Option<Duration>,
  /// Shown in the UI.
  #[arg(long)]
  pub note: Option<String>,
  /// Use the global lock of this name, shared by all machines, instead of
  /// this machine's. The two are separate: neither blocks the other.
  #[arg(long)]
  pub lock_global: bool,
}

#[derive(Subcommand)]
pub enum RelayCmd {
  /// Long-running relay for this machine: watched files, UDP 127.0.0.1:7701,
  /// HTTP 127.0.0.1:7702, the hook queue, leftovers of `run`.
  Daemon,
  /// Wrap a command: pass its output through, parse it, report its state.
  Run {
    #[command(flatten)]
    id: RunIdOpts,
    /// The command and its arguments (after `--`).
    #[arg(required = true, trailing_var_arg = true, allow_hyphen_values = true, value_name = "CMD")]
    cmd: Vec<String>,
  },
  /// Watch files in the foreground (without a daemon).
  Watch {
    /// Files or globs. New files matching a glob are picked up.
    #[arg(required = true)]
    paths: Vec<String>,
    #[arg(long, default_value = "watch")]
    source: String,
    /// Run name template: {stem} {file} {parent_dir} {date} {host}.
    #[arg(long, default_value = "{stem}")]
    run: String,
    #[arg(long, value_name = "S/R")]
    owner: Option<String>,
    #[arg(long, value_enum, default_value = "auto")]
    format: Format,
    /// Lines may set source/run themselves.
    #[arg(long)]
    allow_override: bool,
    /// Skip what is already in files seen for the first time.
    #[arg(long)]
    from_end: bool,
    /// Project id for the files' runs. Default: detected from each file's
    /// git checkout; "" for none.
    #[arg(long)]
    project: Option<String>,
    /// Polling interval (in addition to file notifications).
    #[arg(long, default_value = "1s", value_parser = parse_duration)]
    poll: Duration,
  },
  /// Give an agent session a title and goal on the dashboard:
  /// `claudash relay describe --title "Fix login" --goal "Make SSO logins survive a restart"`.
  Describe {
    /// Run (source/run). Default: the agent session this runs in
    /// (e.g. $CLAUDE_CODE_SESSION_ID), else $CLAUDASH_OWNER.
    #[arg(long, value_name = "S/R")]
    run: Option<String>,
    /// A short title (a few words).
    #[arg(long)]
    title: Option<String>,
    /// What the run is working towards, in one sentence.
    #[arg(long)]
    goal: Option<String>,
    /// The agent running the session, e.g. its model (`claude-opus-5-5`).
    #[arg(long)]
    agent: Option<String>,
    /// How hard the agent is set to think (`low` … `max`).
    #[arg(long)]
    effort: Option<String>,
  },
  /// Send one record: `claudash relay send step=10 loss=0.3 msg="saved ckpt"`.
  Send {
    /// Run (source/run). Default: $CLAUDASH_RUN.
    #[arg(long, value_name = "S/R")]
    run: Option<String>,
    #[arg(long, value_name = "S/R")]
    owner: Option<String>,
    /// Level, overriding level=… and prefix words.
    #[arg(long)]
    level: Option<String>,
    /// key=value pairs and words (words become the message).
    #[arg(trailing_var_arg = true, allow_hyphen_values = true)]
    args: Vec<String>,
  },
  /// Hold a lease on a resource while a command runs.
  Lock {
    #[command(flatten)]
    lease: LeaseOpts,
    /// Run the command without the lease if claudash can't be reached.
    #[arg(long)]
    fail_open: bool,
    #[command(flatten)]
    id: RunIdOpts,
    #[arg(required = true, trailing_var_arg = true, allow_hyphen_values = true, value_name = "CMD")]
    cmd: Vec<String>,
  },
  /// Acquire a lease and print its id (for agents; release it with `release`).
  Acquire {
    #[command(flatten)]
    lease: LeaseOpts,
    /// Holder run (source/run). Default: $CLAUDASH_RUN, then $CLAUDASH_OWNER.
    #[arg(long, value_name = "S/R")]
    holder: Option<String>,
  },
  /// Renew a lease by id (leases expire after their ttl without renewal).
  Renew { lease: u64 },
  /// Release a lease (or cancel a queued request) by id.
  Release { lease: u64 },
  /// Take over another session's running jobs (e.g. after forking it): its
  /// open runs move under this session, and so do jobs it starts later.
  Adopt {
    /// The session whose jobs to take (source/run), e.g. claude-code/<id>.
    #[arg(value_name = "FROM")]
    from: String,
    /// The new owner. Default: the agent session this runs in, else $CLAUDASH_OWNER.
    #[arg(long, value_name = "S/R")]
    run: Option<String>,
  },
  /// Show the project detected for a directory (default: the current one).
  Project { dir: Option<PathBuf> },
  /// Take jobs you've dealt with (fixed, re-ran, or no longer need) out of
  /// the user's "needs you": `claudash relay dismiss --note "fixed the path, re-ran as train/x2"`.
  /// With no runs: every job under this session that is silent, lost or
  /// failed. A dismissed job comes back if its status changes.
  Dismiss {
    /// Runs (source/run). Default: this session's jobs in trouble.
    #[arg(value_name = "S/R")]
    runs: Vec<String>,
    /// What you did about them, shown on their run pages.
    #[arg(long)]
    note: Option<String>,
    /// Archive them too: hidden from the overview as well (data kept), for
    /// jobs that don't matter any more.
    #[arg(long)]
    archive: bool,
    /// With no runs given: whose jobs. Default: the agent session this runs
    /// in, else $CLAUDASH_OWNER.
    #[arg(long, value_name = "S/R")]
    session: Option<String>,
  },
}

/// The run a `relay run` / `relay lock` reports as. A step given the same
/// name as the job it runs inside would report as that job, and end it when
/// the step ends: it becomes the job's child `<job>/step` instead, with a
/// warning.
fn run_ref_for(id: &RunIdOpts, cmd: &[String], env: &dyn Env) -> RunRef {
  let source = id.source.clone().unwrap_or_else(|| wrap::default_source(cmd));
  let name = id.run.clone().unwrap_or_else(wrap::default_run_name);
  let run = ident::run_ref(&source, &name);
  if env.var("CLAUDASH_RUN").as_deref() != Some(run.to_string().as_str()) {
    return run;
  }
  let step = ident::run_ref(&source, &format!("{name}/step"));
  eprintln!("claudash relay: {run} is the job this command runs inside; reporting it as {step} instead");
  step
}

fn exec_opts(
  id: &RunIdOpts,
  cmd: Vec<String>,
  relay_id: String,
  stop: Option<tokio::sync::watch::Receiver<Option<String>>>,
) -> wrap::ExecOpts {
  let sample = (!id.no_stats).then_some(id.sample);
  wrap::ExecOpts { cmd, expect: id.expect, parse: ParseOpts { format: id.format, ..Default::default() }, relay_id, stop, sample }
}

/// What a job needs to know when its command fails, for the agent that
/// started it ([`JobEnd::failed`]).
struct JobEnd {
  run: RunRef,
  /// What the foreground call that ran it contains: `relay run` / `relay
  /// lock`, and the title (else the program's name).
  needles: Vec<String>,
  started_ms: u64,
  /// A step inside another relay run: the outer job speaks for it.
  step: bool,
}

impl JobEnd {
  fn new(run: &RunRef, env: &dyn Env, verb: &str, id: &RunIdOpts, cmd: &[String]) -> Self {
    let what = id.title.clone().filter(|t| !t.trim().is_empty()).unwrap_or_else(|| wrap::default_source(cmd));
    JobEnd {
      run: run.clone(),
      needles: vec![format!("relay {verb}"), what],
      started_ms: SystemTime::now().duration_since(UNIX_EPOCH).unwrap_or_default().as_millis() as u64,
      step: env.var("CLAUDASH_RUN").is_some(),
    }
  }

  /// The command failed. An agent waiting on it in a foreground call sees
  /// that there, so the run is marked `wakes_agent` (no nudge). Either way an
  /// agent is told, in one line, how to clear it from the user's "needs you".
  fn failed(&self, session: &Session, env: &dyn Env, state_dir: &Path) {
    if self.step || agents::session_from_env(env).is_none() {
      return;
    }
    if agents::adapters().iter().any(|a| a.watching(env, state_dir, &self.needles, self.started_ms)) {
      let mut attrs = Attrs::new();
      attrs.insert(claudash_proto::api::attrs::WAKES_AGENT.into(), true.into());
      session.push(Level::Info, Body::Run(RunMeta { title: None, attrs, expect: None, silent_after: None }));
    }
    eprintln!("claudash: {} failed; once dealt with: claudash relay dismiss {} --note \"<what you did>\"", self.run, self.run);
  }
}

async fn cmd_run(ctx: &Ctx, env: &dyn Env, id: RunIdOpts, cmd: Vec<String>) -> anyhow::Result<i32> {
  let owner = config::resolve_owner(id.owner.as_deref(), env, None, ctx.cfg.owner.as_deref())?;
  let run = run_ref_for(&id, &cmd, env);
  let end = JobEnd::new(&run, env, "run", &id, &cmd);
  let session = Session::start(ctx, run, owner)?;
  wrap::announce(&session, &cmd, id.title.as_deref(), id.expect, id.job_attrs(env, &ctx.state_dir, &cmd, Attrs::new())).await;
  let relay_id = session.pipeline.relay_id().to_owned();
  let code = wrap::exec(&session, exec_opts(&id, cmd, relay_id, None)).await?;
  if code != 0 {
    end.failed(&session, env, &ctx.state_dir);
  }
  session.finish(id.flush_timeout).await;
  Ok(code)
}

fn acquire_req(l: &LeaseOpts, holder: RunRef, note: Option<String>) -> anyhow::Result<AcquireReq> {
  // Default: this machine's scope; `--lock-global` uses the global scope.
  let scope = if l.lock_global { LockScope::Global } else { LockScope::Machine { host: crate::ident::host() } };
  Ok(AcquireReq {
    resource: ResourceName::new(l.resource.clone()).with_context(|| format!("resource {:?}", l.resource))?,
    mode: if l.exclusive { LockMode::Exclusive } else { LockMode::Shared },
    holder,
    ttl: l.ttl.map(WireDuration::from),
    wait: Some(WireDuration::from(l.timeout)),
    priority: l.priority,
    note: l.note.clone().or(note),
    scope: Some(scope),
  })
}

/// "timed out waiting for gpu0 after 30m (position 2)" and the like.
fn acquire_error_message(e: &lock::AcquireError, l: &LeaseOpts) -> String {
  match e {
    lock::AcquireError::TimedOut { lease, position, cancel_error } => {
      let mut s = format!("timed out waiting for {} after {} (position {position})", l.resource, humantime::format_duration(l.timeout));
      if let Some(c) = cancel_error {
        s.push_str(&format!("; couldn't cancel queued lease {lease}: {c}"));
      }
      s
    }
    other => format!("couldn't lock {}: {other}", l.resource),
  }
}

fn event(name: &str, msg: String, attrs: Attrs) -> Body {
  Body::Event(Event { name: Some(name.into()), msg: Some(msg), attrs })
}

async fn cmd_lock(ctx: &Ctx, env: &dyn Env, l: LeaseOpts, fail_open: bool, id: RunIdOpts, cmd: Vec<String>) -> anyhow::Result<i32> {
  let owner = config::resolve_owner(id.owner.as_deref(), env, None, ctx.cfg.owner.as_deref())?;
  let run = run_ref_for(&id, &cmd, env);
  let client = ctx.client()?;
  let end = JobEnd::new(&run, env, "lock", &id, &cmd);
  let session = Session::start(ctx, run.clone(), owner)?;
  let mut extra = Attrs::new();
  extra.insert("lock".into(), l.resource.clone().into());
  wrap::announce(&session, &cmd, id.title.as_deref(), id.expect, id.job_attrs(env, &ctx.state_dir, &cmd, extra)).await;
  let req = acquire_req(&l, run.clone(), Some(cmd.join(" ")))?;
  let mut a = Attrs::new();
  a.insert("resource".into(), l.resource.clone().into());
  session.push(Level::Info, event("lock_wait", format!("waiting for {}", l.resource), a.clone()));
  let ttl = l.ttl.unwrap_or(DEFAULT_LEASE_TTL.as_std());
  let (lease, keeper) = match lock::acquire(&client, req).await {
    Ok(lease) => {
      let mut a = a.clone();
      a.insert("lease".into(), lease.id.into());
      if let Some(f) = lock::fence(&lease) {
        a.insert("fence".into(), f.into());
      }
      session.push(Level::Info, event("lock_granted", format!("holding {}", l.resource), a));
      let (task, rx) = lock::keep_alive(client.clone(), lease.clone(), ttl);
      (Some(lease), Some((task, rx)))
    }
    Err(lock::AcquireError::Unreachable(e)) if fail_open => {
      eprintln!("claudash relay: {e}; running without the {} lock (--fail-open)", l.resource);
      session.push(Level::Warn, event("lock_skipped", format!("ran without {}: {e}", l.resource), a));
      (None, None)
    }
    Err(e) => {
      let reason = acquire_error_message(&e, &l);
      eprintln!("claudash relay: {reason}");
      // A timed-out request was already cancelled by id; the run fails
      // (non-zero exit means `error` throughout the relay).
      let state = StateChange { state: ReportedState::Error, reason: Some(format!("{reason}; command not run")) };
      session.push(Level::Error, Body::State(state));
      session.finish(id.flush_timeout).await;
      return Ok(1);
    }
  };
  let relay_id = session.pipeline.relay_id().to_owned();
  let stop = keeper.as_ref().map(|(_, rx)| rx.clone());
  let code = wrap::exec(&session, exec_opts(&id, cmd, relay_id, stop)).await;
  if code.as_ref().is_ok_and(|c| *c != 0) {
    end.failed(&session, env, &ctx.state_dir);
  }
  if let Some((task, _)) = keeper {
    task.abort();
  }
  if let Some(lease) = lease
    && let Err(e) = lock::release(&client, lease.id).await
  {
    eprintln!("claudash relay: releasing lease {}: {e}", lease.id);
  }
  session.finish(id.flush_timeout).await;
  code
}

fn holder_from(flag: Option<&str>, env: &dyn Env) -> anyhow::Result<RunRef> {
  let h = flag.map(str::to_owned).or_else(|| env.var("CLAUDASH_RUN")).or_else(|| env.var("CLAUDASH_OWNER"));
  let Some(h) = h else { bail!("no holder: pass --holder source/run, or run under CLAUDASH_RUN / CLAUDASH_OWNER") };
  h.parse().with_context(|| format!("holder {h:?} is not \"source/run\""))
}

/// `run` meta for a lease holder named by `relay acquire`: its working
/// directory, host and project (from the directory's checkout), and its
/// owner, so it lands in the right project like a `relay run` would.
fn holder_meta(holder: RunRef, owner: Option<RunRef>, cwd: &Path) -> claudash_proto::ingest::Message {
  let mut attrs = Attrs::new();
  attrs.insert(claudash_proto::api::attrs::CWD.into(), cwd.display().to_string().into());
  attrs.insert("host".into(), ident::display_host().into());
  if let Some(p) = project::detect(cwd) {
    attrs.extend(p.attrs());
  }
  ident::message(holder, owner, Level::Info, Body::Run(RunMeta { title: None, attrs, expect: None, silent_after: None }))
}

/// Which run `relay describe` describes: `--run`, else the agent session it
/// runs in, else `$CLAUDASH_OWNER`.
fn describe_target(flag: Option<String>, env: &dyn Env) -> anyhow::Result<RunRef> {
  let session = agents::session_from_env(env).map(|r| r.to_string());
  let r = flag.or(session).or_else(|| env.var("CLAUDASH_OWNER"));
  let Some(r) = r else { bail!("no run: pass --run source/run, or run inside an agent session") };
  r.parse().with_context(|| format!("run {r:?} is not \"source/run\""))
}

/// The run meta for `relay describe`: the title, and the goal, agent and
/// effort as attrs. `None` if all are missing or blank.
fn describe_meta(title: Option<String>, goal: Option<String>, agent: Option<String>, effort: Option<String>) -> Option<RunMeta> {
  use claudash_proto::api::attrs as keys;
  let clean = |s: Option<String>| s.map(|s| s.split_whitespace().collect::<Vec<_>>().join(" ")).filter(|s| !s.is_empty());
  let title = clean(title);
  let attrs: Attrs = [(keys::GOAL, goal), (keys::AGENT, agent), (keys::EFFORT, effort)]
    .into_iter()
    .filter_map(|(k, v)| clean(v).map(|v| (k.to_owned(), v.into())))
    .collect();
  (title.is_some() || !attrs.is_empty()).then_some(RunMeta { title, attrs, expect: None, silent_after: None })
}

/// Runs a relay command and returns the process exit code.
pub async fn execute(args: RelayArgs, env: &dyn Env) -> anyhow::Result<i32> {
  let g = args.global;
  if let RelayCmd::Project { dir } = &args.cmd {
    let dir = match dir {
      Some(d) => d.clone(),
      None => std::env::current_dir()?,
    };
    let (found, how) = match project::detect(&dir) {
      Some(p) => (Some(p), "a git checkout"),
      None => (project::plain(&dir), "not a git checkout: an agent session started here uses the folder"),
    };
    match found {
      Some(p) => println!("id:       {}\nname:     {}\nroot:     {}\nlocation: {}\n({how})", p.id, p.name, p.root, p.loc),
      None => println!("no project: {} is not a git checkout, and is a home or root folder", dir.display()),
    }
    return Ok(0);
  }
  let ctx = Ctx::load(&g, env)?;
  match args.cmd {
    RelayCmd::Project { .. } => Ok(0),
    RelayCmd::Daemon => daemon::daemon(&ctx, env, None).await.map(|_| 0),
    RelayCmd::Run { id, cmd } => cmd_run(&ctx, env, id, cmd).await,
    RelayCmd::Watch { paths, source, run, owner, format, allow_override, from_end, project, poll } => {
      let owner = config::resolve_owner(owner.as_deref(), env, None, ctx.cfg.owner.as_deref())?;
      let specs = paths
        .iter()
        .map(|p| watch::WatchSpec {
          pattern: watch::normalize_pattern(p),
          source: source.clone(),
          run: run.clone(),
          owner: owner.clone(),
          opts: ParseOpts { format, ..Default::default() },
          allow_override,
          start: if from_end { config::StartAt::End } else { config::StartAt::Beginning },
          project: project.clone(),
        })
        .collect();
      watch_foreground(&ctx, specs, poll, None).await.map(|_| 0)
    }
    RelayCmd::Describe { run, title, goal, agent, effort } => {
      let run = describe_target(run, env)?;
      // The chat already has a title in the agent's app: that one is shown.
      let app_titled = agents::adapters().iter().any(|a| a.has_app_title(env));
      let title = title.filter(|_| !app_titled);
      if app_titled {
        eprintln!("claudash relay: the chat's title from the agent's app is used; only the goal is set");
      }
      let Some(meta) = describe_meta(title, goal, agent, effort) else {
        bail!("nothing to describe: give --title, --goal, --agent and/or --effort")
      };
      let goal = meta.attrs.get(claudash_proto::api::attrs::GOAL).and_then(|g| g.as_str()).map(str::to_owned);
      let described = agents::Described {
        title: meta.title.is_some(),
        goal: goal.as_deref(),
        agent: meta.attrs.contains_key(claudash_proto::api::attrs::AGENT),
      };
      let m = ident::message(run.clone(), None, Level::Info, Body::Run(meta));
      send::deliver(&ctx, &[m]).await?;
      // No more first-prompt titles; the goal reminder shows the new goal.
      for a in agents::adapters() {
        a.described(&ctx.state_dir, &run, &described)?;
      }
      eprintln!("claudash relay: described {run}");
      Ok(0)
    }
    RelayCmd::Send { run, owner, level, args } => {
      let run = run.or_else(|| env.var("CLAUDASH_RUN"));
      let Some(run) = run else { bail!("no run: pass --run source/run or set CLAUDASH_RUN") };
      let run: RunRef = run.parse().with_context(|| format!("run {run:?} is not \"source/run\""))?;
      let owner = config::resolve_owner(owner.as_deref(), env, None, ctx.cfg.owner.as_deref())?;
      let level = level.map(|l| level::parse_level(&l).with_context(|| format!("unknown level {l:?}"))).transpose()?;
      if args.is_empty() {
        bail!("nothing to send: give key=value pairs and/or words");
      }
      let m = send::build_record(&args, run, owner, level);
      send::deliver(&ctx, &[m]).await?;
      Ok(0)
    }
    RelayCmd::Lock { lease, fail_open, id, cmd } => cmd_lock(&ctx, env, lease, fail_open, id, cmd).await,
    RelayCmd::Acquire { lease, holder } => {
      let holder = holder_from(holder.as_deref(), env)?;
      // The server would create the holder run bare; give it what `relay run` would.
      let owner = config::resolve_owner(None, env, None, ctx.cfg.owner.as_deref())?.filter(|o| *o != holder);
      let cwd = std::env::current_dir().unwrap_or_default();
      send::deliver(&ctx, &[holder_meta(holder.clone(), owner, &cwd)]).await?;
      let req = acquire_req(&lease, holder, None)?;
      match lock::acquire(&ctx.client()?, req).await {
        Ok(l) => {
          println!("{}", l.id);
          eprintln!(
            "claudash relay: lease {} on {} granted (fence {:?}); it expires after {} unless renewed",
            l.id,
            l.resource,
            lock::fence(&l),
            humantime::format_duration(lease.ttl.unwrap_or(DEFAULT_LEASE_TTL.as_std()))
          );
          Ok(0)
        }
        Err(e) => {
          eprintln!("claudash relay: {}", acquire_error_message(&e, &lease));
          Ok(1)
        }
      }
    }
    RelayCmd::Renew { lease } => {
      let l = lock::renew(&ctx.client()?, lease, Duration::from_secs(30)).await?;
      println!("{}", serde_json::to_string(&l.state)?);
      Ok(if lock::fence(&l).is_some() { 0 } else { 1 })
    }
    RelayCmd::Release { lease } => {
      lock::release(&ctx.client()?, lease).await?;
      Ok(0)
    }
    RelayCmd::Dismiss { runs, note, archive, session } => cmd_dismiss(&ctx, env, runs, note, archive, session).await,
    RelayCmd::Adopt { from, run } => {
      let from: RunRef = from.parse().with_context(|| format!("run {from:?} is not \"source/run\""))?;
      let to = describe_target(run, env)?;
      let cmd = claudash_proto::api::Command::AdoptRuns { from: from.clone(), to: to.clone() };
      let reply = ctx.client()?.call(&claudash_proto::api::Request::Command(cmd), Duration::from_secs(10)).await?;
      let n = match reply {
        claudash_proto::api::Reply::Adopted { runs } => runs,
        other => bail!("unexpected reply: {other:?}"),
      };
      eprintln!("claudash relay: {to} adopted {n} open run(s) from {from}; jobs {from} starts from now on go under {to} too");
      Ok(0)
    }
  }
}

/// `claudash relay dismiss`: the runs given, else the session's jobs in
/// trouble ([`nudge::open_trouble`]), dismissed (with the note) and
/// archived if asked.
async fn cmd_dismiss(
  ctx: &Ctx,
  env: &dyn Env,
  runs: Vec<String>,
  note: Option<String>,
  archive: bool,
  session: Option<String>,
) -> anyhow::Result<i32> {
  use claudash_proto::api::{Command, Request};
  let client = ctx.client()?;
  let timeout = Duration::from_secs(10);
  let targets: Vec<(RunRef, String)> = if runs.is_empty() {
    let session = describe_target(session, env)?;
    let found = nudge::open_trouble(&client, &session).await?;
    if found.is_empty() {
      eprintln!("claudash relay: no silent, lost or failed jobs under {session} in needs you");
      return Ok(0);
    }
    found.into_iter().map(|r| (r.run.clone(), nudge::describe(&r))).collect()
  } else {
    runs
      .iter()
      .map(|r| r.parse::<RunRef>().map(|x| (x.clone(), x.to_string())).with_context(|| format!("run {r:?} is not \"source/run\"")))
      .collect::<anyhow::Result<_>>()?
  };
  let mut failed = 0;
  for (run, label) in &targets {
    let mut r =
      client.call(&Request::Command(Command::DismissRun { run: run.clone(), dismissed: true, note: note.clone() }), timeout).await;
    if archive && r.is_ok() {
      r = client.call(&Request::Command(Command::ArchiveRun { run: run.clone(), archived: true }), timeout).await;
    }
    match r {
      Ok(_) => eprintln!("claudash relay: {} {label}", if archive { "archived" } else { "dismissed" }),
      Err(e) => {
        failed += 1;
        eprintln!("claudash relay: couldn't dismiss {run}: {e}");
      }
    }
  }
  Ok(if failed > 0 { 1 } else { 0 })
}

/// `claudash relay watch`: its own spool and shipper, cursors in the state dir.
pub async fn watch_foreground(
  ctx: &Ctx,
  specs: Vec<watch::WatchSpec>,
  poll: Duration,
  stop: Option<tokio::sync::watch::Receiver<bool>>,
) -> anyhow::Result<()> {
  let id = format!("{}.watch", ctx.relay_id()?);
  let dir = ctx.state_dir.join("watch-spool");
  let spool = spool::Spool::open(&dir, &id, ctx.spool_max()).context("is another `claudash relay watch` running on this state dir?")?;
  let pipeline = ship::Pipeline::new(spool);
  let errors = std::sync::Arc::new(input::ErrorReporter::new());
  let (tx, rx) = tokio::sync::watch::channel(false);
  let ship_task = pipeline.start(ctx.client()?, rx.clone());
  let fw = watch::FileWatcher::new(specs, &ctx.state_dir.join("watch-cursors.json"), errors.clone());
  let watcher = tokio::spawn(watch::run_watcher(fw, pipeline.clone(), poll, rx));
  match stop {
    Some(mut s) => ship::wait_stop(&mut s).await,
    None => {
      let _ = tokio::signal::ctrl_c().await;
    }
  }
  let _ = tx.send(true);
  let _ = watcher.await;
  pipeline.push_all(errors.report());
  pipeline.drain(Duration::from_secs(3)).await;
  let _ = ship_task.await;
  Ok(())
}

/// `claudash relay …` from the `claudash` binary. Exits with the wrapped command's
/// code for `run` and `lock`.
pub async fn run(args: RelayArgs) -> anyhow::Result<()> {
  let code = execute(args, &ProcessEnv).await?;
  if code != 0 {
    std::process::exit(code);
  }
  Ok(())
}

#[cfg(test)]
mod tests {
  use super::*;
  use crate::testkit::TestEnv as MapEnv;

  #[test]
  fn acquire_gives_its_holder_a_project() {
    let d = tempfile::tempdir().unwrap();
    std::fs::create_dir_all(d.path().join(".git")).unwrap();
    std::fs::write(d.path().join(".git").join("config"), "[remote \"origin\"]\n\turl = git@github.com:me/adfucker.git\n").unwrap();
    let holder: RunRef = "brandmask/hold-flow-cls".parse().unwrap();
    let m = holder_meta(holder.clone(), Some("claude-code/s1".parse().unwrap()), d.path());
    assert_eq!(m.run, holder);
    assert_eq!(m.owner.as_ref().map(ToString::to_string).as_deref(), Some("claude-code/s1"));
    let Body::Run(meta) = &m.body else { panic!("{m:?}") };
    assert_eq!(meta.attrs["project"], "github.com/me/adfucker");
    assert_eq!(meta.attrs["cwd"], d.path().display().to_string());
    // outside git: no project attrs (it inherits its owner's, if any)
    let outside = tempfile::tempdir().unwrap();
    let Body::Run(meta) = holder_meta(holder, None, outside.path()).body else { panic!() };
    assert!(!meta.attrs.contains_key("project"));
  }

  #[test]
  fn describe_finds_its_session_and_cleans_text() {
    crate::testkit::register_fake_agent();
    let env = MapEnv::new(&[("FAKE_AGENT_SESSION", "abc-123"), ("CLAUDASH_OWNER", "train/x")]);
    assert_eq!(describe_target(None, &env).unwrap().to_string(), "fake-agent/abc-123");
    assert_eq!(describe_target(Some("bench/b".into()), &env).unwrap().to_string(), "bench/b");
    let only_owner = MapEnv::new(&[("CLAUDASH_OWNER", "train/x")]);
    assert_eq!(describe_target(None, &only_owner).unwrap().to_string(), "train/x");
    assert!(describe_target(None, &MapEnv::new(&[])).is_err());

    let m = describe_meta(Some("  Fix\n login ".into()), Some("Make SSO logins\tsurvive a restart.".into()), None, None).unwrap();
    assert_eq!(m.title.as_deref(), Some("Fix login"));
    assert_eq!(m.attrs["goal"], "Make SSO logins survive a restart.");
    assert!(!m.attrs.contains_key("agent"), "not given: not sent");
    assert!(describe_meta(Some(" ".into()), None, Some("".into()), None).is_none());
    assert!(describe_meta(None, Some("g".into()), None, None).unwrap().title.is_none());
    let m = describe_meta(None, None, Some(" claude-opus-5-5 ".into()), Some("high".into())).unwrap();
    assert_eq!((&m.attrs["agent"], &m.attrs["effort"]), (&"claude-opus-5-5".into(), &"high".into()));
  }
}
