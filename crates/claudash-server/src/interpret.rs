//! Ingest rules (§5.1): turn a record's raw fields into points, attrs, the
//! timestamp, the step, the level, the message and the state. Pure.

use claudash_proto::ingest::{Level, NonFinite, Record, ReportedState, Scalar, Value};
use claudash_proto::names::MAX_METRIC_NAME_LEN;
use claudash_proto::rules::{FieldRule, FieldUse, IngestRules, TsUnit};
use claudash_proto::{FieldName, MetricName};
use jiff::Timestamp;

/// How one field was seen, for the field catalog.
#[derive(Debug, Clone, PartialEq)]
pub struct Observation {
    pub field: FieldName,
    pub value: Scalar,
    /// The rule said what to do but the value didn't fit (counted as `dropped`).
    pub dropped: bool,
}

#[derive(Debug, Clone, Default, PartialEq)]
pub struct Interpreted {
    pub ts: Option<Timestamp>,
    pub step: Option<f64>,
    pub level: Option<Level>,
    pub msg: Option<String>,
    pub state: Option<ReportedState>,
    pub metrics: Vec<(MetricName, Value)>,
    pub attrs: Vec<(String, serde_json::Value)>,
    pub observations: Vec<Observation>,
}

/// The catalog's name for a scalar's kind.
pub fn scalar_kind(s: &Scalar) -> &'static str {
    match s {
        Scalar::Num(_) => "num",
        Scalar::Bool(_) => "bool",
        Scalar::NonFinite(_) => "nonfinite",
        Scalar::Str(_) => "str",
    }
}

/// `warning`, `err`, `critical`, `fatal` and any case accepted.
pub fn parse_level(s: &str) -> Option<Level> {
    match s.trim().to_ascii_lowercase().as_str() {
        "trace" => Some(Level::Trace),
        "debug" => Some(Level::Debug),
        "info" => Some(Level::Info),
        "warn" | "warning" => Some(Level::Warn),
        "error" | "err" | "critical" | "fatal" => Some(Level::Error),
        _ => None,
    }
}

pub fn parse_state(s: &str) -> Option<ReportedState> {
    match s.trim().to_ascii_lowercase().as_str() {
        "running" => Some(ReportedState::Running),
        "idle" => Some(ReportedState::Idle),
        "needs_input" => Some(ReportedState::NeedsInput),
        "error" => Some(ReportedState::Error),
        "done" => Some(ReportedState::Done),
        _ => None,
    }
}

/// Field name → metric name: `/` → `.`, other invalid characters → `_`,
/// empty segments dropped, cut to the maximum length.
pub fn clean_metric_name(field: &str) -> MetricName {
    let mapped: String = field
        .chars()
        .map(|c| match c {
            '/' => '.',
            c if c.is_ascii_alphanumeric() || c == '_' || c == '-' || c == '.' => c,
            _ => '_',
        })
        .collect();
    let mut out = String::new();
    for seg in mapped.split('.').filter(|s| !s.is_empty()) {
        let extra = if out.is_empty() { seg.len() } else { seg.len() + 1 };
        if out.len() + extra > MAX_METRIC_NAME_LEN {
            if out.is_empty() {
                out.push_str(&seg[..MAX_METRIC_NAME_LEN]);
            }
            break;
        }
        if !out.is_empty() {
            out.push('.');
        }
        out.push_str(seg);
    }
    if out.is_empty() {
        out.push('_');
    }
    MetricName::new(out).expect("cleaned metric names are valid")
}

fn scalar_value(s: &Scalar) -> Option<Value> {
    match s {
        Scalar::Num(x) => Some(Value::from_f64(*x)),
        Scalar::Bool(b) => Some(Value::Bool(*b)),
        Scalar::NonFinite(nf) => Some(Value::NonFinite(*nf)),
        Scalar::Str(_) => None,
    }
}

pub fn parse_numeric_str(s: &str) -> Option<Value> {
    let t = s.trim();
    match t {
        "NaN" | "nan" => return Some(Value::NonFinite(NonFinite::NaN)),
        "Inf" | "inf" | "+Inf" | "Infinity" => return Some(Value::NonFinite(NonFinite::Inf)),
        "-Inf" | "-inf" | "-Infinity" => return Some(Value::NonFinite(NonFinite::NegInf)),
        _ => {}
    }
    t.parse::<f64>().ok().filter(|x| x.is_finite()).map(Value::Num)
}

pub fn scalar_json(s: &Scalar) -> serde_json::Value {
    match s {
        Scalar::Num(x) => serde_json::Number::from_f64(*x).map(serde_json::Value::Number).unwrap_or(serde_json::Value::Null),
        Scalar::Bool(b) => serde_json::Value::Bool(*b),
        Scalar::NonFinite(nf) => serde_json::to_value(nf).unwrap_or(serde_json::Value::Null),
        Scalar::Str(s) => serde_json::Value::String(s.clone()),
    }
}

fn scalar_text(s: &Scalar) -> String {
    match s {
        Scalar::Str(s) => s.clone(),
        other => scalar_json(other).to_string().trim_matches('"').to_owned(),
    }
}

/// Read a timestamp field in the given unit.
pub fn parse_ts(s: &Scalar, unit: TsUnit) -> Option<Timestamp> {
    let per_us = match unit {
        TsUnit::Rfc3339 => {
            return match s {
                Scalar::Str(t) => t.trim().parse::<Timestamp>().ok(),
                _ => None,
            };
        }
        TsUnit::UnixS => 1e6,
        TsUnit::UnixMs => 1e3,
        TsUnit::UnixUs => 1.0,
        TsUnit::UnixNs => 1e-3,
    };
    let num = match s {
        Scalar::Num(x) => Some(*x),
        Scalar::Str(t) => t.trim().parse::<f64>().ok(),
        _ => None,
    };
    let x = num.filter(|x| x.is_finite())?;
    let us = (x * per_us).round();
    if us.abs() > 9.0e15 {
        return None;
    }
    Timestamp::from_microsecond(us as i64).ok()
}

const DEFAULT_TS_NAMES: [&str; 3] = ["ts", "time", "timestamp"];

/// Apply a source's ingest rules to one record.
pub fn interpret(record: &Record, rules: Option<&IngestRules>) -> Interpreted {
    let mut out = Interpreted { msg: record.msg.clone().filter(|m| !m.is_empty()), ..Default::default() };
    for (field, value) in &record.fields {
        let rule: Option<&FieldRule> = rules.and_then(|r| r.fields.get(field));
        let use_ = rule.map(|r| r.use_.clone()).unwrap_or_default();
        let metric_name = || rule.and_then(|r| r.rename.clone()).unwrap_or_else(|| clean_metric_name(field.as_str()));
        let attr_key = || rule.and_then(|r| r.rename.as_ref().map(|m| m.to_string())).unwrap_or_else(|| field.to_string());
        let mut dropped = false;
        match use_ {
            FieldUse::Default => match value {
                Scalar::Str(s) => {
                    let ts = DEFAULT_TS_NAMES
                        .contains(&field.as_str())
                        .then(|| s.trim().parse::<Timestamp>().ok())
                        .flatten();
                    match ts {
                        Some(t) => out.ts = Some(t),
                        None => out.attrs.push((attr_key(), scalar_json(value))),
                    }
                }
                other => out.metrics.push((metric_name(), scalar_value(other).expect("non-string"))),
            },
            FieldUse::Metric => {
                let v = match value {
                    Scalar::Str(s) => parse_numeric_str(s),
                    other => scalar_value(other),
                };
                match v {
                    Some(v) => out.metrics.push((metric_name(), v)),
                    None => dropped = true,
                }
            }
            FieldUse::Attr => out.attrs.push((attr_key(), scalar_json(value))),
            FieldUse::Timestamp { unit } => match parse_ts(value, unit) {
                Some(t) => out.ts = Some(t),
                None => dropped = true,
            },
            FieldUse::Step => {
                let v = match value {
                    Scalar::Num(x) if x.is_finite() => Some(*x),
                    Scalar::Str(s) => s.trim().parse::<f64>().ok().filter(|x| x.is_finite()),
                    _ => None,
                };
                match v {
                    Some(x) => out.step = Some(x),
                    None => dropped = true,
                }
            }
            FieldUse::Level => match parse_level(&scalar_text(value)) {
                Some(l) => out.level = Some(l),
                None => dropped = true,
            },
            FieldUse::Message => out.msg = Some(scalar_text(value)),
            FieldUse::State => match parse_state(&scalar_text(value)) {
                Some(s) => out.state = Some(s),
                None => dropped = true,
            },
            FieldUse::Ignore => {}
        }
        out.observations.push(Observation { field: field.clone(), value: value.clone(), dropped });
    }
    out
}

#[cfg(test)]
mod tests {
    use super::*;
    use claudash_proto::rules::FieldRule;
    use std::collections::BTreeMap;

    fn rec(fields: &[(&str, Scalar)]) -> Record {
        Record {
            stream: None,
            msg: None,
            fields: fields.iter().map(|(k, v)| (FieldName::new(*k).unwrap(), v.clone())).collect(),
        }
    }

    fn m(s: &str) -> MetricName {
        MetricName::new(s).unwrap()
    }

    #[test]
    fn clean_names() {
        assert_eq!(clean_metric_name("val/loss").as_str(), "val.loss");
        assert_eq!(clean_metric_name("gpu mem (GB)").as_str(), "gpu_mem__GB_");
        assert_eq!(clean_metric_name("a//b/").as_str(), "a.b");
        assert_eq!(clean_metric_name("/").as_str(), "_");
        assert_eq!(clean_metric_name("ä").as_str(), "_");
        assert!(clean_metric_name(&"x".repeat(300)).as_str().len() <= MAX_METRIC_NAME_LEN);
    }

    #[test]
    fn default_interpretation() {
        let r = rec(&[
            ("step", Scalar::Num(4.0)),
            ("loss", Scalar::Num(0.5)),
            ("ok", Scalar::Bool(true)),
            ("val/loss", Scalar::NonFinite(NonFinite::NaN)),
            ("phase", Scalar::Str("warmup".into())),
            ("time", Scalar::Str("2026-11-23T10:00:00Z".into())),
            ("ts", Scalar::Str("not a time".into())),
        ]);
        let i = interpret(&r, None);
        assert_eq!(i.ts, Some("2026-11-23T10:00:00Z".parse().unwrap()));
        assert_eq!(i.step, None, "step is only a step with a rule");
        let names: Vec<_> = i.metrics.iter().map(|(n, _)| n.as_str()).collect();
        assert_eq!(names, ["loss", "ok", "step", "val.loss"]);
        assert!(i.metrics.iter().any(|(n, v)| n.as_str() == "val.loss" && v.as_f64().is_nan()));
        assert_eq!(
            i.attrs,
            vec![
                ("phase".to_owned(), serde_json::json!("warmup")),
                ("ts".to_owned(), serde_json::json!("not a time"))
            ]
        );
        assert_eq!(i.observations.len(), 7);
    }

    #[test]
    fn rules_apply() {
        let mut fields = BTreeMap::new();
        let mut put = |k: &str, use_: FieldUse, rename: Option<&str>| {
            fields.insert(FieldName::new(k).unwrap(), FieldRule { use_, rename: rename.map(m) });
        };
        put("time", FieldUse::Timestamp { unit: TsUnit::UnixS }, None);
        put("it", FieldUse::Step, None);
        put("val/loss", FieldUse::Metric, Some("loss.val"));
        put("blob", FieldUse::Ignore, None);
        put("lvl", FieldUse::Level, None);
        put("text", FieldUse::Message, None);
        put("st", FieldUse::State, None);
        put("lr", FieldUse::Attr, None);
        put("bad", FieldUse::Metric, None);
        let rules = IngestRules { source: "train-seg".parse().unwrap(), fields };
        let r = rec(&[
            ("time", Scalar::Num(1_795_428_000.0)),
            ("it", Scalar::Num(7.0)),
            ("val/loss", Scalar::Str("0.25".into())),
            ("blob", Scalar::Str("xxx".into())),
            ("lvl", Scalar::Str("WARNING".into())),
            ("text", Scalar::Str("saved".into())),
            ("st", Scalar::Str("needs_input".into())),
            ("lr", Scalar::Num(0.001)),
            ("bad", Scalar::Str("abc".into())),
        ]);
        let i = interpret(&r, Some(&rules));
        assert_eq!(i.ts.unwrap().as_second(), 1_795_428_000);
        assert_eq!(i.step, Some(7.0));
        assert_eq!(i.metrics, vec![(m("loss.val"), Value::Num(0.25))]);
        assert_eq!(i.level, Some(Level::Warn));
        assert_eq!(i.msg.as_deref(), Some("saved"));
        assert_eq!(i.state, Some(ReportedState::NeedsInput));
        assert_eq!(i.attrs, vec![("lr".to_owned(), serde_json::json!(0.001))]);
        let bad = i.observations.iter().find(|o| o.field.as_str() == "bad").unwrap();
        assert!(bad.dropped);
    }

    #[test]
    fn ts_units() {
        let t = |x: f64, u| parse_ts(&Scalar::Num(x), u).unwrap().as_millisecond();
        assert_eq!(t(1_795_428_000.5, TsUnit::UnixS), 1_795_428_000_500);
        assert_eq!(t(1_795_428_000_500.0, TsUnit::UnixMs), 1_795_428_000_500);
        assert_eq!(t(1_795_428_000_500_000.0, TsUnit::UnixUs), 1_795_428_000_500);
        assert_eq!(t(1.795_428_000_5e18, TsUnit::UnixNs), 1_795_428_000_500);
        assert!(parse_ts(&Scalar::Num(1e30), TsUnit::UnixS).is_none());
        assert!(parse_ts(&Scalar::Str("2026-11-23T10:00:00Z".into()), TsUnit::Rfc3339).is_some());
    }

    #[test]
    fn levels() {
        assert_eq!(parse_level("Fatal"), Some(Level::Error));
        assert_eq!(parse_level("err"), Some(Level::Error));
        assert_eq!(parse_level("nope"), None);
    }
}
