//! SQL differences between database engines. Only SQLite is implemented;
//! a Postgres dialect would implement the same trait (placeholders `$n`,
//! `jsonb`, `double precision`) and pass the same tests.

use super::validate_attr_path;
use crate::docs::status_str;
use claudash_proto::api::{ArchivedFilter, AttrOp, EventQuery, RunFilter, RunStatus};

/// A bound SQL parameter.
#[derive(Debug, Clone, PartialEq)]
pub enum Arg {
  I(i64),
  F(f64),
  T(String),
}

pub trait Dialect: Send + Sync {
  /// Rewrite `?` placeholders to the engine's style.
  fn placeholders(&self, sql: &str) -> String;
  /// Column type for JSON documents.
  fn doc_type(&self) -> &'static str;
  /// Expression to bind a JSON text parameter into a document column.
  fn doc_in(&self) -> &'static str;
  /// Expression reading a document column back as JSON text.
  fn doc_out(&self, col: &str) -> String;
  /// A 64-bit float type for CAST.
  fn float_type(&self) -> &'static str;
  /// Table option for tables with a composite primary key.
  fn without_rowid(&self) -> &'static str;
  /// `doc -> 'attrs' -> 'a' ->> 'b'`: the value at `path` as SQL scalar.
  /// The path must have passed [`validate_attr_path`].
  fn attr_text(&self, path: &[String]) -> String {
    let (last, init) = path.split_last().expect("non-empty path");
    let mut s = String::from("doc -> 'attrs'");
    for k in init {
      s.push_str(&format!(" -> '{k}'"));
    }
    s.push_str(&format!(" ->> '{last}'"));
    s
  }
  /// `doc -> 'attrs' -> 'a' -> 'b'`: the JSON at `path` (for existence).
  fn attr_json(&self, path: &[String]) -> String {
    let mut s = String::from("doc -> 'attrs'");
    for k in path {
      s.push_str(&format!(" -> '{k}'"));
    }
    s
  }
  /// DDL for an expression index (Postgres needs the double parentheses;
  /// SQLite accepts them).
  fn create_expr_index(&self, name: &str, table: &str, expr: &str) -> String {
    format!("CREATE INDEX IF NOT EXISTS {name} ON {table} (({expr}))")
  }
  fn vacuum_into(&self, dest: &str) -> String;
  /// DML that renames run attr `old` to `new` in every run that has it.
  fn rename_run_attr(&self, old: &str, new: &str) -> String;
  /// Like [`Dialect::rename_run_attr`], with the new value a SQL
  /// expression made by `value` from the old value's text expression.
  fn rename_run_attr_with(&self, old: &str, new: &str, value: &dyn Fn(&str) -> String) -> String;
  /// DML that sets run attr `key` to the JSON literal `json` in the runs
  /// matching `cond` that don't have it.
  fn default_run_attr(&self, key: &str, json: &str, cond: &str) -> String;
  /// DML that ends every open lease and clears the lock shown on every run.
  fn end_all_leases(&self) -> String;
}

pub struct SqliteDialect;

impl Dialect for SqliteDialect {
  fn placeholders(&self, sql: &str) -> String {
    sql.to_owned()
  }
  fn doc_type(&self) -> &'static str {
    "BLOB"
  }
  fn doc_in(&self) -> &'static str {
    "jsonb(?)"
  }
  fn doc_out(&self, col: &str) -> String {
    format!("json({col})")
  }
  fn float_type(&self) -> &'static str {
    "REAL"
  }
  fn without_rowid(&self) -> &'static str {
    " WITHOUT ROWID"
  }
  fn vacuum_into(&self, dest: &str) -> String {
    format!("VACUUM INTO '{}'", dest.replace('\'', "''"))
  }
  fn rename_run_attr(&self, old: &str, new: &str) -> String {
    format!(
      "UPDATE runs SET doc = jsonb_set(jsonb_remove(doc, '$.attrs.{old}'), '$.attrs.{new}', doc -> '$.attrs.{old}') \
       WHERE doc -> '$.attrs.{old}' IS NOT NULL;"
    )
  }
  fn rename_run_attr_with(&self, old: &str, new: &str, value: &dyn Fn(&str) -> String) -> String {
    let v = value(&format!("(doc ->> '$.attrs.{old}')"));
    format!(
      "UPDATE runs SET doc = jsonb_set(jsonb_remove(doc, '$.attrs.{old}'), '$.attrs.{new}', {v})        WHERE doc -> '$.attrs.{old}' IS NOT NULL;"
    )
  }
  fn default_run_attr(&self, key: &str, json: &str, cond: &str) -> String {
    format!("UPDATE runs SET doc = jsonb_set(doc, '$.attrs.{key}', json('{json}')) WHERE ({cond}) AND doc -> '$.attrs.{key}' IS NULL;")
  }
  fn end_all_leases(&self) -> String {
    "UPDATE leases SET state = 'expired', doc = jsonb_set(doc, '$.phase', 'expired') WHERE state IN ('queued', 'granted');
     UPDATE runs SET doc = jsonb_remove(doc, '$.lock') WHERE doc -> '$.lock' IS NOT NULL;"
      .to_owned()
  }
}

/// `*`/`?` glob → SQL LIKE pattern with `\` escapes.
pub fn glob_to_like(glob: &str) -> String {
  let mut out = String::new();
  for c in glob.chars() {
    match c {
      '*' => out.push('%'),
      '?' => out.push('_'),
      '%' | '_' | '\\' => {
        out.push('\\');
        out.push(c);
      }
      c => out.push(c),
    }
  }
  out
}

fn push_archived(sql: &mut String, col: &str, f: ArchivedFilter) {
  match f {
    ArchivedFilter::Exclude => sql.push_str(&format!(" AND {col} = 0")),
    ArchivedFilter::Only => sql.push_str(&format!(" AND {col} = 1")),
    ArchivedFilter::Include => {}
  }
}

/// `%`, `_` and `\` escaped for a LIKE pattern with `ESCAPE '\'`.
pub fn like_escape(s: &str) -> String {
  let mut out = String::new();
  for c in s.chars() {
    if matches!(c, '%' | '_' | '\\') {
      out.push('\\');
    }
    out.push(c);
  }
  out
}

/// The SQL for `Query::Events`: one run (optionally with descendants) or
/// all runs, newest first. Columns: ts_us, level, doc, source, name.
/// Returns whether rows need the exact source-glob check in Rust.
pub fn events_sql(d: &dyn Dialect, q: &EventQuery) -> (String, Vec<Arg>, bool) {
  let mut sql = String::new();
  let mut args = Vec::new();
  let mut recheck = false;
  if let (Some(run), true) = (&q.run, q.descendants) {
    sql.push_str(
      "WITH RECURSIVE sub(id) AS (SELECT id FROM runs WHERE source = ? AND name = ? \
             UNION SELECT r.id FROM runs r JOIN sub ON r.owner_id = sub.id) ",
    );
    args.push(Arg::T(run.source.to_string()));
    args.push(Arg::T(run.run.to_string()));
  }
  sql.push_str(&format!(
    "SELECT e.ts_us, e.level, {}, r.source, r.name FROM events e JOIN runs r ON r.id = e.run_id WHERE 1 = 1",
    d.doc_out("e.doc")
  ));
  match (&q.run, q.descendants) {
    (Some(_), true) => sql.push_str(" AND e.run_id IN (SELECT id FROM sub)"),
    (Some(run), false) => {
      sql.push_str(" AND r.source = ? AND r.name = ?");
      args.push(Arg::T(run.source.to_string()));
      args.push(Arg::T(run.run.to_string()));
    }
    (None, _) => {}
  }
  if let Some(p) = &q.project {
    sql.push_str(" AND r.project = ?");
    args.push(Arg::T(p.clone()));
  }
  if let Some(g) = &q.source {
    if g.contains(['*', '?']) {
      sql.push_str(" AND r.source LIKE ? ESCAPE '\\'");
      args.push(Arg::T(glob_to_like(g)));
      recheck = true;
    } else {
      sql.push_str(" AND r.source = ?");
      args.push(Arg::T(g.clone()));
    }
  }
  push_archived(&mut sql, "r.archived", q.archived);
  if let Some(l) = q.min_level {
    sql.push_str(" AND e.level >= ?");
    args.push(Arg::I(crate::store::sqlite::event_level(l)));
  }
  if let Some(n) = &q.name {
    sql.push_str(" AND e.name = ?");
    args.push(Arg::T(n.clone()));
  }
  if let Some(b) = q.before {
    sql.push_str(" AND e.ts_us < ?");
    args.push(Arg::I(b.as_microsecond()));
  }
  if let Some(t) = q.text.as_ref().filter(|t| !t.is_empty()) {
    sql.push_str(" AND LOWER(e.doc ->> 'msg') LIKE LOWER(?) ESCAPE '\\'");
    args.push(Arg::T(format!("%{}%", like_escape(t))));
  }
  sql.push_str(" ORDER BY e.ts_us DESC, e.id DESC LIMIT ?");
  args.push(Arg::I(q.limit.min(10_000) as i64));
  (d.placeholders(&sql), args, recheck)
}

/// The SQL for `Query::Runs`. Returns the statement, its arguments, and
/// whether rows still need the exact check in Rust (attr filters and
/// source globs narrow in SQL but are decided by
/// [`super::attr_matches`] / the glob). When they do, no LIMIT is applied
/// in SQL.
pub fn runs_sql(d: &dyn Dialect, f: &RunFilter, default_limit: u32) -> Result<(String, Vec<Arg>, bool), String> {
  let mut args = Vec::new();
  let mut sql = String::new();
  let mut recheck = false;
  if let Some(root) = &f.descendants_of {
    sql.push_str(
      "WITH RECURSIVE sub(id) AS (SELECT id FROM runs WHERE owner_id = (SELECT id FROM runs WHERE source = ? AND name = ?) \
             UNION SELECT r.id FROM runs r JOIN sub ON r.owner_id = sub.id) ",
    );
    args.push(Arg::T(root.source.to_string()));
    args.push(Arg::T(root.run.to_string()));
  }
  sql.push_str(&format!("SELECT id, source, name, first_seen_us, last_seen_us, {} FROM runs WHERE 1 = 1", d.doc_out("doc")));
  if let Some(g) = &f.source {
    if g.contains(['*', '?']) {
      sql.push_str(" AND source LIKE ? ESCAPE '\\'");
      args.push(Arg::T(glob_to_like(g)));
      recheck = true;
    } else {
      sql.push_str(" AND source = ?");
      args.push(Arg::T(g.clone()));
    }
  }
  if let Some(o) = &f.owner {
    sql.push_str(" AND owner_id = (SELECT id FROM runs WHERE source = ? AND name = ?)");
    args.push(Arg::T(o.source.to_string()));
    args.push(Arg::T(o.run.to_string()));
  }
  if f.descendants_of.is_some() {
    sql.push_str(" AND id IN (SELECT id FROM sub)");
  }
  if !f.status.is_empty() {
    sql.push_str(" AND status IN (");
    for (i, s) in f.status.iter().enumerate() {
      sql.push_str(if i == 0 { "?" } else { ", ?" });
      args.push(Arg::T(status_str(*s).to_owned()));
    }
    sql.push(')');
  }
  if f.active {
    let fin: Vec<String> = RunStatus::ALL.into_iter().filter(|s| s.is_final()).map(|s| format!("'{}'", status_str(s))).collect();
    sql.push_str(&format!(" AND status NOT IN ({})", fin.join(", ")));
  }
  if f.needs_you {
    sql.push_str(" AND needs_you = 1");
  }
  if let Some(t) = f.started_after {
    sql.push_str(" AND first_seen_us > ?");
    args.push(Arg::I(t.as_microsecond()));
  }
  if let Some(t) = f.started_before {
    sql.push_str(" AND first_seen_us < ?");
    args.push(Arg::I(t.as_microsecond()));
  }
  if let Some(p) = &f.project {
    sql.push_str(" AND project = ?");
    args.push(Arg::T(p.clone()));
  }
  push_archived(&mut sql, "archived", f.archived);
  if let Some(t) = f.last_seen_after {
    sql.push_str(" AND last_seen_us > ?");
    args.push(Arg::I(t.as_microsecond()));
  }
  for a in &f.attrs {
    validate_attr_path(&a.path)?;
    recheck = true;
    let op = match a.op {
      AttrOp::Exists => {
        sql.push_str(&format!(" AND {} IS NOT NULL", d.attr_json(&a.path)));
        continue;
      }
      AttrOp::Eq => "=",
      AttrOp::Ne => "!=",
      AttrOp::Lt => "<",
      AttrOp::Le => "<=",
      AttrOp::Gt => ">",
      AttrOp::Ge => ">=",
    };
    let arg = match &a.value {
      serde_json::Value::Number(n) => n.as_f64().map(Arg::F),
      serde_json::Value::String(s) => Some(Arg::T(s.clone())),
      serde_json::Value::Bool(b) if matches!(a.op, AttrOp::Eq | AttrOp::Ne) => Some(Arg::I(*b as i64)),
      _ => None,
    };
    match arg {
      // SQL narrows; Rust decides (it also requires matching types).
      Some(arg) if a.op != AttrOp::Ne => {
        sql.push_str(&format!(" AND {} {op} ?", d.attr_text(&a.path)));
        args.push(arg);
      }
      _ => sql.push_str(&format!(" AND {} IS NOT NULL", d.attr_json(&a.path))),
    }
  }
  sql.push_str(" ORDER BY first_seen_us DESC, id DESC");
  if !recheck {
    sql.push_str(" LIMIT ?");
    args.push(Arg::I(f.limit.unwrap_or(default_limit) as i64));
  }
  Ok((d.placeholders(&sql), args, recheck))
}

#[cfg(test)]
mod tests {
  use super::*;
  use claudash_proto::api::AttrFilter;
  use serde_json::json;

  #[test]
  fn json_paths_use_single_keys() {
    let d = SqliteDialect;
    let p = vec!["opt".to_owned(), "lr".to_owned()];
    assert_eq!(d.attr_text(&p), "doc -> 'attrs' -> 'opt' ->> 'lr'");
    assert_eq!(d.attr_json(&p), "doc -> 'attrs' -> 'opt' -> 'lr'");
    assert_eq!(
      d.create_expr_index("i1", "runs", &d.attr_text(&p)),
      "CREATE INDEX IF NOT EXISTS i1 ON runs ((doc -> 'attrs' -> 'opt' ->> 'lr'))"
    );
    assert_eq!(d.vacuum_into("/tmp/it's.db"), "VACUUM INTO '/tmp/it''s.db'");
    assert_eq!(glob_to_like("train_*?%"), "train\\_%_\\%");
  }

  #[test]
  fn runs_sql_shapes() {
    let d = SqliteDialect;
    let f = RunFilter { source: Some("claude-code".into()), active: true, limit: Some(5), ..Default::default() };
    let (sql, args, recheck) = runs_sql(&d, &f, 500).unwrap();
    assert!(!recheck);
    assert!(sql.contains("source = ?") && sql.contains("NOT IN ('error', 'done')") && sql.ends_with("LIMIT ?"));
    assert!(sql.contains("archived = 0"), "archived runs are left out by default");
    assert_eq!(args, vec![Arg::T("claude-code".into()), Arg::I(5)]);

    let f = RunFilter {
      descendants_of: Some("claude-code/8c1e".parse().unwrap()),
      attrs: vec![AttrFilter { path: vec!["opt".into(), "lr".into()], op: AttrOp::Lt, value: json!(0.01) }],
      ..Default::default()
    };
    let (sql, args, recheck) = runs_sql(&d, &f, 500).unwrap();
    assert!(recheck);
    assert!(sql.starts_with("WITH RECURSIVE sub(id)"));
    assert!(sql.contains("doc -> 'attrs' -> 'opt' ->> 'lr' < ?"));
    assert!(!sql.contains("LIMIT"));
    assert_eq!(args.last(), Some(&Arg::F(0.01)));

    let bad =
      RunFilter { attrs: vec![AttrFilter { path: vec!["a'--".into()], op: AttrOp::Exists, value: json!(null) }], ..Default::default() };
    assert!(runs_sql(&d, &bad, 500).is_err());
  }
}
