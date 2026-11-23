//! Ingest messages: what producers send, as `Command::Ingest` (see
//! [`crate::api`]) or NDJSON to `POST /api/v1/ingest`.
//!
//! Every message has a `kind`, a `run`, and a `level`. Example:
//! ```json
//! {"kind":"record","run":"train-seg/a","level":"info","owner":"claude-code/8c1e",
//!  "stream":"stdout","fields":{"step":4200,"loss":0.31,"phase":"warmup","time":1795428000}}
//! ```

use crate::names::{FieldName, MetricName, RunRef};
use crate::time::{Duration, Timestamp};
use crate::{Attrs, PROTOCOL_VERSION};
use serde::{Deserialize, Serialize};
use std::collections::BTreeMap;

fn default_version() -> u16 {
    PROTOCOL_VERSION
}

/// A batch of messages from one sender.
#[cfg_attr(feature = "ts", derive(ts_rs::TS), ts(export))]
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
#[cfg_attr(feature = "ts", derive(ts_rs::TS), ts(export))]
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct Origin {
    /// Stable ID of the relay instance, saved in its state dir.
    pub relay: String,
    pub host: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub pid: Option<u32>,
    /// `claudash` version of the sender.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub version: Option<String>,
}

/// One message about one run.
#[cfg_attr(feature = "ts", derive(ts_rs::TS), ts(export))]
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct Message {
    /// Sequence number per [`Origin::relay`], strictly increasing. The server
    /// keeps a high-water mark per relay and drops anything at or below it.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub seq: Option<u64>,
    /// A unique id (random, up to 64 characters) that stays the same when the
    /// message is sent again: the server drops a repeat it has seen in the last
    /// few minutes. For senders without `seq` ordering, like hooks, whose
    /// quick direct send may time out after the server already took it.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub id: Option<String>,
    /// When it happened. Missing: the time the server received it. (For
    /// records, an ingest rule can also take the time from a field.)
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub ts: Option<Timestamp>,
    /// The run this message is about.
    pub run: RunRef,
    /// The run that launched this producer (an agent session, a wrapping
    /// job), as decided by the relay when it started. `None`: started by a
    /// person or by something claudash doesn't know about.
    ///
    /// The first owner seen for a run becomes its parent. A later, different
    /// owner is recorded as an event and does not change the parent.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub owner: Option<RunRef>,
    /// Required. The relay always sets it, by explicit field or by its
    /// level rules (plain stdout → trace, plain stderr → warn, structured
    /// without a level → info).
    pub level: Level,
    #[serde(flatten)]
    pub body: Body,
}

#[cfg_attr(feature = "ts", derive(ts_rs::TS), ts(export))]
#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Hash, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum Level {
    Trace,
    Debug,
    Info,
    Warn,
    Error,
}

/// What a message says. Tagged by `"kind"`.
#[cfg_attr(feature = "ts", derive(ts_rs::TS), ts(export))]
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(tag = "kind", rename_all = "snake_case")]
pub enum Body {
    /// Loosely structured fields, interpreted by the server's ingest rules.
    /// What the relay sends for lines it reads.
    Record(Record),
    /// Exactly typed samples, for producers that want full control.
    Metric(Metric),
    State(StateChange),
    Event(Event),
    Heartbeat(Heartbeat),
    Run(RunMeta),
}

/// A bag of raw fields from one line (or one `claudash relay send`). The server
/// applies the source's ingest rules ([`crate::rules::IngestRules`]) to turn
/// fields into metric points, run attrs, the timestamp, the step, and so on.
/// The record itself is not stored.
#[cfg_attr(feature = "ts", derive(ts_rs::TS), ts(export))]
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct Record {
    /// Where the relay read it.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub stream: Option<StreamKind>,
    /// Free text: a plain text line, or a `msg` field.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub msg: Option<String>,
    #[serde(default, skip_serializing_if = "BTreeMap::is_empty")]
    pub fields: BTreeMap<FieldName, Scalar>,
}

#[cfg_attr(feature = "ts", derive(ts_rs::TS), ts(export))]
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum StreamKind {
    Stdout,
    Stderr,
    Stdin,
    File,
    Udp,
    Http,
    Cli,
    Hook,
}

/// A raw field value. JSON types are kept as sent; the relay turns logfmt
/// values that parse as numbers or `true`/`false` into numbers or bools.
#[cfg_attr(feature = "ts", derive(ts_rs::TS), ts(export))]
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(untagged)]
pub enum Scalar {
    Num(f64),
    Bool(bool),
    NonFinite(NonFinite),
    Str(String),
}

/// Exactly typed samples at one instant. Each key is a series in the run.
///
/// `step` is optional. Every point also gets `n`, the run's message counter
/// (see `docs/design.md` §3.4), which views can use as the x-axis.
#[cfg_attr(feature = "ts", derive(ts_rs::TS), ts(export))]
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct Metric {
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub step: Option<f64>,
    pub values: BTreeMap<MetricName, Value>,
}

/// A metric value. JSON can't carry NaN or infinities, so they are strings.
#[cfg_attr(feature = "ts", derive(ts_rs::TS), ts(export))]
#[derive(Debug, Clone, Copy, PartialEq, Serialize, Deserialize)]
#[serde(untagged)]
pub enum Value {
    Num(f64),
    /// Stored as 0.0 / 1.0.
    Bool(bool),
    NonFinite(NonFinite),
}

#[cfg_attr(feature = "ts", derive(ts_rs::TS), ts(export))]
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize)]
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
            Value::NonFinite(nf) => nf.as_f64(),
        }
    }

    /// Encode an f64 for the wire, turning non-finite values into strings.
    pub fn from_f64(x: f64) -> Self {
        match NonFinite::from_f64(x) {
            Some(nf) => Value::NonFinite(nf),
            None => Value::Num(x),
        }
    }
}

impl NonFinite {
    pub fn as_f64(self) -> f64 {
        match self {
            NonFinite::NaN => f64::NAN,
            NonFinite::Inf => f64::INFINITY,
            NonFinite::NegInf => f64::NEG_INFINITY,
        }
    }
    pub fn from_f64(x: f64) -> Option<Self> {
        if x.is_nan() {
            Some(NonFinite::NaN)
        } else if x == f64::INFINITY {
            Some(NonFinite::Inf)
        } else if x == f64::NEG_INFINITY {
            Some(NonFinite::NegInf)
        } else {
            None
        }
    }
}

/// The states a producer can report. The server adds derived states; see
/// [`crate::api::RunStatus`].
#[cfg_attr(feature = "ts", derive(ts_rs::TS), ts(export))]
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

#[cfg_attr(feature = "ts", derive(ts_rs::TS), ts(export))]
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct StateChange {
    pub state: ReportedState,
    /// Shown in the UI and in alerts, e.g. "Permission: Bash(cargo build)".
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub reason: Option<String>,
}

/// A structured event.
#[cfg_attr(feature = "ts", derive(ts_rs::TS), ts(export))]
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct Event {
    /// Machine-readable event type, e.g. `tool_use`.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub name: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub msg: Option<String>,
    #[serde(default, skip_serializing_if = "Attrs::is_empty")]
    pub attrs: Attrs,
}

/// "Still alive."
#[cfg_attr(feature = "ts", derive(ts_rs::TS), ts(export))]
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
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
    /// Resource usage of the process, sampled by the relay (names in
    /// [`stats`]). Stored as series like metrics, but **not** counted as
    /// activity: a stuck process that still reports its memory goes `silent`.
    #[serde(default, skip_serializing_if = "BTreeMap::is_empty")]
    pub stats: BTreeMap<MetricName, Value>,
}

/// Series names for [`Heartbeat::stats`]. `proc.*` cover the wrapped process
/// and all its descendants (summed); `gpu.*` come from NVML when present;
/// `host.*` are machine-wide, sent by the relay daemon on its own run.
pub mod stats {
    /// Resident memory, bytes.
    pub const PROC_RSS_BYTES: &str = "proc.rss_bytes";
    /// Highest `proc.rss_bytes` seen so far in this run.
    pub const PROC_RSS_PEAK_BYTES: &str = "proc.rss_peak_bytes";
    /// CPU in use, in cores (1.0 = one core busy).
    pub const PROC_CPU_CORES: &str = "proc.cpu_cores";
    /// Disk reads and writes, bytes per second over the last interval.
    pub const PROC_READ_BYTES_PER_S: &str = "proc.read_bytes_per_s";
    pub const PROC_WRITE_BYTES_PER_S: &str = "proc.write_bytes_per_s";
    /// Processes in the tree (the wrapped process plus descendants).
    pub const PROC_COUNT: &str = "proc.count";
    /// GPU memory used by the process tree, where the driver reports it.
    pub const GPU_PROC_MEM_BYTES: &str = "gpu.proc_mem_bytes";
    /// Device-wide, per GPU index `i`: `gpu.<i>.util` (0..1),
    /// `gpu.<i>.mem_used_bytes`, `gpu.<i>.mem_total_bytes`.
    pub const GPU_PREFIX: &str = "gpu";
    pub const HOST_MEM_USED_BYTES: &str = "host.mem_used_bytes";
    pub const HOST_MEM_TOTAL_BYTES: &str = "host.mem_total_bytes";
    pub const HOST_CPU_CORES: &str = "host.cpu_cores";
    pub const HOST_CPU_CORES_TOTAL: &str = "host.cpu_cores_total";
}

/// Create or update run metadata. Runs are also created implicitly by their
/// first message of any kind.
#[cfg_attr(feature = "ts", derive(ts_rs::TS), ts(export))]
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
    /// Mark the run `silent` after this long with no record, metric, event
    /// or state message while its process is alive. Server default: 5 minutes.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub silent_after: Option<Duration>,
}

#[cfg(test)]
mod tests {
    use super::*;

    fn parse(s: &str) -> Result<Message, serde_json::Error> {
        serde_json::from_str(s)
    }

    #[test]
    fn record_keeps_raw_types() {
        let m = parse(
            r#"{"kind":"record","run":"train-seg/a","level":"info","stream":"stdout",
                "fields":{"step":4200,"loss":0.31,"phase":"warmup","ok":true,"val/loss":"NaN","time":1795428000}}"#,
        )
        .unwrap();
        let Body::Record(r) = m.body else { panic!("not a record") };
        let f = |k: &str| r.fields[&FieldName::new(k).unwrap()].clone();
        assert_eq!(f("step"), Scalar::Num(4200.0));
        assert_eq!(f("phase"), Scalar::Str("warmup".into()));
        assert_eq!(f("ok"), Scalar::Bool(true));
        assert_eq!(f("val/loss"), Scalar::NonFinite(NonFinite::NaN));
        assert_eq!(f("time"), Scalar::Num(1795428000.0)); // a number until a rule says otherwise
        assert_eq!(r.stream, Some(StreamKind::Stdout));
    }

    #[test]
    fn metric_message() {
        let m = parse(
            r#"{"kind":"metric","run":"train-seg/a","level":"info","ts":"2026-11-23T10:00:00Z",
                "owner":"claude-code/8c1e","step":4200,
                "values":{"loss.train":0.31,"ok":true,"loss.val":"NaN"}}"#,
        )
        .unwrap();
        assert_eq!(m.owner.unwrap().to_string(), "claude-code/8c1e");
        let Body::Metric(metric) = m.body else { panic!("not a metric") };
        let v = |k: &str| metric.values[&MetricName::new(k).unwrap()];
        assert_eq!(v("loss.train"), Value::Num(0.31));
        assert_eq!(v("ok").as_f64(), 1.0);
        assert!(v("loss.val").as_f64().is_nan());
    }

    #[test]
    fn level_is_required_and_strict() {
        assert!(parse(r#"{"kind":"state","run":"t/a","state":"done"}"#).is_err());
        assert!(parse(r#"{"kind":"state","run":"t/a","level":"warning","state":"done"}"#).is_err());
        let m = parse(r#"{"kind":"state","run":"t/a","level":"warn","state":"needs_input"}"#).unwrap();
        assert_eq!(m.level, Level::Warn);
    }

    #[test]
    fn rejects_numeric_timestamps_durations_and_unknown_fields() {
        assert!(parse(r#"{"kind":"state","run":"t/a","level":"info","state":"done","ts":1795428000}"#).is_err());
        assert!(parse(r#"{"kind":"heartbeat","run":"t/a","level":"trace","expect":30}"#).is_err());
        assert!(parse(r#"{"kind":"heartbeat","run":"t/a","level":"trace","expect":"30s"}"#).is_ok());
        assert!(parse(r#"{"kind":"state","run":"t/a","level":"info","state":"done","staet":"x"}"#).is_err());
        assert!(parse(r#"{"kind":"progress","run":"t/a","level":"info"}"#).is_err());
    }

    #[test]
    fn round_trip_batch() {
        let b: Batch = serde_json::from_str(
            r#"{"origin":{"relay":"r-7f3a","host":"pc","pid":42},
                "messages":[{"seq":1,"kind":"event","run":"t/a","level":"debug","msg":"hi","attrs":{"k":1}}]}"#,
        )
        .unwrap();
        assert_eq!(b.v, PROTOCOL_VERSION);
        let again: Batch = serde_json::from_str(&serde_json::to_string(&b).unwrap()).unwrap();
        assert_eq!(b, again);
    }
}
