//! `claudash relay daemon`: one per machine (it holds `<state>/relay.lock`).
//! Watches the configured paths, listens on UDP and HTTP for messages or
//! logfmt lines, drains the queue that hooks and `send` write when it runs,
//! delivers spools left behind by `claudash relay run`, and reports its own
//! stats as the run `claudash-relay/<host>`.

use crate::config::{self, Env};
use crate::context::Ctx;
use crate::ident;
use crate::input::{ErrorReporter, REPORT_EVERY};
use crate::parse::{Format, ParseOpts, parse_line};
use crate::ship::{Pipeline, wait_stop};
use crate::spool::{Spool, write_atomic};
use crate::stats::HostSampler;
use crate::watch::{FileWatcher, WatchSpec, run_watcher};
use anyhow::{Context as _, bail};
use axum::extract::State;
use axum::http::{HeaderMap, StatusCode, header};
use axum::routing::{get, post};
use axum::{Json, Router};
use claudash_proto::ingest::{Body, Heartbeat, Level, Message, Metric, Record, ReportedState, RunMeta, StateChange, StreamKind, Value};
use claudash_proto::{Duration as WireDuration, FieldName, MetricName, RunRef};
use serde::Serialize;
use std::collections::{BTreeMap, HashSet};
use std::fs::{self, OpenOptions, TryLockError};
use std::path::{Path, PathBuf};
use std::sync::atomic::Ordering;
use std::sync::{Arc, Mutex};
use std::time::Duration;
use tokio::net::UdpSocket;
use tokio::sync::watch;

const QUEUE_EVERY: Duration = Duration::from_millis(250);
const ADOPT_EVERY: Duration = Duration::from_secs(10);
const STATS_EVERY: Duration = Duration::from_secs(60);
/// Host stats (`host.*`, device `gpu.*`) on the relay's own run.
const HOST_EVERY: Duration = Duration::from_secs(30);

/// A line that couldn't be taken in, with why.
#[derive(Debug, Serialize, PartialEq)]
pub struct LineError {
  pub line: usize,
  pub error: String,
}

/// Lines from UDP or HTTP: each a JSON [`Message`] or a logfmt line that
/// names its run (`run=source/name`, or `source=… run=…`).
pub fn parse_lines(text: &str, stream: Option<StreamKind>, owner: Option<&RunRef>) -> (Vec<Message>, Vec<LineError>) {
  let mut msgs = Vec::new();
  let mut errors = Vec::new();
  let opts = ParseOpts { format: Format::Logfmt, ..Default::default() };
  for (i, line) in text.lines().enumerate() {
    let t = line.trim();
    if t.is_empty() {
      continue;
    }
    if t.starts_with('{') {
      match serde_json::from_str::<Message>(t) {
        Ok(mut m) => {
          m.seq = None;
          if m.owner.is_none() {
            m.owner = owner.cloned();
          }
          msgs.push(m);
        }
        Err(e) => errors.push(LineError { line: i + 1, error: format!("not a valid message: {e}") }),
      }
      continue;
    }
    let Some(mut p) = parse_line(t, stream, &opts) else { continue };
    let take = |p: &mut crate::parse::Parsed, k: &str| match FieldName::new(k).ok().and_then(|k| p.fields.remove(&k)) {
      Some(claudash_proto::ingest::Scalar::Str(s)) => Some(s),
      Some(other) => Some(serde_json::to_value(&other).map(|v| v.to_string()).unwrap_or_default()),
      None => None,
    };
    let source = take(&mut p, "source");
    let run = take(&mut p, "run");
    let run: Result<RunRef, String> = match (source, run) {
      (Some(s), Some(r)) => format!("{s}/{r}").parse().map_err(|e| format!("{e}")),
      (None, Some(r)) => r.parse().map_err(|e| format!("{e}")),
      _ => Err("logfmt lines need run=source/name (or source=… run=…)".into()),
    };
    match run {
      Ok(run) => {
        let rec = Record { stream, msg: p.msg, fields: p.fields };
        msgs.push(ident::message(run, owner.cloned(), p.level, Body::Record(rec)));
      }
      Err(e) => errors.push(LineError { line: i + 1, error: e }),
    }
  }
  (msgs, errors)
}

#[derive(Clone)]
struct HttpState {
  pipeline: Pipeline,
  owner: Option<RunRef>,
  relay: String,
  state_dir: PathBuf,
}

/// `POST /inbox`: an agent session's inbox, for nudges ([`crate::nudge`]),
/// from an adapter that has no hook process of its own to write it (the pi
/// extension lives inside pi). `address: null` forgets it.
#[derive(serde::Deserialize)]
struct InboxReq {
  run: RunRef,
  adapter: String,
  #[serde(default)]
  address: Option<serde_json::Value>,
}

/// Is `host` (a `Host` header) this machine by a loopback name, any port?
/// A web page that rebinds its own name to 127.0.0.1 still sends its name,
/// so it can't register inboxes (which the daemon then posts to).
fn loopback_host(host: &str) -> bool {
  let name = match host.strip_prefix('[') {
    Some(v6) => v6.split_once(']').map_or("", |(h, _)| h),
    None => host.rsplit_once(':').map_or(host, |(h, _)| h),
  };
  name.eq_ignore_ascii_case("localhost") || name.parse::<std::net::IpAddr>().is_ok_and(|ip| ip.is_loopback())
}

async fn http_inbox(State(st): State<HttpState>, headers: HeaderMap, Json(req): Json<InboxReq>) -> StatusCode {
  let host = headers.get(header::HOST).and_then(|h| h.to_str().ok());
  if !host.is_some_and(loopback_host) {
    tracing::warn!(run = %req.run, ?host, "inbox refused: not addressed to this machine by a loopback name");
    return StatusCode::FORBIDDEN;
  }
  match req.address {
    Some(a) if !a.is_null() => match crate::nudge::register(&st.state_dir, &req.run, &req.adapter, a) {
      Ok(()) => StatusCode::NO_CONTENT,
      Err(e) => {
        tracing::warn!(run = %req.run, "inbox not registered: {e:#}");
        StatusCode::INTERNAL_SERVER_ERROR
      }
    },
    _ => {
      crate::nudge::unregister(&st.state_dir, &req.run);
      StatusCode::NO_CONTENT
    }
  }
}

#[derive(Serialize)]
struct IngestAnswer {
  accepted: usize,
  rejected: Vec<LineError>,
}

async fn http_ingest(State(st): State<HttpState>, body: String) -> (StatusCode, Json<IngestAnswer>) {
  let (msgs, rejected) = parse_lines(&body, Some(StreamKind::Http), st.owner.as_ref());
  let accepted = msgs.len();
  st.pipeline.push_all(msgs);
  let code = if accepted == 0 && !rejected.is_empty() { StatusCode::BAD_REQUEST } else { StatusCode::OK };
  (code, Json(IngestAnswer { accepted, rejected }))
}

async fn http_health(State(st): State<HttpState>) -> Json<serde_json::Value> {
  Json(serde_json::json!({"app": "claudash-relay", "relay": st.relay, "pid": std::process::id(), "version": ident::VERSION}))
}

fn router(st: HttpState) -> Router {
  Router::new()
    .route("/", post(http_ingest))
    .route("/ingest", post(http_ingest))
    .route("/inbox", post(http_inbox))
    .route("/health", get(http_health))
    .with_state(st)
}

async fn udp_loop(sock: UdpSocket, pipeline: Pipeline, owner: Option<RunRef>, errors: Arc<ErrorReporter>, mut stop: watch::Receiver<bool>) {
  let mut buf = vec![0u8; 65536];
  loop {
    tokio::select! {
        r = sock.recv_from(&mut buf) => {
            let Ok((n, _)) = r else { continue };
            let text = String::from_utf8_lossy(&buf[..n]);
            let (msgs, bad) = parse_lines(&text, Some(StreamKind::Udp), owner.as_ref());
            for b in bad {
                errors.record("udp", text.lines().nth(b.line - 1).unwrap_or(""), &b.error);
            }
            pipeline.push_all(msgs);
        }
        _ = wait_stop(&mut stop) => return,
    }
  }
}

/// Moves queued files (from hooks and `send`) into the spool.
pub fn drain_queue(dir: &Path, pipeline: &Pipeline, errors: &ErrorReporter) -> anyhow::Result<usize> {
  let files = crate::context::queued_files(dir);
  if files.is_empty() {
    return Ok(0);
  }
  // A hook may be sending the queue itself right now.
  let Some(_lock) = crate::context::try_lock_queue(dir) else { return Ok(0) };
  let mut n = 0;
  for f in files {
    if !f.exists() {
      continue;
    }
    let Ok(text) = fs::read_to_string(&f) else { continue };
    for line in text.lines().filter(|l| !l.trim().is_empty()) {
      match serde_json::from_str::<Message>(line) {
        Ok(mut m) => {
          m.seq = None;
          pipeline.push(m);
          n += 1;
        }
        Err(e) => errors.record("queue", line, &e.to_string()),
      }
    }
    // Durable in the spool before the queue file goes.
    pipeline.flush()?;
    fs::remove_file(&f).with_context(|| format!("removing {}", f.display()))?;
  }
  Ok(n)
}

/// Spools left by `claudash relay run` processes that exited before delivering
/// everything. Each gets its own shipper (keeping its relay id and seqs).
async fn adopt_loop(ctx_server: String, token: Option<String>, spools: PathBuf, max: u64, mut stop: watch::Receiver<bool>) {
  let adopted: Arc<Mutex<HashSet<PathBuf>>> = Arc::default();
  loop {
    if let Ok(rd) = fs::read_dir(&spools) {
      for e in rd.flatten() {
        let dir = e.path();
        if !dir.is_dir() || adopted.lock().unwrap_or_else(|e| e.into_inner()).contains(&dir) {
          continue;
        }
        let id = dir.file_name().map(|s| s.to_string_lossy().into_owned()).unwrap_or_default();
        let Ok(spool) = Spool::open(&dir, &id, max) else { continue }; // still in use
        if spool.is_empty() {
          drop(spool);
          let _ = fs::remove_dir_all(&dir);
          continue;
        }
        tracing::info!(spool = %dir.display(), "delivering messages left by an earlier relay");
        adopted.lock().unwrap_or_else(|e| e.into_inner()).insert(dir.clone());
        let p = Pipeline::new(spool);
        let Ok(client) = crate::client::Client::new(&ctx_server, token.clone()) else { continue };
        let (tx, rx) = watch::channel(false);
        let task = p.start(client, rx);
        let adopted = adopted.clone();
        let mut stop2 = stop.clone();
        tokio::spawn(async move {
          loop {
            if p.drain(Duration::from_secs(5)).await {
              break;
            }
            if crate::ship::is_stopped(&stop2) {
              break;
            }
            tokio::select! { _ = wait_stop(&mut stop2) => {}, _ = tokio::time::sleep(Duration::from_secs(1)) => {} }
          }
          let _ = tx.send(true);
          let _ = task.await;
          let empty = p.is_empty();
          drop(p);
          if empty {
            let _ = fs::remove_dir_all(&dir);
          }
          adopted.lock().unwrap_or_else(|e| e.into_inner()).remove(&dir);
        });
      }
    }
    tokio::select! {
        _ = tokio::time::sleep(ADOPT_EVERY) => {}
        _ = wait_stop(&mut stop) => return,
    }
  }
}

fn stats_metric(p: &Pipeline, errors: &ErrorReporter) -> Message {
  let s = p.stats();
  let mut values = BTreeMap::new();
  let mut put = |k: &str, v: u64| {
    if let Ok(n) = MetricName::new(k) {
      values.insert(n, Value::Num(v as f64));
    }
  };
  put("relay.queue_bytes", p.spool_bytes());
  put("relay.received", s.pushed.load(Ordering::Relaxed));
  put("relay.sent", s.sent.load(Ordering::Relaxed));
  put("relay.duplicates", s.duplicates.load(Ordering::Relaxed));
  put("relay.rejected", s.rejected.load(Ordering::Relaxed));
  put("relay.send_failures", s.failures.load(Ordering::Relaxed));
  put("relay.dropped", s.dropped.load(Ordering::Relaxed));
  put("relay.parse_errors", errors.total());
  ident::message(ident::relay_run(), None, Level::Trace, Body::Metric(Metric { step: None, values }))
}

/// Holds `relay.lock` for the daemon's lifetime.
pub struct DaemonLock {
  _file: fs::File,
}

pub fn take_lock(ctx: &Ctx) -> anyhow::Result<DaemonLock> {
  fs::create_dir_all(&ctx.state_dir)?;
  let f = OpenOptions::new().create(true).truncate(false).write(true).open(ctx.lock_path())?;
  match f.try_lock() {
    Ok(()) => {}
    Err(TryLockError::WouldBlock) => {
      let other = fs::read_to_string(ctx.state_dir.join("daemon.json")).unwrap_or_default();
      bail!("a claudash relay daemon is already running on {} ({})", ctx.state_dir.display(), other.trim());
    }
    Err(TryLockError::Error(e)) => return Err(e).context("locking relay.lock"),
  }
  Ok(DaemonLock { _file: f })
}

fn listen_addr(cfg: &Option<String>, default: &str) -> Option<String> {
  match cfg.as_deref() {
    Some("") => None,
    Some(a) => Some(a.to_owned()),
    None => Some(default.to_owned()),
  }
}

/// Runs the daemon until `stop` turns true (or Ctrl-C when `stop` is None).
pub async fn daemon(ctx: &Ctx, env: &dyn Env, stop: Option<watch::Receiver<bool>>) -> anyhow::Result<()> {
  let relay = ctx.relay_id()?;
  let udp_addr = listen_addr(&ctx.cfg.udp, config::DEFAULT_UDP);
  let http_addr = listen_addr(&ctx.cfg.http, config::DEFAULT_HTTP);
  let _lock = take_lock(ctx)?;
  let mut udp_bound = None;
  let mut http_bound = None;
  let owner = config::resolve_owner(None, env, None, ctx.cfg.owner.as_deref())?;
  let spool = Spool::open(&ctx.state_dir.join("spool"), &relay, ctx.spool_max())?;
  let pipeline = Pipeline::new(spool);
  let errors = Arc::new(ErrorReporter::new());
  let (stop_tx, stop_rx) = watch::channel(false);
  let ship = pipeline.start(ctx.client()?, stop_rx.clone());
  let mut tasks = Vec::new();

  let me = ident::relay_run();
  let expect = WireDuration::from(STATS_EVERY * 2);
  let mut attrs = claudash_proto::Attrs::new();
  attrs.insert("relay".into(), relay.clone().into());
  attrs.insert("version".into(), ident::VERSION.into());
  attrs.insert("state_dir".into(), ctx.state_dir.display().to_string().into());
  pipeline.push(ident::message(
    me.clone(),
    None,
    Level::Info,
    Body::Run(RunMeta {
      title: Some(format!("claudash relay on {}", ident::display_host())),
      attrs,
      expect: Some(expect),
      silent_after: None,
    }),
  ));
  pipeline.push(ident::message(me.clone(), None, Level::Info, Body::State(StateChange { state: ReportedState::Running, reason: None })));

  // Watched files.
  let mut specs = Vec::new();
  for w in &ctx.cfg.watch {
    let o = config::resolve_owner(None, env, w.owner.as_deref(), ctx.cfg.owner.as_deref())?;
    specs.push(WatchSpec::from_config(w, o)?);
  }
  let poll = match &ctx.cfg.poll_interval {
    Some(s) => humantime::parse_duration(s).with_context(|| format!("poll_interval {s:?}"))?,
    None => Duration::from_secs(1),
  };
  if !specs.is_empty() {
    let fw = FileWatcher::new(specs, &ctx.state_dir.join("cursors.json"), errors.clone());
    let (p, rx) = (pipeline.clone(), stop_rx.clone());
    tasks.push(tokio::spawn(async move {
      if let Err(e) = run_watcher(fw, p, poll, rx).await {
        tracing::error!("file watcher stopped: {e:#}");
      }
    }));
  }
  // UDP.
  if let Some(a) = &udp_addr {
    let sock = UdpSocket::bind(a).await.with_context(|| format!("binding UDP {a}"))?;
    udp_bound = Some(sock.local_addr()?.to_string());
    tracing::info!("listening on udp://{}", sock.local_addr()?);
    tasks.push(tokio::spawn(udp_loop(sock, pipeline.clone(), owner.clone(), errors.clone(), stop_rx.clone())));
  }
  // HTTP.
  if let Some(a) = &http_addr {
    let l = tokio::net::TcpListener::bind(a).await.with_context(|| format!("binding HTTP {a}"))?;
    http_bound = Some(l.local_addr()?.to_string());
    tracing::info!("listening on http://{}", l.local_addr()?);
    let app =
      router(HttpState { pipeline: pipeline.clone(), owner: owner.clone(), relay: relay.clone(), state_dir: ctx.state_dir.clone() });
    let mut rx = stop_rx.clone();
    tasks.push(tokio::spawn(async move {
      let _ = axum::serve(l, app).with_graceful_shutdown(async move { wait_stop(&mut rx).await }).await;
    }));
  }
  let info = serde_json::json!({
      "pid": std::process::id(), "started": jiff::Timestamp::now().to_string(), "version": ident::VERSION,
      "relay": relay, "server": ctx.server, "udp": udp_bound, "http": http_bound,
  });
  write_atomic(&ctx.state_dir.join("daemon.json"), serde_json::to_string(&info)?.as_bytes())?;
  // Queue from hooks and send.
  {
    let (p, e, dir, mut rx) = (pipeline.clone(), errors.clone(), ctx.queue_dir(), stop_rx.clone());
    tasks.push(tokio::spawn(async move {
      loop {
        if let Err(err) = drain_queue(&dir, &p, &e) {
          tracing::error!("hook queue: {err:#}");
        }
        tokio::select! { _ = tokio::time::sleep(QUEUE_EVERY) => {}, _ = wait_stop(&mut rx) => return }
      }
    }));
  }
  // Nudges: agents told when their jobs go wrong.
  if ctx.cfg.nudge_agents != Some(false) {
    tasks.push(tokio::spawn(crate::nudge::nudge_loop(
      ctx.client()?,
      ctx.server.clone(),
      ctx.state_dir.clone(),
      pipeline.clone(),
      stop_rx.clone(),
    )));
  }
  // Spools left behind.
  tasks.push(tokio::spawn(adopt_loop(ctx.server.clone(), ctx.token.clone(), ctx.spools_dir(), ctx.spool_max(), stop_rx.clone())));
  // Own stats and error reports.
  {
    let (p, e, me, mut rx) = (pipeline.clone(), errors.clone(), me.clone(), stop_rx.clone());
    tasks.push(tokio::spawn(async move {
      let mut stats = tokio::time::interval(STATS_EVERY);
      let mut reports = tokio::time::interval(REPORT_EVERY);
      let mut host = tokio::time::interval(HOST_EVERY);
      let mut sampler = HostSampler::new();
      loop {
        tokio::select! {
            _ = stats.tick() => p.push(stats_metric(&p, &e)),
            _ = host.tick() => {
                let stats = sampler.sample();
                let hb = Heartbeat { expect: Some(expect), alive: Some(true), stats };
                p.push(ident::message(me.clone(), None, Level::Trace, Body::Heartbeat(hb)));
            }
            _ = reports.tick() => p.push_all(e.report()),
            _ = wait_stop(&mut rx) => return,
        }
      }
    }));
  }
  tracing::info!(relay = %relay, server = %ctx.server, state = %ctx.state_dir.display(), "claudash relay daemon running");

  match stop {
    Some(mut s) => wait_stop(&mut s).await,
    None => {
      let _ = tokio::signal::ctrl_c().await;
    }
  }
  tracing::info!("shutting down");
  pipeline.push(ident::message(
    me,
    None,
    Level::Info,
    Body::State(StateChange { state: ReportedState::Done, reason: Some("daemon stopped".into()) }),
  ));
  pipeline.push_all(errors.report());
  let _ = stop_tx.send(true);
  for t in tasks {
    let _ = t.await;
  }
  if !pipeline.drain(Duration::from_secs(3)).await {
    tracing::warn!("undelivered messages stay in the spool for next time");
  }
  let _ = ship.await;
  Ok(())
}

#[cfg(test)]
mod tests {
  use super::*;

  #[test]
  fn inbox_hosts() {
    for ok in ["127.0.0.1:7702", "127.0.0.1", "localhost:7702", "LOCALHOST", "[::1]:7702", "[::1]"] {
      assert!(loopback_host(ok), "{ok}");
    }
    for bad in
      ["evil.example:7702", "evil.example", "192.168.1.14:7702", "enclave.mahi-morpho.ts.net:7702", "localhost.evil.example", "[::2]:1", ""]
    {
      assert!(!loopback_host(bad), "{bad}");
    }
  }

  #[test]
  fn udp_http_lines() {
    let owner: RunRef = "o/x".parse().unwrap();
    let text = "run=train/a step=1 loss=0.5\n\n{\"kind\":\"state\",\"run\":\"t/b\",\"level\":\"info\",\"state\":\"done\",\"seq\":99}\nstep=2\nsource=s run=r ok=true\n{bad\n";
    let (msgs, errs) = parse_lines(text, Some(StreamKind::Udp), Some(&owner));
    assert_eq!(msgs.len(), 3);
    assert_eq!(msgs[0].run.to_string(), "train/a");
    assert_eq!(msgs[0].owner.as_ref(), Some(&owner));
    assert_eq!(msgs[0].level, Level::Info);
    assert_eq!(msgs[1].seq, None, "seq is ours to give");
    assert_eq!(msgs[2].run.to_string(), "s/r");
    assert_eq!(errs.iter().map(|e| e.line).collect::<Vec<_>>(), vec![4, 6]);
    let Body::Record(r) = &msgs[0].body else { panic!() };
    assert!(!r.fields.contains_key(&FieldName::new("run").unwrap()));
  }

  #[test]
  fn queue_drain() {
    let d = tempfile::tempdir().unwrap();
    let q = d.path().join("queue");
    let m =
      ident::message("t/a".parse().unwrap(), None, Level::Info, Body::State(StateChange { state: ReportedState::Idle, reason: None }));
    crate::context::enqueue(&q, &[m.clone(), m]).unwrap();
    fs::write(q.join("x.tmp"), "partial").unwrap();
    let spool = Spool::open(&d.path().join("spool"), "r", 1 << 30).unwrap();
    let p = Pipeline::new(spool);
    let n = drain_queue(&q, &p, &ErrorReporter::new()).unwrap();
    assert_eq!(n, 2);
    assert!(!p.is_empty());
    let left: Vec<_> =
      fs::read_dir(&q).unwrap().map(|e| e.unwrap().file_name()).filter(|n| !n.to_string_lossy().ends_with(".lock")).collect();
    assert_eq!(left.len(), 1, "only the temp file is left: {left:?}");
  }
}
