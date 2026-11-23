//! Live API over WebSocket: `GET /api/v1/ws`.
//!
//! Each frame is one JSON text message. The client sends [`ClientMsg`]s
//! (tagged by `"op"`); the server sends [`ServerMsg`]s (tagged by `"type"`).
//! The server sends [`ServerMsg::Hello`] first. Each subscription gets a
//! [`ServerMsg::Snapshot`] of current state, then incremental updates.
//! On reconnect, clients re-subscribe and get a fresh snapshot.

use crate::ingest::{Event, ReportedState, Value};
use crate::names::{MetricName, RunRef};
use crate::time::Timestamp;
use crate::Attrs;
use serde::{Deserialize, Serialize};

/// Client-chosen subscription ID, echoed in every update for it.
pub type SubId = u32;
/// Server-assigned run ID (stable for the life of the data dir).
pub type RunId = u64;
pub type AlertId = u64;

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(tag = "op", rename_all = "snake_case", deny_unknown_fields)]
pub enum ClientMsg {
    Subscribe { sub: SubId, topic: Topic },
    Unsubscribe { sub: SubId },
    AckAlert { alert: AlertId },
    Ping,
}

/// What to subscribe to.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(tag = "topic", rename_all = "snake_case", deny_unknown_fields)]
pub enum Topic {
    /// Run summaries matching a filter (the overview page).
    Runs { filter: RunFilter },
    /// One run: summary updates, events, progress (the run page).
    Run { run: RunRef },
    /// Live points for some series of one run (chart tails).
    Series { run: RunRef, names: Vec<MetricName> },
    /// All alert state changes.
    Alerts,
}

#[derive(Debug, Clone, PartialEq, Default, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct RunFilter {
    /// Glob on the source name, e.g. `train-*`.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub source: Option<String>,
    /// Only direct children of this run.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub owner: Option<RunRef>,
    /// All descendants of this run, at any depth.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub descendants_of: Option<RunRef>,
    /// Only runs not in a final state (done / error).
    #[serde(default)]
    pub active: bool,
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(tag = "type", rename_all = "snake_case")]
pub enum ServerMsg {
    Hello { protocol: u16, version: String, instance_id: String },
    /// Current state for a new subscription.
    Snapshot { sub: SubId, runs: Vec<RunSummary>, alerts: Vec<AlertView> },
    Run { sub: SubId, run: RunSummary },
    Event { sub: SubId, run: RunRef, ts: Timestamp, event: Event },
    Points { sub: SubId, run: RunRef, name: MetricName, points: Vec<Point> },
    Alert { sub: SubId, alert: AlertView },
    Error { sub: Option<SubId>, message: String },
    Pong,
}

/// A run's state as the server sees it: what producers report, plus what
/// the server works out from timing.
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
    /// The process or its relay is gone.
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
    pub attrs: Attrs,
    pub progress: Vec<ProgressView>,
}

/// One stored point. `n` is the run's metric-message counter; `step` is the
/// explicit step if one was sent, else equal to `n`.
#[derive(Debug, Clone, Copy, PartialEq, Serialize, Deserialize)]
pub struct Point {
    pub ts: Timestamp,
    pub n: u64,
    pub step: f64,
    pub value: Value,
}

/// A progress bar with the server's estimate of when it finishes.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct ProgressView {
    pub name: MetricName,
    pub current: f64,
    pub total: Option<f64>,
    pub unit: Option<String>,
    pub within: Option<MetricName>,
    /// 0..=1 including nested bars' partial progress. `None` if no total.
    pub fraction: Option<f64>,
    /// Units per second, smoothed over recent history.
    pub rate: Option<f64>,
    /// Projected finish time. `None` if no total or rate yet.
    pub eta: Option<Timestamp>,
    /// Spread of the estimate: the ETA is likely within `eta ± eta_spread`.
    pub eta_spread: Option<crate::time::Duration>,
    pub updated: Timestamp,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum AlertState {
    /// Condition true, still inside the rule's `for` window.
    Pending,
    Firing,
    Resolved,
}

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

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn client_subscribe() {
        let m: ClientMsg = serde_json::from_str(
            r#"{"op":"subscribe","sub":1,"topic":{"topic":"runs","filter":{"descendants_of":"claude-code/8c1e","active":true}}}"#,
        )
        .unwrap();
        let ClientMsg::Subscribe { sub: 1, topic: Topic::Runs { filter } } = m else { panic!() };
        assert_eq!(filter.descendants_of.unwrap().to_string(), "claude-code/8c1e");
        assert!(filter.active);
    }

    #[test]
    fn server_points_nan_survives_json() {
        let ts: Timestamp = "2026-11-23T10:00:00Z".parse().unwrap();
        let msg = ServerMsg::Points {
            sub: 2,
            run: "t/a".parse().unwrap(),
            name: MetricName::new("loss").unwrap(),
            points: vec![Point { ts, n: 0, step: 0.0, value: Value::from_f64(f64::NAN) }],
        };
        let s = serde_json::to_string(&msg).unwrap();
        assert!(s.contains(r#""value":"NaN""#), "{s}");
        let back: ServerMsg = serde_json::from_str(&s).unwrap();
        let ServerMsg::Points { points, .. } = back else { panic!() };
        assert!(points[0].value.as_f64().is_nan());
    }
}
