//! Progress bars (design §7): a faithful port of `web/src/lib/progress.ts`
//! plus the progress part of `resolveView` in `web/src/lib/views.ts`, so the
//! dashboard and agents show the same fraction and ETA. Checked against the
//! TS implementation by `tests/progress_cases.json`
//! (written by `tools/progress-fixtures.ts`).
//!
//! Times are milliseconds since the epoch as `f64`, like the browser.

use claudash_proto::api::SeriesData;
use claudash_proto::ingest::Value;
use claudash_proto::rules::{ProgressDef, Total, View, ViewScope};
use claudash_proto::{MetricName, RunRef};
use serde::Serialize;
use std::collections::{BTreeMap, HashMap, HashSet};

/// Fit window: the last 10 minutes or the last 20 points, whichever covers more.
pub const FIT_WINDOW_MS: f64 = 10.0 * 60_000.0;
pub const FIT_MIN_WINDOW_POINTS: usize = 20;
pub const FIT_MIN_POINTS: usize = 3;

// ------------------------------------------------------------ structure

/// Top-level bars: no `within`, or `within` names a bar that doesn't exist.
pub fn top_bars(defs: &[ProgressDef]) -> Vec<&ProgressDef> {
    let names: HashSet<&str> = defs.iter().map(|d| d.name.as_str()).collect();
    defs.iter().filter(|d| d.within.as_deref().is_none_or(|w| !names.contains(w))).collect()
}

/// `top` and its nested bars, outermost first (the first inner bar at each level).
pub fn chain_from(defs: &[ProgressDef], top: &ProgressDef) -> Vec<ProgressDef> {
    let mut chain = vec![top.clone()];
    let mut seen: HashSet<String> = HashSet::from([top.name.clone()]);
    loop {
        let last = chain.last().map(|d| d.name.clone()).unwrap_or_default();
        let Some(inner) = defs.iter().find(|d| d.within.as_deref() == Some(last.as_str()) && !seen.contains(&d.name)) else {
            return chain;
        };
        seen.insert(inner.name.clone());
        chain.push(inner.clone());
    }
}

/// Series names a chain needs (current and series totals), first use first.
pub fn chain_series(chain: &[ProgressDef]) -> Vec<MetricName> {
    let mut out: Vec<MetricName> = Vec::new();
    let mut add = |n: &MetricName| {
        if !out.contains(n) {
            out.push(n.clone());
        }
    };
    for d in chain {
        add(&d.current);
        if let Total::Series { name } = &d.total {
            add(name);
        }
    }
    out
}

#[derive(Debug, Clone, PartialEq, Serialize)]
pub struct BarValue {
    pub def: ProgressDef,
    pub current: f64,
    pub total: f64,
    /// This bar's fraction, refined by its inner bars.
    pub fraction: f64,
}

fn total_of(d: &ProgressDef, get: &impl Fn(&MetricName) -> f64) -> f64 {
    match &d.total {
        Total::Const { value } => *value,
        Total::Series { name } => get(name),
    }
}

fn clamp01(x: f64) -> f64 {
    // `Math.min(1, Math.max(0, x))`
    1f64.min(0f64.max(x))
}

/// Fractions along a chain. Each level: `(completed + inner) / total`, where
/// `completed` is `current` (zero-based) or `current − 1` (1-based) and
/// `inner` is the next bar's fraction (0 for the innermost). `None` if a
/// value is missing.
pub fn chain_values(chain: &[ProgressDef], get: impl Fn(&MetricName) -> f64) -> Option<Vec<BarValue>> {
    let mut vals: Vec<BarValue> = Vec::with_capacity(chain.len());
    let mut inner = 0.0;
    for d in chain.iter().rev() {
        let cur = get(&d.current);
        let tot = total_of(d, &get);
        if !cur.is_finite() || !tot.is_finite() || tot <= 0.0 {
            return None;
        }
        let completed = if d.zero_based { cur } else { cur - 1.0 };
        let f = clamp01((completed + inner) / tot);
        vals.push(BarValue { def: d.clone(), current: cur, total: tot, fraction: f });
        inner = f;
    }
    vals.reverse();
    Some(vals)
}

/// A metric value as a number: bools → 0/1, `NaN` / `±Inf` as such
/// (`valueToNumber`).
pub fn value_to_f64(v: Option<&Value>) -> f64 {
    v.map_or(f64::NAN, |v| v.as_f64())
}

/// Bar values from a run's `latest` map.
pub fn chain_from_latest(chain: &[ProgressDef], latest: &BTreeMap<MetricName, Value>) -> Option<Vec<BarValue>> {
    chain_values(chain, |n| value_to_f64(latest.get(n)))
}

// ------------------------------------------------------------ history

/// One series as plain columns (ms times).
#[derive(Debug, Clone, Default, PartialEq)]
pub struct Cols {
    pub ts_ms: Vec<f64>,
    pub n: Vec<f64>,
    pub v: Vec<f64>,
}

/// Columns of a series reply. Buckets use their `last` value and `last_n`,
/// as the browser does for progress.
pub fn cols_of(s: &SeriesData) -> (MetricName, Cols) {
    match s {
        SeriesData::Raw { name, ts_us, n, value, .. } => (
            name.clone(),
            Cols {
                ts_ms: ts_us.iter().map(|&t| t as f64 / 1000.0).collect(),
                n: n.iter().map(|&n| n as f64).collect(),
                v: value.iter().map(|v| v.as_f64()).collect(),
            },
        ),
        SeriesData::Buckets { name, ts_us, last, last_n, .. } => (
            name.clone(),
            Cols {
                ts_ms: ts_us.iter().map(|&t| t as f64 / 1000.0).collect(),
                n: last_n.iter().map(|&n| n as f64).collect(),
                v: last.iter().map(|v| v.as_f64()).collect(),
            },
        ),
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Serialize)]
pub struct FracPoint {
    pub t: f64,
    pub f: f64,
}

/// (time, fraction) points of a chain, lined up by message counter `n`
/// (as-of: each series keeps its latest value). History restarts when an
/// outer bar's `current` goes down.
pub fn progress_history(chain: &[ProgressDef], series: &HashMap<MetricName, Cols>) -> Vec<FracPoint> {
    struct Row<'a> {
        n: f64,
        t: f64,
        name: &'a MetricName,
        v: f64,
    }
    let names = chain_series(chain);
    let mut rows: Vec<Row> = Vec::new();
    for name in &names {
        let Some(c) = series.get(name) else { return Vec::new() };
        for i in 0..c.n.len() {
            rows.push(Row { n: c.n[i], t: c.ts_ms[i], name, v: c.v[i] });
        }
    }
    // Stable, like Array.prototype.sort: `a.n - b.n || a.t - b.t`.
    rows.sort_by(|a, b| a.n.total_cmp(&b.n).then(a.t.total_cmp(&b.t)));
    let mut state: HashMap<&MetricName, f64> = HashMap::new();
    // Bars whose decrease restarts history: all but the innermost, or the only one.
    let outer = if chain.len() == 1 { chain } else { &chain[..chain.len() - 1] };
    let mut prev_cur: HashMap<&str, f64> = HashMap::new();
    let mut out: Vec<FracPoint> = Vec::new();
    let mut i = 0;
    while i < rows.len() {
        let n = rows[i].n;
        let mut t = rows[i].t;
        while i < rows.len() && rows[i].n == n {
            let r = &rows[i];
            if r.v.is_finite() {
                state.insert(r.name, r.v);
            }
            t = t.max(r.t);
            i += 1;
        }
        let Some(vals) = chain_values(chain, |m| state.get(m).copied().unwrap_or(f64::NAN)) else { continue };
        for d in outer {
            let cur = state.get(&d.current).copied().unwrap_or(f64::NAN);
            if let Some(&prev) = prev_cur.get(d.name.as_str())
                && cur < prev
            {
                out.clear();
            }
            prev_cur.insert(d.name.as_str(), cur);
        }
        let f = vals[0].fraction;
        match out.last_mut() {
            Some(last) if last.t == t => last.f = f,
            _ => out.push(FracPoint { t, f }),
        }
    }
    out
}

// ------------------------------------------------------------ rate and ETA

#[derive(Debug, Clone, Copy, PartialEq, Serialize)]
pub struct Estimate {
    /// Fraction per millisecond.
    pub rate: f64,
    /// Latest observed fraction.
    pub fraction: f64,
    /// Absolute time (ms) when 100% is expected.
    pub eta: f64,
    /// ms still to go from `now`.
    pub remaining: f64,
    /// ± ms, from the fit's residuals and slope error.
    pub spread: f64,
    /// The fitted line: f(t) = f0 + rate * (t − t0).
    pub t0: f64,
    pub f0: f64,
    /// Points the fit used.
    pub used: usize,
}

/// Index of the first point in the fit window.
pub fn fit_window_start(points: &[FracPoint]) -> usize {
    let Some(last) = points.last() else { return 0 };
    let t_last = last.t;
    let mut by_time = points.len();
    while by_time > 0 && points[by_time - 1].t >= t_last - FIT_WINDOW_MS {
        by_time -= 1;
    }
    let by_count = points.len().saturating_sub(FIT_MIN_WINDOW_POINTS);
    by_time.min(by_count)
}

/// Weighted linear fit over the recent window (recent points weigh more:
/// the weight halves every half window). `None` with fewer than 3 points or
/// a rate ≤ 0.
pub fn estimate(points: &[FracPoint], now: f64) -> Option<Estimate> {
    let win = &points[fit_window_start(points)..];
    let k = win.len();
    if k < FIT_MIN_POINTS {
        return None;
    }
    let t_last = win[k - 1].t;
    let span = t_last - win[0].t;
    if span <= 0.0 || span.is_nan() {
        return None;
    }
    let half = span / 2.0;
    let (mut big_w, mut sx, mut sy) = (0.0, 0.0, 0.0);
    let mut w: Vec<f64> = Vec::with_capacity(k);
    for p in win {
        let wi = 2f64.powf(-(t_last - p.t) / half);
        w.push(wi);
        big_w += wi;
        sx += wi * (p.t - t_last);
        sy += wi * p.f;
    }
    let xm = sx / big_w;
    let ym = sy / big_w;
    let (mut sxx, mut sxy) = (0.0, 0.0);
    for (i, p) in win.iter().enumerate() {
        let dx = p.t - t_last - xm;
        sxx += w[i] * dx * dx;
        sxy += w[i] * dx * (p.f - ym);
    }
    if sxx <= 0.0 || sxx.is_nan() {
        return None;
    }
    let b = sxy / sxx;
    if b.is_nan() || b <= 0.0 {
        return None;
    }
    let a = ym - b * xm; // fitted fraction at t_last
    let mut ss = 0.0;
    for (i, p) in win.iter().enumerate() {
        let r = p.f - (a + b * (p.t - t_last));
        ss += w[i] * r * r;
    }
    let sigma2 = ss / big_w * (k as f64 / 1f64.max(k as f64 - 2.0));
    let se_b = (sigma2 / sxx).sqrt();
    let fraction = win[k - 1].f;
    let remaining = if fraction >= 1.0 { 0.0 } else { (1.0 - fraction) / b };
    let spread = if fraction >= 1.0 { 0.0 } else { (sigma2 / (b * b) + (remaining * se_b / b).powi(2)).sqrt() };
    Some(Estimate { rate: b, fraction, eta: now + remaining, remaining, spread, t0: t_last, f0: a, used: k })
}

// ------------------------------------------------------------ suggestions

const INNER_NAMES: &[&str] = &["batch", "batches", "step", "steps", "iter", "iters", "it", "minibatch", "sample", "samples"];
const OUTER_NAMES: &[&str] = &["epoch", "epochs", "round", "rounds", "stage", "phase_n"];

fn metric(s: &str) -> Option<MetricName> {
    MetricName::new(s).ok()
}

/// Default bars guessed from series names (never saved automatically):
/// `X` + `X_total` / `total_X`; tqdm `X.n` + `X.total`; `X.done` + `X.total`
/// (Claude Code's `todo.done` / `todo.total`).
pub fn suggest_progress(names: &[MetricName]) -> Vec<ProgressDef> {
    let set: HashSet<&str> = names.iter().map(|n| n.as_str()).collect();
    let mut out: Vec<ProgressDef> = Vec::new();
    for x in names {
        let x = x.as_str();
        if x.ends_with("_total") || x.starts_with("total_") {
            continue;
        }
        let a = format!("{x}_total");
        let b = format!("total_{x}");
        let tot = if set.contains(a.as_str()) {
            Some(a)
        } else if set.contains(b.as_str()) {
            Some(b)
        } else {
            None
        };
        if let (Some(tot), Some(cur)) = (tot.as_deref().and_then(metric), metric(x)) {
            out.push(ProgressDef { name: x.to_owned(), current: cur, total: Total::Series { name: tot }, within: None, zero_based: false });
        }
    }
    for x in names {
        let xs = x.as_str();
        let Some(prefix) = xs.strip_suffix(".n").or_else(|| xs.strip_suffix(".done")) else { continue };
        let tot = format!("{prefix}.total");
        if set.contains(tot.as_str())
            && let Some(tot) = metric(&tot)
        {
            out.push(ProgressDef { name: prefix.to_owned(), current: x.clone(), total: Total::Series { name: tot }, within: None, zero_based: true });
        }
    }
    if let Some(oi) = out.iter().position(|d| OUTER_NAMES.contains(&d.name.as_str())) {
        let outer_name = out[oi].name.clone();
        for (i, d) in out.iter_mut().enumerate() {
            if i != oi && INNER_NAMES.contains(&d.name.as_str()) {
                d.within = Some(outer_name.clone());
            }
        }
    }
    // Outer bars first.
    let (tops, inner): (Vec<_>, Vec<_>) = out.into_iter().partition(|d| d.within.is_none());
    tops.into_iter().chain(inner).collect()
}

/// The progress bars for a run: the run view's (if it has any), else the
/// source view's, else suggestions from series names. The flag says they
/// were guessed.
pub fn resolve_progress(views: &[View], run: &RunRef, names: &[MetricName]) -> (Vec<ProgressDef>, bool) {
    let sv = views.iter().find(|v| matches!(&v.scope, ViewScope::Source { source } if *source == run.source));
    let rv = views.iter().find(|v| matches!(&v.scope, ViewScope::Run { run: r } if r == run));
    let progress = match rv {
        Some(rv) if !rv.progress.is_empty() => rv.progress.clone(),
        _ => sv.map(|v| v.progress.clone()).unwrap_or_default(),
    };
    if progress.is_empty() {
        let s = suggest_progress(names);
        let guessed = !s.is_empty();
        (s, guessed)
    } else {
        (progress, false)
    }
}

/// The pinned series: the view's, else the first `loss`-like series, else
/// the first series not used by progress (`guessPinned`).
pub fn resolve_pinned(views: &[View], run: &RunRef, names: &[MetricName], progress: &[ProgressDef]) -> Option<MetricName> {
    let sv = views.iter().find(|v| matches!(&v.scope, ViewScope::Source { source } if *source == run.source));
    let rv = views.iter().find(|v| matches!(&v.scope, ViewScope::Run { run: r } if r == run));
    if let Some(p) = rv.and_then(|v| v.pinned.clone()).or_else(|| sv.and_then(|v| v.pinned.clone())) {
        return Some(p);
    }
    let used: HashSet<&str> = progress
        .iter()
        .flat_map(|p| {
            let t = match &p.total {
                Total::Series { name } => Some(name.as_str()),
                Total::Const { .. } => None,
            };
            [Some(p.current.as_str()), t]
        })
        .flatten()
        .collect();
    let leaf_is = |n: &str, set: &[&str]| set.contains(&n.rsplit('.').next().unwrap_or(n));
    let pref = names.iter().find(|n| leaf_is(n.as_str(), &["loss"])).or_else(|| names.iter().find(|n| n.as_str().contains("loss")));
    if let Some(p) = pref {
        return Some(p.clone());
    }
    names
        .iter()
        .find(|n| {
            let s = n.as_str();
            !used.contains(s) && !leaf_is(s, &["time", "ts", "timestamp", "lr"]) && !is_stat(s)
        })
        .cloned()
}

/// Process and host stats (`proc.*`, `gpu.*`, `host.*`): not "metrics" for
/// display purposes.
pub fn is_stat(name: &str) -> bool {
    name.starts_with("proc.") || name.starts_with("gpu.") || name.starts_with("host.")
}

#[cfg(test)]
mod tests {
    use super::*;

    fn m(s: &str) -> MetricName {
        MetricName::new(s).unwrap()
    }

    #[test]
    fn nested_fraction() {
        let defs = suggest_progress(&[m("batch"), m("batch_total"), m("epoch"), m("epoch_total")]);
        assert_eq!(defs[0].name, "epoch");
        assert_eq!(defs[1].within.as_deref(), Some("epoch"));
        let chain = chain_from(&defs, top_bars(&defs)[0]);
        let latest: HashMap<&str, f64> = [("epoch", 15.0), ("epoch_total", 30.0), ("batch", 101.0), ("batch_total", 200.0)].into();
        let v = chain_values(&chain, |n| latest[n.as_str()]).unwrap();
        assert!((v[0].fraction - (14.0 + 0.5) / 30.0).abs() < 1e-12);
    }
}
