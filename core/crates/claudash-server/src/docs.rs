//! Documents stored in the `doc` columns (§11.2). Their contents change only
//! in Rust; the database stores, extracts and indexes them.

use claudash_proto::api::{AlertState, LeaseId, LockMode, RunId, RunLock, RunStatus, RunSummary};
use claudash_proto::ingest::{ReportedState, Scalar, Value};
use claudash_proto::{Attrs, Duration, MetricName, ResourceName, RunRef};
use jiff::Timestamp;
use serde::{Deserialize, Serialize};
use std::collections::BTreeMap;

/// `runs.doc`. Everything about a run that isn't a column.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct RunDoc {
  #[serde(default, skip_serializing_if = "Option::is_none")]
  pub title: Option<String>,
  /// The parent run: the first owner seen.
  #[serde(default, skip_serializing_if = "Option::is_none")]
  pub owner: Option<RunRef>,
  pub status: RunStatus,
  pub status_since: Timestamp,
  #[serde(default, skip_serializing_if = "Option::is_none")]
  pub reason: Option<String>,
  pub n: u64,
  #[serde(default)]
  pub attrs: Attrs,
  #[serde(default)]
  pub latest: BTreeMap<MetricName, Value>,
  /// The last state a producer reported (the base for derived states).
  pub reported: ReportedState,
  /// Last record, metric, event or state message (for `silent`).
  pub last_activity: Timestamp,
  #[serde(default, skip_serializing_if = "Option::is_none")]
  pub alive: Option<bool>,
  #[serde(default, skip_serializing_if = "Option::is_none")]
  pub expect: Option<Duration>,
  #[serde(default, skip_serializing_if = "Option::is_none")]
  pub silent_after: Option<Duration>,
  #[serde(default)]
  pub heartbeat_seen: bool,
  /// Known only as another run's owner or a lease holder: never sent a
  /// message itself, so it gets no derived states and no alerts.
  #[serde(default)]
  pub implicit: bool,
  /// Nothing but run metadata and lease requests so far (no records, states
  /// or heartbeats). Such a run is a lock holder only: releasing its last
  /// lease ends it (`done`). False for runs stored before this existed.
  #[serde(default)]
  pub lease_only: bool,
  /// The parent was set by `Command::AdoptRuns`: messages naming another
  /// owner don't change it, or count as conflicts.
  #[serde(default, skip_serializing_if = "std::ops::Not::not")]
  pub owner_by_user: bool,
  /// Its runs were adopted by this run (`Command::AdoptRuns`): a new run
  /// naming this one as its owner goes under the adopter instead.
  #[serde(default, skip_serializing_if = "Option::is_none")]
  pub adopted_by: Option<RunRef>,
  /// Owners seen after the parent was set (each recorded once as an event).
  #[serde(default, skip_serializing_if = "Vec::is_empty")]
  pub other_owners: Vec<RunRef>,
  /// Own `attrs.project`, else the nearest owner's (worked out by the engine).
  #[serde(default, skip_serializing_if = "Option::is_none")]
  pub project: Option<String>,
  /// Archived by the user (`Command::ArchiveRun`).
  #[serde(default)]
  pub archived_self: bool,
  /// Archived itself, or its project is (worked out by the engine).
  #[serde(default)]
  pub archived: bool,
  /// When it became archived (itself or by its project); `None` while not.
  #[serde(default, skip_serializing_if = "Option::is_none")]
  pub archived_at: Option<Timestamp>,
  /// A title the user gave the run in the UI. It wins over `title` (from
  /// the producer: `relay describe`, a first prompt, `relay run`).
  #[serde(default, skip_serializing_if = "Option::is_none")]
  pub user_title: Option<String>,
  /// An awaited child run that is still running (worked out by the engine):
  /// an idle agent with one is `waiting`, not idle.
  #[serde(default, skip_serializing_if = "Option::is_none")]
  pub waiting_on: Option<RunRef>,
  /// Dismissed from "needs you" by the user (`Command::DismissRun`): no
  /// alerts and not counted until the status changes, which clears it.
  #[serde(default)]
  pub dismissed: bool,
  /// In "needs you" ([`crate::needs`], worked out by the engine). Also a
  /// column, so queries can ask for these runs.
  #[serde(default)]
  pub needs_you: bool,
  /// The lock it waits for or holds (worked out by the engine from its leases).
  #[serde(default, skip_serializing_if = "Option::is_none")]
  pub lock: Option<RunLock>,
}

impl RunDoc {
  pub fn summary(&self, id: RunId, run: RunRef, first_seen: Timestamp, last_seen: Timestamp) -> RunSummary {
    RunSummary {
      id,
      run,
      title: self.user_title.clone().or_else(|| self.title.clone()),
      title_by_user: self.user_title.is_some(),
      owner: self.owner.clone(),
      status: self.status,
      status_since: self.status_since,
      reason: self.reason.clone(),
      first_seen,
      last_seen,
      n: self.n,
      attrs: self.attrs.clone(),
      latest: self.latest.clone(),
      project: self.project.clone(),
      archived: self.archived,
      archived_at: self.archived_at,
      waiting_on: self.waiting_on.clone(),
      dismissed: self.dismissed,
      needs_you: self.needs_you,
      lock: self.lock.clone(),
    }
  }
}

/// `series.doc`.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct SeriesDoc {
  pub count: u64,
  pub first: Timestamp,
  pub last: Timestamp,
  pub last_value: Value,
}

/// `fields.doc`: one field of one source in the catalog (§5.2).
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct FieldDoc {
  pub seen: BTreeMap<String, u64>,
  pub first_seen: Timestamp,
  pub last_seen: Timestamp,
  pub samples: Vec<Scalar>,
}

/// `projects.doc`: the user's settings for a project, plus whether it's
/// archived (kept apart so `PutProject` doesn't reset it).
#[derive(Debug, Clone, PartialEq, Eq, Default, Serialize, Deserialize)]
pub struct ProjectDoc {
  pub id: String,
  #[serde(default)]
  pub priority: claudash_proto::api::ProjectPriority,
  #[serde(default, skip_serializing_if = "Option::is_none")]
  pub label: Option<String>,
  #[serde(default)]
  pub archived: bool,
}

/// `resources.doc`.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct ResourceDoc {
  pub capacity: u32,
  /// The fence the next grant gets.
  pub next_fence: u64,
  #[serde(default)]
  pub configured: bool,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum LeasePhase {
  Queued,
  Granted,
  Released,
  Expired,
}

impl LeasePhase {
  pub fn as_str(self) -> &'static str {
    match self {
      LeasePhase::Queued => "queued",
      LeasePhase::Granted => "granted",
      LeasePhase::Released => "released",
      LeasePhase::Expired => "expired",
    }
  }
  pub fn is_open(self) -> bool {
    matches!(self, LeasePhase::Queued | LeasePhase::Granted)
  }
}

/// `leases.doc`: a lease as the lock manager keeps it.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct LeaseDoc {
  pub id: LeaseId,
  pub resource: ResourceName,
  pub mode: LockMode,
  pub holder: RunRef,
  pub priority: i32,
  #[serde(default, skip_serializing_if = "Option::is_none")]
  pub note: Option<String>,
  pub requested: Timestamp,
  pub ttl: Duration,
  pub phase: LeasePhase,
  /// Queue position (1 = next) while queued.
  #[serde(default)]
  pub position: u32,
  #[serde(default)]
  pub fence: u64,
  #[serde(default, skip_serializing_if = "Option::is_none")]
  pub granted: Option<Timestamp>,
  #[serde(default, skip_serializing_if = "Option::is_none")]
  pub expires: Option<Timestamp>,
  /// When it was released or expired.
  #[serde(default, skip_serializing_if = "Option::is_none")]
  pub ended: Option<Timestamp>,
}

/// `alerts.doc`.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct AlertDoc {
  pub id: u64,
  pub rule: String,
  pub run: RunRef,
  pub run_id: RunId,
  pub state: AlertState,
  pub since: Timestamp,
  /// When the condition first held (start of the `for` window).
  pub started: Timestamp,
  pub acked: bool,
  pub message: String,
  #[serde(default, skip_serializing_if = "Option::is_none")]
  pub last_notified: Option<Timestamp>,
  /// The rule's channels when the alert opened.
  #[serde(default)]
  pub notify: Vec<String>,
  /// One of them is a browser channel.
  #[serde(default)]
  pub browser: bool,
  /// Fired while its project was hidden: no notification, and no repeats
  /// later either (un-hiding doesn't send old alerts).
  #[serde(default)]
  pub silenced: bool,
}

impl AlertDoc {
  pub fn view(&self) -> claudash_proto::api::AlertView {
    claudash_proto::api::AlertView {
      id: self.id,
      rule: self.rule.clone(),
      run: self.run.clone(),
      state: self.state,
      since: self.since,
      acked: self.acked,
      message: self.message.clone(),
      notify: self.notify.clone(),
      browser: self.browser,
    }
  }
}

/// A mute (`Command::Mute`), kept in `meta` under `mutes`.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct MuteDoc {
  pub target: claudash_proto::api::MuteTarget,
  pub until: Timestamp,
}

pub fn status_str(s: RunStatus) -> &'static str {
  match s {
    RunStatus::Running => "running",
    RunStatus::Idle => "idle",
    RunStatus::NeedsInput => "needs_input",
    RunStatus::Error => "error",
    RunStatus::Done => "done",
    RunStatus::Silent => "silent",
    RunStatus::Lost => "lost",
    RunStatus::Waiting => "waiting",
    RunStatus::Queued => "queued",
  }
}

pub fn is_final(s: RunStatus) -> bool {
  s.is_final()
}

pub fn alert_state_str(s: AlertState) -> &'static str {
  match s {
    AlertState::Pending => "pending",
    AlertState::Firing => "firing",
    AlertState::Resolved => "resolved",
  }
}
