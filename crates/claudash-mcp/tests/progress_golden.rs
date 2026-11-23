//! The Rust progress/ETA port against the browser's implementation.
//! `progress_cases.json` is written by `tools/progress-fixtures.ts`
//! (`bun tools/progress-fixtures.ts`), which runs `web/src/lib/progress.ts`.

use claudash_mcp::progress::{Cols, Estimate, FracPoint, chain_from, chain_values, estimate, progress_history, suggest_progress, top_bars};
use claudash_proto::MetricName;
use claudash_proto::ingest::Value;
use claudash_proto::rules::ProgressDef;
use serde::Deserialize;
use std::collections::{BTreeMap, HashMap};

#[derive(Deserialize)]
struct File {
    pipeline: Vec<PipelineCase>,
    estimate: Vec<EstimateCase>,
    suggest: Vec<SuggestCase>,
}

#[derive(Deserialize)]
struct ColsIn {
    ts_ms: Vec<f64>,
    n: Vec<f64>,
    v: Vec<Value>,
}

#[derive(Deserialize)]
struct PipelineIn {
    defs: Vec<ProgressDef>,
    series: BTreeMap<MetricName, ColsIn>,
    latest: BTreeMap<MetricName, Value>,
    now: f64,
}

#[derive(Deserialize)]
struct ValueOut {
    name: String,
    current: f64,
    total: f64,
    fraction: f64,
}

#[derive(Deserialize)]
struct PointOut {
    t: f64,
    f: f64,
}

#[derive(Deserialize)]
struct EstimateOut {
    rate: f64,
    fraction: f64,
    eta: f64,
    remaining: f64,
    spread: f64,
    t0: f64,
    f0: f64,
    used: usize,
}

#[derive(Deserialize)]
struct PipelineOut {
    tops: Vec<String>,
    chain: Vec<String>,
    values: Option<Vec<ValueOut>>,
    history: Vec<PointOut>,
    estimate: Option<EstimateOut>,
}

#[derive(Deserialize)]
struct PipelineCase {
    name: String,
    input: PipelineIn,
    expected: PipelineOut,
}

#[derive(Deserialize)]
struct EstimateIn {
    points: Vec<PointOut>,
    now: f64,
}

#[derive(Deserialize)]
struct EstimateCase {
    name: String,
    input: EstimateIn,
    expected: Option<EstimateOut>,
}

#[derive(Deserialize)]
struct SuggestCase {
    name: String,
    input: Vec<MetricName>,
    expected: Vec<ProgressDef>,
}

fn load() -> File {
    let path = concat!(env!("CARGO_MANIFEST_DIR"), "/tests/progress_cases.json");
    serde_json::from_str(&std::fs::read_to_string(path).unwrap()).unwrap()
}

/// Relative tolerance with an absolute floor (ms-scale values are large,
/// fractions are small).
fn close(a: f64, b: f64, abs: f64) -> bool {
    (a - b).abs() <= abs.max(1e-9 * a.abs().max(b.abs()))
}

fn check_estimate(case: &str, got: Option<Estimate>, want: &Option<EstimateOut>) {
    match (got, want) {
        (None, None) => {}
        (Some(g), Some(w)) => {
            assert_eq!(g.used, w.used, "{case}: used");
            assert!(close(g.rate, w.rate, 1e-15), "{case}: rate {} vs {}", g.rate, w.rate);
            assert!(close(g.fraction, w.fraction, 1e-12), "{case}: fraction");
            assert!(close(g.f0, w.f0, 1e-9), "{case}: f0 {} vs {}", g.f0, w.f0);
            assert!(close(g.t0, w.t0, 1e-3), "{case}: t0");
            // ms: within 1 ms (or 1e-9 relative)
            assert!(close(g.remaining, w.remaining, 1.0), "{case}: remaining {} vs {}", g.remaining, w.remaining);
            assert!(close(g.eta, w.eta, 1.0), "{case}: eta {} vs {}", g.eta, w.eta);
            assert!(close(g.spread, w.spread, 1.0), "{case}: spread {} vs {}", g.spread, w.spread);
        }
        (g, w) => panic!("{case}: estimate {g:?} vs expected {}", if w.is_some() { "some" } else { "none" }),
    }
}

#[test]
fn pipeline_matches_typescript() {
    let file = load();
    assert!(file.pipeline.len() >= 25);
    for c in &file.pipeline {
        let name = &c.name;
        let tops = top_bars(&c.input.defs);
        assert_eq!(tops.iter().map(|d| d.name.clone()).collect::<Vec<_>>(), c.expected.tops, "{name}: tops");
        let chain = tops.first().map(|t| chain_from(&c.input.defs, t)).unwrap_or_default();
        assert_eq!(chain.iter().map(|d| d.name.clone()).collect::<Vec<_>>(), c.expected.chain, "{name}: chain");

        let values = chain_values(&chain, |n| c.input.latest.get(n).map_or(f64::NAN, |v| v.as_f64()));
        match (&values, &c.expected.values) {
            (None, None) => {}
            (Some(g), Some(w)) => {
                assert_eq!(g.len(), w.len(), "{name}: values");
                for (g, w) in g.iter().zip(w) {
                    assert_eq!(g.def.name, w.name, "{name}");
                    assert!(close(g.current, w.current, 1e-12) && close(g.total, w.total, 1e-12), "{name}: cur/total");
                    assert!(close(g.fraction, w.fraction, 1e-12), "{name}: fraction {} vs {}", g.fraction, w.fraction);
                }
            }
            _ => panic!("{name}: values {values:?}"),
        }

        let series: HashMap<MetricName, Cols> = c
            .input
            .series
            .iter()
            .map(|(k, s)| (k.clone(), Cols { ts_ms: s.ts_ms.clone(), n: s.n.clone(), v: s.v.iter().map(|v| v.as_f64()).collect() }))
            .collect();
        let history = progress_history(&chain, &series);
        assert_eq!(history.len(), c.expected.history.len(), "{name}: history length");
        for (g, w) in history.iter().zip(&c.expected.history) {
            assert!(g.t == w.t && close(g.f, w.f, 1e-12), "{name}: history point {g:?} vs ({}, {})", w.t, w.f);
        }
        check_estimate(name, estimate(&history, c.input.now), &c.expected.estimate);
    }
}

#[test]
fn estimate_matches_typescript() {
    for c in load().estimate {
        let pts: Vec<FracPoint> = c.input.points.iter().map(|p| FracPoint { t: p.t, f: p.f }).collect();
        check_estimate(&c.name, estimate(&pts, c.input.now), &c.expected);
    }
}

#[test]
fn suggestions_match_typescript() {
    for c in load().suggest {
        assert_eq!(suggest_progress(&c.input), c.expected, "{}", c.name);
    }
}
