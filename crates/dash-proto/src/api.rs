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

use crate::ingest::{Batch, Event, Level, ReportedState, Value};
use crate::names::{MetricName, ResourceName, RunRef, Source};
use crate::rules::{IngestRules, View, ViewScope};
use crate::time::{Duration, Timestamp};
use crate::Attrs;
use serde::{Deserialize, Serialize};

pub type RunId = u64;
pub type AlertId = u64;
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
    /// → [`Reply::Alerts`]; updates: `alert`.
    Alerts { #[serde(default)] open_only: bool },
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
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub status: Vec<RunStatus>,
    /// Not in a final state (done / error).
    #[serde(default, skip_serializing_if = "std::ops::Not::not")]
    pub active: bool,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub started_after: Option<Timestamp>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub started_before: Option<Timestamp>,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub attrs: Vec<AttrFilter>,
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
    pub run: RunRef,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub min_level: Option<Level>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub name: Option<String>,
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
    /// → [`Reply::Ok`].
    AckAlert { alert: AlertId },
    /// → [`Reply::Ok`].
    Mute { target: MuteTarget, #[serde(rename = "for")] for_: Duration },
    /// → [`Reply::Lease`] (granted or queued). With `wait`, an HTTP call
    /// blocks up to that long for a grant; over WebSocket, watch
    /// [`Query::Lease`] instead.
    Acquire(AcquireReq),
    /// Extend a lease's expiry by its ttl. → [`Reply::Lease`].
    Renew { lease: LeaseId },
    /// → [`Reply::Ok`]. Also cancels a queued request.
    Release { lease: LeaseId },
    /// → [`Reply::Ok`].
    PutIngestRules(IngestRules),
    /// → [`Reply::Ok`].
    PutView(View),
    /// → [`Reply::Ok`].
    DeleteView { scope: ViewScope },
    /// Add an index on a run attr path, for fast [`AttrFilter`]s.
    /// → [`Reply::Ok`].
    CreateAttrIndex { path: Vec<String> },
    DropAttrIndex { path: Vec<String> },
    /// Delete a run and everything under it (series, events, children
    /// are kept but lose their owner link). → [`Reply::Ok`].
    DeleteRun { run: RunRef },
}

#[cfg_attr(feature = "ts", derive(ts_rs::TS), ts(export))]
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(tag = "mute", rename_all = "snake_case", deny_unknown_fields)]
pub enum MuteTarget {
    Run { run: RunRef },
    Source { source: Source },
    Rule { rule: String },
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

/// `{"ok": Reply}` or `{"error": ApiError}`.
#[cfg_attr(feature = "ts", derive(ts_rs::TS), ts(export))]
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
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
    /// `Acquire` with `wait` timed out; the request stays queued.
    Timeout,
    Internal,
}

#[cfg_attr(feature = "ts", derive(ts_rs::TS), ts(export))]
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(tag = "reply", rename_all = "snake_case")]
pub enum Reply {
    Ok,
    Runs { runs: Vec<RunSummary> },
    Run(RunDetail),
    Series { series: Vec<SeriesData> },
    Events { events: Vec<EventView> },
    Alerts { alerts: Vec<AlertView> },
    Resources { resources: Vec<ResourceView> },
    Lease(LeaseView),
    Fields { fields: Vec<FieldInfo> },
    IngestRules(IngestRules),
    Views { views: Vec<View> },
    Server(ServerInfo),
    Ingested { accepted: u32, duplicates: u32, rejected: Vec<Rejected> },
}

/// Pushed to a watcher after the first reply.
#[cfg_attr(feature = "ts", derive(ts_rs::TS), ts(export))]
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(tag = "update", rename_all = "snake_case")]
pub enum Update {
    Run(RunSummary),
    RunRemoved { id: RunId },
    SeriesAdded(SeriesInfo),
    Points(SeriesData),
    Event(EventView),
    Alert(AlertView),
    Resource(ResourceView),
    Lease(LeaseView),
    Field(FieldInfo),
    View(View),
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
    pub title: Option<String>,
    /// Parent run (the first owner seen).
    pub owner: Option<RunRef>,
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

#[cfg_attr(feature = "ts", derive(ts_rs::TS), ts(export))]
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum AlertState {
    /// Condition true, still inside the rule's `for` window.
    Pending,
    Firing,
    Resolved,
}

#[cfg_attr(feature = "ts", derive(ts_rs::TS), ts(export))]
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct AlertView {
    pub id: AlertId,
    pub rule: String,
    pub run: RunRef,
    pub state: AlertState,
    pub since: Timestamp,
    pub acked: bool,
    pub message: String,
}

#[cfg_attr(feature = "ts", derive(ts_rs::TS), ts(export))]
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct ResourceView {
    pub name: ResourceName,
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
    Queued { position: u32 },
    /// `fence` increases with every grant of this resource, so a holder
    /// whose lease expired can tell it no longer owns it.
    Granted { fence: u64, granted: Timestamp },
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
}

#[cfg(test)]
mod tests {
    use super::*;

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
