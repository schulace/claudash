//! Embedded migrations, run at startup. Each entry is applied once, in
//! order; `meta.schema` records how many have run.

use super::Dialect;

/// The DDL of each migration, for a dialect.
pub fn migrations(d: &dyn Dialect) -> Vec<String> {
  let doc = d.doc_type();
  let float = d.float_type();
  let wr = d.without_rowid();
  vec![
    format!(
      r#"
CREATE TABLE runs (
    id BIGINT PRIMARY KEY,
    source TEXT NOT NULL,
    name TEXT NOT NULL,
    owner_id BIGINT,
    status TEXT NOT NULL,
    first_seen_us BIGINT NOT NULL,
    last_seen_us BIGINT NOT NULL,
    doc {doc} NOT NULL,
    UNIQUE (source, name)
);
CREATE INDEX runs_owner ON runs (owner_id);
CREATE INDEX runs_source_first ON runs (source, first_seen_us);
CREATE INDEX runs_status ON runs (status);
CREATE INDEX runs_first ON runs (first_seen_us);

CREATE TABLE series (
    id BIGINT PRIMARY KEY,
    run_id BIGINT NOT NULL,
    name TEXT NOT NULL,
    doc {doc} NOT NULL,
    UNIQUE (run_id, name)
);

CREATE TABLE points (
    series_id BIGINT NOT NULL,
    ts_us BIGINT NOT NULL,
    n BIGINT NOT NULL,
    step {float},
    value {float},
    kind SMALLINT NOT NULL,
    PRIMARY KEY (series_id, ts_us, n)
){wr};

CREATE TABLE buckets (
    series_id BIGINT NOT NULL,
    width_s INTEGER NOT NULL,
    start_us BIGINT NOT NULL,
    count BIGINT NOT NULL,
    sum {float} NOT NULL,
    min {float},
    max {float},
    last {float},
    last_kind SMALLINT NOT NULL,
    last_n BIGINT NOT NULL,
    nonfinite BIGINT NOT NULL,
    PRIMARY KEY (series_id, width_s, start_us)
){wr};

CREATE TABLE events (
    id BIGINT PRIMARY KEY,
    run_id BIGINT NOT NULL,
    ts_us BIGINT NOT NULL,
    level SMALLINT NOT NULL,
    name TEXT,
    doc {doc} NOT NULL
);
CREATE INDEX events_run_ts ON events (run_id, ts_us);
CREATE INDEX events_level_ts ON events (level, ts_us);

CREATE TABLE fields (
    source TEXT NOT NULL,
    field TEXT NOT NULL,
    doc {doc} NOT NULL,
    PRIMARY KEY (source, field)
);

CREATE TABLE rules (
    kind TEXT NOT NULL,
    scope TEXT NOT NULL,
    doc {doc} NOT NULL,
    PRIMARY KEY (kind, scope)
);

CREATE TABLE alerts (
    id BIGINT PRIMARY KEY,
    rule TEXT NOT NULL,
    run_id BIGINT NOT NULL,
    state TEXT NOT NULL,
    since_us BIGINT NOT NULL,
    doc {doc} NOT NULL
);
CREATE INDEX alerts_state ON alerts (state);
CREATE INDEX alerts_run ON alerts (run_id);

CREATE TABLE resources (
    name TEXT PRIMARY KEY,
    doc {doc} NOT NULL
);

CREATE TABLE leases (
    id BIGINT PRIMARY KEY,
    resource TEXT NOT NULL,
    holder_run_id BIGINT,
    state TEXT NOT NULL,
    priority INTEGER NOT NULL,
    fence BIGINT NOT NULL,
    requested_us BIGINT NOT NULL,
    expires_us BIGINT,
    doc {doc} NOT NULL
);
CREATE INDEX leases_queue ON leases (resource, state, priority, requested_us);

CREATE TABLE relay_hwm (
    relay TEXT PRIMARY KEY,
    seq BIGINT NOT NULL
);
"#
    ),
    // 2: RunFilter.last_seen_after
    "CREATE INDEX runs_last ON runs (last_seen_us);".to_owned(),
    // 3: projects (§7a)
    format!(
      "ALTER TABLE runs ADD COLUMN project TEXT;\n\
             CREATE INDEX runs_project ON runs (project);\n\
             CREATE TABLE projects (id TEXT PRIMARY KEY, doc {doc} NOT NULL);"
    ),
    // 4: archive (§7b), and the tail of the cross-run event log
    "ALTER TABLE runs ADD COLUMN archived SMALLINT NOT NULL DEFAULT 0;\n\
         CREATE INDEX runs_archived ON runs (archived);\n\
         CREATE INDEX runs_project_archived ON runs (project, archived);\n\
         CREATE INDEX events_ts ON events (ts_us);"
      .to_owned(),
    // 5: agent-neutral attrs (the Claude Code names came first), and the
    // agent marker on Claude Code runs from before it existed. The surface
    // was Claude Code's raw value; now it's the label the UI shows.
    [
      d.rename_run_attr("claude_url", "session_url"),
      d.rename_run_attr("claude_app_url", "app_url"),
      d.rename_run_attr_with("claude_surface", "surface", &|v| {
        format!("CASE WHEN {v} = 'remote_control' THEN 'remote control' WHEN {v} = 'cloud' THEN 'cloud' WHEN {v} LIKE '%desktop%' THEN 'desktop' ELSE 'cli' END")
      }),
      d.rename_run_attr("claude_title", "session_title"),
      d.rename_run_attr("claude_resume", "resume"),
      d.rename_run_attr("claude_turn_ended", "turn_ended"),
      d.default_run_attr("agent", "true", "source = 'claude-code'"),
    ]
    .join("\n"),
    // 6: "needs you" worked out by the server (§10), as a column so queries
    // can ask for it. The engine fills it in on its first pass after loading.
    "ALTER TABLE runs ADD COLUMN needs_you SMALLINT NOT NULL DEFAULT 0;\n\
         CREATE INDEX runs_needs_you ON runs (needs_you);"
      .to_owned(),
    // 7: alerting was removed; its table and the mutes go.
    "DROP TABLE IF EXISTS alerts;\n\
         DELETE FROM meta WHERE key = 'mutes';"
      .to_owned(),
    // 8: retention deletes by age across all series; without these it took
    // three statements per series (series_id leads both primary keys).
    "CREATE INDEX points_ts ON points (ts_us);\n\
         CREATE INDEX buckets_age ON buckets (width_s, start_us);"
      .to_owned(),
    // 9: lock scopes: resources are keyed by (name, scope). Locks from before
    // scopes are wiped, not converted: resources come back on first use (or
    // from config). Lease rows stay, ended, so their ids are never reused: a
    // holder from before can't renew or release someone else's lease.
    format!(
      "DROP TABLE resources;\n\
         CREATE TABLE resources (
         name TEXT NOT NULL,
         scope TEXT NOT NULL,
         doc {doc} NOT NULL,
         PRIMARY KEY (name, scope)
     );\n\
         {}",
      d.end_all_leases()
    ),
  ]
}
