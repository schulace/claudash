//! The one API (§4). Every [`Query`] is implemented once, as [`run`] (the
//! reply) plus [`watch`] (the reply, then a stream of updates that starts
//! exactly where the reply left off). Transports call [`request`] and
//! [`watch`] and contain no data logic.

use crate::catalog;
use crate::docs::is_final;
use crate::engine::{Change, Commit, Engine, api_error};
use crate::glob::Glob;
use crate::store::attr_matches;
use crate::store::sqlite::{BadRequest, NotFound};
use claudash_proto::RunRef;
use claudash_proto::api::{
  ApiError, ArchivedFilter, Command, ErrorCode, EventQuery, EventView, LeaseState, MuteView, Query, Reply, Request, Response, RunFilter,
  RunId, RunSummary, SeriesData, Update,
};
use claudash_proto::rules::{IngestRules, ViewScope};
use std::collections::HashSet;
use std::sync::Arc;
use tokio::sync::broadcast;
use tokio::sync::broadcast::error::RecvError;

/// What a caller may do.
#[derive(Debug, Clone, PartialEq)]
pub enum Access {
  /// The UI token, the session cookie, or auth disabled.
  Full,
  /// An ingest token: ingest for these sources, plus leases.
  Ingest { sources: Vec<Glob> },
}

/// Who is calling, for access checks and the audit log.
#[derive(Debug, Clone, PartialEq)]
pub struct Caller {
  pub access: Access,
  pub via: crate::auth::Via,
  /// Came through `/mcp`.
  pub mcp: bool,
  pub remote: Option<String>,
  pub user_agent: Option<String>,
}

impl Caller {
  pub fn new(access: Access, via: crate::auth::Via) -> Self {
    Self { access, via, mcp: false, remote: None, user_agent: None }
  }
}

/// Event name of audit records. (Local until claudash-proto's `api::events` has it.)
pub const AUDIT: &str = "audit";

/// Where an audited command's event goes: its run if it has one.
#[derive(Debug, Clone, PartialEq)]
pub enum AuditTarget {
  Run(RunRef),
  Alert(claudash_proto::api::AlertId),
  Lease(claudash_proto::api::LeaseId),
  /// The system run `claudash/server`.
  Server,
}

/// What an audit record says about a command: its name, target, and its
/// arguments (the command's own JSON, which names the target too).
/// `None` for commands that aren't audited (ingest).
pub fn audit_of(cmd: &Command) -> Option<(String, AuditTarget, serde_json::Map<String, serde_json::Value>)> {
  let target = match cmd {
    // Ingest is data; Renew is routine (every ttl/3 per lease).
    Command::Ingest(_) | Command::Renew { .. } => return None,
    // About one run: recorded on it.
    Command::ArchiveRun { run, .. } | Command::DeleteRun { run } | Command::SetRunTitle { run, .. } | Command::DismissRun { run, .. } => {
      AuditTarget::Run(run.clone())
    }
    Command::AdoptRuns { to, .. } => AuditTarget::Run(to.clone()),
    Command::Acquire(a) => AuditTarget::Run(a.holder.clone()),
    Command::Release { lease } => AuditTarget::Lease(*lease),
    Command::AckAlert { alert } => AuditTarget::Alert(*alert),
    // Server-wide (or about a project, source or rule): the system run.
    // Listed one by one, so a new command has to pick its target here.
    Command::Mute { .. }
    | Command::Unmute { .. }
    | Command::PutIngestRules(_)
    | Command::PutView(_)
    | Command::DeleteView { .. }
    | Command::CreateAttrIndex { .. }
    | Command::DropAttrIndex { .. }
    | Command::PutProject(_)
    | Command::SetLinkHost { .. }
    | Command::PutSettings(_)
    | Command::ArchiveProject { .. }
    | Command::DeleteProject { .. } => AuditTarget::Server,
  };
  let args = match serde_json::to_value(cmd) {
    Ok(serde_json::Value::Object(m)) => m,
    _ => serde_json::Map::new(),
  };
  let name = args.get("cmd").and_then(|c| c.as_str()).unwrap_or("command").to_owned();
  Some((name, target, args))
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Transport {
  Http,
  Ws,
}

pub fn store_error(e: anyhow::Error) -> ApiError {
  if let Some(b) = e.downcast_ref::<BadRequest>() {
    return api_error(ErrorCode::BadRequest, b.0.clone());
  }
  if let Some(n) = e.downcast_ref::<NotFound>() {
    return api_error(ErrorCode::NotFound, n.0.clone());
  }
  tracing::error!("store error: {e:#}");
  api_error(ErrorCode::Internal, format!("storage error: {e}"))
}

fn scope_allows(sources: &[Glob], run: &RunRef) -> bool {
  sources.iter().any(|g| g.matches(run.source.as_str()))
}

pub fn check_access(access: &Access, req: &Request) -> Result<(), ApiError> {
  let Access::Ingest { sources } = access else { return Ok(()) };
  let ok = match req {
    Request::Command(Command::Ingest(_)) => true,
    Request::Command(Command::Acquire(a)) => scope_allows(sources, &a.holder),
    Request::Command(Command::Renew { .. } | Command::Release { .. }) => true,
    // Archiving (never unarchiving) runs it may write: the relay mirrors a
    // chat archived in the Claude app.
    Request::Command(Command::ArchiveRun { run, archived: true }) => scope_allows(sources, run),
    // An agent clearing a job it dealt with out of "needs you" (`relay dismiss`).
    Request::Command(Command::DismissRun { run, .. }) => scope_allows(sources, run),
    // A forked agent session taking over its parent's jobs (`relay adopt`).
    Request::Command(Command::AdoptRuns { from, to }) => scope_allows(sources, from) && scope_allows(sources, to),
    Request::Query(Query::Lease { .. } | Query::Resources | Query::Server) => true,
    // The runs under one it may write (the relay daemon looking for an
    // agent's jobs that went wrong, to nudge the agent). The reply keeps only
    // runs in its scope ([`scoped_reply`]).
    Request::Query(Query::Runs(f)) => f.descendants_of.as_ref().is_some_and(|r| scope_allows(sources, r)),
    _ => false,
  };
  if ok { Ok(()) } else { Err(api_error(ErrorCode::Unauthorized, "an ingest token can't do this; use the UI token")) }
}

/// `q` with old project ids (merged into another project) replaced by
/// their current id, so old links and filters keep working.
pub fn with_current_projects(engine: &Engine, mut q: Query) -> Query {
  let project = match &mut q {
    Query::Runs(f) => &mut f.project,
    Query::Events(e) => &mut e.project,
    _ => return q,
  };
  if let Some(p) = project.as_mut() {
    *p = engine.canonical_project(p);
  }
  q
}

/// Queries running right now (for the slow-query warning).
static QUERIES_IN_FLIGHT: std::sync::atomic::AtomicUsize = std::sync::atomic::AtomicUsize::new(0);

/// A request slower than this is logged.
const SLOW: std::time::Duration = std::time::Duration::from_millis(500);

/// A query or command, short, for the log.
fn short_json<T: serde::Serialize>(v: &T) -> String {
  let s = serde_json::to_string(v).unwrap_or_default();
  if s.len() > 200 { format!("{}…", &s[..s.floor_char_boundary(200)]) } else { s }
}

/// Answers a query (from `/rpc` or a watch): the reply and the store
/// version it reflects. Logs it if it was slow, with how many queries were
/// running when it started.
pub async fn run(engine: &Engine, q: &Query) -> Result<(u64, Reply), ApiError> {
  use std::sync::atomic::Ordering;
  let started = std::time::Instant::now();
  let others = QUERIES_IN_FLIGHT.fetch_add(1, Ordering::Relaxed);
  let r = answer(engine, q).await;
  QUERIES_IN_FLIGHT.fetch_sub(1, Ordering::Relaxed);
  let took = started.elapsed();
  if took > SLOW {
    tracing::warn!(took_ms = took.as_millis() as u64, others_running = others, query = %short_json(q), "slow query");
  }
  r
}

async fn answer(engine: &Engine, q: &Query) -> Result<(u64, Reply), ApiError> {
  let q = &with_current_projects(engine, q.clone());
  let store = engine.store();
  let r = match q {
    Query::Runs(f) => store.runs(f).await.map(|(v, runs)| (v, Reply::Runs { runs })),
    Query::Run { run } => match store.run_detail(run).await.map_err(store_error)? {
      (v, Some(d)) => Ok((v, Reply::Run(Box::new(d)))),
      (_, None) => return Err(api_error(ErrorCode::NotFound, format!("no run {run}"))),
    },
    Query::Series(sq) => store.series(sq).await.map(|(v, series)| (v, Reply::Series { series })),
    Query::Events(eq) => store.events(eq).await.map(|(v, events)| (v, Reply::Events { events })),
    Query::Alerts { open_only } => store.alerts(*open_only).await.map(|(v, alerts)| (v, Reply::Alerts { alerts })),
    Query::Resources => store.resources().await.map(|(v, resources)| (v, Reply::Resources { resources })),
    Query::Lease { lease } => match store.lease(*lease).await.map_err(store_error)? {
      (v, Some(l)) => Ok((v, Reply::Lease(l))),
      (_, None) => return Err(api_error(ErrorCode::NotFound, format!("no lease {lease}"))),
    },
    Query::Fields { source } => store.fields(source).await.map(|(v, (fields, rules))| {
      let now = engine.now();
      let fields = fields.iter().map(|(f, doc)| catalog::info(source, f, doc, rules.as_ref().and_then(|r| r.fields.get(f)), now)).collect();
      (v, Reply::Fields { fields })
    }),
    Query::IngestRules { source } => store
      .ingest_rules(source)
      .await
      .map(|(v, r)| (v, Reply::IngestRules(r.unwrap_or_else(|| IngestRules { source: source.clone(), fields: Default::default() })))),
    Query::Views { scope } => store.views(scope.as_ref()).await.map(|(v, views)| (v, Reply::Views { views })),
    Query::Server => store.version().await.map(|v| (v, Reply::Server(engine.info().clone()))),
    Query::Projects { include_archived } => store.projects().await.map(|(v, (rows, settings))| {
      let settings = settings.into_iter().map(|s| (s.id.clone(), s)).collect();
      (v, Reply::Projects { projects: crate::projects::list(rows, &settings, *include_archived) })
    }),
    Query::AlertRules => store.version().await.map(|v| (v, Reply::AlertRules { rules: engine.alert_rules() })),
    Query::Mutes => store.mutes().await.map(|(v, mutes)| {
      let now = engine.now();
      let mutes = mutes.into_iter().filter(|m| m.until > now).map(|m| MuteView { target: m.target, until: m.until }).collect();
      (v, Reply::Mutes { mutes })
    }),
    Query::LinkHosts => store.version().await.map(|v| (v, Reply::LinkHosts { hosts: engine.link_hosts() })),
    Query::Settings => store.version().await.map(|v| (v, Reply::Settings(engine.settings()))),
    Query::AttrIndexes => match store.version().await {
      Ok(v) => store.attr_indexes().await.map(|paths| (v, Reply::AttrIndexes { paths })),
      Err(e) => Err(e),
    },
  };
  r.map_err(store_error)
}

/// Does a run summary match a filter? The same meaning as the SQL in
/// `store::dialect::runs_sql` (minus `limit`).
pub fn run_matches(f: &RunFilter, s: &RunSummary, ancestors: &[RunRef]) -> bool {
  f.source.as_ref().is_none_or(|g| Glob::new(g.clone()).matches(s.run.source.as_str()))
    && f.owner.as_ref().is_none_or(|o| s.owner.as_ref() == Some(o))
    && f.descendants_of.as_ref().is_none_or(|d| ancestors.contains(d))
    && (f.status.is_empty() || f.status.contains(&s.status))
    && (!f.active || !is_final(s.status))
    && (!f.needs_you || s.needs_you)
    && f.started_after.is_none_or(|t| s.first_seen > t)
    && f.started_before.is_none_or(|t| s.first_seen < t)
    && f.last_seen_after.is_none_or(|t| s.last_seen > t)
    && f.project.as_ref().is_none_or(|p| s.project.as_ref() == Some(p))
    && archived_matches(f.archived, s.archived)
    && f.attrs.iter().all(|a| attr_matches(&s.attrs, a))
}

pub fn archived_matches(f: ArchivedFilter, archived: bool) -> bool {
  match f {
    ArchivedFilter::Exclude => !archived,
    ArchivedFilter::Include => true,
    ArchivedFilter::Only => archived,
  }
}

/// Does a new event match an events query? The same meaning as
/// `store::dialect::events_sql` (minus `limit`; `text` lowercases ASCII
/// only, as SQL `LOWER` does).
pub fn event_matches(q: &EventQuery, e: &EventView, project: Option<&str>, archived: bool, ancestors: &[RunRef]) -> bool {
  let run_ok = match &q.run {
    None => true,
    Some(r) => &e.run == r || (q.descendants && ancestors.contains(r)),
  };
  let text_ok = q
    .text
    .as_ref()
    .filter(|t| !t.is_empty())
    .is_none_or(|t| e.event.msg.as_ref().is_some_and(|m| m.to_ascii_lowercase().contains(&t.to_ascii_lowercase())));
  run_ok
    && text_ok
    && q.project.as_deref().is_none_or(|p| project == Some(p))
    && q.source.as_ref().is_none_or(|g| Glob::new(g.clone()).matches(e.run.source.as_str()))
    && archived_matches(q.archived, archived)
    && q.min_level.is_none_or(|l| e.level >= l)
    && q.name.as_ref().is_none_or(|n| e.event.name.as_ref() == Some(n))
    && q.before.is_none_or(|b| e.ts < b)
}

/// A live query: the updates after its first reply.
pub struct Watch {
  rx: broadcast::Receiver<Arc<Commit>>,
  version: u64,
  query: Query,
  /// For `Query::Runs`: the runs the watcher knows, so a run that stops
  /// matching is sent as `run_removed`.
  known: HashSet<RunId>,
}

/// Start a watch: subscribe, then run the query, so every commit after the
/// reply's version reaches [`Watch::next`].
pub async fn watch(engine: &Engine, q: Query) -> Result<(Reply, Watch), ApiError> {
  let q = with_current_projects(engine, q);
  let rx = engine.subscribe();
  let (version, reply) = run(engine, &q).await?;
  let known = match &reply {
    Reply::Runs { runs } => runs.iter().map(|r| r.id).collect(),
    _ => HashSet::new(),
  };
  Ok((reply, Watch { rx, version, query: q, known }))
}

fn view_scope_matches(want: &Option<ViewScope>, got: &ViewScope) -> bool {
  match (want, got) {
    (None, _) => true,
    (Some(w), g) if w == g => true,
    (Some(ViewScope::Run { run }), ViewScope::Source { source }) => &run.source == source,
    _ => false,
  }
}

fn clip_points(d: &SeriesData, from: Option<i64>, to: Option<i64>) -> Option<SeriesData> {
  let SeriesData::Raw { run, name, ts_us, n, step, value } = d else { return None };
  let keep: Vec<usize> = (0..ts_us.len()).filter(|&i| from.is_none_or(|f| ts_us[i] >= f) && to.is_none_or(|t| ts_us[i] <= t)).collect();
  if keep.is_empty() {
    return None;
  }
  Some(SeriesData::Raw {
    run: run.clone(),
    name: name.clone(),
    ts_us: keep.iter().map(|&i| ts_us[i]).collect(),
    n: keep.iter().map(|&i| n[i]).collect(),
    step: keep.iter().map(|&i| step[i]).collect(),
    value: keep.iter().map(|&i| value[i]).collect(),
  })
}

impl Watch {
  pub fn query(&self) -> &Query {
    &self.query
  }

  /// The updates one commit means for this watch.
  pub fn updates_for(&mut self, commit: &Commit) -> Vec<Update> {
    let mut out = Vec::new();
    for c in &commit.changes {
      match (&self.query, c) {
        (Query::Runs(f), Change::Run { summary, ancestors }) => {
          if run_matches(f, summary, ancestors) {
            self.known.insert(summary.id);
            out.push(Update::Run(Box::new(summary.clone())));
          } else if self.known.remove(&summary.id) {
            out.push(Update::RunRemoved { id: summary.id });
          }
        }
        (Query::Runs(_), Change::RunRemoved { id, .. }) => {
          if self.known.remove(id) {
            out.push(Update::RunRemoved { id: *id });
          }
        }
        (Query::Run { run }, Change::Run { summary, .. }) if &summary.run == run => out.push(Update::Run(Box::new(summary.clone()))),
        (Query::Run { run: want }, Change::RunRemoved { id, run }) if run == want => out.push(Update::RunRemoved { id: *id }),
        (Query::Run { run }, Change::SeriesAdded(s)) if &s.run == run => out.push(Update::SeriesAdded(s.clone())),
        (Query::Series(q), Change::Points(d @ SeriesData::Raw { run, name, .. })) if run == &q.run && q.names.contains(name) => {
          if let Some(d) = clip_points(d, q.from.map(|t| t.as_microsecond()), q.to.map(|t| t.as_microsecond())) {
            out.push(Update::Points(d));
          }
        }
        (Query::Events(q), Change::Event { view, project, archived, ancestors })
          if event_matches(q, view, project.as_deref(), *archived, ancestors) =>
        {
          out.push(Update::Event(view.clone()))
        }
        (Query::Alerts { .. }, Change::Alert(a)) => out.push(Update::Alert(a.clone())),
        (Query::Resources, Change::Resource(r)) => out.push(Update::Resource(r.clone())),
        (Query::Lease { lease }, Change::Lease(l)) if l.id == *lease => out.push(Update::Lease(l.clone())),
        (Query::Fields { source }, Change::Field(f)) if &f.source == source => out.push(Update::Field(f.clone())),
        (Query::Views { scope }, Change::View(v)) if view_scope_matches(scope, &v.scope) => out.push(Update::View(v.clone())),
        (Query::Views { scope }, Change::ViewDeleted(s)) if view_scope_matches(scope, s) => {
          out.push(Update::ViewRemoved { scope: s.clone() })
        }
        (Query::Mutes, Change::Mute(m)) => out.push(Update::Mute(m.clone())),
        (Query::Projects { .. }, Change::Project(p)) => out.push(Update::Project(p.clone())),
        (Query::Mutes, Change::Unmuted(t)) => out.push(Update::Unmuted { target: t.clone() }),
        (Query::LinkHosts, Change::LinkHosts(h)) => out.push(Update::LinkHosts { hosts: h.clone() }),
        (Query::Settings, Change::Settings(s)) => out.push(Update::Settings(s.clone())),
        _ => {}
      }
    }
    out
  }

  /// The next non-empty group of updates. `[Resync]` if this watch fell
  /// behind the broadcast; `None` when the server is shutting down.
  pub async fn next(&mut self) -> Option<Vec<Update>> {
    loop {
      match self.rx.recv().await {
        Ok(commit) => {
          if commit.version <= self.version {
            continue;
          }
          self.version = commit.version;
          let u = self.updates_for(&commit);
          if !u.is_empty() {
            return Some(u);
          }
        }
        Err(RecvError::Lagged(_)) => return Some(vec![Update::Resync]),
        Err(RecvError::Closed) => return None,
      }
    }
  }
}

async fn acquire_and_wait(engine: &Engine, cmd: Command, wait: std::time::Duration) -> Result<Reply, ApiError> {
  let mut rx = engine.subscribe();
  let reply = engine.command(cmd).await?;
  let Reply::Lease(lease) = &reply else { return Ok(reply) };
  if !matches!(lease.state, LeaseState::Queued { .. }) || wait.is_zero() {
    return Ok(reply);
  }
  let id = lease.id;
  let mut last = lease.clone();
  let deadline = tokio::time::Instant::now() + wait;
  // The caller is waiting on this connection, so its holder run is alive:
  // renew the queued request now and then (that touches the holder), or a
  // long wait in the queue would make the holder `lost` and cancel it. If
  // the caller goes away, this future is dropped and the renewals stop.
  let mut alive = tokio::time::interval(engine.queued_keepalive().as_std().max(std::time::Duration::from_millis(10)));
  alive.tick().await;
  loop {
    let next = tokio::select! {
        r = tokio::time::timeout_at(deadline, rx.recv()) => r,
        _ = alive.tick() => {
            let _ = engine.command(Command::Renew { lease: id }).await;
            continue;
        }
    };
    match next {
      // The wait ran out: the lease as it is, still queued.
      Err(_) => return Ok(Reply::Lease(last)),
      Ok(Ok(commit)) => {
        for c in &commit.changes {
          if let Change::Lease(l) = c
            && l.id == id
          {
            if !matches!(l.state, LeaseState::Queued { .. }) {
              return Ok(Reply::Lease(l.clone()));
            }
            last = l.clone();
          }
        }
      }
      Ok(Err(RecvError::Lagged(_))) => {
        if let Ok((_, Reply::Lease(l))) = run(engine, &Query::Lease { lease: id }).await {
          if !matches!(l.state, LeaseState::Queued { .. }) {
            return Ok(Reply::Lease(l));
          }
          last = l;
        }
      }
      Ok(Err(RecvError::Closed)) => return Err(api_error(ErrorCode::Internal, "server is shutting down")),
    }
  }
}

async fn command(engine: &Engine, cmd: Command, access: &Access, transport: Transport) -> Result<Reply, ApiError> {
  match cmd {
    Command::Ingest(batch) => {
      let scope = match access {
        Access::Full => None,
        Access::Ingest { sources } => Some(sources.clone()),
      };
      engine.ingest(batch, scope).await
    }
    Command::CreateAttrIndex { path } => {
      engine.store().create_attr_index(&path).await.map_err(store_error)?;
      Ok(Reply::Ok)
    }
    Command::DropAttrIndex { path } => match engine.store().drop_attr_index(&path).await.map_err(store_error)? {
      true => Ok(Reply::Ok),
      false => Err(api_error(ErrorCode::NotFound, format!("no index on attrs path {path:?}"))),
    },
    Command::Acquire(req) if transport == Transport::Http && req.wait.is_some() => {
      let wait = req.wait.map(|w| w.0).unwrap_or_default();
      acquire_and_wait(engine, Command::Acquire(req), wait).await
    }
    other => engine.command(other).await,
  }
}

/// Answer one request. State-changing commands (all but ingest) are
/// recorded as `audit` events, with how the caller authenticated.
pub async fn request(engine: &Engine, req: Request, caller: &Caller, transport: Transport) -> Response {
  let access = &caller.access;
  if let Err(e) = check_access(access, &req) {
    return Response::Error(e);
  }
  let r = match req {
    Request::Query(q) => run(engine, &q).await.map(|(_, r)| scoped_reply(access, r)),
    Request::Command(c) => {
      let audit = audit_of(&c);
      let started = std::time::Instant::now();
      let what = (!matches!(c, Command::Ingest(_))).then(|| short_json(&c));
      let r = command(engine, c, access, transport).await;
      let took = started.elapsed();
      if took > SLOW {
        let what = what.unwrap_or_else(|| "ingest".into());
        tracing::warn!(took_ms = took.as_millis() as u64, via = caller.via.as_str(), mcp = caller.mcp, command = %what, "slow command");
      }
      if let Some((cmd, target, mut attrs)) = audit {
        attrs.insert("via".into(), caller.via.as_str().into());
        if caller.mcp {
          attrs.insert("mcp".into(), true.into());
        }
        if let Some(a) = &caller.remote {
          attrs.insert("remote".into(), a.clone().into());
        }
        if let Some(u) = &caller.user_agent {
          attrs.insert("user_agent".into(), u.clone().into());
        }
        attrs.insert("ok".into(), r.is_ok().into());
        if let Err(e) = &r {
          attrs.insert("error".into(), e.message.clone().into());
        }
        let mut msg = format!("{cmd} via {}", caller.via.as_str());
        if caller.mcp {
          msg.push_str(" (mcp)");
        }
        if r.is_err() {
          msg.push_str(" (failed)");
        }
        engine.audit(target, msg, attrs).await;
      }
      r
    }
  };
  match r {
    Ok(r) => Response::Ok(r),
    Err(e) => Response::Error(e),
  }
}

/// A reply cut down to what the caller may see: an ingest token gets only
/// the runs in its scope.
pub fn scoped_reply(access: &Access, reply: Reply) -> Reply {
  match (access, reply) {
    (Access::Ingest { sources }, Reply::Runs { mut runs }) => {
      runs.retain(|r| scope_allows(sources, &r.run));
      Reply::Runs { runs }
    }
    (_, r) => r,
  }
}

/// May this caller watch this query? Ingest tokens watch nothing that
/// lists runs (a watch's updates aren't cut to their scope).
pub fn check_watch(access: &Access, q: &Query) -> Result<(), ApiError> {
  if matches!((access, q), (Access::Ingest { .. }, Query::Runs(_))) {
    return Err(api_error(ErrorCode::Unauthorized, "an ingest token can't watch runs; use the UI token"));
  }
  check_access(access, &Request::Query(q.clone()))
}

#[cfg(test)]
mod tests {
  use super::*;
  use claudash_proto::api::RunStatus;

  fn summary(id: RunId, run: &str, owner: Option<&str>, status: RunStatus) -> RunSummary {
    let t: jiff::Timestamp = "2026-11-23T10:00:00Z".parse().unwrap();
    RunSummary {
      id,
      run: run.parse().unwrap(),
      title: None,
      owner: owner.map(|o| o.parse().unwrap()),
      status,
      status_since: t,
      reason: None,
      first_seen: t,
      last_seen: t,
      n: 0,
      attrs: Default::default(),
      latest: Default::default(),
      project: None,
      archived: false,
      archived_at: None,
      title_by_user: false,
      dismissed: false,
      needs_you: false,
      lock: None,
      waiting_on: None,
    }
  }

  #[test]
  fn filters_match_like_sql() {
    let s = summary(3, "train-seg/a", Some("claude-code/x"), RunStatus::Running);
    let anc: Vec<RunRef> = vec!["claude-code/x".parse().unwrap(), "claude-code/root".parse().unwrap()];
    let f = |f: RunFilter| run_matches(&f, &s, &anc);
    assert!(f(RunFilter::default()));
    assert!(f(RunFilter { source: Some("train-*".into()), ..Default::default() }));
    assert!(!f(RunFilter { source: Some("claude-*".into()), ..Default::default() }));
    assert!(f(RunFilter { descendants_of: Some("claude-code/root".parse().unwrap()), ..Default::default() }));
    assert!(!f(RunFilter { owner: Some("claude-code/root".parse().unwrap()), ..Default::default() }));
    assert!(f(RunFilter { active: true, status: vec![RunStatus::Running], ..Default::default() }));
    let done = summary(3, "train-seg/a", None, RunStatus::Done);
    assert!(!run_matches(&RunFilter { active: true, ..Default::default() }, &done, &[]));
  }

  #[test]
  fn ingest_tokens_are_limited() {
    let a = Access::Ingest { sources: vec![Glob::new("train-*")] };
    assert!(check_access(&a, &Request::Query(Query::Server)).is_ok());
    assert!(check_access(&a, &Request::Query(Query::Runs(RunFilter::default()))).is_err());
    let acq = |holder: &str| {
      Request::Command(Command::Acquire(claudash_proto::api::AcquireReq {
        resource: "gpu0".parse().unwrap(),
        mode: claudash_proto::api::LockMode::Exclusive,
        holder: holder.parse().unwrap(),
        ttl: None,
        wait: None,
        priority: 0,
        note: None,
      }))
    };
    assert!(check_access(&a, &acq("train-seg/a")).is_ok());
    assert!(check_access(&a, &acq("other/a")).is_err());
    let archive = |run: &str, archived: bool| Request::Command(Command::ArchiveRun { run: run.parse().unwrap(), archived });
    assert!(check_access(&a, &archive("train-seg/a", true)).is_ok(), "archive what it may write");
    assert!(check_access(&a, &archive("train-seg/a", false)).is_err(), "never unarchive");
    assert!(check_access(&a, &archive("other/a", true)).is_err(), "only in its scope");
    let dismiss = |run: &str| Request::Command(Command::DismissRun { run: run.parse().unwrap(), dismissed: true, note: None });
    assert!(check_access(&a, &dismiss("train-seg/a")).is_ok(), "an agent clears its own job");
    assert!(check_access(&a, &dismiss("other/a")).is_err(), "only in its scope");
    assert!(check_access(&Access::Full, &Request::Query(Query::Runs(RunFilter::default()))).is_ok());
    // The runs under one it may write, cut to its scope.
    let under = |r: &str| Request::Query(Query::Runs(RunFilter { descendants_of: Some(r.parse().unwrap()), ..Default::default() }));
    assert!(check_access(&a, &under("train-seg/a")).is_ok());
    assert!(check_access(&a, &under("other/a")).is_err());
    let Request::Query(q) = under("train-seg/a") else { unreachable!() };
    assert!(check_watch(&a, &q).is_err(), "no watches: updates aren't cut to the scope");
    let runs =
      vec![summary(1, "train-seg/b", Some("train-seg/a"), RunStatus::Error), summary(2, "other/c", Some("train-seg/a"), RunStatus::Lost)];
    let Reply::Runs { runs } = scoped_reply(&a, Reply::Runs { runs }) else { panic!() };
    assert_eq!(runs.iter().map(|r| r.run.to_string()).collect::<Vec<_>>(), vec!["train-seg/b"]);
  }
}
