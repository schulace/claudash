//! Field catalog and suggestions (§5.2). Suggestions are only shown, never
//! applied.

use crate::docs::FieldDoc;
use crate::interpret::{Observation, parse_level, parse_numeric_str, parse_state, scalar_kind};
use claudash_proto::api::FieldInfo;
use claudash_proto::ingest::Scalar;
use claudash_proto::rules::{FieldRule, FieldUse, TsUnit};
use claudash_proto::{FieldName, Source};
use jiff::Timestamp;

/// How many recent values each field keeps.
pub const MAX_SAMPLES: usize = 5;

pub fn new_doc(now: Timestamp) -> FieldDoc {
    FieldDoc { seen: Default::default(), first_seen: now, last_seen: now, samples: Vec::new() }
}

/// Count one observation of a field.
pub fn observe(doc: &mut FieldDoc, obs: &Observation, now: Timestamp) {
    *doc.seen.entry(scalar_kind(&obs.value).to_owned()).or_default() += 1;
    if obs.dropped {
        *doc.seen.entry("dropped".to_owned()).or_default() += 1;
    }
    doc.last_seen = now;
    if !doc.samples.contains(&obs.value) {
        doc.samples.push(obs.value.clone());
        if doc.samples.len() > MAX_SAMPLES {
            doc.samples.remove(0);
        }
    }
}

const TIME_NAMES: [&str; 10] = ["time", "ts", "timestamp", "t", "unix", "epoch", "wall", "wall_time", "created", "updated"];
const TIME_SUFFIXES: [&str; 6] = ["_time", "_ts", "_at", ".time", ".ts", ".timestamp"];
const STEP_NAMES: [&str; 6] = ["step", "global_step", "iter", "iteration", "it", "steps"];

fn time_hint(name: &str) -> bool {
    TIME_NAMES.contains(&name) || TIME_SUFFIXES.iter().any(|s| name.ends_with(s))
}

/// Which unix unit puts `x` within `window_s` of `now`.
fn unix_unit_near(x: f64, now: Timestamp, window_s: f64) -> Option<TsUnit> {
    let now_s = now.as_microsecond() as f64 / 1e6;
    [(TsUnit::UnixS, 1.0), (TsUnit::UnixMs, 1e3), (TsUnit::UnixUs, 1e6), (TsUnit::UnixNs, 1e9)]
        .into_iter()
        .find(|(_, per_s)| (x / per_s - now_s).abs() <= window_s)
        .map(|(u, _)| u)
}

/// The server's guess for a field, from its name and recent values.
pub fn suggest(field: &FieldName, doc: &FieldDoc, now: Timestamp) -> Option<FieldUse> {
    let name = field.as_str().to_ascii_lowercase();
    let nums: Vec<f64> = doc
        .samples
        .iter()
        .filter_map(|s| match s {
            Scalar::Num(x) => Some(*x),
            _ => None,
        })
        .collect();
    let strs: Vec<&str> = doc
        .samples
        .iter()
        .filter_map(|s| match s {
            Scalar::Str(x) => Some(x.as_str()),
            _ => None,
        })
        .collect();
    if !nums.is_empty() && nums.len() == doc.samples.len() {
        const YEAR: f64 = 365.0 * 86400.0;
        let window = if time_hint(&name) { 5.0 * YEAR } else { 7.0 * 86400.0 };
        let units: Vec<Option<TsUnit>> = nums.iter().map(|x| unix_unit_near(*x, now, window)).collect();
        if let Some(Some(u)) = units.first()
            && units.iter().all(|x| x == &Some(*u))
        {
            return Some(FieldUse::Timestamp { unit: *u });
        }
        if STEP_NAMES.contains(&name.as_str()) {
            return Some(FieldUse::Step);
        }
        return None;
    }
    if !strs.is_empty() && strs.len() == doc.samples.len() {
        if ["level", "lvl", "severity", "loglevel"].contains(&name.as_str()) && strs.iter().all(|s| parse_level(s).is_some()) {
            return Some(FieldUse::Level);
        }
        if ["msg", "message", "text", "log"].contains(&name.as_str()) {
            return Some(FieldUse::Message);
        }
        if ["state", "status"].contains(&name.as_str()) && strs.iter().all(|s| parse_state(s).is_some()) {
            return Some(FieldUse::State);
        }
        if strs.iter().all(|s| parse_numeric_str(s).is_some()) {
            return Some(FieldUse::Metric);
        }
        if !["ts", "time", "timestamp"].contains(&name.as_str()) && strs.iter().all(|s| s.trim().parse::<Timestamp>().is_ok()) {
            return Some(FieldUse::Timestamp { unit: TsUnit::Rfc3339 });
        }
    }
    None
}

pub fn info(source: &Source, field: &FieldName, doc: &FieldDoc, rule: Option<&FieldRule>, now: Timestamp) -> FieldInfo {
    FieldInfo {
        source: source.clone(),
        field: field.clone(),
        seen: doc.seen.clone(),
        first_seen: doc.first_seen,
        last_seen: doc.last_seen,
        samples: doc.samples.clone(),
        rule: rule.cloned(),
        suggestion: if rule.is_some() { None } else { suggest(field, doc, now) },
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn doc_with(samples: Vec<Scalar>) -> FieldDoc {
        let now: Timestamp = "2026-11-23T10:00:00Z".parse().unwrap();
        let mut d = new_doc(now);
        for s in samples {
            observe(&mut d, &Observation { field: FieldName::new("x").unwrap(), value: s, dropped: false }, now);
        }
        d
    }

    fn f(s: &str) -> FieldName {
        FieldName::new(s).unwrap()
    }

    #[test]
    fn suggests_unix_seconds_for_time() {
        let now: Timestamp = "2026-11-23T10:00:00Z".parse().unwrap();
        let d = doc_with(vec![Scalar::Num(1_795_428_000.0), Scalar::Num(1_795_428_010.0)]);
        assert_eq!(suggest(&f("time"), &d, now), Some(FieldUse::Timestamp { unit: TsUnit::UnixS }));
        let d = doc_with(vec![Scalar::Num(1_795_428_000_123.0)]);
        assert_eq!(suggest(&f("wall_ms_at"), &d, now), Some(FieldUse::Timestamp { unit: TsUnit::UnixMs }));
        // A small number named `time` is a duration, not a timestamp.
        let d = doc_with(vec![Scalar::Num(12.5)]);
        assert_eq!(suggest(&f("time"), &d, now), None);
        // Close to now without a name hint still counts.
        let d = doc_with(vec![Scalar::Num(1_795_427_000.0)]);
        assert_eq!(suggest(&f("started"), &d, now), Some(FieldUse::Timestamp { unit: TsUnit::UnixS }));
    }

    #[test]
    fn other_suggestions() {
        let now: Timestamp = "2026-11-23T10:00:00Z".parse().unwrap();
        assert_eq!(suggest(&f("step"), &doc_with(vec![Scalar::Num(3.0)]), now), Some(FieldUse::Step));
        assert_eq!(suggest(&f("lr"), &doc_with(vec![Scalar::Str("0.001".into())]), now), Some(FieldUse::Metric));
        assert_eq!(suggest(&f("level"), &doc_with(vec![Scalar::Str("WARN".into())]), now), Some(FieldUse::Level));
        assert_eq!(suggest(&f("phase"), &doc_with(vec![Scalar::Str("warmup".into())]), now), None);
    }

    #[test]
    fn counts_and_samples() {
        let d = doc_with((0..10).map(|i| Scalar::Num(i as f64)).chain([Scalar::Str("x".into())]).collect());
        assert_eq!(d.seen["num"], 10);
        assert_eq!(d.seen["str"], 1);
        assert_eq!(d.samples.len(), MAX_SAMPLES);
        assert_eq!(d.samples.last(), Some(&Scalar::Str("x".into())));
    }
}
