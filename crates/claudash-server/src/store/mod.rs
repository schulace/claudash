//! Storage (§11). All SQL lives in this module. The engine talks to a
//! [`Store`]; SQL differences between engines go through a [`Dialect`].
//! Only the Postgres-portable subset of SQL JSON is used (§11.1): `->` and
//! `->>` with single keys, chained; document contents change in Rust.

pub mod dialect;
pub mod schema;
pub mod sqlite;

use crate::docs::{AlertDoc, FieldDoc, LeaseDoc, MuteDoc, ResourceDoc, RunDoc, SeriesDoc};
use claudash_proto::api::{
    AlertView, AttrFilter, AttrOp, EventQuery, EventView, LeaseView, ResourceView, RunDetail, RunFilter, RunId, RunSummary,
    SeriesData, SeriesQuery,
};
use claudash_proto::ingest::{NonFinite, Value};
use claudash_proto::rules::{IngestRules, View, ViewScope};
use claudash_proto::{Attrs, FieldName, MetricName, ResourceName, RunRef, Source};
use std::path::Path;

pub use dialect::{Dialect, SqliteDialect};

pub type SeriesId = u64;

/// Bucket widths in seconds, finest first.
pub const BUCKET_WIDTHS: [i64; 3] = [10, 60, 3600];

/// `points.kind` / `buckets.last_kind`: SQLite stores NaN as NULL, so the
/// kind of value sits next to it.
pub const KIND_FINITE: i64 = 0;
pub const KIND_NAN: i64 = 1;
pub const KIND_INF: i64 = 2;
pub const KIND_NEG_INF: i64 = 3;

pub fn value_to_row(v: Value) -> (Option<f64>, i64) {
    let x = v.as_f64();
    match NonFinite::from_f64(x) {
        None => (Some(x), KIND_FINITE),
        Some(NonFinite::NaN) => (None, KIND_NAN),
        Some(NonFinite::Inf) => (None, KIND_INF),
        Some(NonFinite::NegInf) => (None, KIND_NEG_INF),
    }
}

pub fn row_to_value(x: Option<f64>, kind: i64) -> Value {
    match kind {
        KIND_INF => Value::NonFinite(NonFinite::Inf),
        KIND_NEG_INF => Value::NonFinite(NonFinite::NegInf),
        KIND_NAN => Value::NonFinite(NonFinite::NaN),
        _ => x.map(Value::from_f64).unwrap_or(Value::NonFinite(NonFinite::NaN)),
    }
}

#[derive(Debug, Clone, PartialEq)]
pub struct PointRow {
    pub series_id: SeriesId,
    pub ts_us: i64,
    pub n: u64,
    pub step: Option<f64>,
    pub value: Value,
}

/// A change to one bucket: added to what is stored.
#[derive(Debug, Clone, PartialEq)]
pub struct BucketDelta {
    pub series_id: SeriesId,
    pub width_s: i64,
    pub start_us: i64,
    pub count: u64,
    pub sum: f64,
    pub min: Option<f64>,
    pub max: Option<f64>,
    pub last: Value,
    pub last_n: u64,
    pub nonfinite: u64,
}

impl BucketDelta {
    pub fn new(series_id: SeriesId, width_s: i64, p: &PointRow) -> Self {
        let width_us = width_s * 1_000_000;
        let x = p.value.as_f64();
        let finite = x.is_finite();
        BucketDelta {
            series_id,
            width_s,
            start_us: p.ts_us.div_euclid(width_us) * width_us,
            count: 1,
            sum: if finite { x } else { 0.0 },
            min: finite.then_some(x),
            max: finite.then_some(x),
            last: p.value,
            last_n: p.n,
            nonfinite: (!finite) as u64,
        }
    }

    /// Fold another point of the same bucket in.
    pub fn add(&mut self, p: &PointRow) {
        let x = p.value.as_f64();
        self.count += 1;
        if x.is_finite() {
            self.sum += x;
            self.min = Some(self.min.map_or(x, |m| m.min(x)));
            self.max = Some(self.max.map_or(x, |m| m.max(x)));
        } else {
            self.nonfinite += 1;
        }
        if p.n >= self.last_n {
            self.last = p.value;
            self.last_n = p.n;
        }
    }
}

/// One write. A batch of ops is committed in one transaction.
#[derive(Debug, Clone)]
pub enum Op {
    UpsertRun { id: RunId, run: RunRef, owner_id: Option<RunId>, first_seen_us: i64, last_seen_us: i64, doc: Box<RunDoc> },
    /// The run row, its alerts, and owner links to it. Its series, points,
    /// buckets and events are purged afterwards in small batches
    /// ([`Store::purge_run`]); nothing reads them once the run is gone.
    DeleteRun { id: RunId },
    UpsertSeries { id: SeriesId, run_id: RunId, name: MetricName, doc: SeriesDoc },
    Points(Vec<PointRow>),
    Buckets(Vec<BucketDelta>),
    InsertEvent { id: u64, run_id: RunId, ts_us: i64, level: i64, name: Option<String>, doc: serde_json::Value },
    UpsertField { source: Source, field: FieldName, doc: FieldDoc },
    PutIngestRules(IngestRules),
    PutView(View),
    DeleteView(ViewScope),
    UpsertAlert(AlertDoc),
    UpsertResource { name: ResourceName, doc: ResourceDoc },
    UpsertLease { holder_run_id: Option<RunId>, doc: LeaseDoc },
    SetHwm { relay: String, seq: u64 },
    PutProject(crate::docs::ProjectDoc),
    DeleteProject(String),
    PutMeta { key: String, doc: serde_json::Value },
}

#[derive(Debug, Clone)]
pub struct StoredRun {
    pub id: RunId,
    pub run: RunRef,
    pub owner_id: Option<RunId>,
    pub first_seen_us: i64,
    pub last_seen_us: i64,
    pub doc: RunDoc,
}

#[derive(Debug, Clone)]
pub struct StoredSeries {
    pub id: SeriesId,
    pub run_id: RunId,
    pub name: MetricName,
    pub doc: SeriesDoc,
}

/// Everything the engine keeps in memory, read at startup.
#[derive(Debug, Default)]
pub struct Loaded {
    pub instance_id: String,
    pub runs: Vec<StoredRun>,
    pub series: Vec<StoredSeries>,
    pub hwm: Vec<(String, u64)>,
    pub ingest_rules: Vec<IngestRules>,
    pub fields: Vec<(Source, FieldName, FieldDoc)>,
    pub resources: Vec<(ResourceName, ResourceDoc)>,
    /// Open (queued or granted) leases.
    pub leases: Vec<LeaseDoc>,
    /// Open (pending or firing) alerts.
    pub alerts: Vec<AlertDoc>,
    pub mutes: Vec<MuteDoc>,
    pub projects: Vec<crate::docs::ProjectDoc>,
    pub project_map: crate::project_map::ProjectMap,
    pub max_event_id: u64,
    pub max_alert_id: u64,
    pub max_lease_id: u64,
}

/// Retention cutoffs, in microseconds since the epoch.
#[derive(Debug, Clone, Copy)]
pub struct Cutoffs {
    pub points_us: i64,
    pub buckets_10s_us: i64,
    pub buckets_1m_us: i64,
}

/// A read result plus the store version it reflects. A watcher forwards
/// only changes newer than this version.
pub type Versioned<T> = (u64, T);

pub type StoreResult<T> = anyhow::Result<T>;

#[async_trait::async_trait]
pub trait Store: Send + Sync {
    fn dialect(&self) -> &dyn Dialect;
    async fn load(&self) -> StoreResult<Loaded>;
    /// Apply ops in one transaction and bump the version. Returns the new version.
    async fn commit(&self, ops: Vec<Op>) -> StoreResult<u64>;
    async fn version(&self) -> StoreResult<u64>;

    async fn runs(&self, filter: &RunFilter) -> StoreResult<Versioned<Vec<RunSummary>>>;
    async fn run_detail(&self, run: &RunRef) -> StoreResult<Versioned<Option<RunDetail>>>;
    async fn series(&self, q: &SeriesQuery) -> StoreResult<Versioned<Vec<SeriesData>>>;
    async fn events(&self, q: &EventQuery) -> StoreResult<Versioned<Vec<EventView>>>;
    async fn alerts(&self, open_only: bool) -> StoreResult<Versioned<Vec<AlertView>>>;
    async fn resources(&self) -> StoreResult<Versioned<Vec<ResourceView>>>;
    async fn lease(&self, id: u64) -> StoreResult<Versioned<Option<LeaseView>>>;
    async fn fields(&self, source: &Source) -> StoreResult<Versioned<(Vec<(FieldName, FieldDoc)>, Option<IngestRules>)>>;
    async fn ingest_rules(&self, source: &Source) -> StoreResult<Versioned<Option<IngestRules>>>;
    async fn views(&self, scope: Option<&ViewScope>) -> StoreResult<Versioned<Vec<View>>>;
    async fn mutes(&self) -> StoreResult<Versioned<Vec<MuteDoc>>>;
    /// Runs that have a project, with what the project list needs, plus
    /// the stored project settings.
    #[allow(clippy::type_complexity)]
    async fn projects(
        &self,
    ) -> StoreResult<Versioned<(Vec<(String, crate::projects::RunRow)>, Vec<crate::docs::ProjectDoc>)>>;
    /// Delete one batch of a deleted run's leftover rows (points, buckets,
    /// series, events). Returns rows deleted; 0 when nothing is left.
    async fn purge_run(&self, run_id: RunId, batch: u32) -> StoreResult<u64>;
    /// Runs that were deleted but still have rows (after a crash mid-purge).
    async fn orphan_run_ids(&self) -> StoreResult<Vec<RunId>>;

    async fn create_attr_index(&self, path: &[String]) -> StoreResult<()>;
    /// Returns false if there was no such index.
    async fn drop_attr_index(&self, path: &[String]) -> StoreResult<bool>;
    async fn attr_indexes(&self) -> StoreResult<Vec<Vec<String>>>;

    /// Delete one small batch of expired rows per series. Returns rows deleted.
    async fn retention_pass(&self, cutoffs: Cutoffs, batch: u32) -> StoreResult<u64>;
    async fn backup(&self, dest: &Path) -> StoreResult<()>;
}

/// Attr path segments must be plain keys: SQLite reads `.`, `$` and `[`
/// in a `->` operand as path syntax, and segments are written into SQL
/// (index expressions can't use parameters), so only these are allowed.
pub fn validate_attr_path(path: &[String]) -> Result<(), String> {
    if path.is_empty() || path.len() > 8 {
        return Err("attr path must have 1 to 8 segments".into());
    }
    for seg in path {
        let ok = !seg.is_empty() && seg.len() <= 64 && seg.bytes().all(|b| b.is_ascii_alphanumeric() || b == b'_' || b == b'-');
        if !ok {
            return Err(format!("attr path segment {seg:?}: use 1-64 letters, digits, '_' or '-'"));
        }
    }
    Ok(())
}

fn lookup<'a>(attrs: &'a Attrs, path: &[String]) -> Option<&'a serde_json::Value> {
    let (first, rest) = path.split_first()?;
    let mut v = attrs.get(first)?;
    for k in rest {
        v = v.as_object()?.get(k)?;
    }
    Some(v)
}

/// The exact meaning of an [`AttrFilter`], checked in Rust (on rows SQL has
/// narrowed, and on live updates). Comparisons need matching types:
/// numbers with numbers, strings with strings; `eq`/`ne` compare any JSON.
pub fn attr_matches(attrs: &Attrs, f: &AttrFilter) -> bool {
    use serde_json::Value as J;
    let Some(v) = lookup(attrs, &f.path) else { return false };
    match f.op {
        AttrOp::Exists => true,
        AttrOp::Eq => json_eq(v, &f.value),
        AttrOp::Ne => !json_eq(v, &f.value),
        op => {
            let ord = match (v, &f.value) {
                (J::Number(a), J::Number(b)) => a.as_f64().zip(b.as_f64()).and_then(|(a, b)| a.partial_cmp(&b)),
                (J::String(a), J::String(b)) => Some(a.cmp(b)),
                _ => None,
            };
            let Some(ord) = ord else { return false };
            match op {
                AttrOp::Lt => ord.is_lt(),
                AttrOp::Le => ord.is_le(),
                AttrOp::Gt => ord.is_gt(),
                AttrOp::Ge => ord.is_ge(),
                _ => unreachable!(),
            }
        }
    }
}

fn json_eq(a: &serde_json::Value, b: &serde_json::Value) -> bool {
    match (a, b) {
        (serde_json::Value::Number(x), serde_json::Value::Number(y)) => x.as_f64() == y.as_f64(),
        _ => a == b,
    }
}

/// Merge `patch` into `target` per RFC 7386 (JSON Merge Patch).
pub fn merge_patch(target: &mut Attrs, patch: &Attrs) {
    for (k, v) in patch {
        match v {
            serde_json::Value::Null => {
                target.remove(k);
            }
            serde_json::Value::Object(p) => {
                let entry = target.entry(k.clone()).or_insert_with(|| serde_json::Value::Object(Default::default()));
                if !entry.is_object() {
                    *entry = serde_json::Value::Object(Default::default());
                }
                if let serde_json::Value::Object(t) = entry {
                    merge_patch(t, p);
                }
            }
            other => {
                target.insert(k.clone(), other.clone());
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    fn attrs(v: serde_json::Value) -> Attrs {
        v.as_object().unwrap().clone()
    }

    fn f(path: &[&str], op: AttrOp, value: serde_json::Value) -> AttrFilter {
        AttrFilter { path: path.iter().map(|s| s.to_string()).collect(), op, value }
    }

    #[test]
    fn attr_semantics() {
        let a = attrs(json!({"opt": {"lr": 0.001}, "gpu": "0", "n": 3, "ok": true}));
        assert!(attr_matches(&a, &f(&["opt", "lr"], AttrOp::Lt, json!(0.01))));
        assert!(!attr_matches(&a, &f(&["opt", "lr"], AttrOp::Gt, json!(0.01))));
        assert!(attr_matches(&a, &f(&["gpu"], AttrOp::Eq, json!("0"))));
        assert!(!attr_matches(&a, &f(&["gpu"], AttrOp::Eq, json!(0))));
        assert!(!attr_matches(&a, &f(&["gpu"], AttrOp::Lt, json!(5))), "types must match");
        assert!(attr_matches(&a, &f(&["n"], AttrOp::Eq, json!(3.0))));
        assert!(attr_matches(&a, &f(&["ok"], AttrOp::Exists, json!(null))));
        assert!(!attr_matches(&a, &f(&["missing"], AttrOp::Ne, json!(1))));
        assert!(attr_matches(&a, &f(&["n"], AttrOp::Ne, json!(4))));
    }

    #[test]
    fn merge_patch_rfc7386() {
        let mut t = attrs(json!({"a": 1, "b": {"c": 2, "d": 3}, "e": 5}));
        merge_patch(&mut t, &attrs(json!({"a": null, "b": {"c": null, "x": 1}, "e": {"f": 1}})));
        assert_eq!(serde_json::Value::Object(t), json!({"b": {"d": 3, "x": 1}, "e": {"f": 1}}));
    }

    #[test]
    fn attr_paths_are_strict() {
        assert!(validate_attr_path(&["opt".into(), "lr".into()]).is_ok());
        assert!(validate_attr_path(&[]).is_err());
        assert!(validate_attr_path(&["a.b".into()]).is_err());
        assert!(validate_attr_path(&["x'); DROP TABLE runs; --".into()]).is_err());
        assert!(validate_attr_path(&["$".into()]).is_err());
    }

    #[test]
    fn buckets_fold() {
        let p = |ts_us, n, v: f64| PointRow { series_id: 1, ts_us, n, step: None, value: Value::from_f64(v) };
        let mut b = BucketDelta::new(1, 10, &p(12_000_000, 1, 2.0));
        assert_eq!(b.start_us, 10_000_000);
        b.add(&p(13_000_000, 3, f64::NAN));
        b.add(&p(14_000_000, 2, 5.0));
        assert_eq!((b.count, b.nonfinite, b.sum, b.min, b.max, b.last_n), (3, 1, 7.0, Some(2.0), Some(5.0), 3));
        assert!(b.last.as_f64().is_nan());
        assert_eq!(BucketDelta::new(1, 10, &p(-1, 1, 0.0)).start_us, -10_000_000);
        assert_eq!(row_to_value(None, KIND_INF), Value::NonFinite(NonFinite::Inf));
        assert_eq!(value_to_row(Value::Bool(true)), (Some(1.0), KIND_FINITE));
    }
}
