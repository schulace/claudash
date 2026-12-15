//! The one API. A [`Request`] is either a [`Query`] (read) or a
//! [`Command`] (write). Each query is implemented once on the server as
//! `run(query) -> Reply` plus `watch(query) -> stream of Update`;
//! transports only move these types:
//!
//! - HTTP: `POST /api/v1/rpc` with a `Request` body → a [`Response`].
//! - WebSocket: see [`crate::ws`]. `call` sends a `Request` and gets a
//!   `Response`; `watch` sends a `Query`, gets its `Response`, then
//!   [`Update`]s until cancelled.
//! - `POST /api/v1/ingest` with NDJSON is only a decoder for
//!   [`Command::Ingest`].

use crate::Attrs;
use crate::ingest::{Batch, Event, Level, ReportedState, Value};
use crate::names::{MetricName, ResourceName, RunRef, Source};
use crate::rules::{IngestRules, View, ViewScope};
use crate::time::{Duration, Timestamp};
use serde::{Deserialize, Serialize};

pub type RunId = u64;
pub type LeaseId = u64;

/// How long a lease lasts without renewal unless [`AcquireReq::ttl`] says
/// otherwise. Long enough that a paused or busy machine doesn't lose a GPU
/// lease mid-benchmark; a crashed holder is still freed sooner when its run
/// goes `lost`.
pub const DEFAULT_LEASE_TTL: Duration = Duration::from_secs(5 * 60);

#[cfg_attr(feature = "ts", derive(ts_rs::TS), ts(export))]
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case", deny_unknown_fields)]
pub enum Request {
  Query(Query),
  Command(Command),
}

// ---------------------------------------------------------------- queries

/// Every query can be watched: its first reply is the same as over HTTP.
#[cfg_attr(feature = "ts", derive(ts_rs::TS), ts(export))]
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(tag = "q", rename_all = "snake_case")]
pub enum Query {
  /// → [`Reply::Runs`]; updates: `run`, `run_removed`.
  Runs(RunFilter),
  /// → [`Reply::Run`]; updates: `run`, `series_added`.
  Run { run: RunRef },
  /// → [`Reply::Series`]; updates: `points` (raw only).
  Series(SeriesQuery),
  /// → [`Reply::Events`]; updates: `event`.
  Events(EventQuery),
  /// → [`Reply::Resources`]; updates: `resource`.
  Resources,
  /// → [`Reply::Lease`]; updates: `lease`. How a waiting client learns it
  /// was granted.
  Lease { lease: LeaseId },
  /// Field catalog for a source: names, types seen, counts, rules.
  /// → [`Reply::Fields`]; updates: `field`.
  Fields { source: Source },
  /// → [`Reply::IngestRules`].
  IngestRules { source: Source },
  /// → [`Reply::Views`]; updates: `view`.
  Views { scope: Option<ViewScope> },
  /// → [`Reply::Server`].
  Server,
  /// Attr indexes created with [`Command::CreateAttrIndex`].
  /// → [`Reply::AttrIndexes`].
  AttrIndexes,
  /// Every project with run counts and the user's priority, in display
  /// order (priority, then most "needs you", then most recent).
  /// → [`Reply::Projects`]; updates: `project`.
  Projects {
    /// Also list archived projects.
    #[serde(default, skip_serializing_if = "std::ops::Not::not")]
    include_archived: bool,
  },
  /// Hosts whose session links (`attrs.session_url`) the UI opens without
  /// asking. → [`Reply::LinkHosts`]; updates: `link_hosts`.
  LinkHosts,
  /// Server-wide settings edited from the UI. → [`Reply::Settings`];
  /// updates: `settings`.
  Settings,
}

/// Whether a run query includes archived runs.
#[cfg_attr(feature = "ts", derive(ts_rs::TS), ts(export))]
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Default, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum ArchivedFilter {
  /// Leave archived runs (and runs in archived projects) out.
  #[default]
  Exclude,
  Include,
  /// Only archived runs.
  Only,
}

impl ArchivedFilter {
  pub fn is_default(&self) -> bool {
    *self == ArchivedFilter::Exclude
  }
}

/// Run filters. Each condition uses an index where one exists (owner,
/// source + first_seen, status, indexed attrs); the rest are checked on the
/// narrowed candidates.
#[cfg_attr(feature = "ts", derive(ts_rs::TS), ts(export))]
#[derive(Debug, Clone, PartialEq, Default, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct RunFilter {
  /// Glob on the source name, e.g. `train-*`.
  #[serde(default, skip_serializing_if = "Option::is_none")]
  pub source: Option<String>,
  /// Direct children of this run.
  #[serde(default, skip_serializing_if = "Option::is_none")]
  pub owner: Option<RunRef>,
  /// All descendants of this run, at any depth.
  #[serde(default, skip_serializing_if = "Option::is_none")]
  pub descendants_of: Option<RunRef>,
  /// Runs in this project ([`crate::project`] id), own or inherited.
  #[serde(default, skip_serializing_if = "Option::is_none")]
  pub project: Option<String>,
  #[serde(default, skip_serializing_if = "Vec::is_empty")]
  pub status: Vec<RunStatus>,
  /// Not in a final state (done / error).
  #[serde(default, skip_serializing_if = "std::ops::Not::not")]
  pub active: bool,
  /// Only runs in "needs you" ([`RunSummary::needs_you`]).
  #[serde(default, skip_serializing_if = "std::ops::Not::not")]
  pub needs_you: bool,
  #[serde(default, skip_serializing_if = "Option::is_none")]
  pub started_after: Option<Timestamp>,
  #[serde(default, skip_serializing_if = "Option::is_none")]
  pub started_before: Option<Timestamp>,
  /// Last message after this time: "recently active", including long runs
  /// that finished recently.
  #[serde(default, skip_serializing_if = "Option::is_none")]
  pub last_seen_after: Option<Timestamp>,
  #[serde(default, skip_serializing_if = "Vec::is_empty")]
  pub attrs: Vec<AttrFilter>,
  /// Default: archived runs are left out.
  #[serde(default, skip_serializing_if = "ArchivedFilter::is_default")]
  pub archived: ArchivedFilter,
  #[serde(default, skip_serializing_if = "Option::is_none")]
  pub limit: Option<u32>,
}

/// A condition on a run attr. `path` is a list of keys into the attrs
/// object (`["opt", "lr"]`), which maps to chained `->` / `->>` in SQL.
#[cfg_attr(feature = "ts", derive(ts_rs::TS), ts(export))]
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct AttrFilter {
  pub path: Vec<String>,
  pub op: AttrOp,
  /// Unused for `exists`.
  #[serde(default, skip_serializing_if = "serde_json::Value::is_null")]
  pub value: serde_json::Value,
}

#[cfg_attr(feature = "ts", derive(ts_rs::TS), ts(export))]
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum AttrOp {
  Eq,
  Ne,
  Lt,
  Le,
  Gt,
  Ge,
  Exists,
}

#[cfg_attr(feature = "ts", derive(ts_rs::TS), ts(export))]
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct SeriesQuery {
  pub run: RunRef,
  pub names: Vec<MetricName>,
  #[serde(default, skip_serializing_if = "Option::is_none")]
  pub from: Option<Timestamp>,
  #[serde(default, skip_serializing_if = "Option::is_none")]
  pub to: Option<Timestamp>,
  /// Target number of points per series. The server returns raw points
  /// if there are fewer, otherwise pre-computed buckets.
  #[serde(default = "default_max_points")]
  pub max_points: u32,
}

fn default_max_points() -> u32 {
  1500
}

#[cfg_attr(feature = "ts", derive(ts_rs::TS), ts(export))]
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct EventQuery {
  /// One run's events. Missing: events across all runs (the logs page),
  /// narrowed by the filters below.
  #[serde(default, skip_serializing_if = "Option::is_none")]
  pub run: Option<RunRef>,
  /// Include events of this run's descendants too (with `run`).
  #[serde(default, skip_serializing_if = "std::ops::Not::not")]
  pub descendants: bool,
  /// Runs in this project (own or inherited).
  #[serde(default, skip_serializing_if = "Option::is_none")]
  pub project: Option<String>,
  /// Glob on the source name.
  #[serde(default, skip_serializing_if = "Option::is_none")]
  pub source: Option<String>,
  #[serde(default, skip_serializing_if = "Option::is_none")]
  pub min_level: Option<Level>,
  #[serde(default, skip_serializing_if = "Option::is_none")]
  pub name: Option<String>,
  /// Case-insensitive substring of the message.
  #[serde(default, skip_serializing_if = "Option::is_none")]
  pub text: Option<String>,
  /// Default: events of archived runs are left out.
  #[serde(default, skip_serializing_if = "ArchivedFilter::is_default")]
  pub archived: ArchivedFilter,
  #[serde(default, skip_serializing_if = "Option::is_none")]
  pub before: Option<Timestamp>,
  #[serde(default = "default_event_limit")]
  pub limit: u32,
}

fn default_event_limit() -> u32 {
  200
}

// ---------------------------------------------------------------- commands

#[cfg_attr(feature = "ts", derive(ts_rs::TS), ts(export))]
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(tag = "cmd", rename_all = "snake_case")]
pub enum Command {
  /// → [`Reply::Ingested`].
  Ingest(Batch),
  /// → [`Reply::Lease`]: granted, or queued with its position. With
  /// `wait`, an HTTP call blocks up to that long for a grant and then
  /// returns the lease as it is (still `queued` if the wait ran out, so
  /// the caller has the id to release/cancel it). Over WebSocket, watch
  /// [`Query::Lease`] instead.
  Acquire(AcquireReq),
  /// Extend a lease's expiry by its ttl. → [`Reply::Lease`].
  Renew {
    lease: LeaseId,
  },
  /// → [`Reply::Ok`]. Also cancels a queued request.
  Release {
    lease: LeaseId,
  },
  /// → [`Reply::Ok`].
  PutIngestRules(IngestRules),
  /// → [`Reply::Ok`].
  PutView(View),
  /// → [`Reply::Ok`].
  DeleteView {
    scope: ViewScope,
  },
  /// Add an index on a run attr path, for fast [`AttrFilter`]s.
  /// → [`Reply::Ok`].
  CreateAttrIndex {
    path: Vec<String>,
  },
  DropAttrIndex {
    path: Vec<String>,
  },
  /// Delete a run and everything under it (series, events, children
  /// are kept but lose their owner link). → [`Reply::Ok`].
  DeleteRun {
    run: RunRef,
  },
  /// Set a project's priority and label. → [`Reply::Ok`].
  PutProject(ProjectSettings),
  /// Archive or unarchive a run: hidden from the overview and default
  /// queries, data kept. A `running`, `idle` or `needs_input` state that
  /// reopens it also unarchives it; a repeated `done` or `error` doesn't.
  /// → [`Reply::Ok`].
  ArchiveRun {
    run: RunRef,
    archived: bool,
  },
  /// Give a run your own title (the UI's rename), or `null` to go back to the
  /// producer's. Yours wins over later `relay describe` or prompt titles.
  /// → [`Reply::Ok`].
  SetRunTitle {
    run: RunRef,
    title: Option<String>,
  },
  /// Allow session links on `host` (and its subdomains) without asking, or
  /// stop allowing a host added this way. Hosts from the config can't be
  /// removed here. → [`Reply::Ok`].
  SetLinkHost {
    host: String,
    allowed: bool,
  },
  /// Move `from`'s live child runs (not finished, lost or archived) under `to`, e.g.
  /// when a forked agent session takes over its parent's jobs. The move
  /// sticks: the jobs' later messages naming `from` don't undo it, and new
  /// runs that name `from` as their owner go under `to` too.
  /// → [`Reply::Adopted`].
  AdoptRuns {
    from: RunRef,
    to: RunRef,
  },
  /// Take a run out of "needs you" until its status
  /// changes, or bring it back with `dismissed: false`. `note`: why (e.g. an
  /// agent saying what it did about it), kept as a `dismissed` event.
  /// → [`Reply::Ok`].
  DismissRun {
    run: RunRef,
    dismissed: bool,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    #[cfg_attr(feature = "ts", ts(optional))]
    note: Option<String>,
  },
  /// Archive or unarchive a project: all its runs are treated as
  /// archived. A new run arriving in it unarchives the project.
  /// → [`Reply::Ok`].
  ArchiveProject {
    id: String,
    archived: bool,
  },
  /// Delete a project's runs (own or inherited project), their series and
  /// events, and its settings. Runs in other projects that were owned by
  /// them lose their owner link. → [`Reply::Deleted`].
  DeleteProject {
    id: String,
  },
  /// Change the server-wide settings (all of them at once).
  /// → [`Reply::Ok`].
  PutSettings(ServerSettings),
}

/// How long a failed or lost run stays in "needs you" unless
/// [`ServerSettings::needs_you_for`] says otherwise.
pub const DEFAULT_NEEDS_YOU_FOR: Duration = Duration::from_secs(3 * 3600);
/// The shortest and longest [`ServerSettings::needs_you_for`]. The longest
/// is the overview's 48 h window of finished runs, so every run in "needs
/// you" is also in the overview's list.
pub const NEEDS_YOU_FOR_MIN: Duration = Duration::from_secs(60);
pub const NEEDS_YOU_FOR_MAX: Duration = Duration::from_secs(48 * 3600);

/// Server-wide settings, edited from the UI's Settings page. Every device
/// and agent sees the same ones.
#[cfg_attr(feature = "ts", derive(ts_rs::TS), ts(export))]
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct ServerSettings {
  /// How long a run that failed (`error`) or went `lost` stays in "needs
  /// you", from when it got that status. Between [`NEEDS_YOU_FOR_MIN`] and
  /// [`NEEDS_YOU_FOR_MAX`].
  #[serde(default = "default_needs_you_for")]
  pub needs_you_for: Duration,
}

fn default_needs_you_for() -> Duration {
  DEFAULT_NEEDS_YOU_FOR
}

impl Default for ServerSettings {
  fn default() -> Self {
    Self { needs_you_for: DEFAULT_NEEDS_YOU_FOR }
  }
}

/// How much the user cares about a project. Orders the dashboard; `hidden`
/// keeps it out of the app-wide "needs you" list.
#[cfg_attr(feature = "ts", derive(ts_rs::TS), ts(export))]
#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Hash, Default, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum ProjectPriority {
  Pinned,
  High,
  #[default]
  Normal,
  Low,
  Hidden,
}

#[cfg_attr(feature = "ts", derive(ts_rs::TS), ts(export))]
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct ProjectSettings {
  /// [`crate::project`] id.
  pub id: String,
  #[serde(default)]
  pub priority: ProjectPriority,
  /// Display name instead of the repo name.
  #[serde(default, skip_serializing_if = "Option::is_none")]
  pub label: Option<String>,
}

#[cfg_attr(feature = "ts", derive(ts_rs::TS), ts(export))]
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct AcquireReq {
  pub resource: ResourceName,
  pub mode: LockMode,
  /// The run that will hold the lease. If it ends or goes `lost`, the
  /// lease is released.
  pub holder: RunRef,
  /// Lease lifetime without renewal. Default [`DEFAULT_LEASE_TTL`] (5m);
  /// the relay renews every ttl/3.
  #[serde(default, skip_serializing_if = "Option::is_none")]
  pub ttl: Option<Duration>,
  /// HTTP only: block up to this long waiting for a grant.
  #[serde(default, skip_serializing_if = "Option::is_none")]
  pub wait: Option<Duration>,
  /// Higher goes first; equal priorities are first come, first served.
  #[serde(default)]
  pub priority: i32,
  /// Shown in the UI: "cargo bench --bench detector".
  #[serde(default, skip_serializing_if = "Option::is_none")]
  pub note: Option<String>,
  /// Which requests contend on this resource. `None` (an older client):
  /// one global namespace per name, as before scopes existed.
  #[serde(default, skip_serializing_if = "Option::is_none")]
  pub scope: Option<LockScope>,
}

/// Which machines' requests contend on a resource name.
#[cfg_attr(feature = "ts", derive(ts_rs::TS), ts(export))]
#[derive(Debug, Clone, PartialEq, Eq, PartialOrd, Ord, Hash, Serialize, Deserialize)]
#[serde(tag = "scope", rename_all = "snake_case")]
pub enum LockScope {
  /// Contends only against requests from this machine (`host`).
  Machine { host: String },
  /// One scope shared by all machines, separate from every machine's own.
  Global,
}

impl Default for LockScope {
  /// The scope everything shared before scopes existed.
  fn default() -> Self {
    Self::Global
  }
}

impl LockScope {
  /// Storage form: `"global"` or `"machine:<host>"`. Used as a DB column
  /// value.
  pub fn to_key(&self) -> String {
    match self {
      Self::Machine { host } => format!("machine:{host}"),
      Self::Global => "global".to_owned(),
    }
  }

  /// Inverse of [`LockScope::to_key`].
  pub fn from_key(key: &str) -> Option<Self> {
    match key.split_once(':') {
      Some(("machine", host)) if !host.is_empty() => Some(Self::Machine { host: host.to_owned() }),
      _ if key == "global" => Some(Self::Global),
      _ => None,
    }
  }

  /// True for the global scope.
  pub fn is_global(&self) -> bool {
    matches!(self, Self::Global)
  }
}

#[cfg_attr(feature = "ts", derive(ts_rs::TS), ts(export))]
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum LockMode {
  /// Counts 1 against the resource's capacity.
  Shared,
  /// Needs the resource to have no other holders.
  Exclusive,
}

// ---------------------------------------------------------------- replies

/// `{"ok": Reply}` or `{"error": ApiError}`. (Short-lived values; boxing
/// `Reply` would only cost allocations.)
#[cfg_attr(feature = "ts", derive(ts_rs::TS), ts(export))]
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
#[allow(clippy::large_enum_variant)]
pub enum Response {
  Ok(Reply),
  Error(ApiError),
}

#[cfg_attr(feature = "ts", derive(ts_rs::TS), ts(export))]
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct ApiError {
  pub code: ErrorCode,
  pub message: String,
}

#[cfg_attr(feature = "ts", derive(ts_rs::TS), ts(export))]
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum ErrorCode {
  BadRequest,
  Unauthorized,
  NotFound,
  Conflict,
  /// The server gave up waiting on something internal. (`Acquire` with a
  /// `wait` that runs out is *not* an error: it returns the queued lease.)
  Timeout,
  Internal,
}

#[cfg_attr(feature = "ts", derive(ts_rs::TS), ts(export))]
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(tag = "reply", rename_all = "snake_case")]
pub enum Reply {
  Ok,
  Runs {
    runs: Vec<RunSummary>,
  },
  Run(Box<RunDetail>),
  Series {
    series: Vec<SeriesData>,
  },
  Events {
    events: Vec<EventView>,
  },
  Resources {
    resources: Vec<ResourceView>,
  },
  Lease(LeaseView),
  Fields {
    fields: Vec<FieldInfo>,
  },
  IngestRules(IngestRules),
  Views {
    views: Vec<View>,
  },
  Server(ServerInfo),
  Ingested {
    accepted: u32,
    duplicates: u32,
    rejected: Vec<Rejected>,
  },
  /// Each index is a path of keys into run attrs.
  AttrIndexes {
    paths: Vec<Vec<String>>,
  },
  Projects {
    projects: Vec<ProjectInfo>,
  },
  LinkHosts {
    hosts: Vec<LinkHost>,
  },
  Settings(ServerSettings),
  /// What a delete removed.
  Deleted {
    runs: u32,
  },
  /// How many runs `AdoptRuns` moved.
  Adopted {
    runs: u32,
  },
}

/// Pushed to a watcher after the first reply.
#[cfg_attr(feature = "ts", derive(ts_rs::TS), ts(export))]
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(tag = "update", rename_all = "snake_case")]
pub enum Update {
  Run(Box<RunSummary>),
  RunRemoved {
    id: RunId,
  },
  SeriesAdded(SeriesInfo),
  Points(SeriesData),
  Event(EventView),
  Resource(ResourceView),
  Lease(LeaseView),
  Field(FieldInfo),
  View(View),
  ViewRemoved {
    scope: ViewScope,
  },
  /// A project's counts or settings changed (or it appeared).
  Project(ProjectInfo),
  /// The link allowlist changed: the whole new list.
  LinkHosts {
    hosts: Vec<LinkHost>,
  },
  /// The server-wide settings changed: all of them.
  Settings(ServerSettings),
  /// The watcher fell too far behind; it should watch again for a fresh
  /// first reply.
  Resync,
}

#[cfg_attr(feature = "ts", derive(ts_rs::TS), ts(export))]
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct Rejected {
  pub index: u32,
  pub message: String,
}

/// A run's state as the server sees it: what producers report, plus what
/// the server works out from timing.
#[cfg_attr(feature = "ts", derive(ts_rs::TS), ts(export))]
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum RunStatus {
  Running,
  Idle,
  NeedsInput,
  Error,
  Done,
  /// Derived: the process is alive (relay heartbeat says so) but nothing
  /// else has arrived for `silent_after`. Probably stuck.
  Silent,
  /// Derived: nothing at all, not even heartbeats, for 3x `expect`.
  Lost,
  /// Derived: an idle agent whose job it is waiting on (an awaited child run)
  /// is still running. Doesn't need you; back to idle when the job ends.
  Waiting,
  /// Derived: waiting in a lock's queue (`RunSummary.lock` says which).
  /// Not stalled and not needing you: it goes on when the lock is free.
  Queued,
}

impl RunStatus {
  pub const ALL: [RunStatus; 9] = [
    RunStatus::Running,
    RunStatus::Idle,
    RunStatus::NeedsInput,
    RunStatus::Error,
    RunStatus::Done,
    RunStatus::Silent,
    RunStatus::Lost,
    RunStatus::Waiting,
    RunStatus::Queued,
  ];

  /// `done` and `error`: the run ended. Every other status is active. An
  /// explicit `running`, `idle` or `needs_input` state reopens it (§9).
  pub fn is_final(self) -> bool {
    match self {
      RunStatus::Done | RunStatus::Error => true,
      RunStatus::Running
      | RunStatus::Idle
      | RunStatus::NeedsInput
      | RunStatus::Silent
      | RunStatus::Lost
      | RunStatus::Waiting
      | RunStatus::Queued => false,
    }
  }
}

/// The lock a run waits for, else the one it holds. Waiting wins: that is
/// what holds the run up.
#[cfg_attr(feature = "ts", derive(ts_rs::TS), ts(export))]
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct RunLock {
  pub resource: ResourceName,
  /// Which machines contend on it (the lease's scope).
  pub scope: LockScope,
  /// It holds the lock; `false`: it's waiting in the queue.
  pub holding: bool,
  /// When it got the lock, or asked for it.
  pub since: Timestamp,
  /// While waiting: its place in the queue (1 = next).
  pub position: Option<u32>,
}

impl From<ReportedState> for RunStatus {
  fn from(s: ReportedState) -> Self {
    match s {
      ReportedState::Running => RunStatus::Running,
      ReportedState::Idle => RunStatus::Idle,
      ReportedState::NeedsInput => RunStatus::NeedsInput,
      ReportedState::Error => RunStatus::Error,
      ReportedState::Done => RunStatus::Done,
    }
  }
}

#[cfg_attr(feature = "ts", derive(ts_rs::TS), ts(export))]
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct RunSummary {
  pub id: RunId,
  pub run: RunRef,
  /// The user's title if they set one, else the producer's.
  pub title: Option<String>,
  /// `title` is the user's own (set in the UI); clearing it brings back the producer's.
  pub title_by_user: bool,
  /// Parent run (the first owner seen).
  pub owner: Option<RunRef>,
  /// Project id: the run's own `attrs.project`, else inherited from the
  /// nearest owner that has one.
  pub project: Option<String>,
  /// Archived itself, or its project is archived.
  pub archived: bool,
  /// When it was archived (for "recently archived"); `None` if it isn't.
  pub archived_at: Option<Timestamp>,
  /// With status `waiting`: the child run it waits on.
  pub waiting_on: Option<RunRef>,
  /// The user dismissed it from "needs you"; cleared when its status changes.
  pub dismissed: bool,
  /// It is in "needs you" (§10). Worked out by the server, and the only
  /// place that rule lives: the UI's strip, nav badge, project chips and
  /// group headers, [`ProjectInfo::needs_you`] and the MCP tools all count
  /// this flag.
  pub needs_you: bool,
  /// The lock it waits for (status `queued`) or holds.
  pub lock: Option<RunLock>,
  pub status: RunStatus,
  pub status_since: Timestamp,
  pub reason: Option<String>,
  pub first_seen: Timestamp,
  pub last_seen: Timestamp,
  /// The run's message counter so far.
  pub n: u64,
  pub attrs: Attrs,
  /// Latest value of each series, so overview cards and progress bars
  /// don't need a series query.
  pub latest: std::collections::BTreeMap<MetricName, Value>,
}

#[cfg_attr(feature = "ts", derive(ts_rs::TS), ts(export))]
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct RunDetail {
  pub summary: RunSummary,
  pub series: Vec<SeriesInfo>,
  pub children: Vec<RunSummary>,
  /// The owner chain up to the root, nearest first.
  pub ancestors: Vec<RunRef>,
}

#[cfg_attr(feature = "ts", derive(ts_rs::TS), ts(export))]
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct SeriesInfo {
  pub run: RunRef,
  pub name: MetricName,
  pub count: u64,
  pub first: Timestamp,
  pub last: Timestamp,
  pub last_value: Value,
}

/// Chart data in columns (uPlot-friendly). Times are integer microseconds
/// since the unix epoch, in fields named `*_us`.
#[cfg_attr(feature = "ts", derive(ts_rs::TS), ts(export))]
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(tag = "shape", rename_all = "snake_case")]
pub enum SeriesData {
  Raw {
    run: RunRef,
    name: MetricName,
    ts_us: Vec<i64>,
    n: Vec<u64>,
    step: Vec<Option<f64>>,
    value: Vec<Value>,
  },
  Buckets {
    run: RunRef,
    name: MetricName,
    width: Duration,
    /// Bucket start times.
    ts_us: Vec<i64>,
    count: Vec<u64>,
    min: Vec<Value>,
    max: Vec<Value>,
    avg: Vec<Value>,
    last: Vec<Value>,
    /// Last `n` in each bucket, so views can line series up by message.
    last_n: Vec<u64>,
  },
}

#[cfg_attr(feature = "ts", derive(ts_rs::TS), ts(export))]
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct EventView {
  pub run: RunRef,
  pub ts: Timestamp,
  pub level: Level,
  #[serde(flatten)]
  pub event: Event,
}

/// What the server knows about one field of a source.
#[cfg_attr(feature = "ts", derive(ts_rs::TS), ts(export))]
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct FieldInfo {
  pub source: Source,
  pub field: crate::names::FieldName,
  /// Kinds seen so far, with counts: `{"num": 812, "str": 3}`.
  pub seen: std::collections::BTreeMap<String, u64>,
  pub first_seen: Timestamp,
  pub last_seen: Timestamp,
  /// A few recent raw values, for the UI's "what is this?" prompt.
  pub samples: Vec<crate::ingest::Scalar>,
  /// The rule in effect, if any.
  pub rule: Option<crate::rules::FieldRule>,
  /// The server's guess, shown as a suggestion only, e.g.
  /// `timestamp unix_s` for a numeric `time` field near the current time.
  pub suggestion: Option<crate::rules::FieldUse>,
}

/// A host session links may point at without asking.
#[cfg_attr(feature = "ts", derive(ts_rs::TS), ts(export))]
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct LinkHost {
  pub host: String,
  /// From the config (or the defaults): not removable from the UI.
  pub builtin: bool,
}

/// The link allowlist when the config doesn't set `[links] allowed_hosts`:
/// the major AI providers' chat and agent apps.
pub const DEFAULT_LINK_HOSTS: [&str; 12] = [
  "claude.ai",
  "chatgpt.com",
  "chat.openai.com",
  "platform.openai.com",
  "gemini.google.com",
  "aistudio.google.com",
  "copilot.microsoft.com",
  "github.com",
  "grok.com",
  "chat.mistral.ai",
  "chat.deepseek.com",
  "meta.ai",
];

/// The desktop-app link schemes when the config doesn't set `[links] app_schemes`.
pub const DEFAULT_APP_SCHEMES: [&str; 2] = ["claude", "openclaw"];

/// A host as an allowlist entry: lowercase, no scheme, port, path or
/// trailing dot; `None` if that leaves nothing like a host name.
pub fn normalize_link_host(s: &str) -> Option<String> {
  let s = s.trim().to_ascii_lowercase();
  let s = s.split_once("://").map_or(s.as_str(), |(_, r)| r);
  let host = s.split(['/', '?', '#']).next()?.rsplit('@').next()?;
  let host = host.split(':').next()?.trim_end_matches('.');
  let ok = !host.is_empty() && host.contains('.') && host.chars().all(|c| c.is_ascii_alphanumeric() || c == '-' || c == '.');
  ok.then(|| host.to_owned())
}

/// The host of an `https://` URL that a link may point at (no user info,
/// which is how `https://claude.ai@evil.com` fools a reader), or `None`.
pub fn https_link_host(url: &str) -> Option<String> {
  let rest = url.trim().strip_prefix("https://")?;
  let authority = rest.split(['/', '?', '#']).next()?;
  if authority.contains('@') || authority.chars().any(char::is_whitespace) {
    return None;
  }
  normalize_link_host(authority)
}

/// May a session link to `url` open without asking: https, on a listed
/// host or one of its subdomains?
pub fn link_allowed<S: AsRef<str>>(url: &str, hosts: &[S]) -> bool {
  https_link_host(url).is_some_and(|h| hosts.iter().any(|a| h == a.as_ref() || h.ends_with(&format!(".{}", a.as_ref()))))
}

#[cfg_attr(feature = "ts", derive(ts_rs::TS), ts(export))]
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct ProjectInfo {
  pub id: String,
  /// `label` if set, else the repo name from runs' `project_name`.
  pub name: String,
  pub priority: ProjectPriority,
  pub label: Option<String>,
  /// Root directories seen for it (one per checkout/machine).
  pub roots: Vec<String>,
  /// Runs in the project (archived ones too).
  pub runs: u32,
  /// Runs not archived and not final ([`RunStatus::is_final`]).
  pub active: u32,
  /// Runs with [`RunSummary::needs_you`]. Counted whatever the project's
  /// priority: only the app-wide list leaves hidden projects out.
  pub needs_you: u32,
  pub last_seen: Option<Timestamp>,
  pub archived: bool,
}

/// Run attr keys with fixed meanings.
pub mod attrs {
  /// Project id ([`crate::project`]). Set by the relay from the run's
  /// working directory.
  pub const PROJECT: &str = "project";
  /// Repo name for display.
  pub const PROJECT_NAME: &str = "project_name";
  /// The checkout's root directory on the machine that sent it.
  pub const PROJECT_ROOT: &str = "project_root";
  /// Where the project lives: `<host>:<normalized root>`
  /// ([`crate::project::location`]). The server maps each location to
  /// one project, so a folder that becomes a git repo, gets a remote, or
  /// has its remote renamed keeps its project (its old id is merged in).
  pub const PROJECT_LOC: &str = "project_loc";
  /// The run's working directory.
  pub const CWD: &str = "cwd";
  /// Process id of a wrapped process (relay).
  pub const PID: &str = "pid";
  /// The run is an AI agent session: `true`, or a string naming the agent
  /// (its model, e.g. `claude-opus-5-5`, `gpt-6-codex`). An idle agent is
  /// waiting for you, not finished ([`is_agent`]). Set by the agent's adapter.
  pub const AGENT: &str = "agent";
  /// How hard the agent is set to think (`low` … `max`), if it reports it.
  pub const EFFORT: &str = "effort";
  /// An agent session finished a turn and is waiting for you (`true`, set
  /// when the turn ends), as opposed to a session that was just opened or
  /// resumed and hasn't been given anything yet (`false`). Only the former
  /// needs you.
  pub const TURN_ENDED: &str = "turn_ended";
  /// Where the session can be opened in a browser (its chat page). The UI
  /// links it only on an allowed host (`[links] allowed_hosts`).
  pub const SESSION_URL: &str = "session_url";
  /// The session's title in the agent's own app, to find it there.
  pub const SESSION_TITLE: &str = "session_title";
  /// Shell command that resumes the session in a terminal, e.g.
  /// `claude --resume <id>`.
  pub const RESUME: &str = "resume";
  /// Opens the session in the agent's desktop app, on the machine running
  /// it only (e.g. `claude://code/continue?session=…`). Its scheme must be
  /// in `[links] app_schemes`.
  pub const APP_URL: &str = "app_url";
  /// With these three, `app_url` only brings the app to the front, on any
  /// computer running `app_platform` (`mac`), and the UI also POSTs to
  /// `app_open_url` (https, on an allowed host) to have the app show this
  /// session. `app_name` is for the button: "Open in OpenClaw".
  pub const APP_NAME: &str = "app_name";
  pub const APP_PLATFORM: &str = "app_platform";
  pub const APP_OPEN_URL: &str = "app_open_url";
  /// Where the session runs, as a short label for a badge: `cloud`,
  /// `remote control`, `desktop`, `cli`, …
  pub const SURFACE: &str = "surface";
  /// How to get a session link when there's none yet, in a sentence (e.g.
  /// "Turn on Remote Control for this session to get a link.").
  pub const LINK_HINT: &str = "link_hint";
  /// The run's owner (an agent) can't go on until this run ends: `true` when
  /// the agent started it as a background task (Claude Code wakes the agent
  /// when it exits) or with `relay run --awaited`; `false` with `--service`.
  pub const AWAITED: &str = "awaited";
  /// The agent hears of this run's end without claudash: `true` when the
  /// agent started it as a background task, which wakes the agent when it
  /// exits. A failure is then not worth a nudge (`relay run --awaited`
  /// detaches, so it doesn't set this).
  pub const WAKES_AGENT: &str = "wakes_agent";
  /// What the run is working towards, in one sentence. Agents report it
  /// with `claudash relay describe --goal …`.
  pub const GOAL: &str = "goal";

  /// Is a run with these attrs an agent session (`agent` is `true` or a
  /// non-empty name)?
  pub fn is_agent(a: &crate::Attrs) -> bool {
    match a.get(AGENT) {
      Some(serde_json::Value::Bool(b)) => *b,
      Some(serde_json::Value::String(s)) => !s.trim().is_empty(),
      _ => false,
    }
  }

  /// An agent session that ended a turn (`turn_ended` is `true`).
  pub fn turn_ended(a: &crate::Attrs) -> bool {
    a.get(TURN_ENDED) == Some(&serde_json::Value::Bool(true))
  }
}

/// Names of events the server and relay record themselves, with the shape
/// of their `attrs`. Producers may use any other names.
pub mod events {
  /// Status change. attrs: `{status, from (null first), reason}`.
  pub const STATUS: &str = "status";
  /// A message reopened a done/error run. attrs: `{from}`.
  pub const REOPENED: &str = "reopened";
  /// A string field changed a run attr. attrs: `{key, from, to}`.
  pub const ATTR_CHANGED: &str = "attr_changed";
  /// A later message named a different owner than the run's parent.
  pub const OWNER_CONFLICT: &str = "owner_conflict";
  /// An owner link would have made a cycle; ignored.
  pub const OWNER_CYCLE: &str = "owner_cycle";
  /// `AdoptRuns` moved the run to a new owner. attrs: `{from, to}`.
  pub const ADOPTED: &str = "adopted";
  /// `DismissRun` took the run out of "needs you" (or brought it back).
  /// attrs: `{dismissed, note?}`; msg: the note, if any.
  pub const DISMISSED: &str = "dismissed";
  /// A record's free text. attrs: `{stream}`.
  pub const LOG: &str = "log";
  /// A wrapped process exited (relay). attrs: `{code, stderr_tail}`.
  pub const EXIT: &str = "exit";
  /// An agent tool call (relay hooks). attrs: `{tool, ...}`.
  pub const TOOL_USE: &str = "tool_use";
  /// The relay dropped queued data (spool full). attrs: counts per run.
  pub const RELAY_DROPPED: &str = "relay_dropped";
  /// The relay couldn't parse some lines. attrs: counts and samples.
  pub const PARSE_ERRORS: &str = "parse_errors";
  /// A run or project was archived or unarchived. attrs: `{archived, by}`
  /// where `by` is `user`, `reopened` or `new_run`.
  pub const ARCHIVED: &str = "archived";
  /// A project was merged into another, because one of its locations now
  /// reports the other's id (on the `claudash/server` run).
  /// attrs: `{from, to, location}`.
  pub const PROJECT_MOVED: &str = "project_moved";
  /// The relay told an agent session about this run (a nudge: the run is
  /// lost, silent or failed). attrs: `{agent, status}`. A note *about* the
  /// run, not from it: see [`is_note`].
  pub const NUDGED_AGENT: &str = "nudged_agent";

  /// Events that others write on a run (the relay's nudges): stored on its
  /// timeline, but not the run's own message, so they don't count as its
  /// activity or as a sign of life. A nudge about a lost run used to make
  /// it look alive again (lost → running), which undid the user's dismiss,
  /// and the run went lost and was nudged again, every few minutes.
  pub fn is_note(name: Option<&str>) -> bool {
    matches!(name, Some(NUDGED_AGENT))
  }
}

#[cfg_attr(feature = "ts", derive(ts_rs::TS), ts(export))]
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct ResourceView {
  pub name: ResourceName,
  /// Which machines contend on it.
  pub scope: LockScope,
  pub capacity: u32,
  pub holders: Vec<LeaseView>,
  /// In grant order.
  pub queue: Vec<LeaseView>,
}

#[cfg_attr(feature = "ts", derive(ts_rs::TS), ts(export))]
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct LeaseView {
  pub id: LeaseId,
  pub resource: ResourceName,
  /// Which machines contend on it.
  pub scope: LockScope,
  pub mode: LockMode,
  pub holder: RunRef,
  pub state: LeaseState,
  pub priority: i32,
  pub note: Option<String>,
  pub requested: Timestamp,
  pub expires: Option<Timestamp>,
}

#[cfg_attr(feature = "ts", derive(ts_rs::TS), ts(export))]
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(tag = "state", rename_all = "snake_case")]
pub enum LeaseState {
  Queued {
    position: u32,
  },
  /// `fence` increases with every grant of this resource, so a holder
  /// whose lease expired can tell it no longer owns it.
  Granted {
    fence: u64,
    granted: Timestamp,
  },
  Released,
  /// Not renewed in time, or the holder run ended or went `lost`.
  Expired,
}

#[cfg_attr(feature = "ts", derive(ts_rs::TS), ts(export))]
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct ServerInfo {
  pub version: String,
  pub protocol: u16,
  pub instance_id: String,
  pub started: Timestamp,
  /// The server machine's host name. A browser that reaches the server on
  /// loopback is on this machine (for desktop-app links).
  pub host: Option<String>,
  /// URL schemes `attrs.app_url` may use (`[links] app_schemes`).
  pub app_schemes: Vec<String>,
}

#[cfg(test)]
mod tests {
  use super::*;

  /// The web's copy of per-status facts (`core/web/src/lib/status.ts`
  /// `FINAL`) is checked against this file by `status.test.ts`. Written
  /// with the generated types (`cargo test -p claudash-proto --features
  /// ts`); a plain test run fails if it's out of date.
  #[test]
  fn status_facts_for_the_web() {
    let facts: serde_json::Map<String, serde_json::Value> = RunStatus::ALL
      .iter()
      .map(|s| {
        let name = serde_json::to_value(s).unwrap().as_str().unwrap().to_owned();
        (name, serde_json::json!({ "final": s.is_final() }))
      })
      .collect();
    let want = serde_json::Value::Object(facts);
    let path = concat!(env!("CARGO_MANIFEST_DIR"), "/../../web/src/gen/status_facts.json");
    if cfg!(feature = "ts") {
      std::fs::write(path, serde_json::to_string_pretty(&want).unwrap() + "\n").unwrap();
    } else {
      let got: serde_json::Value = serde_json::from_str(&std::fs::read_to_string(path).unwrap()).unwrap();
      assert_eq!(got, want, "{path} is out of date: run cargo test -p claudash-proto --features ts");
    }
  }

  #[test]
  fn lock_scope() {
    for scope in [LockScope::Global, LockScope::Machine { host: "enclave".into() }, LockScope::Machine { host: "host:with:colons".into() }]
    {
      let key = scope.to_key();
      assert_eq!(LockScope::from_key(&key).as_ref(), Some(&scope), "{key}");
    }
    assert_eq!(LockScope::from_key("machine:"), None);
    assert_eq!(LockScope::from_key("machine"), None);
    assert_eq!(LockScope::default(), LockScope::Global);
    assert!(LockScope::Global.is_global());
    assert!(!LockScope::Machine { host: "h".into() }.is_global());
    // tagged form, and an older client's request without `scope` parses
    assert_eq!(serde_json::to_string(&LockScope::Machine { host: "h".into() }).unwrap(), r#"{"scope":"machine","host":"h"}"#);
    assert_eq!(serde_json::to_string(&LockScope::Global).unwrap(), r#"{"scope":"global"}"#);
    let legacy = r#"{"resource":"gpu0","mode":"exclusive","holder":"claude-code/s1"}"#;
    let mut req: AcquireReq = serde_json::from_str(legacy).unwrap();
    assert_eq!(req.scope, None);
    req.scope = Some(LockScope::Global);
    let json = serde_json::to_string(&req).unwrap();
    assert_eq!(serde_json::from_str::<AcquireReq>(&json).unwrap(), req);
  }

  #[test]
  fn link_hosts() {
    let hosts = ["claude.ai", "chatgpt.com"];
    assert!(link_allowed("https://claude.ai/code/session_1", &hosts));
    assert!(link_allowed("https://www.chatgpt.com/codex/tasks/x", &hosts));
    assert!(!link_allowed("http://claude.ai/x", &hosts), "https only");
    assert!(!link_allowed("https://claude.ai@evil.com/x", &hosts), "user info");
    assert!(!link_allowed("https://claude.ai.evil.com/", &hosts));
    assert!(!link_allowed("https://evilclaude.ai/", &hosts));
    assert!(!link_allowed("javascript:alert(1)", &hosts));
    assert_eq!(https_link_host("https://Chat.Example.com:8443/a?b").as_deref(), Some("chat.example.com"));
    assert_eq!(normalize_link_host("https://Foo.dev/x").as_deref(), Some("foo.dev"));
    assert_eq!(normalize_link_host("localhost"), None, "a bare name isn't a host to allow");
    assert_eq!(normalize_link_host("a b.com"), None);
  }

  #[test]
  fn request_shapes() {
    let r: Request = serde_json::from_str(
      r#"{"query":{"q":"runs","descendants_of":"claude-code/8c1e","active":true,
                "attrs":[{"path":["opt","lr"],"op":"lt","value":0.001}]}}"#,
    )
    .unwrap();
    let Request::Query(Query::Runs(f)) = r else { panic!() };
    assert_eq!(f.attrs[0].op, AttrOp::Lt);

    let r: Request = serde_json::from_str(
      r#"{"command":{"cmd":"acquire","resource":"gpu0","mode":"exclusive",
                "holder":"bench/detector","ttl":"60s","wait":"30m","note":"cargo bench"}}"#,
    )
    .unwrap();
    let Request::Command(Command::Acquire(a)) = r else { panic!() };
    assert_eq!(a.mode, LockMode::Exclusive);

    let r: Request = serde_json::from_str(r#"{"query":{"q":"resources"}}"#).unwrap();
    assert_eq!(r, Request::Query(Query::Resources));
  }

  #[test]
  fn response_shapes() {
    let s = serde_json::to_string(&Response::Ok(Reply::Ok)).unwrap();
    assert_eq!(s, r#"{"ok":{"reply":"ok"}}"#);
    let lease = LeaseView {
      id: 7,
      resource: ResourceName::new("gpu0").unwrap(),
      scope: LockScope::Global,
      mode: LockMode::Exclusive,
      holder: "bench/detector".parse().unwrap(),
      state: LeaseState::Queued { position: 2 },
      priority: 0,
      note: None,
      requested: "2026-11-23T10:00:00Z".parse().unwrap(),
      expires: None,
    };
    let s = serde_json::to_string(&Update::Lease(lease.clone())).unwrap();
    assert!(s.contains(r#""update":"lease""#) && s.contains(r#""state":{"state":"queued","position":2}"#), "{s}");
    let back: Update = serde_json::from_str(&s).unwrap();
    assert_eq!(back, Update::Lease(lease));
  }
}
