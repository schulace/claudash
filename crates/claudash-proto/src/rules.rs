//! How fields are interpreted. Two layers, both edited on the dashboard and
//! stored on the server as JSON documents:
//!
//! - [`IngestRules`]: **server-side, forward-only.** Decide how fields of
//!   incoming [`crate::ingest::Record`]s are stored: as a metric, an attr,
//!   the timestamp, the step, and so on. Changing a rule affects new data
//!   only; stored data stays as it was (a "migrate" feature may come later).
//! - [`View`]: **client-side, retroactive, display only.** Decide how stored
//!   series are shown: a number shown as a time, the x-axis, units, progress
//!   bars. Works on all past data because it never changes what is stored.

use crate::names::{FieldName, MetricName, RunRef, Source};
use serde::{Deserialize, Serialize};
use std::collections::BTreeMap;

// ---------------------------------------------------------------- ingest

/// Ingest rules for one source. Fields without a rule get
/// [`FieldUse::Default`].
#[cfg_attr(feature = "ts", derive(ts_rs::TS), ts(export))]
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct IngestRules {
    pub source: Source,
    #[serde(default)]
    pub fields: BTreeMap<FieldName, FieldRule>,
}

#[cfg_attr(feature = "ts", derive(ts_rs::TS), ts(export))]
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct FieldRule {
    #[serde(rename = "use")]
    pub use_: FieldUse,
    /// Store under this name instead of the cleaned-up field name.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub rename: Option<MetricName>,
}

/// What a field is used for at ingest.
#[cfg_attr(feature = "ts", derive(ts_rs::TS), ts(export))]
#[derive(Debug, Clone, PartialEq, Eq, Default, Serialize, Deserialize)]
#[serde(tag = "as", rename_all = "snake_case", deny_unknown_fields)]
pub enum FieldUse {
    /// Numbers and bools → metric; strings → attr; `ts`/`time`/`timestamp`
    /// strings that parse as RFC 3339 → the message timestamp.
    #[default]
    Default,
    /// Numeric series. Strings that parse as numbers are accepted; other
    /// strings are dropped (counted in the field catalog).
    Metric,
    /// Latest value is merged into run attrs; a change records an
    /// `attr_changed` event.
    Attr,
    /// The message's timestamp.
    Timestamp { unit: TsUnit },
    /// The message's step.
    Step,
    /// The message's level (`warning`, `err`, `critical`, `fatal` accepted).
    Level,
    /// The message's free text.
    Message,
    /// A [`crate::ingest::ReportedState`] name (`running`, `idle`, ...).
    State,
    Ignore,
}

/// How to read a timestamp field. Always explicit.
#[cfg_attr(feature = "ts", derive(ts_rs::TS), ts(export))]
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum TsUnit {
    /// An RFC 3339 string.
    Rfc3339,
    UnixS,
    UnixMs,
    UnixUs,
    UnixNs,
}

// ---------------------------------------------------------------- views

/// Display rules for a source (or a single run, which overrides its source).
#[cfg_attr(feature = "ts", derive(ts_rs::TS), ts(export))]
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct View {
    pub scope: ViewScope,
    /// Which x-axis charts use by default.
    #[serde(default)]
    pub x_axis: XAxis,
    #[serde(default, skip_serializing_if = "BTreeMap::is_empty")]
    pub series: BTreeMap<MetricName, SeriesView>,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub progress: Vec<ProgressDef>,
    /// Series shown in the overview sparkline.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub pinned: Option<MetricName>,
}

#[cfg_attr(feature = "ts", derive(ts_rs::TS), ts(export))]
#[derive(Debug, Clone, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(tag = "scope", rename_all = "snake_case", deny_unknown_fields)]
pub enum ViewScope {
    Source { source: Source },
    Run { run: RunRef },
}

/// Points of one message share `(run, n)`, so any series can be the x-axis
/// for the others.
#[cfg_attr(feature = "ts", derive(ts_rs::TS), ts(export))]
#[derive(Debug, Clone, PartialEq, Eq, Default, Serialize, Deserialize)]
#[serde(tag = "x", rename_all = "snake_case", deny_unknown_fields)]
pub enum XAxis {
    /// The message timestamp.
    #[default]
    Time,
    /// The run's message counter.
    N,
    /// The explicit step, falling back to `n` where it is missing.
    Step,
    /// Another series, e.g. `epoch`, or a numeric `time` field shown as a time.
    Series { name: MetricName },
}

#[cfg_attr(feature = "ts", derive(ts_rs::TS), ts(export))]
#[derive(Debug, Clone, PartialEq, Default, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct SeriesView {
    #[serde(default)]
    pub display: Display,
    /// Label, e.g. `GB`, `img/s`.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub unit: Option<String>,
    /// Multiply before display.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub scale: Option<f64>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub label: Option<String>,
    #[serde(default, skip_serializing_if = "std::ops::Not::not")]
    pub hidden: bool,
    #[serde(default, skip_serializing_if = "std::ops::Not::not")]
    pub log_scale: bool,
}

/// How to render a numeric series' values.
#[cfg_attr(feature = "ts", derive(ts_rs::TS), ts(export))]
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default, Serialize, Deserialize)]
#[serde(tag = "as", rename_all = "snake_case", deny_unknown_fields)]
pub enum Display {
    #[default]
    Number,
    /// The value is a unix time in `unit`; shown as a date/time.
    Timestamp { unit: TsUnit },
    /// The value is a duration in `unit`; shown as `1h 3m`.
    Duration { unit: DurUnit },
    Bytes,
    /// 0..1 shown as 0..100%.
    Percent,
}

#[cfg_attr(feature = "ts", derive(ts_rs::TS), ts(export))]
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum DurUnit {
    Ns,
    Us,
    Ms,
    S,
}

/// A progress bar, computed in the browser from stored series: fraction,
/// rate and ETA (see `docs/design.md` §7).
#[cfg_attr(feature = "ts", derive(ts_rs::TS), ts(export))]
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct ProgressDef {
    /// Display name, e.g. `epoch`.
    pub name: String,
    pub current: MetricName,
    pub total: Total,
    /// Nested inside another bar (by name): `batch` within `epoch`.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub within: Option<String>,
    /// `current` counts from 0 instead of 1.
    #[serde(default, skip_serializing_if = "std::ops::Not::not")]
    pub zero_based: bool,
}

#[cfg_attr(feature = "ts", derive(ts_rs::TS), ts(export))]
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(tag = "from", rename_all = "snake_case", deny_unknown_fields)]
pub enum Total {
    Series { name: MetricName },
    Const { value: f64 },
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn ingest_rules_json() {
        let r: IngestRules = serde_json::from_str(
            r#"{"source":"train-seg","fields":{
                "time":{"use":{"as":"timestamp","unit":"unix_s"}},
                "it":{"use":{"as":"step"}},
                "val/loss":{"use":{"as":"metric"},"rename":"loss.val"},
                "blob":{"use":{"as":"ignore"}}}}"#,
        )
        .unwrap();
        assert_eq!(
            r.fields[&FieldName::new("time").unwrap()].use_,
            FieldUse::Timestamp { unit: TsUnit::UnixS }
        );
    }

    #[test]
    fn view_json() {
        let v: View = serde_json::from_str(
            r#"{"scope":{"scope":"source","source":"train-seg"},
                "x_axis":{"x":"series","name":"epoch"},
                "series":{"time":{"display":{"as":"timestamp","unit":"unix_s"}},
                          "gpu_mem":{"display":{"as":"bytes"}}},
                "progress":[{"name":"epoch","current":"epoch","total":{"from":"series","name":"epoch_total"}},
                            {"name":"batch","current":"batch","total":{"from":"const","value":1000},"within":"epoch","zero_based":true}]}"#,
        )
        .unwrap();
        assert_eq!(v.progress.len(), 2);
        assert_eq!(v.x_axis, XAxis::Series { name: MetricName::new("epoch").unwrap() });
    }
}
