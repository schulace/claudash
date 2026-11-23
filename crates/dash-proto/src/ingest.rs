//! Ingest protocol: what producers send to `POST /api/v1/ingest`.
//!
//! The request body is one of:
//! - a [`Batch`] (what the relay sends),
//! - a single [`Message`],
//! - NDJSON: one [`Message`] per line (`Content-Type: application/x-ndjson`).
//!
//! Example message:
//! ```json
//! {"kind":"metric","run":"train-seg/a","ts":"2026-11-23T10:00:00Z",
//!  "owner":"claude-code/8c1e","step":4200,"values":{"loss.train":0.31,"lr":3e-4}}
//! ```

use crate::names::{MetricName, RunRef};
use crate::time::{Duration, Timestamp};
use crate::{Attrs, PROTOCOL_VERSION};
use serde::{Deserialize, Serialize};
use std::collections::BTreeMap;

fn default_version() -> u16 {
    PROTOCOL_VERSION
}

/// A batch of messages from one sender.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct Batch {
    #[serde(default = "default_version")]
    pub v: u16,
    /// Who sent the batch. Required for duplicate removal ([`Message::seq`]).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub origin: Option<Origin>,
    pub messages: Vec<Message>,
}

/// The relay (or other sender) that produced a batch.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct Origin {
    /// Stable ID of the relay instance, saved in its state dir.
    pub relay: String,
    pub host: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub pid: Option<u32>,
    /// `dash` version of the sender.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub version: Option<String>,
}

/// One message about one run.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct Message {
    /// Sequence number per [`Origin::relay`], strictly increasing. The server
    /// keeps a high-water mark per relay and drops anything at or below it.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub seq: Option<u64>,
    /// When it happened. Missing: the time the server received it.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub ts: Option<Timestamp>,
    /// The run this message is about.
    pub run: RunRef,
    /// The run that launched this producer (an agent session, a wrapping
    /// job), as decided by the relay when it started. `None`: started by a
    /// person or by something dash doesn't know about.
    ///
    /// The first owner seen for a run becomes its parent. A later, different
    /// owner is recorded as an event and does not change the parent.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub owner: Option<RunRef>,
    #[serde(flatten)]
    pub body: Body,
}

/// What a message says. Tagged by `"kind"`.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(tag = "kind", rename_all = "snake_case")]
pub enum Body {
    Metric(Metric),
    State(StateChange),
    Event(Event),
    Heartbeat(Heartbeat),
    Run(RunMeta),
    Progress(Progress),
}

/// Samples at one instant. Each key is a series in the run.
///
/// `step` is the x-value for step-axis charts. When missing, the server uses
/// the run's metric-message counter `n` (0, 1, 2, ... per metric message
/// received for that run), so every message still has a step.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct Metric {
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub step: Option<f64>,
    pub values: BTreeMap<MetricName, Value>,
}

/// A metric value. JSON can't carry NaN or infinities, so they are strings.
#[derive(Debug, Clone, Copy, PartialEq, Serialize, Deserialize)]
#[serde(untagged)]
pub enum Value {
    Num(f64),
    /// Stored as 0.0 / 1.0.
    Bool(bool),
    NonFinite(NonFinite),
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
pub enum NonFinite {
    #[serde(rename = "NaN")]
    NaN,
    #[serde(rename = "Inf")]
    Inf,
    #[serde(rename = "-Inf")]
    NegInf,
}

impl Value {
    pub fn as_f64(self) -> f64 {
        match self {
            Value::Num(x) => x,
            Value::Bool(b) => b as u8 as f64,
            Value::NonFinite(NonFinite::NaN) => f64::NAN,
            Value::NonFinite(NonFinite::Inf) => f64::INFINITY,
            Value::NonFinite(NonFinite::NegInf) => f64::NEG_INFINITY,
        }
    }

    /// Encode an f64 for the wire, turning non-finite values into strings.
    pub fn from_f64(x: f64) -> Self {
        if x.is_nan() {
            Value::NonFinite(NonFinite::NaN)
        } else if x == f64::INFINITY {
            Value::NonFinite(NonFinite::Inf)
        } else if x == f64::NEG_INFINITY {
            Value::NonFinite(NonFinite::NegInf)
        } else {
            Value::Num(x)
        }
    }
}

/// The states a producer can report. The server adds its own derived states;
/// see [`crate::live::RunStatus`].
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum ReportedState {
    /// Working.
    Running,
    /// Finished a turn or a unit of work; waiting for the next one.
    Idle,
    /// Blocked on a person: a permission prompt, a question.
    NeedsInput,
    /// Failed. Final, unless a later message reopens the run.
    Error,
    /// Finished. Final, unless a later message reopens the run.
    Done,
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct StateChange {
    pub state: ReportedState,
    /// Shown in the UI and in alerts, e.g. "Permission: Bash(cargo build)".
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub reason: Option<String>,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Hash, Default, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum Level {
    Trace,
    Debug,
    #[default]
    Info,
    Warn,
    Error,
}

/// A log line or a structured event.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct Event {
    #[serde(default)]
    pub level: Level,
    /// Machine-readable event type, e.g. `tool_use`.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub name: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub msg: Option<String>,
    #[serde(default, skip_serializing_if = "Attrs::is_empty")]
    pub attrs: Attrs,
}

/// "Still alive."
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct Heartbeat {
    /// How often to expect a heartbeat from now on. The run goes `lost`
    /// after 3x this with no messages at all.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub expect: Option<Duration>,
    /// Set by a relay wrapping a process: whether the process is still
    /// running. `true` plus no other messages lets the server mark the run
    /// `silent` (alive but stuck).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub alive: Option<bool>,
}

/// Create or update run metadata. Runs are also created implicitly by their
/// first message of any kind.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct RunMeta {
    /// Human-readable title for the UI.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub title: Option<String>,
    /// JSON Merge Patch (RFC 7386) applied to the run's attrs: keys are
    /// added or replaced, `null` deletes a key.
    #[serde(default, skip_serializing_if = "Attrs::is_empty")]
    pub attrs: Attrs,
    /// See [`Heartbeat::expect`].
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub expect: Option<Duration>,
    /// Mark the run `silent` after this long with no metric, event or state
    /// message while its process is alive. Server default: 5 minutes.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub silent_after: Option<Duration>,
}

/// A progress bar: `epoch 15 of 30`. The server estimates a rate and an
/// ETA from the history of `current` (see [`crate::live::ProgressView`]).
/// Also stored as the series `progress.<name>`, so it can be charted.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct Progress {
    /// Which bar, e.g. `epoch`, `batch`. A run can have several.
    pub name: MetricName,
    pub current: f64,
    /// Missing: indeterminate (a rate is still shown, no ETA).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub total: Option<f64>,
    /// Display unit, e.g. `epoch`, `files`, `it`.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub unit: Option<String>,
    /// The bar this one is nested inside: `batch` within `epoch`. The outer
    /// bar's fraction then counts the inner one's partial progress:
    /// `(epoch - 1 + batch/batches) / epochs` when `current` is 1-based.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub within: Option<MetricName>,
    /// `current` counts from 0 instead of 1 (affects nested-bar fractions).
    #[serde(default, skip_serializing_if = "std::ops::Not::not")]
    pub zero_based: bool,
}

#[cfg(test)]
mod tests {
    use super::*;

    fn parse(s: &str) -> Result<Message, serde_json::Error> {
        serde_json::from_str(s)
    }

    #[test]
    fn metric_message() {
        let m = parse(
            r#"{"kind":"metric","run":"train-seg/a","ts":"2026-11-23T10:00:00Z",
                "owner":"claude-code/8c1e","step":4200,
                "values":{"loss.train":0.31,"ok":true,"loss.val":"NaN"}}"#,
        )
        .unwrap();
        assert_eq!(m.run.to_string(), "train-seg/a");
        assert_eq!(m.owner.unwrap().to_string(), "claude-code/8c1e");
        let Body::Metric(metric) = m.body else { panic!("not a metric") };
        assert_eq!(metric.step, Some(4200.0));
        let v = |k: &str| metric.values[&MetricName::new(k).unwrap()];
        assert_eq!(v("loss.train"), Value::Num(0.31));
        assert_eq!(v("ok").as_f64(), 1.0);
        assert!(v("loss.val").as_f64().is_nan());
    }

    #[test]
    fn state_and_progress() {
        let m = parse(r#"{"kind":"state","run":"claude-code/x","state":"needs_input","reason":"Bash"}"#).unwrap();
        assert_eq!(
            m.body,
            Body::State(StateChange { state: ReportedState::NeedsInput, reason: Some("Bash".into()) })
        );
        let m = parse(r#"{"kind":"progress","run":"t/a","name":"epoch","current":15,"total":30}"#).unwrap();
        let Body::Progress(p) = m.body else { panic!() };
        assert_eq!((p.current, p.total), (15.0, Some(30.0)));
    }

    #[test]
    fn heartbeat_duration_is_a_string() {
        assert!(parse(r#"{"kind":"heartbeat","run":"t/a","expect":"30s"}"#).is_ok());
        assert!(parse(r#"{"kind":"heartbeat","run":"t/a","expect":30}"#).is_err());
    }

    #[test]
    fn rejects_numeric_timestamps_and_unknown_fields() {
        assert!(parse(r#"{"kind":"state","run":"t/a","state":"done","ts":1763892000}"#).is_err());
        assert!(parse(r#"{"kind":"state","run":"t/a","state":"done","staet":"x"}"#).is_err());
        assert!(parse(r#"{"kind":"bogus","run":"t/a"}"#).is_err());
    }

    #[test]
    fn round_trip_batch() {
        let b: Batch = serde_json::from_str(
            r#"{"origin":{"relay":"r-7f3a","host":"pc","pid":42},
                "messages":[{"seq":1,"kind":"event","run":"t/a","msg":"hi","attrs":{"k":1}}]}"#,
        )
        .unwrap();
        assert_eq!(b.v, PROTOCOL_VERSION);
        let again: Batch = serde_json::from_str(&serde_json::to_string(&b).unwrap()).unwrap();
        assert_eq!(b, again);
    }
}
