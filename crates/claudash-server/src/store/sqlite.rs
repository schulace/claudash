//! The SQLite store: WAL, one writer connection, a pool of read-only
//! connections. Every read runs in one transaction that first reads the
//! store version, so a reply and the version it reflects always match.

use super::dialect::{Arg, Dialect, SqliteDialect, runs_sql};
use super::schema::migrations;
use super::{
    BUCKET_WIDTHS, Cutoffs, Loaded, Op, Store, StoreResult, StoredRun, StoredSeries, Versioned, attr_matches, row_to_value,
    validate_attr_path, value_to_row,
};
use crate::clock::from_us;
use crate::docs::{AlertDoc, FieldDoc, LeaseDoc, LeasePhase, MuteDoc, ResourceDoc, RunDoc, SeriesDoc, alert_state_str, status_str};
use crate::glob::Glob;
use crate::locks::lease_view;
use anyhow::{Context, anyhow};
use claudash_proto::api::{
    AlertView, EventQuery, EventView, LeaseView, ResourceView, RunDetail, RunFilter, RunId, RunSummary, SeriesData, SeriesInfo,
    SeriesQuery,
};
use claudash_proto::ingest::{Event, Level};
use claudash_proto::rules::{IngestRules, View, ViewScope};
use claudash_proto::{Duration, FieldName, MetricName, ResourceName, RunRef, Source};
use serde::de::DeserializeOwned;
use serde_json::json;
use sqlx::sqlite::{
    Sqlite, SqliteArguments, SqliteConnectOptions, SqliteConnection, SqliteJournalMode, SqlitePool, SqlitePoolOptions, SqliteRow,
    SqliteSynchronous,
};
use sqlx::{ConnectOptions, Connection, Row};
use std::path::Path;
use std::sync::atomic::{AtomicU64, Ordering};

const DEFAULT_RUN_LIMIT: u32 = 500;
/// How far (in µs) a colliding point is moved forward at most.
const MAX_POINT_SHIFTS: i64 = 1000;
const MAX_ALERTS: i64 = 500;

type Q<'q> = sqlx::query::Query<'q, Sqlite, SqliteArguments<'q>>;

fn bind_args<'q>(mut q: Q<'q>, args: &'q [Arg]) -> Q<'q> {
    for a in args {
        q = match a {
            Arg::I(v) => q.bind(*v),
            Arg::F(v) => q.bind(*v),
            Arg::T(s) => q.bind(s.as_str()),
        };
    }
    q
}

fn parse_doc<T: DeserializeOwned>(s: &str) -> anyhow::Result<T> {
    serde_json::from_str(s).with_context(|| format!("bad stored document: {s}"))
}

fn to_json<T: serde::Serialize>(v: &T) -> String {
    serde_json::to_string(v).expect("documents serialize")
}

/// Column `i` is `->>` of a JSON `true`: 1 in SQLite, "true" in Postgres.
fn json_true(r: &SqliteRow, i: usize) -> bool {
    r.try_get::<Option<i64>, _>(i).ok().flatten() == Some(1)
        || r.try_get::<Option<String>, _>(i).ok().flatten().as_deref() == Some("true")
}

fn level_int(l: Level) -> i64 {
    match l {
        Level::Trace => 0,
        Level::Debug => 1,
        Level::Info => 2,
        Level::Warn => 3,
        Level::Error => 4,
    }
}

pub fn level_from_int(i: i64) -> Level {
    match i {
        0 => Level::Trace,
        1 => Level::Debug,
        2 => Level::Info,
        3 => Level::Warn,
        _ => Level::Error,
    }
}

pub fn event_level(l: Level) -> i64 {
    level_int(l)
}

fn scope_key(s: &ViewScope) -> String {
    match s {
        ViewScope::Source { source } => format!("source:{source}"),
        ViewScope::Run { run } => format!("run:{run}"),
    }
}

#[derive(serde::Serialize, serde::Deserialize)]
struct AttrIndex {
    name: String,
    path: Vec<String>,
}

async fn get_meta(c: &mut SqliteConnection, key: &str) -> anyhow::Result<Option<serde_json::Value>> {
    let row: Option<(String,)> = sqlx::query_as("SELECT json(doc) FROM meta WHERE key = ?").bind(key).fetch_optional(&mut *c).await?;
    row.map(|(s,)| parse_doc(&s)).transpose()
}

async fn put_meta(c: &mut SqliteConnection, key: &str, doc: &serde_json::Value) -> anyhow::Result<()> {
    sqlx::query("INSERT INTO meta (key, doc) VALUES (?, jsonb(?)) ON CONFLICT (key) DO UPDATE SET doc = excluded.doc")
        .bind(key)
        .bind(doc.to_string())
        .execute(&mut *c)
        .await?;
    Ok(())
}

async fn read_version(c: &mut SqliteConnection) -> anyhow::Result<u64> {
    Ok(get_meta(c, "version").await?.and_then(|v| v.as_u64()).unwrap_or(0))
}

fn random_hex(bytes: usize) -> String {
    let mut buf = vec![0u8; bytes];
    getrandom::fill(&mut buf).expect("OS random numbers");
    buf.iter().map(|b| format!("{b:02x}")).collect()
}

fn run_from_row(r: &SqliteRow) -> anyhow::Result<(RunSummary, RunDoc)> {
    let id: i64 = r.try_get(0)?;
    let source: String = r.try_get(1)?;
    let name: String = r.try_get(2)?;
    let first: i64 = r.try_get(3)?;
    let last: i64 = r.try_get(4)?;
    let doc: RunDoc = parse_doc(&r.try_get::<String, _>(5)?)?;
    let run = RunRef::new(Source::new(source)?, name.parse()?);
    Ok((doc.summary(id as u64, run, from_us(first), from_us(last)), doc))
}

/// The start of the `width_s` bucket holding `t_us`.
fn align(t_us: i64, width_s: i64) -> i64 {
    let w = width_s * 1_000_000;
    t_us.div_euclid(w).checked_mul(w).unwrap_or(i64::MIN)
}

pub struct SqliteStore {
    write: SqlitePool,
    read: SqlitePool,
    version: AtomicU64,
    instance_id: String,
    dialect: SqliteDialect,
}

impl SqliteStore {
    pub async fn open(path: &Path) -> anyhow::Result<SqliteStore> {
        let base = SqliteConnectOptions::new()
            .filename(path)
            .journal_mode(SqliteJournalMode::Wal)
            .synchronous(SqliteSynchronous::Normal)
            .busy_timeout(std::time::Duration::from_secs(10))
            .foreign_keys(false)
            .disable_statement_logging();
        let write = SqlitePoolOptions::new()
            .max_connections(1)
            .min_connections(1)
            .acquire_timeout(std::time::Duration::from_secs(60))
            .connect_with(base.clone().create_if_missing(true))
            .await
            .with_context(|| format!("opening {}", path.display()))?;
        let d = SqliteDialect;
        let (version, instance_id) = {
            let mut c = write.acquire().await?;
            sqlx::query(&format!("CREATE TABLE IF NOT EXISTS meta (key TEXT PRIMARY KEY, doc {} NOT NULL)", d.doc_type()))
                .execute(&mut *c)
                .await?;
            let done = get_meta(&mut c, "schema").await?.and_then(|v| v["version"].as_u64()).unwrap_or(0) as usize;
            let all = migrations(&d);
            if done < all.len() {
                let mut tx = c.begin().await?;
                for m in &all[done..] {
                    sqlx::raw_sql(m).execute(&mut *tx).await.context("running migrations")?;
                }
                put_meta(&mut tx, "schema", &json!({"version": all.len()})).await?;
                tx.commit().await?;
            } else if done > all.len() {
                anyhow::bail!("the database schema ({done}) is newer than this claudash ({}); upgrade claudash", all.len());
            }
            let version = read_version(&mut c).await?;
            if get_meta(&mut c, "version").await?.is_none() {
                put_meta(&mut c, "version", &json!(0)).await?;
            }
            let instance_id = match get_meta(&mut c, "instance_id").await?.and_then(|v| v.as_str().map(str::to_owned)) {
                Some(id) => id,
                None => {
                    let id = random_hex(8);
                    put_meta(&mut c, "instance_id", &json!(id)).await?;
                    id
                }
            };
            (version, instance_id)
        };
        let read = SqlitePoolOptions::new()
            .max_connections(4)
            .acquire_timeout(std::time::Duration::from_secs(60))
            .connect_with(base.read_only(true))
            .await?;
        Ok(SqliteStore { write, read, version: AtomicU64::new(version), instance_id, dialect: d })
    }

    pub fn instance_id(&self) -> &str {
        &self.instance_id
    }

    pub async fn close(&self) {
        self.read.close().await;
        self.write.close().await;
    }

    async fn apply(&self, c: &mut SqliteConnection, op: Op) -> anyhow::Result<()> {
        match op {
            Op::UpsertRun { id, run, owner_id, first_seen_us, last_seen_us, doc } => {
                sqlx::query(
                    "INSERT INTO runs (id, source, name, owner_id, status, first_seen_us, last_seen_us, project, archived, doc) \
                     VALUES (?, ?, ?, ?, ?, ?, ?, ?, ?, jsonb(?)) ON CONFLICT (id) DO UPDATE SET owner_id = excluded.owner_id, \
                     status = excluded.status, first_seen_us = excluded.first_seen_us, last_seen_us = excluded.last_seen_us, \
                     project = excluded.project, archived = excluded.archived, doc = excluded.doc",
                )
                .bind(id as i64)
                .bind(run.source.as_str())
                .bind(run.run.as_str())
                .bind(owner_id.map(|o| o as i64))
                .bind(status_str(doc.status))
                .bind(first_seen_us)
                .bind(last_seen_us)
                .bind(doc.project.as_deref())
                .bind(doc.archived as i64)
                .bind(to_json(&doc))
                .execute(&mut *c)
                .await?;
            }
            Op::DeleteRun { id } => {
                let id = id as i64;
                for sql in [
                    "DELETE FROM alerts WHERE run_id = ?",
                    "UPDATE runs SET owner_id = NULL WHERE owner_id = ?",
                    "DELETE FROM runs WHERE id = ?",
                ] {
                    sqlx::query(sql).bind(id).execute(&mut *c).await?;
                }
            }
            Op::UpsertSeries { id, run_id, name, doc } => {
                sqlx::query(
                    "INSERT INTO series (id, run_id, name, doc) VALUES (?, ?, ?, jsonb(?)) \
                     ON CONFLICT (id) DO UPDATE SET doc = excluded.doc",
                )
                .bind(id as i64)
                .bind(run_id as i64)
                .bind(name.as_str())
                .bind(to_json(&doc))
                .execute(&mut *c)
                .await?;
            }
            Op::Points(points) => {
                for p in points {
                    let (v, kind) = value_to_row(p.value);
                    // The engine already avoids repeats it knows of; a point
                    // that still collides with a stored one (e.g. after a
                    // restart) moves forward 1 µs rather than being dropped.
                    for ts_us in p.ts_us..p.ts_us.saturating_add(MAX_POINT_SHIFTS) {
                        let r = sqlx::query(
                            "INSERT INTO points (series_id, ts_us, n, step, value, kind) VALUES (?, ?, ?, ?, ?, ?) \
                             ON CONFLICT (series_id, ts_us, n) DO NOTHING",
                        )
                        .bind(p.series_id as i64)
                        .bind(ts_us)
                        .bind(p.n as i64)
                        .bind(p.step)
                        .bind(v)
                        .bind(kind)
                        .execute(&mut *c)
                        .await?;
                        if r.rows_affected() == 1 {
                            break;
                        }
                    }
                }
            }
            Op::Buckets(buckets) => {
                for b in buckets {
                    let (last, last_kind) = value_to_row(b.last);
                    sqlx::query(
                        "INSERT INTO buckets (series_id, width_s, start_us, count, sum, min, max, last, last_kind, last_n, nonfinite) \
                         VALUES (?, ?, ?, ?, ?, ?, ?, ?, ?, ?, ?) \
                         ON CONFLICT (series_id, width_s, start_us) DO UPDATE SET \
                         count = buckets.count + excluded.count, \
                         sum = buckets.sum + excluded.sum, \
                         min = CASE WHEN buckets.min IS NULL THEN excluded.min WHEN excluded.min IS NULL THEN buckets.min \
                               WHEN excluded.min < buckets.min THEN excluded.min ELSE buckets.min END, \
                         max = CASE WHEN buckets.max IS NULL THEN excluded.max WHEN excluded.max IS NULL THEN buckets.max \
                               WHEN excluded.max > buckets.max THEN excluded.max ELSE buckets.max END, \
                         last = CASE WHEN excluded.last_n >= buckets.last_n THEN excluded.last ELSE buckets.last END, \
                         last_kind = CASE WHEN excluded.last_n >= buckets.last_n THEN excluded.last_kind ELSE buckets.last_kind END, \
                         last_n = CASE WHEN excluded.last_n >= buckets.last_n THEN excluded.last_n ELSE buckets.last_n END, \
                         nonfinite = buckets.nonfinite + excluded.nonfinite",
                    )
                    .bind(b.series_id as i64)
                    .bind(b.width_s)
                    .bind(b.start_us)
                    .bind(b.count as i64)
                    .bind(b.sum)
                    .bind(b.min)
                    .bind(b.max)
                    .bind(last)
                    .bind(last_kind)
                    .bind(b.last_n as i64)
                    .bind(b.nonfinite as i64)
                    .execute(&mut *c)
                    .await?;
                }
            }
            Op::InsertEvent { id, run_id, ts_us, level, name, doc } => {
                sqlx::query("INSERT INTO events (id, run_id, ts_us, level, name, doc) VALUES (?, ?, ?, ?, ?, jsonb(?))")
                    .bind(id as i64)
                    .bind(run_id as i64)
                    .bind(ts_us)
                    .bind(level)
                    .bind(name)
                    .bind(doc.to_string())
                    .execute(&mut *c)
                    .await?;
            }
            Op::UpsertField { source, field, doc } => {
                sqlx::query(
                    "INSERT INTO fields (source, field, doc) VALUES (?, ?, jsonb(?)) \
                     ON CONFLICT (source, field) DO UPDATE SET doc = excluded.doc",
                )
                .bind(source.as_str())
                .bind(field.as_str())
                .bind(to_json(&doc))
                .execute(&mut *c)
                .await?;
            }
            Op::PutIngestRules(r) => self.put_rule(c, "ingest", r.source.as_str(), &to_json(&r)).await?,
            Op::PutView(v) => self.put_rule(c, "view", &scope_key(&v.scope), &to_json(&v)).await?,
            Op::DeleteView(scope) => {
                sqlx::query("DELETE FROM rules WHERE kind = 'view' AND scope = ?").bind(scope_key(&scope)).execute(&mut *c).await?;
            }
            Op::UpsertAlert(a) => {
                sqlx::query(
                    "INSERT INTO alerts (id, rule, run_id, state, since_us, doc) VALUES (?, ?, ?, ?, ?, jsonb(?)) \
                     ON CONFLICT (id) DO UPDATE SET state = excluded.state, since_us = excluded.since_us, doc = excluded.doc",
                )
                .bind(a.id as i64)
                .bind(a.rule.as_str())
                .bind(a.run_id as i64)
                .bind(alert_state_str(a.state))
                .bind(a.since.as_microsecond())
                .bind(to_json(&a))
                .execute(&mut *c)
                .await?;
            }
            Op::UpsertResource { name, doc } => {
                sqlx::query("INSERT INTO resources (name, doc) VALUES (?, jsonb(?)) ON CONFLICT (name) DO UPDATE SET doc = excluded.doc")
                    .bind(name.as_str())
                    .bind(to_json(&doc))
                    .execute(&mut *c)
                    .await?;
            }
            Op::UpsertLease { holder_run_id, doc } => {
                sqlx::query(
                    "INSERT INTO leases (id, resource, holder_run_id, state, priority, fence, requested_us, expires_us, doc) \
                     VALUES (?, ?, ?, ?, ?, ?, ?, ?, jsonb(?)) ON CONFLICT (id) DO UPDATE SET state = excluded.state, \
                     fence = excluded.fence, expires_us = excluded.expires_us, holder_run_id = excluded.holder_run_id, \
                     doc = excluded.doc",
                )
                .bind(doc.id as i64)
                .bind(doc.resource.as_str())
                .bind(holder_run_id.map(|i| i as i64))
                .bind(doc.phase.as_str())
                .bind(doc.priority)
                .bind(doc.fence as i64)
                .bind(doc.requested.as_microsecond())
                .bind(doc.expires.map(|t| t.as_microsecond()))
                .bind(to_json(&doc))
                .execute(&mut *c)
                .await?;
            }
            Op::SetHwm { relay, seq } => {
                sqlx::query("INSERT INTO relay_hwm (relay, seq) VALUES (?, ?) ON CONFLICT (relay) DO UPDATE SET seq = excluded.seq")
                    .bind(relay)
                    .bind(seq as i64)
                    .execute(&mut *c)
                    .await?;
            }
            Op::PutMeta { key, doc } => put_meta(c, &key, &doc).await?,
            Op::DeleteProject(id) => {
                sqlx::query("DELETE FROM projects WHERE id = ?").bind(id).execute(&mut *c).await?;
            }
            Op::PutProject(p) => {
                sqlx::query("INSERT INTO projects (id, doc) VALUES (?, jsonb(?)) ON CONFLICT (id) DO UPDATE SET doc = excluded.doc")
                    .bind(p.id.as_str())
                    .bind(to_json(&p))
                    .execute(&mut *c)
                    .await?;
            }
        }
        Ok(())
    }

    async fn put_rule(&self, c: &mut SqliteConnection, kind: &str, scope: &str, doc: &str) -> anyhow::Result<()> {
        sqlx::query("INSERT INTO rules (kind, scope, doc) VALUES (?, ?, jsonb(?)) ON CONFLICT (kind, scope) DO UPDATE SET doc = excluded.doc")
            .bind(kind)
            .bind(scope)
            .bind(doc)
            .execute(&mut *c)
            .await?;
        Ok(())
    }

    async fn run_id(c: &mut SqliteConnection, run: &RunRef) -> anyhow::Result<Option<i64>> {
        let row: Option<(i64,)> = sqlx::query_as("SELECT id FROM runs WHERE source = ? AND name = ?")
            .bind(run.source.as_str())
            .bind(run.run.as_str())
            .fetch_optional(&mut *c)
            .await?;
        Ok(row.map(|r| r.0))
    }

    async fn rule_doc<T: DeserializeOwned>(c: &mut SqliteConnection, kind: &str, scope: &str) -> anyhow::Result<Option<T>> {
        let row: Option<(String,)> = sqlx::query_as("SELECT json(doc) FROM rules WHERE kind = ? AND scope = ?")
            .bind(kind)
            .bind(scope)
            .fetch_optional(&mut *c)
            .await?;
        row.map(|(s,)| parse_doc(&s)).transpose()
    }

    async fn series_data(c: &mut SqliteConnection, run: &RunRef, run_id: i64, name: &MetricName, q: &SeriesQuery) -> anyhow::Result<SeriesData> {
        let from = q.from.map(|t| t.as_microsecond()).unwrap_or(i64::MIN);
        let to = q.to.map(|t| t.as_microsecond()).unwrap_or(i64::MAX);
        let sid: Option<(i64,)> = sqlx::query_as("SELECT id FROM series WHERE run_id = ? AND name = ?")
            .bind(run_id)
            .bind(name.as_str())
            .fetch_optional(&mut *c)
            .await?;
        let empty_raw = || SeriesData::Raw { run: run.clone(), name: name.clone(), ts_us: vec![], n: vec![], step: vec![], value: vec![] };
        let Some((sid,)) = sid else { return Ok(empty_raw()) };
        let (raw_count,): (i64,) = sqlx::query_as("SELECT COUNT(*) FROM points WHERE series_id = ? AND ts_us >= ? AND ts_us <= ?")
            .bind(sid)
            .bind(from)
            .bind(to)
            .fetch_one(&mut *c)
            .await?;
        let max = q.max_points.max(1) as i64;
        let mut width = None;
        if raw_count > max {
            for w in BUCKET_WIDTHS.iter().rev() {
                let start = align(from, *w);
                let (n,): (i64,) = sqlx::query_as(
                    "SELECT COUNT(*) FROM buckets WHERE series_id = ? AND width_s = ? AND start_us >= ? AND start_us <= ?",
                )
                .bind(sid)
                .bind(*w)
                .bind(start)
                .bind(to)
                .fetch_one(&mut *c)
                .await?;
                if n >= max {
                    width = Some((*w, start));
                    break;
                }
            }
            if width.is_none() && raw_count > 20 * max {
                let w = BUCKET_WIDTHS[0];
                width = Some((w, align(from, w)));
            }
        }
        match width {
            None => {
                let rows = sqlx::query(
                    "SELECT ts_us, n, step, value, kind FROM points WHERE series_id = ? AND ts_us >= ? AND ts_us <= ? ORDER BY ts_us, n",
                )
                .bind(sid)
                .bind(from)
                .bind(to)
                .fetch_all(&mut *c)
                .await?;
                let (mut ts_us, mut ns, mut step, mut value) = (vec![], vec![], vec![], vec![]);
                for r in rows {
                    ts_us.push(r.try_get::<i64, _>(0)?);
                    ns.push(r.try_get::<i64, _>(1)? as u64);
                    step.push(r.try_get::<Option<f64>, _>(2)?);
                    value.push(row_to_value(r.try_get(3)?, r.try_get(4)?));
                }
                Ok(SeriesData::Raw { run: run.clone(), name: name.clone(), ts_us, n: ns, step, value })
            }
            Some((w, start)) => {
                let rows = sqlx::query(
                    "SELECT start_us, count, sum, min, max, last, last_kind, last_n, nonfinite FROM buckets \
                     WHERE series_id = ? AND width_s = ? AND start_us >= ? AND start_us <= ? ORDER BY start_us",
                )
                .bind(sid)
                .bind(w)
                .bind(start)
                .bind(to)
                .fetch_all(&mut *c)
                .await?;
                let nan = claudash_proto::ingest::Value::from_f64(f64::NAN);
                let (mut ts_us, mut count, mut min, mut max, mut avg, mut last, mut last_n) =
                    (vec![], vec![], vec![], vec![], vec![], vec![], vec![]);
                for r in rows {
                    let cnt: i64 = r.try_get(1)?;
                    let sum: f64 = r.try_get(2)?;
                    let nonfinite: i64 = r.try_get(8)?;
                    ts_us.push(r.try_get::<i64, _>(0)?);
                    count.push(cnt as u64);
                    min.push(r.try_get::<Option<f64>, _>(3)?.map(claudash_proto::ingest::Value::from_f64).unwrap_or(nan));
                    max.push(r.try_get::<Option<f64>, _>(4)?.map(claudash_proto::ingest::Value::from_f64).unwrap_or(nan));
                    let finite = cnt - nonfinite;
                    avg.push(if finite > 0 { claudash_proto::ingest::Value::from_f64(sum / finite as f64) } else { nan });
                    last.push(row_to_value(r.try_get(5)?, r.try_get(6)?));
                    last_n.push(r.try_get::<i64, _>(7)? as u64);
                }
                Ok(SeriesData::Buckets {
                    run: run.clone(),
                    name: name.clone(),
                    width: Duration::from_secs(w as u64),
                    ts_us,
                    count,
                    min,
                    max,
                    avg,
                    last,
                    last_n,
                })
            }
        }
    }
}

/// `claudash backup`: a consistent copy through a read-only connection, while
/// the server may be running.
pub async fn backup_file(db: &Path, dest: &Path) -> anyhow::Result<()> {
    anyhow::ensure!(db.exists(), "no database at {}", db.display());
    anyhow::ensure!(!dest.exists(), "{} already exists", dest.display());
    let mut c = SqliteConnectOptions::new()
        .filename(db)
        .read_only(true)
        .busy_timeout(std::time::Duration::from_secs(30))
        .connect()
        .await?;
    let dest_s = dest.to_str().ok_or_else(|| anyhow!("destination path is not UTF-8"))?;
    sqlx::query(&SqliteDialect.vacuum_into(dest_s)).execute(&mut c).await?;
    c.close().await?;
    Ok(())
}

#[async_trait::async_trait]
impl Store for SqliteStore {
    fn dialect(&self) -> &dyn Dialect {
        &self.dialect
    }

    async fn load(&self) -> StoreResult<Loaded> {
        let mut c = self.read.acquire().await?;
        let mut tx = c.begin().await?;
        let mut l = Loaded { instance_id: self.instance_id.clone(), ..Default::default() };
        for r in sqlx::query("SELECT id, source, name, owner_id, first_seen_us, last_seen_us, json(doc) FROM runs").fetch_all(&mut *tx).await? {
            let source: String = r.try_get(1)?;
            let name: String = r.try_get(2)?;
            l.runs.push(StoredRun {
                id: r.try_get::<i64, _>(0)? as u64,
                run: RunRef::new(Source::new(source)?, name.parse()?),
                owner_id: r.try_get::<Option<i64>, _>(3)?.map(|i| i as u64),
                first_seen_us: r.try_get(4)?,
                last_seen_us: r.try_get(5)?,
                doc: parse_doc(&r.try_get::<String, _>(6)?)?,
            });
        }
        for r in sqlx::query("SELECT id, run_id, name, json(doc) FROM series").fetch_all(&mut *tx).await? {
            l.series.push(StoredSeries {
                id: r.try_get::<i64, _>(0)? as u64,
                run_id: r.try_get::<i64, _>(1)? as u64,
                name: MetricName::new(r.try_get::<String, _>(2)?)?,
                doc: parse_doc::<SeriesDoc>(&r.try_get::<String, _>(3)?)?,
            });
        }
        let hwm: Vec<(String, i64)> = sqlx::query_as("SELECT relay, seq FROM relay_hwm").fetch_all(&mut *tx).await?;
        l.hwm = hwm.into_iter().map(|(r, s)| (r, s as u64)).collect();
        let rules: Vec<(String,)> = sqlx::query_as("SELECT json(doc) FROM rules WHERE kind = 'ingest'").fetch_all(&mut *tx).await?;
        l.ingest_rules = rules.iter().map(|(s,)| parse_doc(s)).collect::<anyhow::Result<_>>()?;
        let fields: Vec<(String, String, String)> = sqlx::query_as("SELECT source, field, json(doc) FROM fields").fetch_all(&mut *tx).await?;
        for (s, f, d) in fields {
            l.fields.push((Source::new(s)?, FieldName::new(f)?, parse_doc::<FieldDoc>(&d)?));
        }
        let res: Vec<(String, String)> = sqlx::query_as("SELECT name, json(doc) FROM resources").fetch_all(&mut *tx).await?;
        for (n, d) in res {
            l.resources.push((ResourceName::new(n)?, parse_doc::<ResourceDoc>(&d)?));
        }
        let leases: Vec<(String,)> =
            sqlx::query_as("SELECT json(doc) FROM leases WHERE state IN ('queued', 'granted')").fetch_all(&mut *tx).await?;
        l.leases = leases.iter().map(|(s,)| parse_doc::<LeaseDoc>(s)).collect::<anyhow::Result<_>>()?;
        let alerts: Vec<(String,)> =
            sqlx::query_as("SELECT json(doc) FROM alerts WHERE state != 'resolved'").fetch_all(&mut *tx).await?;
        l.alerts = alerts.iter().map(|(s,)| parse_doc::<AlertDoc>(s)).collect::<anyhow::Result<_>>()?;
        let projects: Vec<(String,)> = sqlx::query_as("SELECT json(doc) FROM projects").fetch_all(&mut *tx).await?;
        l.projects = projects.iter().map(|(s,)| parse_doc(s)).collect::<anyhow::Result<_>>()?;
        l.mutes = match get_meta(&mut tx, "mutes").await? {
            Some(v) => serde_json::from_value::<Vec<MuteDoc>>(v)?,
            None => vec![],
        };
        l.project_map = match get_meta(&mut tx, "project_map").await? {
            Some(v) => serde_json::from_value(v)?,
            None => Default::default(),
        };
        for (table, slot) in [("events", &mut l.max_event_id), ("alerts", &mut l.max_alert_id), ("leases", &mut l.max_lease_id)] {
            let (m,): (i64,) = sqlx::query_as(&format!("SELECT COALESCE(MAX(id), 0) FROM {table}")).fetch_one(&mut *tx).await?;
            *slot = m as u64;
        }
        Ok(l)
    }

    async fn commit(&self, ops: Vec<Op>) -> StoreResult<u64> {
        let mut c = self.write.acquire().await?;
        let mut tx = c.begin().await?;
        for op in ops {
            self.apply(&mut tx, op).await?;
        }
        let v = self.version.load(Ordering::SeqCst) + 1;
        put_meta(&mut tx, "version", &json!(v)).await?;
        tx.commit().await?;
        self.version.store(v, Ordering::SeqCst);
        Ok(v)
    }

    async fn version(&self) -> StoreResult<u64> {
        Ok(self.version.load(Ordering::SeqCst))
    }

    async fn runs(&self, filter: &RunFilter) -> StoreResult<Versioned<Vec<RunSummary>>> {
        let (sql, args, recheck) = runs_sql(&self.dialect, filter, DEFAULT_RUN_LIMIT).map_err(|e| anyhow!(BadRequest(e)))?;
        let mut c = self.read.acquire().await?;
        let mut tx = c.begin().await?;
        let v = read_version(&mut tx).await?;
        let rows = bind_args(sqlx::query(&sql), &args).fetch_all(&mut *tx).await?;
        let glob = filter.source.as_ref().map(|g| Glob::new(g.clone()));
        let limit = filter.limit.unwrap_or(DEFAULT_RUN_LIMIT) as usize;
        let mut out = Vec::new();
        for r in &rows {
            let (s, _) = run_from_row(r)?;
            if recheck
                && (glob.as_ref().is_some_and(|g| !g.matches(s.run.source.as_str()))
                    || !filter.attrs.iter().all(|a| attr_matches(&s.attrs, a)))
            {
                continue;
            }
            out.push(s);
            if out.len() >= limit {
                break;
            }
        }
        Ok((v, out))
    }

    async fn run_detail(&self, run: &RunRef) -> StoreResult<Versioned<Option<RunDetail>>> {
        let mut c = self.read.acquire().await?;
        let mut tx = c.begin().await?;
        let v = read_version(&mut tx).await?;
        let row = sqlx::query("SELECT id, source, name, first_seen_us, last_seen_us, json(doc) FROM runs WHERE source = ? AND name = ?")
            .bind(run.source.as_str())
            .bind(run.run.as_str())
            .fetch_optional(&mut *tx)
            .await?;
        let Some(row) = row else { return Ok((v, None)) };
        let (summary, _) = run_from_row(&row)?;
        let id = summary.id as i64;
        let mut series = Vec::new();
        let rows: Vec<(String, String)> =
            sqlx::query_as("SELECT name, json(doc) FROM series WHERE run_id = ? ORDER BY name").bind(id).fetch_all(&mut *tx).await?;
        for (name, doc) in rows {
            let d: SeriesDoc = parse_doc(&doc)?;
            series.push(SeriesInfo {
                run: run.clone(),
                name: MetricName::new(name)?,
                count: d.count,
                first: d.first,
                last: d.last,
                last_value: d.last_value,
            });
        }
        let mut children = Vec::new();
        for r in sqlx::query(
            "SELECT id, source, name, first_seen_us, last_seen_us, json(doc) FROM runs WHERE owner_id = ? ORDER BY first_seen_us, id",
        )
        .bind(id)
        .fetch_all(&mut *tx)
        .await?
        {
            children.push(run_from_row(&r)?.0);
        }
        let up: Vec<(String, String)> = sqlx::query_as(
            "WITH RECURSIVE up(id, depth) AS (\
               SELECT owner_id, 1 FROM runs WHERE id = ? AND owner_id IS NOT NULL \
               UNION ALL SELECT r.owner_id, up.depth + 1 FROM runs r JOIN up ON r.id = up.id \
               WHERE r.owner_id IS NOT NULL AND up.depth < 64) \
             SELECT runs.source, runs.name FROM up JOIN runs ON runs.id = up.id ORDER BY up.depth",
        )
        .bind(id)
        .fetch_all(&mut *tx)
        .await?;
        let ancestors = up.into_iter().map(|(s, n)| Ok(RunRef::new(Source::new(s)?, n.parse()?))).collect::<anyhow::Result<_>>()?;
        Ok((v, Some(RunDetail { summary, series, children, ancestors })))
    }

    async fn series(&self, q: &SeriesQuery) -> StoreResult<Versioned<Vec<SeriesData>>> {
        let mut c = self.read.acquire().await?;
        let mut tx = c.begin().await?;
        let v = read_version(&mut tx).await?;
        let run_id = Self::run_id(&mut tx, &q.run).await?.ok_or_else(|| anyhow!(NotFound(format!("no run {}", q.run))))?;
        let mut out = Vec::new();
        for name in &q.names {
            out.push(Self::series_data(&mut tx, &q.run, run_id, name, q).await?);
        }
        Ok((v, out))
    }

    async fn events(&self, q: &EventQuery) -> StoreResult<Versioned<Vec<EventView>>> {
        let mut c = self.read.acquire().await?;
        let mut tx = c.begin().await?;
        let v = read_version(&mut tx).await?;
        if let Some(run) = &q.run {
            Self::run_id(&mut tx, run).await?.ok_or_else(|| anyhow!(NotFound(format!("no run {run}"))))?;
        }
        let (sql, args, recheck) = super::dialect::events_sql(&self.dialect, q);
        let rows = bind_args(sqlx::query(&sql), &args).fetch_all(&mut *tx).await?;
        let glob = q.source.as_ref().map(|g| Glob::new(g.clone()));
        let mut out = Vec::new();
        for r in rows {
            let source: String = r.try_get(3)?;
            if recheck && glob.as_ref().is_some_and(|g| !g.matches(&source)) {
                continue;
            }
            let run = RunRef::new(Source::new(source)?, r.try_get::<String, _>(4)?.parse()?);
            let event: Event = parse_doc(&r.try_get::<String, _>(2)?)?;
            out.push(EventView { run, ts: from_us(r.try_get(0)?), level: level_from_int(r.try_get(1)?), event });
        }
        Ok((v, out))
    }

    async fn alerts(&self, open_only: bool) -> StoreResult<Versioned<Vec<AlertView>>> {
        let mut c = self.read.acquire().await?;
        let mut tx = c.begin().await?;
        let v = read_version(&mut tx).await?;
        let sql = if open_only {
            "SELECT json(doc) FROM alerts WHERE state != 'resolved' ORDER BY id DESC LIMIT ?"
        } else {
            "SELECT json(doc) FROM alerts ORDER BY id DESC LIMIT ?"
        };
        let rows: Vec<(String,)> = sqlx::query_as(sql).bind(MAX_ALERTS).fetch_all(&mut *tx).await?;
        let out = rows.iter().map(|(s,)| parse_doc::<AlertDoc>(s).map(|a| a.view())).collect::<anyhow::Result<_>>()?;
        Ok((v, out))
    }

    async fn resources(&self) -> StoreResult<Versioned<Vec<ResourceView>>> {
        let mut c = self.read.acquire().await?;
        let mut tx = c.begin().await?;
        let v = read_version(&mut tx).await?;
        let res: Vec<(String, String)> = sqlx::query_as("SELECT name, json(doc) FROM resources ORDER BY name").fetch_all(&mut *tx).await?;
        let leases: Vec<(String,)> = sqlx::query_as("SELECT json(doc) FROM leases WHERE state IN ('queued', 'granted') ORDER BY id")
            .fetch_all(&mut *tx)
            .await?;
        let leases: Vec<LeaseDoc> = leases.iter().map(|(s,)| parse_doc(s)).collect::<anyhow::Result<_>>()?;
        let mut out = Vec::new();
        for (name, doc) in res {
            let d: ResourceDoc = parse_doc(&doc)?;
            let name = ResourceName::new(name)?;
            let mut holders: Vec<&LeaseDoc> = leases.iter().filter(|l| l.resource == name && l.phase == LeasePhase::Granted).collect();
            holders.sort_by_key(|l| l.fence);
            let mut queue: Vec<&LeaseDoc> = leases.iter().filter(|l| l.resource == name && l.phase == LeasePhase::Queued).collect();
            queue.sort_by_key(|l| l.position);
            out.push(ResourceView {
                name,
                capacity: d.capacity,
                holders: holders.into_iter().map(lease_view).collect(),
                queue: queue.into_iter().map(lease_view).collect(),
            });
        }
        Ok((v, out))
    }

    async fn lease(&self, id: u64) -> StoreResult<Versioned<Option<LeaseView>>> {
        let mut c = self.read.acquire().await?;
        let mut tx = c.begin().await?;
        let v = read_version(&mut tx).await?;
        let row: Option<(String,)> = sqlx::query_as("SELECT json(doc) FROM leases WHERE id = ?").bind(id as i64).fetch_optional(&mut *tx).await?;
        let lease = row.map(|(s,)| parse_doc::<LeaseDoc>(&s).map(|l| lease_view(&l))).transpose()?;
        Ok((v, lease))
    }

    async fn fields(&self, source: &Source) -> StoreResult<Versioned<(Vec<(FieldName, FieldDoc)>, Option<IngestRules>)>> {
        let mut c = self.read.acquire().await?;
        let mut tx = c.begin().await?;
        let v = read_version(&mut tx).await?;
        let rows: Vec<(String, String)> = sqlx::query_as("SELECT field, json(doc) FROM fields WHERE source = ? ORDER BY field")
            .bind(source.as_str())
            .fetch_all(&mut *tx)
            .await?;
        let fields = rows
            .into_iter()
            .map(|(f, d)| Ok((FieldName::new(f)?, parse_doc::<FieldDoc>(&d)?)))
            .collect::<anyhow::Result<_>>()?;
        let rules = Self::rule_doc(&mut tx, "ingest", source.as_str()).await?;
        Ok((v, (fields, rules)))
    }

    async fn ingest_rules(&self, source: &Source) -> StoreResult<Versioned<Option<IngestRules>>> {
        let mut c = self.read.acquire().await?;
        let mut tx = c.begin().await?;
        let v = read_version(&mut tx).await?;
        Ok((v, Self::rule_doc(&mut tx, "ingest", source.as_str()).await?))
    }

    async fn views(&self, scope: Option<&ViewScope>) -> StoreResult<Versioned<Vec<View>>> {
        let mut c = self.read.acquire().await?;
        let mut tx = c.begin().await?;
        let v = read_version(&mut tx).await?;
        let mut out = Vec::new();
        match scope {
            None => {
                let rows: Vec<(String,)> =
                    sqlx::query_as("SELECT json(doc) FROM rules WHERE kind = 'view' ORDER BY scope").fetch_all(&mut *tx).await?;
                for (s,) in rows {
                    out.push(parse_doc(&s)?);
                }
            }
            Some(s) => {
                // A run's view comes with its source's view, which it overrides.
                if let ViewScope::Run { run } = s {
                    let src = ViewScope::Source { source: run.source.clone() };
                    out.extend(Self::rule_doc::<View>(&mut tx, "view", &scope_key(&src)).await?);
                }
                out.extend(Self::rule_doc::<View>(&mut tx, "view", &scope_key(s)).await?);
            }
        }
        Ok((v, out))
    }

    async fn mutes(&self) -> StoreResult<Versioned<Vec<MuteDoc>>> {
        let mut c = self.read.acquire().await?;
        let mut tx = c.begin().await?;
        let v = read_version(&mut tx).await?;
        let mutes = match get_meta(&mut tx, "mutes").await? {
            Some(m) => serde_json::from_value(m)?,
            None => vec![],
        };
        Ok((v, mutes))
    }

    async fn projects(
        &self,
    ) -> StoreResult<Versioned<(Vec<(String, crate::projects::RunRow)>, Vec<crate::docs::ProjectDoc>)>> {
        let mut c = self.read.acquire().await?;
        let mut tx = c.begin().await?;
        let v = read_version(&mut tx).await?;
        let sql = format!(
            "SELECT project, source, status, last_seen_us, {}, {}, archived, {}, doc ->> 'dismissed' FROM runs WHERE project IS NOT NULL",
            self.dialect.attr_text(&[claudash_proto::api::attrs::PROJECT_ROOT.to_owned()]),
            self.dialect.attr_text(&[claudash_proto::api::attrs::PROJECT_NAME.to_owned()]),
            self.dialect.attr_text(&[claudash_proto::api::attrs::CLAUDE_TURN_ENDED.to_owned()]),
        );
        let mut rows = Vec::new();
        for r in sqlx::query(&sql).fetch_all(&mut *tx).await? {
            let status: String = r.try_get(2)?;
            let status: claudash_proto::api::RunStatus = serde_json::from_value(serde_json::Value::String(status))?;
            // ->> gives SQL values: a non-string attr isn't a root or a name.
            let text = |i: usize| r.try_get::<Option<String>, _>(i).ok().flatten().filter(|s| !s.is_empty());
            rows.push((
                r.try_get::<String, _>(0)?,
                crate::projects::RunRow {
                    source: Source::new(r.try_get::<String, _>(1)?)?,
                    status,
                    last_seen_us: r.try_get(3)?,
                    root: text(4),
                    name: text(5),
                    archived: r.try_get::<i64, _>(6)? != 0,
                    turn_ended: json_true(&r, 7),
                    dismissed: json_true(&r, 8),
                },
            ));
        }
        let settings: Vec<(String,)> = sqlx::query_as("SELECT json(doc) FROM projects").fetch_all(&mut *tx).await?;
        let settings = settings.iter().map(|(s,)| parse_doc(s)).collect::<anyhow::Result<_>>()?;
        Ok((v, (rows, settings)))
    }

    async fn purge_run(&self, run_id: RunId, batch: u32) -> StoreResult<u64> {
        let (id, batch) = (run_id as i64, batch.max(1) as i64);
        let mut deleted = 0;
        for sql in [
            "DELETE FROM points WHERE (series_id, ts_us, n) IN (SELECT series_id, ts_us, n FROM points \
             WHERE series_id IN (SELECT id FROM series WHERE run_id = ?) LIMIT ?)",
            "DELETE FROM buckets WHERE (series_id, width_s, start_us) IN (SELECT series_id, width_s, start_us FROM buckets \
             WHERE series_id IN (SELECT id FROM series WHERE run_id = ?) LIMIT ?)",
            "DELETE FROM events WHERE id IN (SELECT id FROM events WHERE run_id = ? LIMIT ?)",
        ] {
            deleted += sqlx::query(sql).bind(id).bind(batch).execute(&self.write).await?.rows_affected();
        }
        if deleted == 0 {
            // Points and buckets are gone: now the series rows.
            deleted += sqlx::query("DELETE FROM series WHERE run_id = ?").bind(id).execute(&self.write).await?.rows_affected();
        }
        Ok(deleted)
    }

    async fn orphan_run_ids(&self) -> StoreResult<Vec<RunId>> {
        let rows: Vec<(i64,)> = sqlx::query_as(
            "SELECT DISTINCT run_id FROM series WHERE NOT EXISTS (SELECT 1 FROM runs r WHERE r.id = series.run_id) \
             UNION SELECT DISTINCT run_id FROM events WHERE NOT EXISTS (SELECT 1 FROM runs r WHERE r.id = events.run_id)",
        )
        .fetch_all(&self.read)
        .await?;
        Ok(rows.into_iter().map(|(i,)| i as u64).collect())
    }

    async fn create_attr_index(&self, path: &[String]) -> StoreResult<()> {
        validate_attr_path(path).map_err(|e| anyhow!(BadRequest(e)))?;
        let mut c = self.write.acquire().await?;
        let mut list: Vec<AttrIndex> = match get_meta(&mut c, "attr_indexes").await? {
            Some(v) => serde_json::from_value(v)?,
            None => vec![],
        };
        if list.iter().any(|i| i.path == path) {
            return Ok(());
        }
        let next = list.iter().filter_map(|i| i.name.strip_prefix("runs_attr_")?.parse::<u64>().ok()).max().unwrap_or(0) + 1;
        let name = format!("runs_attr_{next}");
        let ddl = self.dialect.create_expr_index(&name, "runs", &self.dialect.attr_text(path));
        let mut tx = c.begin().await?;
        sqlx::query(&ddl).execute(&mut *tx).await?;
        list.push(AttrIndex { name, path: path.to_vec() });
        put_meta(&mut tx, "attr_indexes", &serde_json::to_value(&list)?).await?;
        tx.commit().await?;
        Ok(())
    }

    async fn drop_attr_index(&self, path: &[String]) -> StoreResult<bool> {
        validate_attr_path(path).map_err(|e| anyhow!(BadRequest(e)))?;
        let mut c = self.write.acquire().await?;
        let mut list: Vec<AttrIndex> = match get_meta(&mut c, "attr_indexes").await? {
            Some(v) => serde_json::from_value(v)?,
            None => vec![],
        };
        let Some(pos) = list.iter().position(|i| i.path == path) else { return Ok(false) };
        let idx = list.remove(pos);
        let mut tx = c.begin().await?;
        sqlx::query(&format!("DROP INDEX IF EXISTS {}", idx.name)).execute(&mut *tx).await?;
        put_meta(&mut tx, "attr_indexes", &serde_json::to_value(&list)?).await?;
        tx.commit().await?;
        Ok(true)
    }

    async fn attr_indexes(&self) -> StoreResult<Vec<Vec<String>>> {
        let mut c = self.read.acquire().await?;
        let list: Vec<AttrIndex> = match get_meta(&mut c, "attr_indexes").await? {
            Some(v) => serde_json::from_value(v)?,
            None => vec![],
        };
        Ok(list.into_iter().map(|i| i.path).collect())
    }

    async fn retention_pass(&self, cut: Cutoffs, batch: u32) -> StoreResult<u64> {
        let ids: Vec<(i64,)> = sqlx::query_as("SELECT id FROM series").fetch_all(&self.read).await?;
        let mut deleted = 0u64;
        for (sid,) in ids {
            let r = sqlx::query(
                "DELETE FROM points WHERE (series_id, ts_us, n) IN \
                 (SELECT series_id, ts_us, n FROM points WHERE series_id = ? AND ts_us < ? LIMIT ?)",
            )
            .bind(sid)
            .bind(cut.points_us)
            .bind(batch as i64)
            .execute(&self.write)
            .await?;
            deleted += r.rows_affected();
            for (w, cutoff) in [(10i64, cut.buckets_10s_us), (60, cut.buckets_1m_us)] {
                let r = sqlx::query(
                    "DELETE FROM buckets WHERE (series_id, width_s, start_us) IN \
                     (SELECT series_id, width_s, start_us FROM buckets WHERE series_id = ? AND width_s = ? AND start_us < ? LIMIT ?)",
                )
                .bind(sid)
                .bind(w)
                .bind(cutoff)
                .bind(batch as i64)
                .execute(&self.write)
                .await?;
                deleted += r.rows_affected();
            }
        }
        Ok(deleted)
    }

    async fn backup(&self, dest: &Path) -> StoreResult<()> {
        anyhow::ensure!(!dest.exists(), "{} already exists", dest.display());
        let dest_s = dest.to_str().ok_or_else(|| anyhow!("destination path is not UTF-8"))?;
        sqlx::query(&self.dialect.vacuum_into(dest_s)).execute(&self.read).await?;
        Ok(())
    }
}

/// A store error the API reports as `bad_request`.
#[derive(Debug, thiserror::Error)]
#[error("{0}")]
pub struct BadRequest(pub String);

/// A store error the API reports as `not_found`.
#[derive(Debug, thiserror::Error)]
#[error("{0}")]
pub struct NotFound(pub String);

#[cfg(test)]
mod tests {
    use super::*;
    use crate::docs::RunDoc;
    use crate::store::{BucketDelta, PointRow};
    use claudash_proto::api::{AttrFilter, AttrOp, RunStatus};
    use claudash_proto::ingest::{ReportedState, Value};

    fn doc(attrs: serde_json::Value, owner: Option<&str>) -> RunDoc {
        let t: jiff::Timestamp = "2026-11-23T10:00:00Z".parse().unwrap();
        RunDoc {
            title: None,
            owner: owner.map(|o| o.parse().unwrap()),
            status: RunStatus::Running,
            status_since: t,
            reason: None,
            n: 0,
            attrs: attrs.as_object().unwrap().clone(),
            latest: Default::default(),
            reported: ReportedState::Running,
            last_activity: t,
            alive: None,
            expect: None,
            silent_after: None,
            heartbeat_seen: false,
            implicit: false,
            lease_only: false,
            archived_at: None,
            user_title: None,
            dismissed: false,
            lock: None,
            waiting_on: None,
            other_owners: vec![],
            project: None,
            archived_self: false,
            archived: false,
        }
    }

    fn run_op(id: u64, name: &str, owner: Option<(u64, &str)>, attrs: serde_json::Value, first: i64) -> Op {
        Op::UpsertRun {
            id,
            run: name.parse().unwrap(),
            owner_id: owner.map(|o| o.0),
            first_seen_us: first,
            last_seen_us: first,
            doc: Box::new(doc(attrs, owner.map(|o| o.1))),
        }
    }

    async fn store() -> (tempfile::TempDir, SqliteStore) {
        let dir = tempfile::tempdir().unwrap();
        let s = SqliteStore::open(&dir.path().join("claudash.db")).await.unwrap();
        (dir, s)
    }

    #[tokio::test]
    async fn runs_tree_attrs_and_indexes() {
        let (_dir, s) = store().await;
        let v = s
            .commit(vec![
                run_op(1, "claude-code/root", None, serde_json::json!({}), 1),
                run_op(2, "train-seg/a", Some((1, "claude-code/root")), serde_json::json!({"opt": {"lr": 0.001}, "gpu": "0"}), 2),
                run_op(3, "train-seg/b", Some((2, "train-seg/a")), serde_json::json!({"opt": {"lr": 0.1}}), 3),
                run_op(4, "other/c", None, serde_json::json!({"opt": {"lr": "0.001"}}), 4),
            ])
            .await
            .unwrap();
        assert_eq!(v, 1);
        let refs = |runs: Vec<RunSummary>| runs.into_iter().map(|r| r.run.to_string()).collect::<Vec<_>>();
        let (rv, all) = s.runs(&RunFilter::default()).await.unwrap();
        assert_eq!(rv, 1);
        assert_eq!(refs(all), ["other/c", "train-seg/b", "train-seg/a", "claude-code/root"]);
        let f = RunFilter { descendants_of: Some("claude-code/root".parse().unwrap()), ..Default::default() };
        assert_eq!(refs(s.runs(&f).await.unwrap().1), ["train-seg/b", "train-seg/a"]);
        let f = RunFilter { owner: Some("claude-code/root".parse().unwrap()), ..Default::default() };
        assert_eq!(refs(s.runs(&f).await.unwrap().1), ["train-seg/a"]);
        let f = RunFilter { source: Some("train-*".into()), limit: Some(1), ..Default::default() };
        assert_eq!(refs(s.runs(&f).await.unwrap().1), ["train-seg/b"]);
        let lt = AttrFilter { path: vec!["opt".into(), "lr".into()], op: AttrOp::Lt, value: serde_json::json!(0.01) };
        let f = RunFilter { attrs: vec![lt.clone()], ..Default::default() };
        assert_eq!(refs(s.runs(&f).await.unwrap().1), ["train-seg/a"], "the string \"0.001\" is not a number");
        let ex = AttrFilter { path: vec!["gpu".into()], op: AttrOp::Exists, value: serde_json::Value::Null };
        assert_eq!(refs(s.runs(&RunFilter { attrs: vec![ex], ..Default::default() }).await.unwrap().1), ["train-seg/a"]);
        let f = RunFilter { started_after: Some(from_us(2)), started_before: Some(from_us(4)), ..Default::default() };
        assert_eq!(refs(s.runs(&f).await.unwrap().1), ["train-seg/b"]);

        // Expression index on an attr path, used by the planner.
        let path = vec!["opt".to_owned(), "lr".to_owned()];
        s.create_attr_index(&path).await.unwrap();
        s.create_attr_index(&path).await.unwrap();
        assert_eq!(s.attr_indexes().await.unwrap(), vec![path.clone()]);
        let mut c = s.read.acquire().await.unwrap();
        // EXPLAIN doesn't start a transaction, so it can't notice a schema
        // change on a pooled connection; a real query first refreshes it.
        sqlx::query("SELECT COUNT(*) FROM runs").fetch_one(&mut *c).await.unwrap();
        let plan: Vec<(i64, i64, i64, String)> =
            sqlx::query_as("EXPLAIN QUERY PLAN SELECT id FROM runs WHERE doc -> 'attrs' -> 'opt' ->> 'lr' < 0.01")
                .fetch_all(&mut *c)
                .await
                .unwrap();
        assert!(plan.iter().any(|p| p.3.contains("runs_attr_1")), "{plan:?}");
        drop(c);
        assert_eq!(refs(s.runs(&RunFilter { attrs: vec![lt], ..Default::default() }).await.unwrap().1), ["train-seg/a"]);
        assert!(s.drop_attr_index(&path).await.unwrap());
        assert!(!s.drop_attr_index(&path).await.unwrap());
        assert!(s.create_attr_index(&["a'b".to_owned()]).await.is_err());

        let (_, d) = s.run_detail(&"train-seg/b".parse().unwrap()).await.unwrap();
        let d = d.unwrap();
        assert_eq!(d.ancestors.iter().map(|r| r.to_string()).collect::<Vec<_>>(), ["train-seg/a", "claude-code/root"]);
        let (_, d) = s.run_detail(&"claude-code/root".parse().unwrap()).await.unwrap();
        assert_eq!(d.unwrap().children.len(), 1);
    }

    #[tokio::test]
    async fn points_buckets_and_series_shapes() {
        let (_dir, s) = store().await;
        let run: RunRef = "t/a".parse().unwrap();
        let name = MetricName::new("loss").unwrap();
        let mut points = Vec::new();
        for i in 0..100u64 {
            let v = if i == 50 { f64::NAN } else { i as f64 };
            points.push(PointRow { series_id: 1, ts_us: i as i64 * 1_000_000, n: i, step: None, value: Value::from_f64(v) });
        }
        let mut buckets: Vec<BucketDelta> = Vec::new();
        for p in &points {
            for w in BUCKET_WIDTHS {
                match buckets.iter_mut().find(|b| b.width_s == w && b.start_us == p.ts_us.div_euclid(w * 1_000_000) * w * 1_000_000) {
                    Some(b) => b.add(p),
                    None => buckets.push(BucketDelta::new(1, w, p)),
                }
            }
        }
        let t0 = from_us(0);
        // Split the bucket deltas over two commits to exercise the upsert merge.
        let (b1, b2) = buckets.split_at(buckets.len() / 2);
        s.commit(vec![
            run_op(1, "t/a", None, serde_json::json!({}), 0),
            Op::UpsertSeries { id: 1, run_id: 1, name: name.clone(), doc: SeriesDoc { count: 100, first: t0, last: t0, last_value: Value::Num(99.0) } },
            Op::Points(points),
            Op::Buckets(b1.to_vec()),
        ])
        .await
        .unwrap();
        s.commit(vec![Op::Buckets(b2.to_vec())]).await.unwrap();
        let q = |max| SeriesQuery { run: run.clone(), names: vec![name.clone()], from: None, to: None, max_points: max };
        let (_, raw) = s.series(&q(1500)).await.unwrap();
        let SeriesData::Raw { value, n, .. } = &raw[0] else { panic!("raw expected") };
        assert_eq!(value.len(), 100);
        assert!(value[50].as_f64().is_nan(), "NaN survives via the kind column");
        assert_eq!(n[99], 99);
        let (_, b) = s.series(&q(10)).await.unwrap();
        let SeriesData::Buckets { width, count, min, max, avg, last_n, .. } = &b[0] else { panic!("buckets expected") };
        assert_eq!(*width, Duration::from_secs(10));
        assert_eq!(count.len(), 10);
        assert_eq!(count.iter().sum::<u64>(), 100);
        assert_eq!(min[0], Value::Num(0.0));
        assert_eq!(max[0], Value::Num(9.0));
        assert_eq!(avg[0], Value::Num(4.5));
        assert_eq!(avg[5], Value::Num((51 + 52 + 53 + 54 + 55 + 56 + 57 + 58 + 59) as f64 / 9.0), "NaN left out of the average");
        assert_eq!(last_n[9], 99);
        let (_, d) = s.run_detail(&run).await.unwrap();
        assert_eq!(d.unwrap().series[0].count, 100);

        let deleted = s
            .retention_pass(Cutoffs { points_us: 50_000_000, buckets_10s_us: 50_000_000, buckets_1m_us: 0 }, 1000)
            .await
            .unwrap();
        assert_eq!(deleted, 50 + 5);
        let (_, raw) = s.series(&q(1500)).await.unwrap();
        let SeriesData::Raw { value, .. } = &raw[0] else { panic!() };
        assert_eq!(value.len(), 50);
    }

    #[tokio::test]
    async fn cross_run_events_are_fast_and_purge_is_batched() {
        let (_dir, s) = store().await;
        let mut ops = Vec::new();
        for i in 0..20u64 {
            let mut op = run_op(i + 1, &format!("src{}/r{i}", i % 4), None, serde_json::json!({}), i as i64);
            if let Op::UpsertRun { doc, .. } = &mut op {
                doc.project = Some(format!("proj{}", i % 2));
            }
            ops.push(op);
        }
        for e in 0..10_000u64 {
            let msg = if e % 1000 == 0 { format!("line {e} NEEDLE here") } else { format!("line {e} hay") };
            ops.push(Op::InsertEvent {
                id: e + 1,
                run_id: e % 20 + 1,
                ts_us: e as i64 * 1000,
                level: 2,
                name: Some("log".into()),
                doc: serde_json::json!({"name": "log", "msg": msg}),
            });
        }
        s.commit(ops).await.unwrap();
        let q = |v: serde_json::Value| serde_json::from_value::<EventQuery>(v).unwrap();
        let t = std::time::Instant::now();
        let (_, tail) = s.events(&q(serde_json::json!({}))).await.unwrap();
        let (_, hits) = s.events(&q(serde_json::json!({"text": "needle", "project": "proj0"}))).await.unwrap();
        let (_, src) = s.events(&q(serde_json::json!({"source": "src1*", "limit": 50}))).await.unwrap();
        let (_, one) = s.events(&q(serde_json::json!({"run": "src3/r3", "limit": 5}))).await.unwrap();
        let elapsed = t.elapsed();
        assert_eq!(tail.len(), 200);
        assert_eq!(tail[0].event.msg.as_deref(), Some("line 9999 hay"), "newest first");
        assert_eq!(hits.len(), 10, "every 1000th event, all on even runs (proj0)");
        assert!(src.iter().all(|e| e.run.source.as_str() == "src1") && src.len() == 50);
        assert!(one.iter().all(|e| e.run.to_string() == "src3/r3") && one.len() == 5);
        assert!(elapsed < std::time::Duration::from_secs(2), "four queries over 10k events took {elapsed:?}");

        // Delete run 1: its row goes now, the rest in batches.
        let p = PointRow { series_id: 1, ts_us: 0, n: 0, step: None, value: Value::Num(1.0) };
        s.commit(vec![
            Op::UpsertSeries {
                id: 1,
                run_id: 1,
                name: MetricName::new("x").unwrap(),
                doc: SeriesDoc { count: 1, first: from_us(0), last: from_us(0), last_value: Value::Num(1.0) },
            },
            Op::Points(vec![p.clone()]),
            Op::Buckets(vec![BucketDelta::new(1, 10, &p)]),
            Op::DeleteRun { id: 1 },
        ])
        .await
        .unwrap();
        assert_eq!(s.orphan_run_ids().await.unwrap(), vec![1]);
        let mut passes = 0;
        while s.purge_run(1, 100).await.unwrap() > 0 {
            passes += 1;
        }
        assert!(passes >= 5, "500 events in batches of 100, then the series row ({passes} passes)");
        assert!(s.orphan_run_ids().await.unwrap().is_empty());
        let (_, rest) = s.events(&q(serde_json::json!({"limit": 10000}))).await.unwrap();
        assert_eq!(rest.len(), 9500);
    }

    #[tokio::test]
    async fn colliding_points_move_forward() {
        let (_dir, s) = store().await;
        let p = PointRow { series_id: 1, ts_us: 5, n: 0, step: None, value: Value::Num(1.0) };
        s.commit(vec![
            run_op(1, "t/a", None, serde_json::json!({}), 0),
            Op::UpsertSeries {
                id: 1,
                run_id: 1,
                name: MetricName::new("x").unwrap(),
                doc: SeriesDoc { count: 3, first: from_us(5), last: from_us(5), last_value: Value::Num(1.0) },
            },
            Op::Points(vec![p.clone(), p.clone()]),
        ])
        .await
        .unwrap();
        s.commit(vec![Op::Points(vec![p])]).await.unwrap();
        let q = SeriesQuery { run: "t/a".parse().unwrap(), names: vec![MetricName::new("x").unwrap()], from: None, to: None, max_points: 1500 };
        let (_, d) = s.series(&q).await.unwrap();
        let SeriesData::Raw { ts_us, .. } = &d[0] else { panic!() };
        assert_eq!(ts_us, &[5, 6, 7], "nothing dropped");
    }

    #[tokio::test]
    async fn version_snapshots_and_reopen() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("claudash.db");
        let id = {
            let s = SqliteStore::open(&path).await.unwrap();
            s.commit(vec![run_op(1, "t/a", None, serde_json::json!({}), 0)]).await.unwrap();
            s.commit(vec![Op::SetHwm { relay: "r1".into(), seq: 7 }]).await.unwrap();
            let id = s.instance_id().to_owned();
            s.backup(&dir.path().join("b.db")).await.unwrap();
            s.close().await;
            id
        };
        let s = SqliteStore::open(&path).await.unwrap();
        assert_eq!(s.instance_id(), id);
        assert_eq!(s.version().await.unwrap(), 2);
        let l = s.load().await.unwrap();
        assert_eq!(l.runs.len(), 1);
        assert_eq!(l.hwm, vec![("r1".to_owned(), 7)]);
        s.close().await;
        backup_file(&path, &dir.path().join("c.db")).await.unwrap();
        assert!(backup_file(&path, &dir.path().join("c.db")).await.is_err(), "won't overwrite");
        let b = SqliteStore::open(&dir.path().join("c.db")).await.unwrap();
        assert_eq!(b.load().await.unwrap().runs.len(), 1);
    }
}
