//! The writer task's state and logic.

use super::{ApiResult, Bus, Change, Commit, EngineConfig, Msg, api_error};
use crate::alerts::channels::{self, BROWSER};
use crate::alerts::engine::{AlertEngine, AlertOutput, MetricWindow, Notification, RunCtx};
use crate::catalog;
use crate::clock::{Clock, dur_us, from_us, us};
use crate::docs::ProjectDoc;
use crate::docs::{AlertDoc, FieldDoc, RunDoc, SeriesDoc, is_final, status_str};
use crate::glob::Glob;
use crate::interpret::interpret;
use crate::locks::{LockChanges, LockError, LockManager};
use crate::project_map::{Claim, ProjectMap};
use crate::projects;
use crate::runstate::{self, Applied, RunEvent, Touch, derive, status_level};
use crate::store::sqlite::event_level;
use crate::store::{BUCKET_WIDTHS, BucketDelta, Loaded, Op, PointRow, SeriesId, Store, merge_patch};
use claudash_proto::api::{
  Command, ErrorCode, EventView, LeaseId, MuteView, NEEDS_YOU_FOR_MAX, NEEDS_YOU_FOR_MIN, Rejected, Reply, RunId, RunStatus, SeriesData,
  SeriesInfo, ServerSettings, attrs, events,
};
use claudash_proto::ingest::{Batch, Body, Event, Level, Message, ReportedState, Value};
use claudash_proto::rules::IngestRules;
use claudash_proto::{Attrs, Duration, FieldName, MetricName, RunRef, Source};
use jiff::Timestamp;
use serde_json::json;
use std::collections::{BTreeMap, BTreeSet, HashMap, HashSet, VecDeque};
use std::sync::{Arc, RwLock, RwLockReadGuard, RwLockWriteGuard};
use tokio::sync::{mpsc, oneshot};

/// An awaited child in this status keeps its agent `waiting`: it goes on
/// by itself (running, queued behind a lock, waiting on its own job, or
/// silent: alive but quiet, which the child alerts for itself).
fn busy(status: RunStatus) -> bool {
  match status {
    RunStatus::Running | RunStatus::Queued | RunStatus::Waiting | RunStatus::Silent => true,
    RunStatus::Idle | RunStatus::NeedsInput | RunStatus::Error | RunStatus::Done | RunStatus::Lost => false,
  }
}

/// Most messages folded into one transaction.
const MAX_BATCH: usize = 64;
/// Final runs are still checked by alert rules this long after they ended.
const RECENT_US: i64 = 3_600_000_000;
/// How long message ids are remembered to drop repeats.
const RECENT_IDS_US: i64 = 10 * 60 * 1_000_000;
/// Most message ids remembered (the oldest go first).
const MAX_RECENT_IDS: usize = 100_000;
/// Longest message id kept (a longer one isn't used for deduplication).
const MAX_ID_LEN: usize = 64;

/// Message ids seen in the last [`RECENT_IDS_US`], to drop a message sent
/// twice (a hook's quick send timed out after the server took it, and its
/// queued copy came later). In memory only: repeats come within seconds.
#[derive(Default)]
struct RecentIds {
  seen: HashSet<String>,
  order: VecDeque<(i64, String)>,
}

impl RecentIds {
  /// Records `id`; false if it was seen lately (a repeat).
  fn first_time(&mut self, id: &str, now_us: i64) -> bool {
    while let Some((t, _)) = self.order.front()
      && (now_us - *t > RECENT_IDS_US || self.order.len() > MAX_RECENT_IDS)
    {
      if let Some((_, old)) = self.order.pop_front() {
        self.seen.remove(&old);
      }
    }
    if id.is_empty() || id.len() > MAX_ID_LEN {
      return true;
    }
    if !self.seen.insert(id.to_owned()) {
      return false;
    }
    self.order.push_back((now_us, id.to_owned()));
    true
  }
}

/// Owners take on a child run's activity at most this often.
const OWNER_ACTIVITY_EVERY_US: i64 = 10_000_000;
/// Longest title a user can give a run.
const MAX_USER_TITLE: usize = 200;

struct RunMem {
  id: RunId,
  run: RunRef,
  owner_id: Option<RunId>,
  first_seen_us: i64,
  last_seen_us: i64,
  doc: RunDoc,
  metrics: BTreeMap<MetricName, MetricWindow>,
}

struct SeriesMem {
  id: SeriesId,
  doc: SeriesDoc,
  /// The `n` of the latest points and the times already used with it, so
  /// a point that would repeat `(ts_us, n)` moves forward 1 µs instead of
  /// being dropped.
  used: (u64, HashSet<i64>),
}

impl SeriesMem {
  fn new(id: SeriesId, doc: SeriesDoc) -> Self {
    Self { id, doc, used: (u64::MAX, HashSet::new()) }
  }

  /// A free `ts_us` for a point with `n`, at or just after `ts_us`.
  fn claim(&mut self, mut ts_us: i64, n: u64) -> i64 {
    if self.used.0 != n {
      self.used = (n, HashSet::new());
    }
    while !self.used.1.insert(ts_us) {
      ts_us += 1;
    }
    ts_us
  }
}

#[derive(Default)]
struct RawAcc {
  ts_us: Vec<i64>,
  n: Vec<u64>,
  step: Vec<Option<f64>>,
  value: Vec<Value>,
}

/// What one transaction is building up.
#[derive(Default)]
struct Tx {
  ops: Vec<Op>,
  changes: Vec<Change>,
  dirty_runs: BTreeSet<RunId>,
  dirty_series: BTreeSet<(RunId, MetricName)>,
  new_series: BTreeSet<(RunId, MetricName)>,
  dirty_fields: BTreeSet<(Source, FieldName)>,
  dirty_hwm: BTreeSet<String>,
  points: Vec<PointRow>,
  buckets: HashMap<(SeriesId, i64, i64), BucketDelta>,
  raw: BTreeMap<(RunId, MetricName), RawAcc>,
  locks: LockChanges,
  alert_runs: BTreeSet<RunId>,
  alerts: AlertOutput,
  deleted_series: HashSet<SeriesId>,
  mutes_dirty: bool,
  project_map_dirty: bool,
  /// Runs created in this transaction that haven't had their first status event.
  created: HashSet<RunId>,
  /// Runs whose project may have changed (own attr or owner link); their
  /// subtrees are re-derived at flush.
  project_roots: BTreeSet<RunId>,
  /// Projects whose counts or settings may have changed.
  touched_projects: BTreeSet<String>,
  /// The timer: re-check "needs you" for the runs that have it, not only
  /// the dirty ones, since a failure ages out without anything happening
  /// to the run.
  needs_aging: bool,
  /// Runs that got their first message of their own in this transaction
  /// (a new run in an archived project unarchives it).
  new_runs: BTreeSet<RunId>,
  /// Deleted runs, purged after the commit.
  purged: Vec<RunId>,
  replies: Vec<(oneshot::Sender<ApiResult>, ApiResult)>,
  done: Vec<oneshot::Sender<()>>,
}

struct Notifier {
  http: reqwest::Client,
  channels: Arc<BTreeMap<String, crate::config::ChannelConfig>>,
  public_url: Option<String>,
  retry_delay: Duration,
  tx: mpsc::WeakSender<Msg>,
}

pub(super) struct Core {
  store: Arc<dyn Store>,
  clock: Arc<dyn Clock>,
  cfg: EngineConfig,
  runs: HashMap<RunId, RunMem>,
  by_ref: HashMap<RunRef, RunId>,
  series: HashMap<(RunId, MetricName), SeriesMem>,
  hwm: HashMap<String, u64>,
  rules: HashMap<Source, IngestRules>,
  fields: HashMap<(Source, FieldName), FieldDoc>,
  locks: LockManager,
  alerts: AlertEngine,
  pending_locks: LockChanges,
  /// Message ids seen lately (`Message::id`), oldest first, to drop repeats.
  recent_ids: RecentIds,
  projects: BTreeMap<String, ProjectDoc>,
  /// Locations and old ids of projects (shared with queries, which resolve old ids).
  project_map: Arc<RwLock<ProjectMap>>,
  /// Shared with [`super::Engine`]: link hosts added from the UI.
  pub(super) added_link_hosts: Arc<RwLock<Vec<String>>>,
  /// Shared with [`super::Engine`]: the server-wide settings.
  pub(super) settings: Arc<RwLock<ServerSettings>>,
  /// Work out "needs you" for every run at the next flush (after loading,
  /// or when its setting changed).
  needs_all: bool,
  /// Deleted runs whose rows the purge task removes.
  purge: mpsc::UnboundedSender<RunId>,
  /// Re-derive every run's project at the next flush (after loading).
  rederive_all: bool,
  next_run: RunId,
  next_series: SeriesId,
  next_event: u64,
  notifier: Notifier,
}

fn err(code: ErrorCode, msg: impl Into<String>) -> claudash_proto::api::ApiError {
  api_error(code, msg)
}

impl Core {
  pub(super) fn new(
    store: Arc<dyn Store>,
    clock: Arc<dyn Clock>,
    cfg: EngineConfig,
    loaded: Loaded,
    tx: mpsc::WeakSender<Msg>,
    purge: mpsc::UnboundedSender<RunId>,
    project_map: Arc<RwLock<ProjectMap>>,
  ) -> Core {
    let notifier = Notifier {
      http: reqwest::Client::new(),
      channels: Arc::new(cfg.channels.clone()),
      public_url: cfg.public_url.clone(),
      retry_delay: cfg.retry_delay,
      tx,
    };
    let mut core = Core {
      store,
      clock,
      alerts: AlertEngine::new(cfg.rules.clone(), 1),
      cfg,
      runs: HashMap::new(),
      by_ref: HashMap::new(),
      series: HashMap::new(),
      hwm: HashMap::new(),
      rules: HashMap::new(),
      fields: HashMap::new(),
      locks: LockManager::new(1),
      pending_locks: LockChanges::default(),
      projects: BTreeMap::new(),
      project_map,
      added_link_hosts: Arc::default(),
      settings: Arc::default(),
      needs_all: true,
      recent_ids: RecentIds::default(),
      purge,
      rederive_all: true,
      next_run: 1,
      next_series: 1,
      next_event: 1,
      notifier,
    };
    core.load(loaded);
    core
  }

  fn load(&mut self, l: Loaded) {
    *self.added_link_hosts.write().unwrap_or_else(|e| e.into_inner()) = l.link_hosts;
    *self.settings.write().unwrap_or_else(|e| e.into_inner()) = l.settings;
    self.needs_all = true;
    self.runs.clear();
    self.by_ref.clear();
    self.series.clear();
    for r in l.runs {
      self.next_run = self.next_run.max(r.id + 1);
      self.by_ref.insert(r.run.clone(), r.id);
      self.runs.insert(
        r.id,
        RunMem {
          id: r.id,
          run: r.run,
          owner_id: r.owner_id,
          first_seen_us: r.first_seen_us,
          last_seen_us: r.last_seen_us,
          doc: r.doc,
          metrics: BTreeMap::new(),
        },
      );
    }
    for s in l.series {
      self.next_series = self.next_series.max(s.id + 1);
      if let Some(run) = self.runs.get_mut(&s.run_id) {
        let t = us(s.doc.last);
        run.metrics.insert(s.name.clone(), MetricWindow { last: s.doc.last_value, last_us: t, changed_us: t });
      }
      self.series.insert((s.run_id, s.name), SeriesMem::new(s.id, s.doc));
    }
    self.hwm = l.hwm.into_iter().collect();
    self.projects = l.projects.into_iter().map(|p| (p.id.clone(), p)).collect();
    *self.map_mut() = l.project_map;
    self.rederive_all = true;
    self.rules = l.ingest_rules.into_iter().map(|r| (r.source.clone(), r)).collect();
    self.fields = l.fields.into_iter().map(|(s, f, d)| ((s, f), d)).collect();
    self.next_event = l.max_event_id + 1;
    let mut locks = LockManager::new(l.max_lease_id + 1);
    locks.load(l.resources, l.leases);
    for (name, cap) in &self.cfg.resources {
      if locks.configure(name.clone(), *cap) {
        self.pending_locks.resources.insert(name.clone());
      }
    }
    self.locks = locks;
    let mut alerts = AlertEngine::new(self.cfg.rules.clone(), l.max_alert_id + 1);
    alerts.set_browser_channels(self.cfg.browser_channels().into_iter().skip(1));
    alerts.load(l.alerts, l.mutes);
    self.alerts = alerts;
  }

  // ------------------------------------------------------------ runs

  fn ancestors(&self, id: RunId) -> Vec<RunRef> {
    let mut out = Vec::new();
    let mut seen = HashSet::from([id]);
    let mut cur = self.runs.get(&id).and_then(|r| r.owner_id);
    while let Some(o) = cur {
      if !seen.insert(o) {
        break;
      }
      let Some(r) = self.runs.get(&o) else { break };
      out.push(r.run.clone());
      cur = r.owner_id;
    }
    out
  }

  fn ensure_run(&mut self, tx: &mut Tx, run: &RunRef, first_ts: Timestamp, now: Timestamp, implicit: bool) -> RunId {
    if let Some(id) = self.by_ref.get(run) {
      return *id;
    }
    let id = self.next_run;
    self.next_run += 1;
    let first = first_ts.min(now);
    let doc = RunDoc {
      title: None,
      owner: None,
      status: RunStatus::Running,
      status_since: now,
      reason: None,
      n: 0,
      attrs: Attrs::new(),
      latest: BTreeMap::new(),
      reported: ReportedState::Running,
      last_activity: now,
      alive: None,
      expect: None,
      silent_after: None,
      heartbeat_seen: false,
      implicit,
      lease_only: true,
      owner_by_user: false,
      adopted_by: None,
      other_owners: vec![],
      project: None,
      archived_self: false,
      archived: false,
      archived_at: None,
      user_title: None,
      dismissed: false,
      needs_you: false,
      lock: None,
      waiting_on: None,
    };
    self.by_ref.insert(run.clone(), id);
    self.runs.insert(
      id,
      RunMem { id, run: run.clone(), owner_id: None, first_seen_us: us(first), last_seen_us: us(now), doc, metrics: BTreeMap::new() },
    );
    tx.dirty_runs.insert(id);
    tx.project_roots.insert(id);
    if !implicit {
      tx.created.insert(id);
      tx.new_runs.insert(id);
    }
    id
  }

  fn run_mut(&mut self, tx: &mut Tx, id: RunId) -> &mut RunMem {
    tx.dirty_runs.insert(id);
    self.runs.get_mut(&id).expect("run exists")
  }

  fn archived_event(&mut self, tx: &mut Tx, id: RunId, now: Timestamp, archived: bool, by: &str) {
    let msg = format!("{} ({by})", if archived { "archived" } else { "unarchived" });
    self.sys_event(tx, id, now, Level::Info, events::ARCHIVED, msg, json!({"archived": archived, "by": by}));
  }

  fn event(&mut self, tx: &mut Tx, run_id: RunId, ts: Timestamp, level: Level, event: Event) {
    let ancestors = self.ancestors(run_id);
    let Some(run) = self.runs.get(&run_id) else { return };
    let id = self.next_event;
    self.next_event += 1;
    tx.ops.push(Op::InsertEvent {
      id,
      run_id,
      ts_us: us(ts),
      level: event_level(level),
      name: event.name.clone(),
      doc: serde_json::to_value(&event).expect("events serialize"),
    });
    tx.changes.push(Change::Event {
      view: EventView { run: run.run.clone(), ts, level, event },
      project: run.doc.project.clone(),
      archived: run.doc.archived,
      ancestors,
    });
  }

  #[allow(clippy::too_many_arguments)]
  fn sys_event(&mut self, tx: &mut Tx, run_id: RunId, ts: Timestamp, level: Level, name: &str, msg: String, attrs: serde_json::Value) {
    let attrs = attrs.as_object().cloned().unwrap_or_default();
    self.event(tx, run_id, ts, level, Event { name: Some(name.to_owned()), msg: Some(msg), attrs });
  }

  /// Where runs naming `owner` go: its adopter (`AdoptRuns`), followed
  /// a few hops, else `owner`.
  fn adopter_of(&self, owner: &RunRef) -> RunRef {
    let mut cur = owner.clone();
    for _ in 0..8 {
      match self.by_ref.get(&cur).and_then(|id| self.runs[id].doc.adopted_by.clone()) {
        Some(next) if next != cur => cur = next,
        _ => break,
      }
    }
    cur
  }

  fn set_owner(&mut self, tx: &mut Tx, id: RunId, owner: Option<&RunRef>, ts: Timestamp, now: Timestamp) {
    let Some(owner) = owner else { return };
    if self.runs[&id].doc.owner_by_user {
      return;
    }
    let owner = &self.adopter_of(owner);
    let run = &self.runs[&id];
    if &run.run == owner || run.doc.owner.as_ref() == Some(owner) {
      return;
    }
    if let Some(parent) = run.doc.owner.clone() {
      if run.doc.other_owners.contains(owner) {
        return;
      }
      self.run_mut(tx, id).doc.other_owners.push(owner.clone());
      let msg = format!("owner {owner} differs from the parent {parent}; the parent stays");
      self.sys_event(tx, id, ts, Level::Warn, events::OWNER_CONFLICT, msg, json!({"owner": owner, "parent": parent}));
      return;
    }
    let owner_id = self.ensure_run(tx, owner, ts, now, true);
    if owner_id == id || self.ancestors(owner_id).contains(&self.runs[&id].run) {
      let msg = format!("owner {owner} would make a cycle; ignored");
      self.sys_event(tx, id, ts, Level::Warn, events::OWNER_CYCLE, msg, json!({"owner": owner}));
      return;
    }
    let r = self.run_mut(tx, id);
    r.doc.owner = Some(owner.clone());
    r.owner_id = Some(owner_id);
    tx.project_roots.insert(id);
  }

  /// Applies a [`RunEvent`] to a run's inputs (the transitions live in
  /// [`runstate::apply`]); the run is dirty if they changed.
  fn apply(&mut self, tx: &mut Tx, id: RunId, ev: RunEvent, now: Timestamp) -> Applied {
    let Some(r) = self.runs.get_mut(&id) else { return Applied::default() };
    let a = runstate::apply(&mut r.doc, ev, now);
    if a.changed {
      tx.dirty_runs.insert(id);
    }
    a
  }

  /// Applies an event and re-derives the status if it changed anything.
  fn apply_and_settle(&mut self, tx: &mut Tx, id: RunId, ev: RunEvent, now: Timestamp) {
    if self.apply(tx, id, ev, now).changed {
      self.settle(tx, id, now);
    }
  }

  /// A released lease may have been the holder's last (a lock-only run
  /// is then over).
  fn lease_released(&mut self, tx: &mut Tx, holder: &RunRef) {
    let Some(id) = self.by_ref.get(holder).copied() else { return };
    if self.locks.holds_any(holder) {
      return;
    }
    let now = self.clock.now();
    self.apply_and_settle(tx, id, RunEvent::LastLeaseReleased, now);
  }

  /// A run's activity is its owners' too: a job whose step (a child run,
  /// e.g. a nested `relay run`) is busy isn't `silent`. Each owner is
  /// updated at most every [`OWNER_ACTIVITY_EVERY_US`] to keep writes down.
  fn owners_active(&mut self, tx: &mut Tx, mut owner: Option<RunId>, now: Timestamp) {
    let mut seen = HashSet::new();
    while let Some(o) = owner.filter(|o| seen.insert(*o)) {
      let Some(r) = self.runs.get(&o) else { break };
      let next = r.owner_id;
      if us(now) - us(r.doc.last_activity) >= OWNER_ACTIVITY_EVERY_US {
        self.run_mut(tx, o).doc.last_activity = now;
      }
      owner = next;
    }
  }

  /// Record that a message arrived; reopen a finished run if needed.
  fn touch(&mut self, tx: &mut Tx, id: RunId, touch: Touch, now: Timestamp) {
    let r = self.run_mut(tx, id);
    r.last_seen_us = r.last_seen_us.max(us(now));
    let owner = r.owner_id;
    let a = self.apply(tx, id, RunEvent::Touched(touch), now);
    if a.first_own {
      tx.created.insert(id);
      tx.new_runs.insert(id);
    }
    if a.active {
      self.owners_active(tx, owner, now);
    }
    if let Some(from) = a.reopened_from {
      let msg = format!("reopened after {}", status_str(from));
      self.sys_event(tx, id, now, Level::Info, events::REOPENED, msg, json!({"from": status_str(from)}));
      if a.unarchived {
        self.archived_event(tx, id, now, false, "reopened");
      }
    }
    if a.changed {
      tx.alert_runs.insert(id);
    }
  }

  /// Recompute the derived status; record a change as an event.
  fn settle(&mut self, tx: &mut Tx, id: RunId, now: Timestamp) {
    let Some(r) = self.runs.get(&id) else { return };
    let new = derive(&r.doc, r.last_seen_us, us(now), &self.cfg.defaults);
    let first = tx.created.remove(&id);
    if new == r.doc.status && !first {
      return;
    }
    // The first status event of a run has `from: null`.
    let from = (!first).then_some(r.doc.status);
    let holder = r.run.clone();
    let reason = r.doc.reason.clone();
    let entered = runstate::enter(&mut self.run_mut(tx, id).doc, new, now);
    let mut msg = match from {
      Some(from) => format!("{} → {}", status_str(from), status_str(new)),
      None => status_str(new).to_owned(),
    };
    if let Some(reason) = &reason {
      msg.push_str(": ");
      msg.push_str(reason);
    }
    let attrs = json!({"status": status_str(new), "from": from.map(status_str), "reason": reason});
    self.sys_event(tx, id, now, status_level(new), events::STATUS, msg, attrs);
    tx.alert_runs.insert(id);
    if entered.releases_leases {
      tx.locks.merge(self.locks.release_holder(&holder, now));
    }
  }

  fn report_state(&mut self, tx: &mut Tx, id: RunId, state: ReportedState, reason: Option<String>, now: Timestamp) {
    if self.apply(tx, id, RunEvent::Reported { state, reason }, now).unarchived {
      self.archived_event(tx, id, now, false, "resumed");
    }
  }

  fn set_attr(&mut self, tx: &mut Tx, id: RunId, key: String, value: serde_json::Value, ts: Timestamp) {
    let r = &self.runs[&id];
    let old = r.doc.attrs.get(&key).cloned();
    if old.as_ref() == Some(&value) {
      return;
    }
    self.run_mut(tx, id).doc.attrs.insert(key.clone(), value.clone());
    if key == attrs::PROJECT {
      tx.project_roots.insert(id);
    }
    let msg = format!("{key} = {value}");
    self.sys_event(tx, id, ts, Level::Info, events::ATTR_CHANGED, msg, json!({"key": key, "from": old, "to": value}));
  }

  fn next_n(&mut self, tx: &mut Tx, id: RunId) -> u64 {
    let r = self.run_mut(tx, id);
    let n = r.doc.n;
    r.doc.n += 1;
    n
  }

  #[allow(clippy::too_many_arguments)]
  fn add_point(
    &mut self,
    tx: &mut Tx,
    run_id: RunId,
    name: MetricName,
    ts: Timestamp,
    n: u64,
    step: Option<f64>,
    v: Value,
    now: Timestamp,
  ) {
    let key = (run_id, name.clone());
    if !self.series.contains_key(&key) {
      let id = self.next_series;
      self.next_series += 1;
      let doc = SeriesDoc { count: 0, first: ts, last: ts, last_value: v };
      self.series.insert(key.clone(), SeriesMem::new(id, doc));
      tx.new_series.insert(key.clone());
    }
    let s = self.series.get_mut(&key).expect("just ensured");
    // Points of one message share `n`, and heartbeat stats reuse it: a
    // repeated (ts, n) in a series moves forward 1 µs.
    let ts_us = s.claim(us(ts), n);
    let ts = from_us(ts_us);
    s.doc.count += 1;
    s.doc.first = s.doc.first.min(ts);
    s.doc.last = s.doc.last.max(ts);
    s.doc.last_value = v;
    let sid = s.id;
    tx.dirty_series.insert(key.clone());
    let p = PointRow { series_id: sid, ts_us, n, step, value: v };
    for w in BUCKET_WIDTHS {
      let b = BucketDelta::new(sid, w, &p);
      match tx.buckets.get_mut(&(sid, w, b.start_us)) {
        Some(acc) => acc.add(&p),
        None => {
          tx.buckets.insert((sid, w, b.start_us), b);
        }
      }
    }
    let acc = tx.raw.entry(key).or_default();
    acc.ts_us.push(p.ts_us);
    acc.n.push(n);
    acc.step.push(step);
    acc.value.push(v);
    tx.points.push(p);
    let r = self.run_mut(tx, run_id);
    r.doc.latest.insert(name.clone(), v);
    if let Some(w) = MetricWindow::observe(r.metrics.get_mut(&name), v, us(now)) {
      r.metrics.insert(name, w);
    }
  }

  /// `host`: the sending relay's machine (the batch origin), recorded as
  /// the run's `host` attr unless the run already has one.
  fn ingest_message(&mut self, tx: &mut Tx, msg: Message, host: Option<&str>, now: Timestamp) {
    let ts = msg.ts.unwrap_or(now);
    let touch = match &msg.body {
      Body::Heartbeat(_) => Touch::Heartbeat,
      Body::Run(_) => Touch::Meta,
      Body::State(s) if is_final(s.state.into()) => Touch::Ended,
      Body::State(_) => Touch::State,
      _ => Touch::Activity,
    };
    let id = self.ensure_run(tx, &msg.run, ts, now, false);
    if let Some(h) = host
      && !self.runs[&id].doc.attrs.contains_key("host")
    {
      self.run_mut(tx, id).doc.attrs.insert("host".into(), h.into());
    }
    self.set_owner(tx, id, msg.owner.as_ref(), ts, now);
    self.touch(tx, id, touch, now);
    match msg.body {
      Body::Record(rec) => {
        let source = msg.run.source.clone();
        let i = interpret(&rec, self.rules.get(&source));
        for o in &i.observations {
          let key = (source.clone(), o.field.clone());
          let doc = self.fields.entry(key.clone()).or_insert_with(|| catalog::new_doc(now));
          catalog::observe(doc, o, now);
          tx.dirty_fields.insert(key);
        }
        let ts = i.ts.unwrap_or(ts);
        let level = i.level.unwrap_or(msg.level);
        let n = self.next_n(tx, id);
        for (name, v) in i.metrics {
          self.add_point(tx, id, name, ts, n, i.step, v, now);
        }
        for (k, v) in i.attrs {
          self.set_attr(tx, id, k, v, ts);
        }
        if let Some(text) = i.msg {
          let mut attrs = Attrs::new();
          if let Some(s) = rec.stream {
            attrs.insert("stream".into(), serde_json::to_value(s).expect("stream kinds serialize"));
          }
          self.event(tx, id, ts, level, Event { name: Some(events::LOG.into()), msg: Some(text), attrs });
        }
        if let Some(s) = i.state {
          self.report_state(tx, id, s, None, now);
        }
      }
      Body::Metric(m) => {
        let n = self.next_n(tx, id);
        for (name, v) in m.values {
          self.add_point(tx, id, name, ts, n, m.step, v, now);
        }
      }
      Body::State(s) => self.report_state(tx, id, s.state, s.reason, now),
      Body::Event(e) => self.event(tx, id, ts, msg.level, e),
      Body::Heartbeat(h) => {
        self.apply(tx, id, RunEvent::Heartbeat { expect: h.expect, alive: h.alive }, now);
        // Process stats are series, but not activity: `n` stays
        // and `silent` still applies.
        let n = self.runs[&id].doc.n;
        for (name, v) in h.stats {
          self.add_point(tx, id, name, ts, n, None, v, now);
        }
      }
      Body::Run(meta) => {
        let r = self.run_mut(tx, id);
        if meta.title.is_some() {
          r.doc.title = meta.title;
        }
        merge_patch(&mut r.doc.attrs, &meta.attrs);
        tx.project_roots.insert(id);
        self.apply(tx, id, RunEvent::Meta { expect: meta.expect, silent_after: meta.silent_after }, now);
      }
    }
    self.settle(tx, id, now);
  }

  fn ingest(&mut self, tx: &mut Tx, batch: Batch, scope: Option<&[Glob]>) -> ApiResult {
    let now = self.clock.now();
    let relay = batch.origin.as_ref().map(|o| o.relay.clone());
    let host = batch.origin.as_ref().map(|o| o.host.clone()).filter(|h| !h.trim().is_empty());
    let (mut accepted, mut duplicates, mut rejected) = (0u32, 0u32, Vec::new());
    for (i, msg) in batch.messages.into_iter().enumerate() {
      if let Some(scope) = scope
        && !scope.iter().any(|g| g.matches(msg.run.source.as_str()))
      {
        rejected.push(Rejected { index: i as u32, message: format!("this token may not write source {}", msg.run.source) });
        continue;
      }
      if let Some(id) = msg.id.as_deref()
        && !self.recent_ids.first_time(id, us(now))
      {
        duplicates += 1;
        continue;
      }
      if let (Some(relay), Some(seq)) = (&relay, msg.seq) {
        match self.hwm.get(relay) {
          Some(h) if seq <= *h => {
            duplicates += 1;
            continue;
          }
          _ => {
            self.hwm.insert(relay.clone(), seq);
            tx.dirty_hwm.insert(relay.clone());
          }
        }
      }
      self.ingest_message(tx, msg, host.as_deref(), now);
      accepted += 1;
    }
    Ok(Reply::Ingested { accepted, duplicates, rejected })
  }

  // ------------------------------------------------------------ commands

  fn command(&mut self, tx: &mut Tx, cmd: Command) -> ApiResult {
    let now = self.clock.now();
    match cmd {
      Command::Ingest(_) | Command::CreateAttrIndex { .. } | Command::DropAttrIndex { .. } => {
        Err(err(ErrorCode::Internal, "handled elsewhere"))
      }
      Command::AckAlert { alert } => {
        let a = self.alerts.ack(alert).ok_or_else(|| err(ErrorCode::NotFound, format!("no alert {alert}")))?;
        tx.alerts.changed.push(a);
        Ok(Reply::Ok)
      }
      Command::Mute { target, for_ } => {
        let until = from_us(us(now) + dur_us(for_));
        self.alerts.mute(target.clone(), until);
        tx.mutes_dirty = true;
        tx.changes.push(Change::Mute(MuteView { target, until }));
        Ok(Reply::Ok)
      }
      Command::SetLinkHost { host, allowed } => {
        let h = claudash_proto::api::normalize_link_host(&host)
          .ok_or_else(|| err(ErrorCode::BadRequest, format!("not a host name: {host:?}")))?;
        if self.cfg.link_hosts.contains(&h) {
          return if allowed {
            Ok(Reply::Ok)
          } else {
            Err(err(ErrorCode::BadRequest, format!("{h} is allowed by the config ([links] allowed_hosts)")))
          };
        }
        let list = {
          let mut added = self.added_link_hosts.write().unwrap_or_else(|e| e.into_inner());
          let had = added.contains(&h);
          match (allowed, had) {
            (true, false) => added.push(h),
            (false, true) => added.retain(|x| *x != h),
            _ => return Ok(Reply::Ok),
          }
          added.clone()
        };
        tx.ops.push(Op::PutMeta { key: "link_hosts".into(), doc: serde_json::json!(list) });
        tx.changes.push(Change::LinkHosts(super::link_hosts(&self.cfg.link_hosts, &list)));
        Ok(Reply::Ok)
      }
      Command::PutSettings(s) => {
        if s.needs_you_for < NEEDS_YOU_FOR_MIN || s.needs_you_for > NEEDS_YOU_FOR_MAX {
          return Err(err(ErrorCode::BadRequest, format!("needs_you_for must be between {NEEDS_YOU_FOR_MIN} and {NEEDS_YOU_FOR_MAX}")));
        }
        {
          let mut cur = self.settings.write().unwrap_or_else(|e| e.into_inner());
          if *cur == s {
            return Ok(Reply::Ok);
          }
          *cur = s.clone();
        }
        tx.ops.push(Op::PutMeta { key: "settings".into(), doc: serde_json::to_value(&s).expect("settings serialize") });
        tx.changes.push(Change::Settings(s));
        self.needs_all = true;
        Ok(Reply::Ok)
      }
      Command::Unmute { target } => {
        if self.alerts.unmute(&target) {
          tx.mutes_dirty = true;
          tx.changes.push(Change::Unmuted(target));
        }
        Ok(Reply::Ok)
      }
      Command::Acquire(req) => {
        if req.ttl.is_some_and(|t| t.0.is_zero()) {
          return Err(err(ErrorCode::BadRequest, "ttl must be positive"));
        }
        let hid = self.ensure_run(tx, &req.holder, now, now, true);
        self.touch(tx, hid, Touch::Lease, now);
        self.apply_and_settle(tx, hid, RunEvent::LeaseRequested, now);
        let (id, ch) = self.locks.acquire(&req, now);
        tx.locks.merge(ch);
        Ok(Reply::Lease(self.locks.view(id).expect("new lease")))
      }
      Command::Renew { lease } => {
        let ch = self.locks.renew(lease, now).map_err(lock_err)?;
        tx.locks.merge(ch);
        if let Some(h) = self.locks.lease(lease).map(|l| l.holder.clone())
          && let Some(hid) = self.by_ref.get(&h).copied()
        {
          self.touch(tx, hid, Touch::Lease, now);
        }
        Ok(Reply::Lease(self.locks.view(lease).expect("renewed lease")))
      }
      Command::Release { lease } => {
        let ch = self.locks.release(lease, now).map_err(lock_err)?;
        tx.locks.merge(ch);
        if let Some(holder) = self.locks.lease(lease).map(|l| l.holder.clone()) {
          self.lease_released(tx, &holder);
        }
        Ok(Reply::Ok)
      }
      Command::PutIngestRules(r) => {
        let source = r.source.clone();
        self.rules.insert(source.clone(), r.clone());
        tx.ops.push(Op::PutIngestRules(r));
        let keys: Vec<_> = self.fields.keys().filter(|(s, _)| s == &source).cloned().collect();
        tx.dirty_fields.extend(keys);
        Ok(Reply::Ok)
      }
      Command::PutView(v) => {
        tx.ops.push(Op::PutView(v.clone()));
        tx.changes.push(Change::View(v));
        Ok(Reply::Ok)
      }
      Command::DeleteView { scope } => {
        tx.ops.push(Op::DeleteView(scope.clone()));
        tx.changes.push(Change::ViewDeleted(scope));
        Ok(Reply::Ok)
      }
      Command::PutProject(mut p) => {
        if p.id.trim().is_empty() {
          return Err(err(ErrorCode::BadRequest, "project id is empty"));
        }
        p.id = self.canonical(&p.id);
        let archived = self.projects.get(&p.id).is_some_and(|d| d.archived);
        let doc = ProjectDoc { id: p.id.clone(), priority: p.priority, label: p.label, archived };
        tx.touched_projects.insert(p.id.clone());
        self.projects.insert(p.id, doc.clone());
        tx.ops.push(Op::PutProject(doc));
        Ok(Reply::Ok)
      }
      Command::DeleteRun { run } => {
        let id = *self.by_ref.get(&run).ok_or_else(|| err(ErrorCode::NotFound, format!("no run {run}")))?;
        self.delete_runs(tx, vec![id], now);
        Ok(Reply::Ok)
      }
      Command::ArchiveRun { run, archived } => {
        let id = *self.by_ref.get(&run).ok_or_else(|| err(ErrorCode::NotFound, format!("no run {run}")))?;
        if self.apply(tx, id, RunEvent::ArchivedSelf(archived), now).changed {
          self.archived_event(tx, id, now, archived, "user");
        }
        Ok(Reply::Ok)
      }
      Command::SetRunTitle { run, title } => {
        let id = *self.by_ref.get(&run).ok_or_else(|| err(ErrorCode::NotFound, format!("no run {run}")))?;
        let title = title.map(|t| t.split_whitespace().collect::<Vec<_>>().join(" ")).filter(|t| !t.is_empty());
        if title.as_ref().is_some_and(|t| t.chars().count() > MAX_USER_TITLE) {
          return Err(err(ErrorCode::BadRequest, format!("a title is at most {MAX_USER_TITLE} characters")));
        }
        if self.runs[&id].doc.user_title != title {
          self.run_mut(tx, id).doc.user_title = title;
        }
        Ok(Reply::Ok)
      }
      Command::AdoptRuns { from, to } => {
        let find = |r: &RunRef| self.by_ref.get(r).copied().ok_or_else(|| err(ErrorCode::NotFound, format!("no run {r}")));
        let (from_id, to_id) = (find(&from)?, find(&to)?);
        if from_id == to_id {
          return Err(err(ErrorCode::BadRequest, "a run can't adopt its own runs"));
        }
        // `to` and its owners stay where they are (no cycles).
        let mut keep = self.ancestors(to_id);
        keep.push(to.clone());
        let kids: Vec<RunId> = self
          .runs
          .values()
          // Live jobs only: finished, lost (dead) or archived ones stay put.
          .filter(|c| {
            c.owner_id == Some(from_id)
              && !is_final(c.doc.status)
              && c.doc.status != RunStatus::Lost
              && !c.doc.archived
              && !c.doc.implicit
              && !keep.contains(&c.run)
          })
          .map(|c| c.id)
          .collect();
        for &k in &kids {
          let r = self.run_mut(tx, k);
          r.doc.owner = Some(to.clone());
          r.owner_id = Some(to_id);
          r.doc.owner_by_user = true;
          tx.project_roots.insert(k);
          let msg = format!("adopted by {to} (was {from})");
          self.sys_event(tx, k, now, Level::Info, events::ADOPTED, msg, json!({"from": from, "to": to}));
        }
        let f = self.run_mut(tx, from_id);
        f.doc.adopted_by = Some(to.clone());
        // Both owners' `waiting` is worked out again.
        tx.dirty_runs.insert(from_id);
        tx.dirty_runs.insert(to_id);
        Ok(Reply::Adopted { runs: kids.len() as u32 })
      }
      Command::DismissRun { run, dismissed, note } => {
        let id = *self.by_ref.get(&run).ok_or_else(|| err(ErrorCode::NotFound, format!("no run {run}")))?;
        let note = note.map(|n| n.trim().chars().take(500).collect::<String>()).filter(|n| !n.is_empty());
        if self.apply(tx, id, RunEvent::Dismissed(dismissed), now).changed {
          tx.alert_runs.insert(id);
          let what = if dismissed { "dismissed from needs you" } else { "back in needs you" };
          let msg = match &note {
            Some(n) => format!("{what}: {n}"),
            None => what.to_owned(),
          };
          let mut attrs = json!({ "dismissed": dismissed });
          if let Some(n) = &note {
            attrs["note"] = n.clone().into();
          }
          self.sys_event(tx, id, now, Level::Info, events::DISMISSED, msg, attrs);
        }
        Ok(Reply::Ok)
      }
      Command::ArchiveProject { id, archived } => {
        if id.trim().is_empty() {
          return Err(err(ErrorCode::BadRequest, "project id is empty"));
        }
        let id = self.canonical(&id);
        self.set_project_archived(tx, &id, archived);
        Ok(Reply::Ok)
      }
      Command::DeleteProject { id } => {
        let id = self.canonical(&id);
        self.map_mut().forget(&id);
        tx.project_map_dirty = true;
        let ids: Vec<RunId> = self.runs.values().filter(|r| r.doc.project.as_deref() == Some(id.as_str())).map(|r| r.id).collect();
        let n = ids.len() as u32;
        self.delete_runs(tx, ids, now);
        self.projects.remove(&id);
        tx.ops.push(Op::DeleteProject(id.clone()));
        tx.touched_projects.insert(id);
        Ok(Reply::Deleted { runs: n })
      }
    }
  }

  fn set_project_archived(&mut self, tx: &mut Tx, id: &str, archived: bool) {
    let doc = self.projects.entry(id.to_owned()).or_insert_with(|| ProjectDoc { id: id.to_owned(), ..Default::default() });
    if doc.archived == archived {
      return;
    }
    doc.archived = archived;
    tx.ops.push(Op::PutProject(doc.clone()));
    tx.touched_projects.insert(id.to_owned());
    let ids: Vec<RunId> = self.runs.values().filter(|r| r.doc.project.as_deref() == Some(id)).map(|r| r.id).collect();
    tx.dirty_runs.extend(ids);
  }

  /// Delete runs (`DeleteRun`, `DeleteProject`). Rows go in the same
  /// commit as the run itself only where small (the run, its alerts,
  /// owner links); points, buckets, series and events are purged
  /// afterwards in small batches.
  fn delete_runs(&mut self, tx: &mut Tx, ids: Vec<RunId>, now: Timestamp) {
    for id in ids {
      if self.runs.contains_key(&id) {
        self.delete_run(tx, id, now);
      }
    }
  }

  fn delete_run(&mut self, tx: &mut Tx, id: RunId, now: Timestamp) {
    let r = self.runs.remove(&id).expect("run exists");
    tx.purged.push(id);
    self.by_ref.remove(&r.run);
    tx.touched_projects.extend(r.doc.project.clone());
    tx.ops.push(Op::DeleteRun { id });
    let keys: Vec<_> = self.series.keys().filter(|(rid, _)| *rid == id).cloned().collect();
    for k in keys {
      if let Some(s) = self.series.remove(&k) {
        tx.deleted_series.insert(s.id);
      }
    }
    let children: Vec<RunId> = self.runs.values().filter(|c| c.owner_id == Some(id)).map(|c| c.id).collect();
    for c in children {
      let cm = self.run_mut(tx, c);
      cm.owner_id = None;
      cm.doc.owner = None;
      tx.project_roots.insert(c);
    }
    // The rows go with the run; watchers still hear that they resolved.
    for a in self.alerts.drop_run(id, now).changed {
      tx.changes.push(Change::Alert(a.view()));
    }
    tx.locks.merge(self.locks.release_holder(&r.run, now));
    tx.changes.push(Change::RunRemoved { id, run: r.run });
  }

  // ------------------------------------------------------------ timer

  fn tick(&mut self, tx: &mut Tx) {
    let now = self.clock.now();
    let open: Vec<RunId> = self.runs.values().filter(|r| !is_final(r.doc.status) && !r.doc.implicit).map(|r| r.id).collect();
    for id in open {
      self.settle(tx, id, now);
    }
    tx.locks.merge(self.locks.expire(now));
    let recent = us(now) - RECENT_US;
    let candidates: Vec<RunId> = self
      .runs
      .values()
      .filter(|r| !r.doc.implicit && (!is_final(r.doc.status) || us(r.doc.status_since) > recent || self.alerts.has_open(r.id)))
      .map(|r| r.id)
      .collect();
    tx.alert_runs.extend(candidates);
    for target in self.alerts.prune_mutes(now) {
      tx.mutes_dirty = true;
      tx.changes.push(Change::Unmuted(target));
    }
    tx.needs_aging = true;
  }

  fn evaluate_alerts(&mut self, tx: &mut Tx, now: Timestamp) {
    if tx.alert_runs.is_empty() {
      return;
    }
    let mut waiting: HashMap<RunRef, (String, i64)> = HashMap::new();
    for l in self.locks.queued() {
      let e = waiting.entry(l.holder.clone()).or_insert((l.resource.to_string(), us(l.requested)));
      if us(l.requested) < e.1 {
        *e = (l.resource.to_string(), us(l.requested));
      }
    }
    for id in std::mem::take(&mut tx.alert_runs) {
      let Some(r) = self.runs.get(&id) else { continue };
      if r.doc.implicit {
        continue;
      }
      let w = waiting.get(&r.run);
      let ctx = RunCtx {
        id,
        run: &r.run,
        attrs: &r.doc.attrs,
        status: r.doc.status,
        status_since_us: us(r.doc.status_since),
        reason: r.doc.reason.as_deref(),
        first_seen_us: r.first_seen_us,
        last_any_us: r.last_seen_us,
        metrics: Some(&r.metrics),
        waiting: w.map(|(res, since)| (res.as_str(), *since)),
        quiet: r.doc.archived || projects::is_hidden(&self.projects, r.doc.project.as_deref()),
        // Dismissed from "needs you": its alerts resolve like an archived run's.
        archived: r.doc.archived || r.doc.dismissed,
      };
      let out = self.alerts.evaluate(&ctx, now);
      tx.alerts.merge(out);
    }
  }

  // ------------------------------------------------------------ flush

  /// Turn everything dirty into ops and changes.
  fn flush(&mut self, tx: &mut Tx) {
    let now = self.clock.now();
    self.audit_expired_leases(tx);
    self.rederive_projects(tx);
    self.settle_archived(tx, now);
    // Locks first: a lock change can end a child (lost), which its
    // agent's `waiting` must see in the same pass.
    self.settle_locks(tx, now);
    self.settle_waiting(tx, now);
    self.settle_superseded(tx, now);
    self.evaluate_alerts(tx, now);
    self.settle_needs_you(tx, now);

    let alerts = std::mem::take(&mut tx.alerts);
    for a in alerts.changed {
      self.alert_event(tx, &a, now);
      tx.changes.push(Change::Alert(a.view()));
      tx.ops.push(Op::UpsertAlert(a));
    }
    for n in alerts.notify {
      self.notify(n);
    }

    for key in std::mem::take(&mut tx.dirty_series) {
      let Some(s) = self.series.get(&key) else { continue };
      let (run_id, name) = key.clone();
      tx.ops.push(Op::UpsertSeries { id: s.id, run_id, name: name.clone(), doc: s.doc.clone() });
      if tx.new_series.contains(&key)
        && let Some(r) = self.runs.get(&run_id)
      {
        tx.changes.push(Change::SeriesAdded(SeriesInfo {
          run: r.run.clone(),
          name,
          count: s.doc.count,
          first: s.doc.first,
          last: s.doc.last,
          last_value: s.doc.last_value,
        }));
      }
    }
    let deleted = &tx.deleted_series;
    let points: Vec<PointRow> = std::mem::take(&mut tx.points).into_iter().filter(|p| !deleted.contains(&p.series_id)).collect();
    if !points.is_empty() {
      tx.ops.push(Op::Points(points));
    }
    let buckets: Vec<BucketDelta> = std::mem::take(&mut tx.buckets).into_values().filter(|b| !deleted.contains(&b.series_id)).collect();
    if !buckets.is_empty() {
      tx.ops.push(Op::Buckets(buckets));
    }
    for ((run_id, name), acc) in std::mem::take(&mut tx.raw) {
      let Some(r) = self.runs.get(&run_id) else { continue };
      tx.changes.push(Change::Points(SeriesData::Raw {
        run: r.run.clone(),
        name,
        ts_us: acc.ts_us,
        n: acc.n,
        step: acc.step,
        value: acc.value,
      }));
    }

    for id in &tx.dirty_runs {
      if let Some(p) = self.runs.get(id).and_then(|r| r.doc.project.clone()) {
        tx.touched_projects.insert(p);
      }
    }
    for p in std::mem::take(&mut tx.touched_projects) {
      let info = self.project_info(&p);
      tx.changes.push(Change::Project(info));
    }
    for id in std::mem::take(&mut tx.dirty_runs) {
      let Some(r) = self.runs.get(&id) else { continue };
      tx.ops.push(Op::UpsertRun {
        id,
        run: r.run.clone(),
        owner_id: r.owner_id,
        first_seen_us: r.first_seen_us,
        last_seen_us: r.last_seen_us,
        doc: Box::new(r.doc.clone()),
      });
      let summary = r.doc.summary(id, r.run.clone(), from_us(r.first_seen_us), from_us(r.last_seen_us));
      tx.changes.push(Change::Run { summary, ancestors: self.ancestors(id) });
    }

    for key in std::mem::take(&mut tx.dirty_fields) {
      let Some(doc) = self.fields.get(&key) else { continue };
      let rule = self.rules.get(&key.0).and_then(|r| r.fields.get(&key.1));
      tx.changes.push(Change::Field(catalog::info(&key.0, &key.1, doc, rule, now)));
      tx.ops.push(Op::UpsertField { source: key.0, field: key.1, doc: doc.clone() });
    }

    for relay in std::mem::take(&mut tx.dirty_hwm) {
      let seq = self.hwm[&relay];
      tx.ops.push(Op::SetHwm { relay, seq });
    }

    let mut locks = std::mem::take(&mut tx.locks);
    locks.merge(std::mem::take(&mut self.pending_locks));
    for id in &locks.leases {
      let Some(doc) = self.locks.lease(*id) else { continue };
      let holder_run_id = self.by_ref.get(&doc.holder).copied();
      tx.ops.push(Op::UpsertLease { holder_run_id, doc: doc.clone() });
      tx.changes.push(Change::Lease(crate::locks::lease_view(doc)));
    }
    for name in &locks.resources {
      let Some(doc) = self.locks.resource(name) else { continue };
      tx.ops.push(Op::UpsertResource { name: name.clone(), doc: doc.clone() });
      if let Some(v) = self.locks.resource_view(name) {
        tx.changes.push(Change::Resource(v));
      }
    }
    self.locks.prune(now);

    if std::mem::take(&mut tx.mutes_dirty) {
      tx.ops.push(Op::PutMeta { key: "mutes".into(), doc: serde_json::to_value(self.alerts.mutes()).expect("mutes serialize") });
    }
    if std::mem::take(&mut tx.project_map_dirty) {
      let doc = serde_json::to_value(&*self.map()).expect("project map serializes");
      tx.ops.push(Op::PutMeta { key: "project_map".into(), doc });
    }
  }

  fn map(&self) -> RwLockReadGuard<'_, ProjectMap> {
    self.project_map.read().unwrap_or_else(|e| e.into_inner())
  }

  fn map_mut(&self) -> RwLockWriteGuard<'_, ProjectMap> {
    self.project_map.write().unwrap_or_else(|e| e.into_inner())
  }

  /// The current id of a project (old ids merged into another resolve to it).
  fn canonical(&self, id: &str) -> String {
    self.map().canonical(id)
  }

  /// The nearest own `attrs.project` up the owner chain, starting at `id`,
  /// as its current id.
  fn derive_project(&self, id: RunId) -> Option<String> {
    let mut seen = HashSet::new();
    let mut cur = Some(id);
    while let Some(c) = cur {
      if !seen.insert(c) {
        break;
      }
      let r = self.runs.get(&c)?;
      if let Some(p) = projects::own_project(&r.doc.attrs) {
        return Some(self.canonical(&p));
      }
      cur = r.owner_id;
    }
    None
  }

  /// Record the location of each run whose project attrs changed. A
  /// location that now reports another id merges its old project into the
  /// new one. Returns whether anything merged.
  fn claim_locations(&mut self, tx: &mut Tx, runs: &BTreeSet<RunId>) -> bool {
    let mut merged = false;
    for id in runs {
      let Some(r) = self.runs.get(id) else { continue };
      let Some(own) = projects::own_project(&r.doc.attrs) else { continue };
      let Some(loc) = projects::attr_str(&r.doc.attrs, attrs::PROJECT_LOC) else { continue };
      let claim = self.map_mut().claim(&loc, &own);
      match claim {
        Claim::Same => {}
        Claim::New => tx.project_map_dirty = true,
        Claim::Merged { from, to } => {
          tx.project_map_dirty = true;
          self.merge_project_settings(tx, &from, &to);
          let msg = format!("project {from} continues as {to} (its folder {loc} now reports {to})");
          let attrs = json!({"from": from, "to": to, "location": loc});
          self.server_event(tx, None, events::PROJECT_MOVED, msg, attrs.as_object().cloned().unwrap_or_default());
          merged = true;
        }
      }
    }
    merged
  }

  /// `from` was merged into `to`: its priority, label and archive state
  /// carry over unless `to` has settings of its own.
  fn merge_project_settings(&mut self, tx: &mut Tx, from: &str, to: &str) {
    tx.touched_projects.insert(from.to_owned());
    tx.touched_projects.insert(to.to_owned());
    let Some(mut doc) = self.projects.remove(from) else { return };
    tx.ops.push(Op::DeleteProject(from.to_owned()));
    if !self.projects.contains_key(to) {
      doc.id = to.to_owned();
      tx.ops.push(Op::PutProject(doc.clone()));
      self.projects.insert(to.to_owned(), doc);
    }
  }

  /// Re-derive projects for the runs marked in this transaction and, where
  /// one changed, for everything below it.
  fn rederive_projects(&mut self, tx: &mut Tx) {
    let mut roots = std::mem::take(&mut tx.project_roots);
    // Only runs that sent project attrs claim locations; a reload doesn't
    // replay claims (the stored map already has them).
    if self.claim_locations(tx, &roots) {
      self.rederive_all = true;
    }
    if std::mem::take(&mut self.rederive_all) {
      roots.extend(self.runs.keys().copied());
    }
    if roots.is_empty() {
      return;
    }
    let mut children: HashMap<RunId, Vec<RunId>> = HashMap::new();
    for r in self.runs.values() {
      if let Some(o) = r.owner_id {
        children.entry(o).or_default().push(r.id);
      }
    }
    let mut queue: VecDeque<RunId> = roots.into_iter().collect();
    let mut seen = HashSet::new();
    while let Some(id) = queue.pop_front() {
      if !seen.insert(id) || !self.runs.contains_key(&id) {
        continue;
      }
      let new = self.derive_project(id);
      let r = self.runs.get(&id).expect("checked");
      if new == r.doc.project {
        continue;
      }
      tx.touched_projects.extend(r.doc.project.clone());
      self.run_mut(tx, id).doc.project = new;
      if let Some(ch) = children.get(&id) {
        queue.extend(ch.iter().copied());
      }
    }
  }

  /// A new run in an archived project unarchives it; then every dirty
  /// run's effective `archived` (own flag, or its project's).
  /// An idle agent with an awaited child (`attrs.awaited`) still busy is
  /// `waiting`: work out `waiting_on` for every run that changed, and for
  /// the owners of runs that changed, and re-settle those whose answer moved.
  /// Busy is running, queued behind a lock, itself waiting on its own job,
  /// or silent (alive, just quiet: the child alerts for that itself). A
  /// child that is lost, idle or needs input needs a person, so its agent
  /// doesn't wait on it.
  fn settle_waiting(&mut self, tx: &mut Tx, now: Timestamp) {
    let mut owners = BTreeSet::new();
    for id in &tx.dirty_runs {
      if let Some(r) = self.runs.get(id) {
        owners.insert(*id);
        owners.extend(r.owner_id);
      }
    }
    for o in owners {
      let Some(owner) = self.runs.get(&o) else { continue };
      let awaited = |c: &RunMem| c.doc.attrs.get(attrs::AWAITED) == Some(&serde_json::Value::Bool(true));
      let want =
        self.runs.values().find(|c| c.owner_id == Some(o) && busy(c.doc.status) && !c.doc.archived && awaited(c)).map(|c| c.run.clone());
      if want != owner.doc.waiting_on {
        self.apply_and_settle(tx, o, RunEvent::WaitingOn(want), now);
      }
    }
  }

  /// A job run again supersedes its older attempts in trouble, which leave
  /// "needs you" (dismissed, with an event naming the newer run). Attempts
  /// are siblings with the same owner, source and title, as the overview
  /// stacks repeats; runs without an owner or a title never match. A newer
  /// attempt that ended `done` supersedes older `error`, `lost` and `silent`
  /// ones; one that is `running` only `lost` and `silent` ones (a restart of
  /// a dead or stuck job: a failure waits for a run that succeeds).
  fn settle_superseded(&mut self, tx: &mut Tx, now: Timestamp) {
    fn title(r: &RunMem) -> Option<&str> {
      r.doc.user_title.as_deref().or(r.doc.title.as_deref()).map(str::trim).filter(|t| !t.is_empty())
    }
    // The newest healthy attempt per (owner, source, title) among the dirty runs.
    let mut newer: BTreeMap<(RunId, &str, &str), &RunMem> = BTreeMap::new();
    for r in tx.dirty_runs.iter().filter_map(|id| self.runs.get(id)) {
      let (Some(owner), Some(t)) = (r.owner_id, title(r)) else { continue };
      if !matches!(r.doc.status, RunStatus::Done | RunStatus::Running) {
        continue;
      }
      let e = newer.entry((owner, r.run.source.as_str(), t)).or_insert(r);
      if r.first_seen_us > e.first_seen_us {
        *e = r;
      }
    }
    if newer.is_empty() {
      return;
    }
    // One pass over the runs for older attempts in trouble.
    let mut old: Vec<(RunId, RunRef, RunStatus)> = Vec::new();
    for c in self.runs.values() {
      let (Some(owner), Some(t)) = (c.owner_id, title(c)) else { continue };
      if c.doc.dismissed || c.doc.archived || !matches!(c.doc.status, RunStatus::Error | RunStatus::Lost | RunStatus::Silent) {
        continue;
      }
      let Some(n) = newer.get(&(owner, c.run.source.as_str(), t)) else { continue };
      if c.first_seen_us < n.first_seen_us && (c.doc.status != RunStatus::Error || n.doc.status == RunStatus::Done) {
        old.push((c.id, n.run.clone(), n.doc.status));
      }
    }
    for (o, by, status) in old {
      if self.apply(tx, o, RunEvent::Dismissed(true), now).changed {
        tx.alert_runs.insert(o);
        let how = if status == RunStatus::Done { "succeeded" } else { "is running" };
        let msg = format!("dismissed from needs you: superseded by {by}, which {how}");
        let attrs = json!({ "dismissed": true, "superseded_by": by.to_string() });
        self.sys_event(tx, o, now, Level::Info, events::DISMISSED, msg, attrs);
      }
    }
  }

  /// `RunDoc.lock` for every run whose leases changed: the lock it waits
  /// for (status `queued`) or holds. Re-settles those whose answer moved.
  fn settle_locks(&mut self, tx: &mut Tx, now: Timestamp) {
    // Settling can end a run, which releases its leases: go again for
    // the leases that changed meanwhile.
    let mut done: BTreeSet<LeaseId> = BTreeSet::new();
    loop {
      let fresh: Vec<LeaseId> = tx.locks.leases.difference(&done).copied().collect();
      if fresh.is_empty() {
        return;
      }
      done.extend(&fresh);
      let holders: BTreeSet<RunRef> = fresh.iter().filter_map(|id| self.locks.lease(*id)).map(|l| l.holder.clone()).collect();
      for h in holders {
        let Some(id) = self.by_ref.get(&h).copied() else { continue };
        let want = self.locks.run_lock(&h);
        self.apply_and_settle(tx, id, RunEvent::Lock(want), now);
      }
    }
  }

  fn settle_archived(&mut self, tx: &mut Tx, now: Timestamp) {
    for id in std::mem::take(&mut tx.new_runs) {
      let Some(p) = self.runs.get(&id).and_then(|r| r.doc.project.clone()) else { continue };
      if self.projects.get(&p).is_some_and(|d| d.archived) {
        self.set_project_archived(tx, &p, false);
        self.archived_event(tx, id, now, false, "new_run");
      }
    }
    let dirty: Vec<RunId> = tx.dirty_runs.iter().copied().collect();
    for id in dirty {
      let Some(r) = self.runs.get(&id) else { continue };
      let eff = r.doc.archived_self || r.doc.project.as_ref().and_then(|p| self.projects.get(p)).is_some_and(|d| d.archived);
      // Archived runs have no open alerts; unarchived ones are re-checked.
      if self.apply(tx, id, RunEvent::Archived(eff), now).changed {
        tx.alert_runs.insert(id);
      }
    }
  }

  /// `RunDoc.needs_you` ([`crate::needs`]) for the runs that may have
  /// changed: dirty ones and those whose alerts changed; on the timer also
  /// those that have it (only aging can clear it without a change); every
  /// run after loading or a settings change. A run whose answer moved
  /// becomes dirty, so it's stored, sent, and its project's counts follow.
  fn settle_needs_you(&mut self, tx: &mut Tx, now: Timestamp) {
    let max_age = self.settings.read().unwrap_or_else(|e| e.into_inner()).needs_you_for.as_std();
    let alerted = self.alerts.wanting_you();
    let ids: BTreeSet<RunId> = if std::mem::take(&mut self.needs_all) {
      self.runs.keys().copied().collect()
    } else {
      let mut ids: BTreeSet<RunId> = tx.dirty_runs.iter().copied().chain(tx.alerts.changed.iter().map(|a| a.run_id)).collect();
      if std::mem::take(&mut tx.needs_aging) {
        ids.extend(self.runs.values().filter(|r| r.doc.needs_you).map(|r| r.id));
      }
      ids
    };
    for id in ids {
      let Some(r) = self.runs.get(&id) else { continue };
      let facts = crate::needs::Facts {
        status: r.doc.status,
        status_since: r.doc.status_since,
        agent: attrs::is_agent(&r.doc.attrs),
        turn_ended: attrs::turn_ended(&r.doc.attrs),
        archived: r.doc.archived,
        dismissed: r.doc.dismissed,
        implicit: r.doc.implicit,
        alerted: alerted.contains(&id),
      };
      let want = crate::needs::needs_you(&facts, now, max_age);
      if r.doc.needs_you != want {
        self.run_mut(tx, id).doc.needs_you = want;
      }
    }
  }

  fn project_info(&self, id: &str) -> claudash_proto::api::ProjectInfo {
    let rows: Vec<projects::RunRow> = self
      .runs
      .values()
      .filter(|r| r.doc.project.as_deref() == Some(id))
      .map(|r| projects::RunRow {
        status: r.doc.status,
        last_seen_us: r.last_seen_us,
        root: projects::attr_str(&r.doc.attrs, attrs::PROJECT_ROOT),
        name: projects::attr_str(&r.doc.attrs, attrs::PROJECT_NAME),
        archived: r.doc.archived,
        needs_you: r.doc.needs_you,
      })
      .collect();
    projects::info(id, self.projects.get(id), &rows)
  }

  /// An `audit` event on `run`, or on the system run `claudash/server`.
  fn audit_event(&mut self, tx: &mut Tx, run: Option<RunId>, msg: String, attrs: serde_json::Map<String, serde_json::Value>) {
    self.server_event(tx, run, crate::api::AUDIT, msg, attrs);
  }

  /// An event the server records itself, on `run` or on the system run
  /// `claudash/server`.
  fn server_event(&mut self, tx: &mut Tx, run: Option<RunId>, name: &str, msg: String, attrs: serde_json::Map<String, serde_json::Value>) {
    let now = self.clock.now();
    let run = run.filter(|r| self.runs.contains_key(r)).unwrap_or_else(|| {
      let server: claudash_proto::RunRef = "claudash/server".parse().expect("valid run ref");
      self.ensure_run(tx, &server, now, now, true)
    });
    self.event(tx, run, now, Level::Info, Event { name: Some(name.to_owned()), msg: Some(msg), attrs });
  }

  /// Leases the server ended (not renewed in time, or the holder run
  /// ended, went lost or was deleted) are audited as `lease_expired`.
  fn audit_expired_leases(&mut self, tx: &mut Tx) {
    let expired: Vec<crate::docs::LeaseDoc> = tx
      .locks
      .leases
      .iter()
      .filter_map(|id| self.locks.lease(*id))
      .filter(|l| l.phase == crate::docs::LeasePhase::Expired)
      .cloned()
      .collect();
    for l in expired {
      let run = self.by_ref.get(&l.holder).copied();
      let timed_out = l.expires.zip(l.ended).is_some_and(|(e, end)| e <= end);
      let reason = if timed_out {
        "not renewed in time".to_owned()
      } else {
        match run.and_then(|r| self.runs.get(&r)) {
          Some(r) => format!("holder run is {}", status_str(r.doc.status)),
          None => "holder run was deleted".to_owned(),
        }
      };
      let was = if l.granted.is_some() { "granted" } else { "queued" };
      let msg = format!("lease_expired: {} on {} ({reason})", l.id, l.resource);
      let attrs = json!({"cmd": "lease_expired", "lease": l.id, "resource": l.resource, "holder": l.holder,
                "mode": l.mode, "was": was, "reason": reason, "via": "server", "ok": true});
      self.audit_event(tx, run, msg, attrs.as_object().cloned().unwrap_or_default());
    }
  }

  fn alert_event(&mut self, tx: &mut Tx, a: &AlertDoc, now: Timestamp) {
    if !self.runs.contains_key(&a.run_id) {
      return;
    }
    let state = crate::docs::alert_state_str(a.state);
    let level = if a.state == claudash_proto::api::AlertState::Firing { Level::Warn } else { Level::Info };
    let msg = format!("alert {:?} {state}: {}", a.rule, a.message);
    self.sys_event(tx, a.run_id, now, level, events::ALERT, msg, json!({"alert": a.id, "rule": a.rule, "state": state, "acked": a.acked}));
  }

  fn notify(&self, n: Notification) {
    for name in channels::unknown_channels(&n, &self.notifier.channels) {
      tracing::warn!(channel = name, rule = %n.alert.rule, "alert names a channel that isn't configured");
    }
    for name in n.channels.iter().filter(|c| c.as_str() != BROWSER) {
      let Some(ch) = self.notifier.channels.get(name).cloned() else { continue };
      if matches!(ch, crate::config::ChannelConfig::Browser) {
        continue;
      }
      let http = self.notifier.http.clone();
      let n = n.clone();
      let name = name.clone();
      let url = channels::run_url(self.notifier.public_url.as_deref(), &n.alert.run);
      let delay = self.notifier.retry_delay.0;
      let tx = self.notifier.tx.clone();
      tokio::spawn(async move {
        if let Err(e) = channels::send(&http, &ch, &n, url.as_deref(), delay).await {
          tracing::warn!(channel = %name, rule = %n.alert.rule, "notification failed: {e}");
          if let Some(tx) = tx.upgrade() {
            let msg = format!("notifying {name} about {:?} failed: {e}", n.alert.rule);
            let _ =
              tx.send(Msg::RecordEvent { run: n.alert.run_id, level: Level::Warn, name: events::ALERT_NOTIFY_FAILED.into(), msg }).await;
          }
        }
      });
    }
  }

  fn handle(&mut self, tx: &mut Tx, m: Msg) {
    match m {
      Msg::Ingest { batch, scope, reply } => {
        let r = self.ingest(tx, batch, scope.as_deref());
        tx.replies.push((reply, r));
      }
      Msg::Command { cmd, reply } => {
        let r = self.command(tx, cmd);
        tx.replies.push((reply, r));
      }
      Msg::Tick { done } => {
        self.tick(tx);
        tx.done.extend(done);
      }
      Msg::SetRules { rules, done } => {
        let out = self.alerts.set_rules(rules.clone(), self.clock.now());
        self.cfg.rules = rules;
        tx.alerts.merge(out);
        tx.done.push(done);
        let all: Vec<RunId> = self.runs.keys().copied().collect();
        tx.alert_runs.extend(all);
      }
      Msg::Audit { target, msg, attrs, done } => {
        let run = match target {
          crate::api::AuditTarget::Run(r) => self.by_ref.get(&r).copied(),
          crate::api::AuditTarget::Alert(a) => self.alerts.run_of(a).filter(|r| self.runs.contains_key(r)),
          crate::api::AuditTarget::Lease(l) => self.locks.lease(l).and_then(|l| self.by_ref.get(&l.holder).copied()),
          crate::api::AuditTarget::Server => None,
        };
        self.audit_event(tx, run, msg, attrs);
        tx.done.push(done);
      }
      Msg::RecordEvent { run, level, name, msg } => {
        let now = self.clock.now();
        self.sys_event(tx, run, now, level, &name, msg, json!({}));
      }
    }
  }
}

fn lock_err(e: LockError) -> claudash_proto::api::ApiError {
  match e {
    LockError::NotFound(_) => err(ErrorCode::NotFound, e.to_string()),
    LockError::Ended { .. } => err(ErrorCode::Conflict, e.to_string()),
  }
}

/// The writer loop: gather up to [`MAX_BATCH`] messages, apply them, commit
/// once, then answer and broadcast.
pub(super) async fn run(mut core: Core, mut rx: mpsc::Receiver<Msg>, bus: Bus, tick: Duration) {
  let mut interval = (!tick.0.is_zero()).then(|| {
    let mut i = tokio::time::interval(tick.0);
    i.set_missed_tick_behavior(tokio::time::MissedTickBehavior::Delay);
    i
  });
  loop {
    let first = match &mut interval {
      Some(i) => tokio::select! {
          m = rx.recv() => m,
          _ = i.tick() => Some(Msg::Tick { done: None }),
      },
      None => rx.recv().await,
    };
    let Some(first) = first else { break };
    let mut tx = Tx::default();
    core.handle(&mut tx, first);
    while tx.replies.len() + tx.done.len() < MAX_BATCH {
      match rx.try_recv() {
        Ok(m) => core.handle(&mut tx, m),
        Err(_) => break,
      }
    }
    core.flush(&mut tx);
    let Tx { ops, changes, replies, done, purged, .. } = tx;
    if ops.is_empty() && changes.is_empty() {
      for (reply, r) in replies {
        let _ = reply.send(r);
      }
      for d in done {
        let _ = d.send(());
      }
      continue;
    }
    let (n_ops, n_msgs) = (ops.len(), replies.len() + done.len());
    let started = std::time::Instant::now();
    let committed = core.store.commit(ops).await;
    if started.elapsed() > std::time::Duration::from_millis(500) {
      tracing::warn!(took_ms = started.elapsed().as_millis() as u64, ops = n_ops, requests = n_msgs, "slow commit");
    }
    match committed {
      Ok(version) => {
        for id in purged {
          let _ = core.purge.send(id);
        }
        let _ = bus.send(Arc::new(Commit { version, changes }));
        for (reply, r) in replies {
          let _ = reply.send(r);
        }
      }
      Err(e) => {
        tracing::error!("commit failed: {e:#}");
        for (reply, _) in replies {
          let _ = reply.send(Err(err(ErrorCode::Internal, format!("storage error: {e}"))));
        }
        // Memory may be ahead of disk now: start again from what is stored.
        match core.store.load().await {
          Ok(l) => core.load(l),
          Err(e) => tracing::error!("reloading state failed: {e:#}"),
        }
      }
    }
    for d in done {
      let _ = d.send(());
    }
  }
}
