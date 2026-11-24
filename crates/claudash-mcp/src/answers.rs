//! One function per tool: ask the API what's needed and turn it into a
//! short markdown answer plus structured JSON. Independent of MCP, so it's
//! tested directly against a fake [`ApiHandle`].

use crate::ApiHandle;
use crate::format::{self as fmt, Links};
use crate::progress::{
    BarValue, Cols, Estimate, chain_from, chain_from_latest, chain_series, cols_of, estimate, is_stat, progress_history, resolve_pinned,
    resolve_progress, top_bars,
};
use crate::resolve::{LIST_MAX, ProjectMatch, RunPick, is_active, match_cwd, match_project, parse_ref, pick_run, title_of};
use claudash_proto::api::{
    AlertState, AlertView, ApiError, ArchivedFilter, Command, ErrorCode, EventQuery, EventView, LeaseState, LeaseView, LockMode, MuteTarget,
    ProjectInfo, ProjectPriority, Query, Reply, Request, ResourceView, Response, RunDetail, RunFilter, RunStatus, RunSummary, SeriesData,
    SeriesQuery, attrs,
};
use claudash_proto::ingest::{Level, stats};
use claudash_proto::rules::{ProgressDef, SeriesView, View, ViewScope};
use claudash_proto::{Duration, MetricName, RunRef, Source};
use jiff::Timestamp;
use jiff::tz::TimeZone;
use serde::Serialize;
use serde_json::{Value as Json, json};
use std::collections::{BTreeSet, HashMap};
use std::cmp::Reverse;
use std::fmt::Write as _;

/// How far back series are read for rates, ETAs and trends.
pub const RECENT_WINDOW: std::time::Duration = std::time::Duration::from_secs(30 * 60);
/// Points per series asked for (the browser asks for 600).
pub const SERIES_POINTS: u32 = 600;
/// Errors and lost runs older than this drop out of "needs you" (`status.ts`).
pub const NEEDS_YOU_MAX_AGE_MS: f64 = 24.0 * 3_600_000.0;
/// Sources whose `idle` means "an agent finished its turn and waits for you".
pub const AGENT_SOURCES: [&str; 1] = ["claude-code"];
/// Hard cap for `recent_logs`.
pub const MAX_LOG_LINES: u32 = 200;
pub const DEFAULT_LOG_LINES: u32 = 30;
/// Long log messages are cut to this many characters.
pub const LOG_MESSAGE_MAX: usize = 300;
/// `metric_history` returns at most this many points per series.
pub const MAX_HISTORY_POINTS: usize = 50;
/// Lines per list before "+N more".
pub const RUNS_MAX: usize = 10;

/// A tool's answer: markdown for the agent to read, JSON for programs.
#[derive(Debug, Clone)]
pub struct Answer {
    pub text: String,
    pub data: Json,
}

/// Why a tool couldn't answer (shown to the agent as a tool error).
pub type Fail = String;

pub struct Ctx<'a> {
    pub api: &'a dyn ApiHandle,
    pub links: Links,
    pub now: Timestamp,
    /// For wall-clock times in text (the server's local zone).
    pub tz: TimeZone,
}

// ------------------------------------------------------------ API helpers

fn api_err(e: ApiError) -> Fail {
    format!("claudash API error ({:?}): {}", e.code, e.message)
}

impl Ctx<'_> {
    async fn call(&self, req: Request) -> Result<Reply, ApiError> {
        match self.api.call(req).await {
            Response::Ok(r) => Ok(r),
            Response::Error(e) => Err(e),
        }
    }

    async fn query(&self, q: Query) -> Result<Reply, Fail> {
        self.call(Request::Query(q)).await.map_err(api_err)
    }

    async fn projects(&self) -> Result<Vec<ProjectInfo>, Fail> {
        match self.query(Query::Projects { include_archived: false }).await? {
            Reply::Projects { projects } => Ok(projects),
            other => Err(unexpected(&other)),
        }
    }

    async fn runs(&self, f: RunFilter) -> Result<Vec<RunSummary>, Fail> {
        match self.query(Query::Runs(f)).await? {
            Reply::Runs { runs } => Ok(runs),
            other => Err(unexpected(&other)),
        }
    }

    /// `None` if the run doesn't exist.
    async fn run_detail(&self, run: &RunRef) -> Result<Option<RunDetail>, Fail> {
        match self.call(Request::Query(Query::Run { run: run.clone() })).await {
            Ok(Reply::Run(d)) => Ok(Some(*d)),
            Ok(other) => Err(unexpected(&other)),
            Err(e) if e.code == ErrorCode::NotFound => Ok(None),
            Err(e) => Err(api_err(e)),
        }
    }

    /// Views are only display rules: without them, suggestions still work.
    async fn views(&self) -> Vec<View> {
        match self.query(Query::Views { scope: None }).await {
            Ok(Reply::Views { views }) => views,
            _ => Vec::new(),
        }
    }

    async fn series(&self, run: &RunRef, names: Vec<MetricName>, from: Option<Timestamp>) -> Vec<SeriesData> {
        if names.is_empty() {
            return Vec::new();
        }
        let q = Query::Series(SeriesQuery { run: run.clone(), names, from, to: None, max_points: SERIES_POINTS });
        match self.query(q).await {
            Ok(Reply::Series { series }) => series,
            _ => Vec::new(),
        }
    }

    async fn command(&self, cmd: Command) -> Result<(), Fail> {
        match self.call(Request::Command(cmd)).await {
            Ok(_) => Ok(()),
            Err(e) => Err(api_err(e)),
        }
    }

    fn ago(&self, t: Timestamp) -> String {
        fmt::age(fmt::ms_between(t, self.now))
    }

    fn clock(&self, t: Timestamp) -> String {
        fmt::clock(t, self.now, &self.tz)
    }

    fn recent_from(&self) -> Timestamp {
        self.now.checked_sub(jiff::SignedDuration::try_from(RECENT_WINDOW).unwrap_or_default()).unwrap_or(self.now)
    }
}

fn unexpected(r: &Reply) -> Fail {
    format!("claudash API gave an unexpected reply: {}", serde_json::to_value(r).ok().and_then(|v| v["reply"].as_str().map(str::to_owned)).unwrap_or_default())
}

// ------------------------------------------------------------ scope

/// What a tool call is about.
#[derive(Debug, Clone)]
enum Scope {
    /// Every project; `note` says why if the agent asked for one.
    All { note: Option<String> },
    Project(ProjectInfo),
}

impl Scope {
    fn id(&self) -> Option<&str> {
        match self {
            Scope::All { .. } => None,
            Scope::Project(p) => Some(&p.id),
        }
    }
    fn name(&self) -> Option<&str> {
        match self {
            Scope::All { .. } => None,
            Scope::Project(p) => Some(&p.name),
        }
    }
    fn note(&self) -> Option<&str> {
        match self {
            Scope::All { note } => note.as_deref(),
            Scope::Project(_) => None,
        }
    }
    fn json(&self) -> Json {
        match self {
            Scope::All { note } => json!({ "all": true, "note": note }),
            Scope::Project(p) => project_json(p),
        }
    }
}

pub fn priority_mark(p: ProjectPriority) -> &'static str {
    match p {
        ProjectPriority::Pinned => "📌",
        ProjectPriority::High => "▲",
        ProjectPriority::Normal => "",
        ProjectPriority::Low => "▽",
        ProjectPriority::Hidden => "⊘",
    }
}

fn priority_name(p: ProjectPriority) -> &'static str {
    match p {
        ProjectPriority::Pinned => "pinned",
        ProjectPriority::High => "high",
        ProjectPriority::Normal => "normal",
        ProjectPriority::Low => "low",
        ProjectPriority::Hidden => "hidden",
    }
}

fn project_json(p: &ProjectInfo) -> Json {
    json!({
        "id": p.id, "name": p.name, "label": p.label, "priority": priority_name(p.priority),
        "roots": p.roots, "runs": p.runs, "active": p.active, "needs_you": p.needs_you,
        "last_seen": p.last_seen.map(fmt::rfc3339),
    })
}

fn name_with_mark(p: &ProjectInfo) -> String {
    let m = priority_mark(p.priority);
    if m.is_empty() { p.name.clone() } else { format!("{} {m}", p.name) }
}

/// The known-projects list for "which one did you mean".
fn project_list(ctx: &Ctx, projects: &[ProjectInfo]) -> (String, Json) {
    let mut s = String::new();
    for (i, p) in projects.iter().take(LIST_MAX).enumerate() {
        let _ = writeln!(s, "{}. **{}** (`{}`): {} active, {} need you", i + 1, name_with_mark(p), p.id, p.active, p.needs_you);
    }
    if projects.len() > LIST_MAX {
        let _ = writeln!(s, "{}", fmt::more(projects.len() - LIST_MAX));
    }
    let _ = write!(s, "Dashboard: {}", ctx.links.overview(None));
    (s, Json::Array(projects.iter().take(LIST_MAX).map(project_json).collect()))
}

/// Resolve `project` / `cwd`. `Err` is a complete answer (no match or
/// ambiguous) listing the known projects.
fn resolve_scope(ctx: &Ctx, projects: &[ProjectInfo], cwd: Option<&str>, project: Option<&str>) -> Result<Scope, Answer> {
    let project = project.map(str::trim).filter(|s| !s.is_empty());
    let cwd = cwd.map(str::trim).filter(|s| !s.is_empty());
    let (m, what) = match (project, cwd) {
        (Some(p), _) => (match_project(projects, p), format!("project `{p}`")),
        (None, Some(c)) => (match_cwd(projects, c), format!("cwd `{c}`")),
        (None, None) => return Ok(Scope::All { note: None }),
    };
    match m {
        ProjectMatch::One(p) => Ok(Scope::Project(p)),
        ProjectMatch::NoMatch if project.is_none() => Ok(Scope::All {
            note: Some(format!("No claudash project has a checkout root containing {what}; showing all projects.")),
        }),
        ProjectMatch::NoMatch => {
            let (list, pj) = project_list(ctx, projects);
            let text = if projects.is_empty() {
                format!("No claudash project matches {what}: claudash hasn't seen any projects yet.")
            } else {
                format!("No claudash project matches {what}. Known projects:\n{list}\nPass one of these ids or names as `project`.")
            };
            Err(Answer { text, data: json!({ "matched": false, "query": what, "projects": pj }) })
        }
        ProjectMatch::Ambiguous(cands) => {
            let (list, pj) = project_list(ctx, &cands);
            Err(Answer {
                text: format!("{what} matches {} projects:\n{list}\nPass one of these ids as `project`.", cands.len()),
                data: json!({ "matched": false, "ambiguous": true, "query": what, "projects": pj }),
            })
        }
    }
}

fn with_note(scope: &Scope, mut text: String) -> String {
    if let Some(n) = scope.note() {
        text = format!("_{n}_\n{text}");
    }
    text
}

// ------------------------------------------------------------ runs

/// Does this run want a person? Same rule as the server's `needs_you`
/// count and the browser's `wantsYou`.
pub fn wants_you(r: &RunSummary, now: Timestamp) -> bool {
    match r.status {
        RunStatus::NeedsInput | RunStatus::Silent => true,
        // An agent only once a turn ended (a session just opened waits quietly).
        RunStatus::Idle => {
            AGENT_SOURCES.contains(&r.run.source.as_str())
                && r.attrs.get(claudash_proto::api::attrs::CLAUDE_TURN_ENDED) == Some(&serde_json::Value::Bool(true))
        }
        RunStatus::Error | RunStatus::Lost => fmt::ms_between(r.status_since, now) < NEEDS_YOU_MAX_AGE_MS,
        // Waiting on its own job, or for a lock: nothing for you until that ends.
        RunStatus::Running | RunStatus::Done | RunStatus::Waiting | RunStatus::Queued => false,
    }
}

const NEEDS_YOU_STATUSES: [RunStatus; 5] = [RunStatus::NeedsInput, RunStatus::Idle, RunStatus::Error, RunStatus::Silent, RunStatus::Lost];

fn priority_of(projects: &[ProjectInfo], id: Option<&str>) -> ProjectPriority {
    id.and_then(|id| projects.iter().find(|p| p.id == id)).map_or(ProjectPriority::Normal, |p| p.priority)
}

fn project_name(projects: &[ProjectInfo], id: Option<&str>) -> Option<String> {
    let id = id?;
    Some(projects.iter().find(|p| p.id == id).map_or_else(|| claudash_proto::project::name_from(id), |p| p.name.clone()))
}

/// `claude-code/8c1e “fix the tests”`
fn run_label(r: &RunSummary) -> String {
    match title_of(r) {
        Some(t) if t != r.run.run.as_str() => format!("{} “{}”", r.run, fmt::truncate(t, 60)),
        _ => r.run.to_string(),
    }
}

/// The link back to a Claude Code session: the chat URL (only
/// `https://claude.ai/…`), else the resume command (plus the title for
/// desktop sessions, to find it in the sidebar).
fn chat_of(r: &RunSummary) -> Option<(String, Json)> {
    let get = |k: &str| r.attrs.get(k).and_then(|v| v.as_str()).map(str::trim).filter(|s| !s.is_empty());
    let url = get(attrs::CLAUDE_URL).filter(|u| u.starts_with("https://claude.ai/"));
    let resume = get(attrs::CLAUDE_RESUME);
    let title = get(attrs::CLAUDE_TITLE);
    let surface = get(attrs::CLAUDE_SURFACE);
    if url.is_none() && resume.is_none() {
        return None;
    }
    let text = match (url, resume) {
        (Some(u), _) => format!("open the chat: {u}"),
        (None, Some(cmd)) => {
            let desktop = surface.is_some_and(|s| s.contains("desktop"));
            match title {
                Some(t) if desktop => format!("resume: `{cmd}` (desktop session “{}”)", fmt::truncate(t, 60)),
                _ => format!("resume: `{cmd}`"),
            }
        }
        (None, None) => unreachable!(),
    };
    Some((text, json!({ "url": url, "resume": resume, "title": title, "surface": surface })))
}

fn run_json(ctx: &Ctx, r: &RunSummary, projects: &[ProjectInfo]) -> Json {
    json!({
        "run": r.run.to_string(), "title": title_of(r), "project": r.project,
        "project_name": project_name(projects, r.project.as_deref()),
        "status": r.status, "status_since": fmt::rfc3339(r.status_since),
        "status_for_s": (fmt::ms_between(r.status_since, ctx.now) / 1000.0).round(),
        "reason": r.reason, "owner": r.owner.as_ref().map(|o| o.to_string()),
        "first_seen": fmt::rfc3339(r.first_seen), "last_seen": fmt::rfc3339(r.last_seen),
        "archived": r.archived, "url": ctx.links.run(&r.run.to_string()),
        "chat": chat_of(r).map(|c| c.1),
    })
}

// ------------------------------------------------------------ insight (progress, trend, stats)

#[derive(Debug, Clone, Serialize)]
struct InnerOut {
    name: String,
    current: f64,
    total: f64,
    fraction: f64,
}

#[derive(Debug, Clone, Serialize)]
struct EtaOut {
    /// Seconds still to go.
    remaining_s: f64,
    /// ± seconds.
    spread_s: f64,
    /// Expected finish.
    eta: String,
    /// Percent of the whole per minute.
    percent_per_min: f64,
    /// Points the fit used.
    points: usize,
}

#[derive(Debug, Clone, Serialize)]
struct BarOut {
    name: String,
    current: f64,
    total: f64,
    fraction: f64,
    /// `floor(fraction × 100)`, as the dashboard shows it.
    percent: u32,
    inner: Vec<InnerOut>,
    /// Bars suggested from series names, not saved in a view.
    guessed: bool,
    eta: Option<EtaOut>,
    /// The current todo item (`<prefix>.current` attr), for Claude sessions.
    current_item: Option<String>,
}

#[derive(Debug, Clone, Copy, PartialEq, Serialize)]
pub struct Trend {
    pub first: f64,
    pub last: f64,
    pub min: f64,
    pub max: f64,
    /// `up`, `down` or `flat`, comparing the first and last thirds.
    pub dir: &'static str,
    pub points: usize,
}

impl Trend {
    pub fn arrow(&self) -> &'static str {
        match self.dir {
            "up" => "↑",
            "down" => "↓",
            _ => "→",
        }
    }
}

/// First / last / min / max and a direction over finite values.
pub fn trend(values: &[f64]) -> Option<Trend> {
    let v: Vec<f64> = values.iter().copied().filter(|x| x.is_finite()).collect();
    let (first, last) = (*v.first()?, *v.last()?);
    let min = v.iter().copied().fold(f64::INFINITY, f64::min);
    let max = v.iter().copied().fold(f64::NEG_INFINITY, f64::max);
    let range = max - min;
    let dir = if v.len() < 2 || range <= 0.0 {
        "flat"
    } else {
        let k = (v.len() / 3).max(1);
        let mean = |s: &[f64]| s.iter().sum::<f64>() / s.len() as f64;
        let d = mean(&v[v.len() - k..]) - mean(&v[..k]);
        if d.abs() < 0.1 * range {
            "flat"
        } else if d > 0.0 {
            "up"
        } else {
            "down"
        }
    };
    Some(Trend { first, last, min, max, dir, points: v.len() })
}

#[derive(Debug, Clone, Default)]
struct Insight {
    bars: Vec<BarOut>,
    pinned: Option<(MetricName, f64, Option<Trend>)>,
    stats: Vec<String>,
    stats_json: serde_json::Map<String, Json>,
}

fn series_view<'v>(views: &'v [View], run: &RunRef, name: &MetricName) -> Option<&'v SeriesView> {
    let rv = views.iter().find(|v| matches!(&v.scope, ViewScope::Run { run: r } if r == run));
    let sv = views.iter().find(|v| matches!(&v.scope, ViewScope::Source { source } if *source == run.source));
    rv.and_then(|v| v.series.get(name)).or_else(|| sv.and_then(|v| v.series.get(name)))
}

fn display_value(views: &[View], run: &RunRef, name: &MetricName, x: f64) -> String {
    match series_view(views, run, name) {
        Some(sv) => fmt::value(x, Some(sv)),
        None => fmt::value(x, fmt::default_display(name.as_str()).as_ref()),
    }
}

/// Process stats from `latest`: `RSS 6.90 GiB, 1.8 cores, GPU 87%`.
fn stats_of(r: &RunSummary) -> (Vec<String>, serde_json::Map<String, Json>) {
    let get = |k: &str| r.latest.iter().find(|(n, _)| n.as_str() == k).map(|(_, v)| v.as_f64()).filter(|x| x.is_finite());
    let mut out = Vec::new();
    let mut j = serde_json::Map::new();
    if let Some(x) = get(stats::PROC_RSS_BYTES) {
        let peak = get(stats::PROC_RSS_PEAK_BYTES).filter(|p| *p > x * 1.05).map(|p| format!(" (peak {})", fmt::bytes(p))).unwrap_or_default();
        out.push(format!("RSS {}{peak}", fmt::bytes(x)));
        j.insert("rss_bytes".into(), json!(x));
    }
    if let Some(x) = get(stats::PROC_CPU_CORES) {
        out.push(format!("{} cores", fmt::number_digits(x, 2)));
        j.insert("cpu_cores".into(), json!(x));
    }
    let gpu = r
        .latest
        .iter()
        .filter(|(n, _)| n.as_str().starts_with("gpu.") && n.as_str().ends_with(".util"))
        .map(|(_, v)| v.as_f64())
        .filter(|x| x.is_finite())
        .fold(None, |m: Option<f64>, x| Some(m.map_or(x, |m| m.max(x))));
    if let Some(x) = gpu {
        out.push(format!("GPU {}%", (x * 100.0).round()));
        j.insert("gpu_util".into(), json!(x));
    }
    if let Some(x) = get(stats::GPU_PROC_MEM_BYTES) {
        out.push(format!("VRAM {}", fmt::bytes(x)));
        j.insert("gpu_proc_mem_bytes".into(), json!(x));
    }
    if let Some(x) = get(stats::PROC_WRITE_BYTES_PER_S).filter(|x| *x >= 1024.0 * 1024.0) {
        out.push(format!("write {}/s", fmt::bytes(x)));
        j.insert("write_bytes_per_s".into(), json!(x));
    }
    (out, j)
}

fn latest_names(r: &RunSummary) -> Vec<MetricName> {
    r.latest.keys().cloned().collect()
}

/// Progress chains of a run: the main one (or every top bar).
fn chains_of(views: &[View], r: &RunSummary, all: bool) -> (Vec<Vec<ProgressDef>>, bool) {
    let (defs, guessed) = resolve_progress(views, &r.run, &latest_names(r));
    let tops = top_bars(&defs);
    let tops = if all { tops } else { tops.into_iter().take(1).collect() };
    (tops.into_iter().map(|t| chain_from(&defs, t)).collect(), guessed)
}

fn bar_out(ctx: &Ctx, r: &RunSummary, vals: &[BarValue], est: Option<Estimate>, guessed: bool) -> BarOut {
    let v = &vals[0];
    let prefix = v.def.current.as_str().rsplit_once('.').map_or(v.def.current.as_str(), |(p, _)| p);
    let current_item = r.attrs.get(&format!("{prefix}.current")).and_then(|x| x.as_str()).map(str::to_owned);
    BarOut {
        name: v.def.name.clone(),
        current: v.current,
        total: v.total,
        fraction: v.fraction,
        percent: (v.fraction * 100.0).floor() as u32,
        inner: vals[1..].iter().map(|b| InnerOut { name: b.def.name.clone(), current: b.current, total: b.total, fraction: b.fraction }).collect(),
        guessed,
        eta: est.map(|e| EtaOut {
            remaining_s: (e.remaining / 1000.0).round(),
            spread_s: (e.spread / 1000.0).round(),
            eta: fmt::ts_from_ms(fmt::ts_ms(ctx.now) + e.remaining).map(fmt::rfc3339).unwrap_or_default(),
            percent_per_min: e.rate * 60_000.0 * 100.0,
            points: e.used,
        }),
        current_item,
    }
}

/// Progress, the pinned series' trend and process stats for one run.
/// Reads the recent series history for active runs.
async fn insight(ctx: &Ctx<'_>, views: &[View], r: &RunSummary, all_bars: bool, extra: &[MetricName]) -> (Insight, HashMap<MetricName, Cols>) {
    let (chains, guessed) = chains_of(views, r, all_bars);
    let defs: Vec<ProgressDef> = chains.iter().flatten().cloned().collect();
    let names = latest_names(r);
    let pinned = resolve_pinned(views, &r.run, &names, &defs);
    let live = is_active(r);
    let mut want: Vec<MetricName> = Vec::new();
    for n in chains.iter().flat_map(|c| chain_series(c)).chain(pinned.clone()).chain(extra.iter().cloned()) {
        if !want.contains(&n) {
            want.push(n);
        }
    }
    let from = if live { Some(ctx.recent_from()) } else { None };
    let cols: HashMap<MetricName, Cols> = ctx.series(&r.run, want, from).await.iter().map(cols_of).collect();
    let mut out = Insight::default();
    for chain in &chains {
        let Some(vals) = chain_from_latest(chain, &r.latest) else { continue };
        let est = if live { estimate(&progress_history(chain, &cols), fmt::ts_ms(ctx.now)) } else { None };
        out.bars.push(bar_out(ctx, r, &vals, est, guessed));
    }
    if let Some(p) = pinned
        && let Some(v) = r.latest.get(&p).map(|v| v.as_f64())
    {
        let t = cols.get(&p).and_then(|c| trend(&c.v));
        out.pinned = Some((p, v, t));
    }
    (out.stats, out.stats_json) = stats_of(r);
    (out, cols)
}

fn bar_text(ctx: &Ctx, b: &BarOut) -> String {
    let mut s = format!("{} {}/{} ({}%)", b.name, fmt::number(b.current), fmt::number(b.total), b.percent);
    for i in &b.inner {
        let _ = write!(s, " · {} {}/{}", i.name, fmt::number(i.current), fmt::number(i.total));
    }
    if let Some(e) = &b.eta {
        if e.remaining_s <= 0.0 {
            s.push_str(" · done");
        } else {
            let sp = if e.spread_s > 0.0 { format!(" {}", fmt::spread(e.spread_s * 1000.0)) } else { String::new() };
            let at = fmt::ts_from_ms(fmt::ts_ms(ctx.now) + e.remaining_s * 1000.0).map(|t| format!(" ({})", ctx.clock(t))).unwrap_or_default();
            let _ = write!(s, " · ETA {}{sp}{at}", fmt::eta(e.remaining_s * 1000.0));
        }
    }
    if let Some(item) = &b.current_item {
        let _ = write!(s, " · now: {}", fmt::truncate(item, 60));
    }
    s
}

fn insight_text(ctx: &Ctx, views: &[View], r: &RunSummary, ins: &Insight) -> Vec<String> {
    let mut parts: Vec<String> = ins.bars.iter().take(1).map(|b| bar_text(ctx, b)).collect();
    if let Some((name, v, t)) = &ins.pinned {
        let arrow = t.map(|t| format!(" {}", t.arrow())).unwrap_or_default();
        parts.push(format!("{} {}{arrow}", name, display_value(views, &r.run, name, *v)));
    }
    if !ins.stats.is_empty() {
        parts.push(ins.stats.join(", "));
    }
    parts
}

fn insight_json(ins: &Insight) -> Json {
    json!({
        "progress": ins.bars,
        "pinned": ins.pinned.as_ref().map(|(n, v, t)| json!({ "name": n, "value": v, "trend": t })),
        "stats": ins.stats_json,
    })
}

/// `train-seg/seg-23a (adfucker): running 23m · epoch 18/30 (57%) · …`
fn run_line(ctx: &Ctx, views: &[View], projects: &[ProjectInfo], r: &RunSummary, ins: &Insight, show_project: bool) -> String {
    let proj = if show_project { project_name(projects, r.project.as_deref()).map(|n| format!(" ({n})")).unwrap_or_default() } else { String::new() };
    let mut parts = vec![format!("{} {}", fmt::status_label(r.status), ctx.ago(r.status_since))];
    if let Some(reason) = r.reason.as_deref().filter(|s| !s.is_empty()) {
        parts[0] = format!("{}: {}", parts[0], fmt::truncate(reason, 80));
    }
    parts.extend(insight_text(ctx, views, r, ins));
    format!("{}{proj}: {}", run_label(r), parts.join(" · "))
}

/// Runs in display order: needing you first (oldest wait first), then by
/// most recent activity.
fn sort_runs(runs: &mut [RunSummary], now: Timestamp) {
    runs.sort_by(|a, b| {
        wants_you(b, now).cmp(&wants_you(a, now)).then_with(|| {
            if wants_you(a, now) { a.status_since.cmp(&b.status_since) } else { b.last_seen.cmp(&a.last_seen) }
        })
    });
}

// ------------------------------------------------------------ resolving a run

enum Found {
    Run { detail: Box<RunDetail>, ties: Vec<RunSummary> },
    /// A complete answer: no match, or (for actions) ambiguous.
    Stop(Answer),
}

fn candidates_text(ctx: &Ctx, runs: &[&RunSummary]) -> (String, Json) {
    let mut s = String::new();
    for r in runs.iter().take(LIST_MAX) {
        let _ = writeln!(s, "- {}: {} {}, last seen {} ago", run_label(r), fmt::status_label(r.status), ctx.ago(r.status_since), ctx.ago(r.last_seen));
    }
    (s, Json::Array(runs.iter().take(LIST_MAX).map(|r| json!({ "run": r.run.to_string(), "title": title_of(r), "status": r.status })).collect()))
}

/// Find a run by exact `source/run` ref, else by fuzzy match within the
/// scope (then everywhere). With `strict`, equally good matches are an
/// ambiguity (actions never guess).
async fn find_run(ctx: &Ctx<'_>, scope: &Scope, q: &str, strict: bool) -> Result<Found, Fail> {
    if let Some(rf) = parse_ref(q)
        && let Some(d) = ctx.run_detail(&rf).await?
    {
        return Ok(Found::Run { detail: Box::new(d), ties: Vec::new() });
    }
    let base = RunFilter { archived: ArchivedFilter::Include, limit: Some(1000), ..Default::default() };
    let mut runs = ctx.runs(RunFilter { project: scope.id().map(str::to_owned), ..base.clone() }).await?;
    let mut picked = matches!(pick_run(&runs, q), RunPick::One { .. });
    if !picked && scope.id().is_some() {
        runs = ctx.runs(base).await?;
        picked = matches!(pick_run(&runs, q), RunPick::One { .. });
    }
    if !picked {
        let mut recent: Vec<&RunSummary> = runs.iter().collect();
        recent.sort_by(|a, b| is_active(b).cmp(&is_active(a)).then(b.last_seen.cmp(&a.last_seen)));
        let (list, j) = candidates_text(ctx, &recent);
        let text = if recent.is_empty() { format!("No run matches `{q}`; claudash has no runs yet.") } else { format!("No run matches `{q}`. Recent runs:\n{list}Pass a `source/run` ref.") };
        return Ok(Found::Stop(Answer { text, data: json!({ "matched": false, "query": q, "candidates": j }) }));
    }
    let RunPick::One { run, ties } = pick_run(&runs, q) else { unreachable!() };
    if strict && !ties.is_empty() {
        let mut all = vec![run];
        all.extend(ties.iter().copied());
        let (list, j) = candidates_text(ctx, &all);
        return Ok(Found::Stop(Answer {
            text: format!("`{q}` matches {} runs equally well; nothing was changed. Pass the exact `source/run` ref:\n{list}", all.len()),
            data: json!({ "matched": false, "ambiguous": true, "query": q, "candidates": j }),
        }));
    }
    let ties: Vec<RunSummary> = ties.into_iter().cloned().collect();
    match ctx.run_detail(&run.run).await? {
        Some(d) => Ok(Found::Run { detail: Box::new(d), ties }),
        None => Err(format!("run {} disappeared", run.run)),
    }
}

// ================================================================= tools

/// `dashboard_url`: a link to the project overview, a run, logs, resources
/// or alerts.
pub async fn dashboard_url(ctx: &Ctx<'_>, cwd: Option<&str>, project: Option<&str>, run: Option<&str>, page: Option<&str>) -> Result<Answer, Fail> {
    let projects = ctx.projects().await?;
    let scope = match resolve_scope(ctx, &projects, cwd, project) {
        Ok(s) => s,
        Err(a) => return Ok(a),
    };
    let page = page.map(|p| p.trim().to_lowercase()).filter(|p| !p.is_empty());
    let mut data = json!({ "project": scope.json() });
    let mut lines: Vec<String> = Vec::new();
    let run = run.map(str::trim).filter(|s| !s.is_empty());
    let url = if let Some(q) = run {
        let (detail, ties) = match find_run(ctx, &scope, q, false).await? {
            Found::Run { detail, ties } => (detail, ties),
            Found::Stop(a) => return Ok(a),
        };
        let r = &detail.summary;
        let rf = r.run.to_string();
        let url = match page.as_deref() {
            Some("logs") => ctx.links.logs(None, Some(&rf), None, None),
            Some("overview" | "focus") => ctx.links.focus(r.project.as_deref(), &rf),
            _ => ctx.links.run(&rf),
        };
        lines.push(format!("{} ({} {}): {url}", run_label(r), fmt::status_label(r.status), ctx.ago(r.status_since)));
        if let Some((t, j)) = chat_of(r) {
            lines.push(t);
            data["chat"] = j;
        }
        if !ties.is_empty() {
            lines.push(format!("Also matched: {}", ties.iter().take(5).map(|t| t.run.to_string()).collect::<Vec<_>>().join(", ")));
        }
        data["run"] = json!(rf);
        url
    } else {
        let id = scope.id();
        let url = match page.as_deref() {
            Some("logs") => ctx.links.logs(id, None, None, None),
            Some("resources" | "locks") => ctx.links.resources(),
            Some("alerts") => ctx.links.alerts(),
            Some("settings") => ctx.links.page("/settings", &[]),
            _ => ctx.links.overview(id),
        };
        let what = match page.as_deref() {
            Some("logs") => "Logs",
            Some("resources" | "locks") => "Resources and locks",
            Some("alerts") => "Alerts",
            Some("settings") => "Settings",
            _ => "Dashboard",
        };
        match &scope {
            Scope::Project(p) => lines.push(format!(
                "{what} for **{}**: {url}\n{} active · {} need you · {} runs",
                name_with_mark(p),
                p.active,
                p.needs_you,
                p.runs
            )),
            Scope::All { .. } => lines.push(format!("{what}: {url}")),
        }
        url
    };
    data["url"] = json!(url);
    Ok(Answer { text: with_note(&scope, lines.join("\n")), data })
}

fn default_reason(r: &RunSummary) -> String {
    if let Some(reason) = r.reason.as_deref().map(str::trim).filter(|s| !s.is_empty()) {
        return fmt::truncate(reason, 120);
    }
    match r.status {
        RunStatus::Idle => "finished its turn, waiting for you".into(),
        RunStatus::NeedsInput => "waiting for input".into(),
        RunStatus::Error => "failed".into(),
        RunStatus::Silent => "alive but no output".into(),
        RunStatus::Lost => "stopped reporting (no heartbeat)".into(),
        RunStatus::Waiting => r.waiting_on.as_ref().map(|c| format!("waiting on its job {c}")).unwrap_or_default(),
        _ => String::new(),
    }
}

/// `needs_attention`: what's waiting on the user, in priority order.
pub async fn needs_attention(ctx: &Ctx<'_>, cwd: Option<&str>, project: Option<&str>) -> Result<Answer, Fail> {
    let projects = ctx.projects().await?;
    let scope = match resolve_scope(ctx, &projects, cwd, project) {
        Ok(s) => s,
        Err(a) => return Ok(a),
    };
    let filter = RunFilter { project: scope.id().map(str::to_owned), status: NEEDS_YOU_STATUSES.to_vec(), limit: Some(500), ..Default::default() };
    let scoped = scope.id().is_some();
    let mut runs: Vec<RunSummary> = ctx
        .runs(filter)
        .await?
        .into_iter()
        .filter(|r| wants_you(r, ctx.now) && !r.archived && !r.dismissed)
        .filter(|r| scoped || priority_of(&projects, r.project.as_deref()) != ProjectPriority::Hidden)
        .collect();
    runs.sort_by(|a, b| {
        priority_of(&projects, a.project.as_deref()).cmp(&priority_of(&projects, b.project.as_deref())).then(a.status_since.cmp(&b.status_since))
    });
    let overview = ctx.links.overview(scope.id());
    let where_ = scope.name().map(|n| format!(" in {n}")).unwrap_or_default();
    let mut items = Vec::new();
    let mut text = String::new();
    if runs.is_empty() {
        let active = match &scope {
            Scope::Project(p) => format!(" ({} active runs)", p.active),
            Scope::All { .. } => format!(" ({} active runs)", projects.iter().map(|p| p.active).sum::<u32>()),
        };
        text = format!("Nothing needs you{where_} right now{active}. {overview}");
    } else {
        let n = runs.len();
        let distinct: BTreeSet<Option<&str>> = runs.iter().map(|r| r.project.as_deref()).collect();
        let first = if distinct.len() > 1 {
            runs[0].project.as_deref().and_then(|id| projects.iter().find(|p| p.id == id)).map(|p| format!(" ({} first)", name_with_mark(p))).unwrap_or_default()
        } else {
            String::new()
        };
        let things = if n == 1 { "1 thing needs you".to_owned() } else { format!("{n} things need you") };
        let _ = writeln!(text, "**{things}**{where_}{first}:");
        for (i, r) in runs.iter().take(RUNS_MAX).enumerate() {
            let proj = if scoped { String::new() } else { project_name(&projects, r.project.as_deref()).map(|n| format!(" ({n})")).unwrap_or_default() };
            let url = ctx.links.run(&r.run.to_string());
            let _ = writeln!(text, "{}. {} {}: {}{proj}: {} → {url}", i + 1, fmt::status_label(r.status), ctx.ago(r.status_since), run_label(r), default_reason(r));
            if let Some((t, _)) = chat_of(r) {
                let _ = writeln!(text, "   {t}");
            }
            let mut j = run_json(ctx, r, &projects);
            j["why"] = json!(default_reason(r));
            items.push(j);
        }
        if n > RUNS_MAX {
            let _ = writeln!(text, "{} → {overview}", fmt::more(n - RUNS_MAX));
        }
        text = text.trim_end().to_owned();
    }
    Ok(Answer {
        text: with_note(&scope, text),
        data: json!({ "scope": scope.json(), "count": runs.len(), "items": items, "url": overview }),
    })
}

/// `project_status`: counts, then one line per active run.
pub async fn project_status(ctx: &Ctx<'_>, cwd: Option<&str>, project: Option<&str>) -> Result<Answer, Fail> {
    let projects = ctx.projects().await?;
    let scope = match resolve_scope(ctx, &projects, cwd, project) {
        Ok(s) => s,
        Err(a) => return Ok(a),
    };
    let views = ctx.views().await;
    let mut text = String::new();
    let mut data = json!({ "scope": scope.json() });
    match &scope {
        Scope::Project(p) => {
            let _ = writeln!(
                text,
                "**{}** (`{}`): {} active · {} need you · {} runs{} → {}",
                name_with_mark(p),
                p.id,
                p.active,
                p.needs_you,
                p.runs,
                p.last_seen.map(|t| format!(" · last activity {} ago", ctx.ago(t))).unwrap_or_default(),
                ctx.links.overview(Some(&p.id))
            );
        }
        Scope::All { .. } => {
            let _ = writeln!(text, "**{} projects** → {}", projects.len(), ctx.links.overview(None));
            for p in projects.iter().filter(|p| p.priority != ProjectPriority::Hidden).take(LIST_MAX) {
                let _ = writeln!(text, "- **{}** (`{}`): {} active · {} need you · {} runs", name_with_mark(p), p.id, p.active, p.needs_you, p.runs);
            }
            if projects.len() > LIST_MAX {
                let _ = writeln!(text, "{}", fmt::more(projects.len() - LIST_MAX));
            }
            data["projects"] = Json::Array(projects.iter().take(LIST_MAX).map(project_json).collect());
        }
    }
    let mut active = ctx.runs(RunFilter { project: scope.id().map(str::to_owned), active: true, limit: Some(500), ..Default::default() }).await?;
    if scope.id().is_none() {
        active.retain(|r| priority_of(&projects, r.project.as_deref()) != ProjectPriority::Hidden);
    }
    sort_runs(&mut active, ctx.now);
    let mut runs_json = Vec::new();
    if active.is_empty() {
        let _ = writeln!(text, "No active runs.");
    } else {
        let _ = writeln!(text, "Active runs:");
        for r in active.iter().take(RUNS_MAX) {
            let (ins, _) = insight(ctx, &views, r, false, &[]).await;
            let _ = writeln!(text, "- {}", run_line(ctx, &views, &projects, r, &ins, scope.id().is_none()));
            if let Some((t, _)) = chat_of(r) {
                let _ = writeln!(text, "  {t}");
            }
            let mut j = run_json(ctx, r, &projects);
            j["insight"] = insight_json(&ins);
            runs_json.push(j);
        }
        if active.len() > RUNS_MAX {
            let _ = writeln!(text, "{}", fmt::more(active.len() - RUNS_MAX));
        }
    }
    data["active"] = Json::Array(runs_json);
    data["active_count"] = json!(active.len());
    data["url"] = json!(ctx.links.overview(scope.id()));
    Ok(Answer { text: with_note(&scope, text.trim_end().to_owned()), data })
}

/// `progress`: progress bars with ETA across active runs (or one run).
pub async fn progress(ctx: &Ctx<'_>, cwd: Option<&str>, project: Option<&str>, run: Option<&str>) -> Result<Answer, Fail> {
    let projects = ctx.projects().await?;
    let scope = match resolve_scope(ctx, &projects, cwd, project) {
        Ok(s) => s,
        Err(a) => return Ok(a),
    };
    let views = ctx.views().await;
    let (runs, ties, single) = match run.map(str::trim).filter(|s| !s.is_empty()) {
        Some(q) => match find_run(ctx, &scope, q, false).await? {
            Found::Run { detail, ties } => (vec![detail.summary], ties, true),
            Found::Stop(a) => return Ok(a),
        },
        None => {
            let mut rs = ctx.runs(RunFilter { project: scope.id().map(str::to_owned), active: true, limit: Some(500), ..Default::default() }).await?;
            rs.retain(|r| !chains_of(&views, r, false).0.is_empty());
            rs.sort_by_key(|r| Reverse(r.last_seen));
            (rs, Vec::new(), false)
        }
    };
    let where_ = scope.name().map(|n| format!(" in {n}")).unwrap_or_default();
    let mut text = String::new();
    let mut items = Vec::new();
    let mut shown = 0;
    for r in runs.iter().take(RUNS_MAX) {
        let (ins, _) = insight(ctx, &views, r, single, &[]).await;
        if ins.bars.is_empty() {
            continue;
        }
        shown += 1;
        let proj = if scope.id().is_none() { project_name(&projects, r.project.as_deref()).map(|n| format!(" ({n})")).unwrap_or_default() } else { String::new() };
        let bars: Vec<String> = ins.bars.iter().map(|b| bar_text(ctx, b)).collect();
        let status = if is_active(r) { String::new() } else { format!(" [{}]", fmt::status_label(r.status)) };
        let _ = writeln!(text, "- {}{proj}{status}: {} → {}", run_label(r), bars.join("; "), ctx.links.run(&r.run.to_string()));
        let mut j = run_json(ctx, r, &projects);
        j["progress"] = json!(ins.bars);
        items.push(j);
    }
    if shown == 0 {
        text = match (single, runs.first()) {
            (true, Some(r)) => format!("{} has no progress bars (no `X`+`X_total`, `X.n`+`X.total` or `todo.*` series, and no view defines one).", run_label(r)),
            _ => format!("No active runs with progress bars{where_}."),
        };
    } else {
        text = format!("**Progress{where_}**:\n{}", text.trim_end());
        if runs.len() > RUNS_MAX {
            let _ = write!(text, "\n{}", fmt::more(runs.len() - RUNS_MAX));
        }
    }
    if !ties.is_empty() {
        let _ = write!(text, "\nAlso matched: {}", ties.iter().take(5).map(|t| t.run.to_string()).collect::<Vec<_>>().join(", "));
    }
    Ok(Answer { text: with_note(&scope, text), data: json!({ "scope": scope.json(), "runs": items }) })
}

fn lease_age(ctx: &Ctx, l: &LeaseView) -> String {
    match &l.state {
        LeaseState::Granted { granted, .. } => format!("held {}", ctx.ago(*granted)),
        LeaseState::Queued { position } => format!("#{position} in queue, waiting {}", ctx.ago(l.requested)),
        LeaseState::Released => "released".into(),
        LeaseState::Expired => "expired".into(),
    }
}

fn mode_name(m: LockMode) -> &'static str {
    match m {
        LockMode::Shared => "shared",
        LockMode::Exclusive => "exclusive",
    }
}

fn level_name(l: Level) -> &'static str {
    match l {
        Level::Trace => "TRACE",
        Level::Debug => "DEBUG",
        Level::Info => "INFO",
        Level::Warn => "WARN",
        Level::Error => "ERROR",
    }
}

fn parse_level(s: &str) -> Option<Level> {
    match s.trim().to_lowercase().as_str() {
        "trace" => Some(Level::Trace),
        "debug" => Some(Level::Debug),
        "info" => Some(Level::Info),
        "warn" | "warning" => Some(Level::Warn),
        "error" | "err" => Some(Level::Error),
        _ => None,
    }
}

fn event_text(e: &EventView) -> String {
    let msg = e.event.msg.as_deref().map(str::trim).filter(|s| !s.is_empty());
    let name = e.event.name.as_deref();
    let base = match (name, msg) {
        (Some(n), Some(m)) if n != "log" => format!("[{n}] {m}"),
        (_, Some(m)) => m.to_owned(),
        (Some(n), None) if e.event.attrs.is_empty() => format!("[{n}]"),
        (n, None) => format!("[{}] {}", n.unwrap_or("event"), Json::Object(e.event.attrs.clone())),
    };
    fmt::truncate(&base, LOG_MESSAGE_MAX)
}

/// `run_status`: one run in detail.
pub async fn run_status(ctx: &Ctx<'_>, cwd: Option<&str>, project: Option<&str>, run: Option<&str>) -> Result<Answer, Fail> {
    let projects = ctx.projects().await?;
    let scope = match resolve_scope(ctx, &projects, cwd, project) {
        Ok(s) => s,
        Err(a) => return Ok(a),
    };
    let (detail, ties) = match run.map(str::trim).filter(|s| !s.is_empty()) {
        Some(q) => match find_run(ctx, &scope, q, false).await? {
            Found::Run { detail, ties } => (detail, ties),
            Found::Stop(a) => return Ok(a),
        },
        None => {
            let mut rs = ctx.runs(RunFilter { project: scope.id().map(str::to_owned), limit: Some(200), ..Default::default() }).await?;
            rs.sort_by(|a, b| wants_you(b, ctx.now).cmp(&wants_you(a, ctx.now)).then(is_active(b).cmp(&is_active(a))).then(b.last_seen.cmp(&a.last_seen)));
            let Some(r) = rs.first() else {
                return Ok(Answer { text: format!("No runs{}.", scope.name().map(|n| format!(" in {n}")).unwrap_or_default()), data: json!({ "scope": scope.json() }) });
            };
            match ctx.run_detail(&r.run).await? {
                Some(d) => (Box::new(d), Vec::new()),
                None => return Err(format!("run {} disappeared", r.run)),
            }
        }
    };
    let views = ctx.views().await;
    let r = &detail.summary;
    let rf = r.run.to_string();
    // Key metrics: pinned first, then other non-stat, non-progress series.
    let (chains, _) = chains_of(&views, r, true);
    let progress_series: BTreeSet<MetricName> = chains.iter().flat_map(|c| chain_series(c)).collect();
    let mut metrics: Vec<MetricName> = detail
        .series
        .iter()
        .map(|s| s.name.clone())
        .chain(r.latest.keys().cloned())
        .filter(|n| !is_stat(n.as_str()) && !progress_series.contains(n))
        .collect::<BTreeSet<_>>()
        .into_iter()
        .collect();
    let defs: Vec<ProgressDef> = chains.iter().flatten().cloned().collect();
    if let Some(p) = resolve_pinned(&views, &r.run, &latest_names(r), &defs)
        && let Some(i) = metrics.iter().position(|m| *m == p)
    {
        let p = metrics.remove(i);
        metrics.insert(0, p);
    }
    let more_metrics = metrics.len().saturating_sub(8);
    metrics.truncate(8);
    let (ins, cols) = insight(ctx, &views, r, true, &metrics).await;

    let proj = project_name(&projects, r.project.as_deref()).map(|n| format!(" ({n})")).unwrap_or_default();
    let mut text = String::new();
    let _ = writeln!(
        text,
        "**{}**{proj}: {} {} (since {}) · started {} ago · last message {} ago{}",
        run_label(r),
        fmt::status_label(r.status),
        ctx.ago(r.status_since),
        ctx.clock(r.status_since),
        ctx.ago(r.first_seen),
        ctx.ago(r.last_seen),
        if r.archived { " · archived" } else { "" }
    );
    if let Some(reason) = r.reason.as_deref().filter(|s| !s.trim().is_empty()) {
        let _ = writeln!(text, "Reason: {}", fmt::truncate(reason, 200));
    }
    if !detail.ancestors.is_empty() {
        let chain: Vec<String> = detail.ancestors.iter().rev().map(|a| a.to_string()).collect();
        let _ = writeln!(text, "Under: {}", chain.join(" › "));
    }
    if !detail.children.is_empty() {
        let act: Vec<&RunSummary> = detail.children.iter().filter(|c| is_active(c)).collect();
        let list: Vec<String> = act.iter().take(5).map(|c| format!("{} {}", c.run, fmt::status_label(c.status))).collect();
        let extra = if act.len() > 5 { format!(", {}", fmt::more(act.len() - 5)) } else { String::new() };
        let _ = writeln!(
            text,
            "Children: {} ({} active{}{}{extra})",
            detail.children.len(),
            act.len(),
            if list.is_empty() { "" } else { ": " },
            list.join(", ")
        );
    }
    for b in &ins.bars {
        let _ = writeln!(text, "Progress: {}", bar_text(ctx, b));
    }
    let mut metrics_json = Vec::new();
    let mut mparts = Vec::new();
    for m in &metrics {
        let Some(v) = r.latest.get(m).map(|v| v.as_f64()) else { continue };
        let t = cols.get(m).and_then(|c| trend(&c.v));
        mparts.push(format!("{} {}{}", m, display_value(&views, &r.run, m, v), t.map(|t| format!(" {}", t.arrow())).unwrap_or_default()));
        metrics_json.push(json!({ "name": m, "value": v, "trend": t }));
    }
    if !mparts.is_empty() {
        let extra = if more_metrics > 0 { format!(" ({} more series)", more_metrics) } else { String::new() };
        let _ = writeln!(text, "Metrics: {}{extra}", mparts.join(", "));
    }
    if !ins.stats.is_empty() {
        let _ = writeln!(text, "Resources: {}", ins.stats.join(", "));
    }
    let mut leases_json = Vec::new();
    if let Ok(Reply::Resources { resources }) = ctx.query(Query::Resources).await {
        let mine: Vec<&LeaseView> = resources.iter().flat_map(|res| res.holders.iter().chain(&res.queue)).filter(|l| l.holder == r.run).collect();
        if !mine.is_empty() {
            let parts: Vec<String> = mine.iter().map(|l| format!("{} ({}, {})", l.resource, mode_name(l.mode), lease_age(ctx, l))).collect();
            let _ = writeln!(text, "Leases: {}", parts.join("; "));
        }
        leases_json = mine.iter().map(|l| json!(l)).collect();
    }
    let ev = Query::Events(EventQuery {
        run: Some(r.run.clone()),
        descendants: false,
        project: None,
        source: None,
        min_level: Some(Level::Warn),
        name: None,
        text: None,
        archived: ArchivedFilter::Include,
        before: None,
        limit: 5,
    });
    let mut warn_json = Vec::new();
    if let Ok(Reply::Events { mut events }) = ctx.query(ev).await {
        events.sort_by_key(|e| e.ts);
        if !events.is_empty() {
            let _ = writeln!(text, "Recent warnings:");
            for e in &events {
                let _ = writeln!(text, "  {} {} {}", ctx.clock(e.ts), level_name(e.level), fmt::truncate(&event_text(e), 160));
                warn_json.push(json!({ "ts": fmt::rfc3339(e.ts), "level": e.level, "text": event_text(e) }));
            }
        }
    }
    let mut j = run_json(ctx, r, &projects);
    if let Some((t, _)) = chat_of(r) {
        let _ = writeln!(text, "{t}");
    }
    let _ = write!(text, "→ {}", ctx.links.run(&rf));
    if !ties.is_empty() {
        let _ = write!(text, "\nAlso matched: {}", ties.iter().take(5).map(|t| t.run.to_string()).collect::<Vec<_>>().join(", "));
        j["also_matched"] = json!(ties.iter().take(5).map(|t| t.run.to_string()).collect::<Vec<_>>());
    }
    j["ancestors"] = json!(detail.ancestors.iter().map(|a| a.to_string()).collect::<Vec<_>>());
    j["children"] = json!(detail.children.iter().map(|c| json!({ "run": c.run.to_string(), "status": c.status })).collect::<Vec<_>>());
    j["progress"] = json!(ins.bars);
    j["metrics"] = Json::Array(metrics_json);
    j["stats"] = Json::Object(ins.stats_json.clone());
    j["leases"] = Json::Array(leases_json);
    j["warnings"] = Json::Array(warn_json);
    j["attrs"] = Json::Object(r.attrs.clone());
    Ok(Answer { text: with_note(&scope, text), data: j })
}

/// `recent_logs`: the last N log lines (≤ 200).
pub async fn recent_logs(
    ctx: &Ctx<'_>,
    cwd: Option<&str>,
    project: Option<&str>,
    run: Option<&str>,
    min_level: Option<&str>,
    text_filter: Option<&str>,
    limit: Option<u32>,
) -> Result<Answer, Fail> {
    let projects = ctx.projects().await?;
    let scope = match resolve_scope(ctx, &projects, cwd, project) {
        Ok(s) => s,
        Err(a) => return Ok(a),
    };
    let level = match min_level.map(str::trim).filter(|s| !s.is_empty()) {
        Some(l) => match parse_level(l) {
            Some(l) => Some(l),
            None => return Err(format!("unknown level `{l}`: use trace, debug, info, warn or error")),
        },
        None => None,
    };
    let run_ref = match run.map(str::trim).filter(|s| !s.is_empty()) {
        Some(q) => match find_run(ctx, &scope, q, false).await? {
            Found::Run { detail, .. } => Some(detail.summary.run),
            Found::Stop(a) => return Ok(a),
        },
        None => None,
    };
    let limit = limit.unwrap_or(DEFAULT_LOG_LINES).clamp(1, MAX_LOG_LINES);
    let text_filter = text_filter.map(str::trim).filter(|s| !s.is_empty());
    let q = EventQuery {
        run: run_ref.clone(),
        descendants: run_ref.is_some(),
        project: if run_ref.is_some() { None } else { scope.id().map(str::to_owned) },
        source: None,
        min_level: level,
        name: None,
        text: text_filter.map(str::to_owned),
        archived: ArchivedFilter::Exclude,
        before: None,
        limit,
    };
    let mut events = match ctx.query(Query::Events(q)).await? {
        Reply::Events { events } => events,
        other => return Err(unexpected(&other)),
    };
    events.sort_by_key(|e| e.ts);
    let rf = run_ref.as_ref().map(|r| r.to_string());
    let lvl = level.map(|l| level_name(l).to_lowercase());
    let url = ctx.links.logs(if rf.is_some() { None } else { scope.id() }, rf.as_deref(), lvl.as_deref(), text_filter);
    let mut what = Vec::new();
    if let Some(r) = &rf {
        what.push(format!("{r} and its children"));
    } else if let Some(n) = scope.name() {
        what.push(n.to_owned());
    }
    if let Some(l) = &lvl {
        what.push(format!("≥ {l}"));
    }
    if let Some(t) = text_filter {
        what.push(format!("matching “{t}”"));
    }
    let what = if what.is_empty() { String::new() } else { format!(" ({})", what.join(", ")) };
    let mut text = String::new();
    if events.is_empty() {
        let _ = write!(text, "No log lines{what}. {url}");
    } else {
        let _ = writeln!(text, "**Last {}**{what} → {url}", fmt::plural(events.len(), "log line", "log lines"));
        let today = ctx.now.to_zoned(ctx.tz.clone()).date();
        for e in &events {
            let z = e.ts.to_zoned(ctx.tz.clone());
            let t = if z.date() == today { z.strftime("%H:%M:%S").to_string() } else { z.strftime("%b %-d %H:%M:%S").to_string() };
            let who = if rf.as_deref() == Some(&e.run.to_string()) { String::new() } else { format!(" {}", e.run) };
            let _ = writeln!(text, "{t} {}{who}: {}", level_name(e.level), event_text(e));
        }
        if events.len() as u32 == limit {
            let _ = write!(text, "(limit {limit}; older lines on the logs page)");
        }
    }
    let lines: Vec<Json> = events
        .iter()
        .map(|e| json!({ "ts": fmt::rfc3339(e.ts), "level": e.level, "run": e.run.to_string(), "name": e.event.name, "message": event_text(e) }))
        .collect();
    Ok(Answer { text: with_note(&scope, text.trim_end().to_owned()), data: json!({ "scope": scope.json(), "run": rf, "lines": lines, "url": url }) })
}

fn glob_match(pat: &str, s: &str) -> bool {
    match pat.split_once('*') {
        None => pat == s,
        Some((pre, rest)) => {
            let Some(mut tail) = s.strip_prefix(pre) else { return false };
            // Each further `*`-separated piece must appear in order; the last anchors the end.
            let pieces: Vec<&str> = rest.split('*').collect();
            for (i, p) in pieces.iter().enumerate() {
                if i == pieces.len() - 1 {
                    return tail.ends_with(p);
                }
                match tail.find(p) {
                    Some(at) => tail = &tail[at + p.len()..],
                    None => return false,
                }
            }
            true
        }
    }
}

/// Values of a series reply: raw values, or bucket averages (with true
/// min/max from the buckets).
/// A series as (name, times in µs, values, true min/max for buckets).
type Points = (MetricName, Vec<i64>, Vec<f64>, Option<(f64, f64)>);

fn series_points(s: &SeriesData) -> Points {
    match s {
        SeriesData::Raw { name, ts_us, value, .. } => (name.clone(), ts_us.clone(), value.iter().map(|v| v.as_f64()).collect(), None),
        SeriesData::Buckets { name, ts_us, min, max, avg, .. } => {
            let lo = min.iter().map(|v| v.as_f64()).filter(|x| x.is_finite()).fold(f64::INFINITY, f64::min);
            let hi = max.iter().map(|v| v.as_f64()).filter(|x| x.is_finite()).fold(f64::NEG_INFINITY, f64::max);
            (name.clone(), ts_us.clone(), avg.iter().map(|v| v.as_f64()).collect(), lo.is_finite().then_some((lo, hi)))
        }
    }
}

fn downsample(ts: &[i64], v: &[f64], max: usize) -> Vec<(i64, f64)> {
    let pts: Vec<(i64, f64)> = ts.iter().copied().zip(v.iter().copied()).filter(|(_, x)| x.is_finite()).collect();
    if pts.len() <= max {
        return pts;
    }
    if max < 2 {
        return pts.last().copied().into_iter().collect();
    }
    (0..max).map(|i| pts[i * (pts.len() - 1) / (max - 1)]).collect()
}

/// `metric_history`: first/last/min/max/trend per series, plus optional
/// downsampled points.
pub async fn metric_history(
    ctx: &Ctx<'_>,
    cwd: Option<&str>,
    project: Option<&str>,
    run: &str,
    names: &[String],
    window: Option<&str>,
    points: Option<u32>,
) -> Result<Answer, Fail> {
    let projects = ctx.projects().await?;
    let scope = match resolve_scope(ctx, &projects, cwd, project) {
        Ok(s) => s,
        Err(a) => return Ok(a),
    };
    let (detail, _) = match find_run(ctx, &scope, run, false).await? {
        Found::Run { detail, ties } => (detail, ties),
        Found::Stop(a) => return Ok(a),
    };
    let r = &detail.summary;
    let known: Vec<MetricName> = detail.series.iter().map(|s| s.name.clone()).chain(r.latest.keys().cloned()).collect::<BTreeSet<_>>().into_iter().collect();
    let pats: Vec<&str> = names.iter().map(|s| s.trim()).filter(|s| !s.is_empty()).collect();
    let selected: Vec<MetricName> = if pats.is_empty() {
        known.iter().filter(|n| !is_stat(n.as_str())).take(8).cloned().collect()
    } else {
        known.iter().filter(|n| pats.iter().any(|p| glob_match(p, n.as_str()))).take(20).cloned().collect()
    };
    if selected.is_empty() {
        let list: Vec<&str> = known.iter().map(|n| n.as_str()).take(40).collect();
        return Ok(Answer {
            text: format!("{} has no series matching {}. Its series: {}", r.run, pats.join(", "), list.join(", ")),
            data: json!({ "run": r.run.to_string(), "matched": false, "series": list }),
        });
    }
    let from = match window.map(str::trim).filter(|s| !s.is_empty()) {
        Some(w) => {
            let d: Duration = w.parse().map_err(|e| format!("bad window `{w}` ({e}); use e.g. \"30m\", \"2h\", \"1d\""))?;
            Some(ctx.now.checked_sub(jiff::SignedDuration::try_from(d.as_std()).unwrap_or_default()).unwrap_or(ctx.now))
        }
        None => None,
    };
    let want_points = points.map(|p| (p as usize).min(MAX_HISTORY_POINTS)).unwrap_or(0);
    let views = ctx.views().await;
    let data = ctx.series(&r.run, selected.clone(), from).await;
    let span = match window.map(str::trim).filter(|s| !s.is_empty()) {
        Some(w) => format!("last {w}"),
        None => format!("whole run, {}", fmt::age(fmt::ms_between(r.first_seen, r.last_seen))),
    };
    let mut text = format!("**{}** series ({span}):\n", run_label(r));
    let mut out = Vec::new();
    for s in &data {
        let (name, ts, v, bucket_range) = series_points(s);
        let Some(mut t) = trend(&v) else {
            let _ = writeln!(text, "- {name}: no points in the window");
            out.push(json!({ "name": name, "points": 0 }));
            continue;
        };
        if let Some((lo, hi)) = bucket_range {
            t.min = lo;
            t.max = hi;
        }
        let f = |x: f64| display_value(&views, &r.run, &name, x);
        let _ = writeln!(
            text,
            "- {name}: {} now {} (first {}, min {}, max {}; {}{})",
            f(t.last),
            t.arrow(),
            f(t.first),
            f(t.min),
            f(t.max),
            fmt::plural(t.points, "point", "points"),
            if bucket_range.is_some() { ", bucketed" } else { "" }
        );
        let mut j = json!({ "name": name, "first": t.first, "last": t.last, "min": t.min, "max": t.max, "trend": t.dir, "count": t.points,
            "from": ts.first().and_then(|&u| jiff::Timestamp::from_microsecond(u).ok()).map(fmt::rfc3339),
            "to": ts.last().and_then(|&u| jiff::Timestamp::from_microsecond(u).ok()).map(fmt::rfc3339) });
        if want_points > 0 {
            let pts = downsample(&ts, &v, want_points);
            let vals: Vec<String> = pts.iter().map(|(_, x)| fmt::number(*x)).collect();
            let _ = writeln!(text, "  points: {}", vals.join(", "));
            j["points"] = Json::Array(
                pts.iter().map(|(u, x)| json!([jiff::Timestamp::from_microsecond(*u).ok().map(fmt::rfc3339), x])).collect(),
            );
        }
        out.push(j);
    }
    let _ = write!(text, "→ {}", ctx.links.run(&r.run.to_string()));
    Ok(Answer { text, data: json!({ "run": r.run.to_string(), "window": window, "series": out, "url": ctx.links.run(&r.run.to_string()) }) })
}

/// `locks`: resources, holders and queues.
pub async fn locks(ctx: &Ctx<'_>) -> Result<Answer, Fail> {
    let resources: Vec<ResourceView> = match ctx.query(Query::Resources).await? {
        Reply::Resources { resources } => resources,
        other => return Err(unexpected(&other)),
    };
    let url = ctx.links.resources();
    if resources.is_empty() {
        return Ok(Answer { text: format!("No resources or leases. {url}"), data: json!({ "resources": [], "url": url }) });
    }
    let mut text = format!("**{}** → {url}\n", fmt::plural(resources.len(), "resource", "resources"));
    for res in &resources {
        let held = if res.holders.is_empty() {
            "free".to_owned()
        } else {
            let hs: Vec<String> = res
                .holders
                .iter()
                .map(|l| format!("{} ({}, {}{})", l.holder, mode_name(l.mode), lease_age(ctx, l), l.note.as_deref().map(|n| format!(", “{}”", fmt::truncate(n, 60))).unwrap_or_default()))
                .collect();
            format!("held by {}", hs.join("; "))
        };
        let _ = writeln!(text, "- **{}** (capacity {}): {held}", res.name, res.capacity);
        if !res.queue.is_empty() {
            for l in res.queue.iter().take(5) {
                let _ = writeln!(
                    text,
                    "  queued: {} ({}, {}{})",
                    l.holder,
                    mode_name(l.mode),
                    lease_age(ctx, l),
                    l.note.as_deref().map(|n| format!(", “{}”", fmt::truncate(n, 60))).unwrap_or_default()
                );
            }
            if res.queue.len() > 5 {
                let _ = writeln!(text, "  {}", fmt::more(res.queue.len() - 5));
            }
        }
    }
    Ok(Answer { text: text.trim_end().to_owned(), data: json!({ "resources": resources, "url": url }) })
}

fn alert_state_name(s: AlertState) -> &'static str {
    match s {
        AlertState::Pending => "pending",
        AlertState::Firing => "firing",
        AlertState::Resolved => "resolved",
    }
}

/// `alerts`: firing and pending alerts (optionally resolved too).
pub async fn alerts(ctx: &Ctx<'_>, cwd: Option<&str>, project: Option<&str>, open_only: Option<bool>) -> Result<Answer, Fail> {
    let open_only = open_only.unwrap_or(true);
    let mut list: Vec<AlertView> = match ctx.query(Query::Alerts { open_only }).await? {
        Reply::Alerts { alerts } => alerts,
        other => return Err(unexpected(&other)),
    };
    let scope = if cwd.is_some() || project.is_some() {
        let projects = ctx.projects().await?;
        match resolve_scope(ctx, &projects, cwd, project) {
            Ok(s) => s,
            Err(a) => return Ok(a),
        }
    } else {
        Scope::All { note: None }
    };
    if let Some(id) = scope.id() {
        let runs = ctx.runs(RunFilter { project: Some(id.to_owned()), archived: ArchivedFilter::Include, limit: Some(5000), ..Default::default() }).await?;
        let refs: BTreeSet<RunRef> = runs.into_iter().map(|r| r.run).collect();
        list.retain(|a| refs.contains(&a.run));
    }
    let rank = |s: AlertState| match s {
        AlertState::Firing => 0,
        AlertState::Pending => 1,
        AlertState::Resolved => 2,
    };
    list.sort_by(|a, b| rank(a.state).cmp(&rank(b.state)).then(b.since.cmp(&a.since)));
    let url = ctx.links.alerts();
    let where_ = scope.name().map(|n| format!(" in {n}")).unwrap_or_default();
    let mut text = String::new();
    if list.is_empty() {
        let _ = write!(text, "No {}alerts{where_}. {url}", if open_only { "open " } else { "" });
    } else {
        let firing = list.iter().filter(|a| a.state == AlertState::Firing).count();
        let _ = writeln!(text, "**{} alerts{where_}** ({firing} firing) → {url}", list.len());
        for a in list.iter().take(20) {
            let _ = writeln!(
                text,
                "- {} {}: {} — {}: {} (id {}{})",
                alert_state_name(a.state),
                ctx.ago(a.since),
                a.rule,
                a.run,
                fmt::truncate(&a.message, 120),
                a.id,
                if a.acked { ", acked" } else { "" }
            );
        }
        if list.len() > 20 {
            let _ = writeln!(text, "{}", fmt::more(list.len() - 20));
        }
    }
    let items: Vec<Json> = list
        .iter()
        .take(50)
        .map(|a| {
            json!({ "id": a.id, "rule": a.rule, "run": a.run.to_string(), "state": a.state, "since": fmt::rfc3339(a.since), "acked": a.acked,
            "message": a.message, "url": ctx.links.run(&a.run.to_string()) })
        })
        .collect();
    Ok(Answer { text: with_note(&scope, text.trim_end().to_owned()), data: json!({ "scope": scope.json(), "count": list.len(), "alerts": items, "url": url }) })
}

/// `ack_alert`: stop an alert's repeats.
pub async fn ack_alert(ctx: &Ctx<'_>, alert: u64) -> Result<Answer, Fail> {
    let known = match ctx.query(Query::Alerts { open_only: false }).await {
        Ok(Reply::Alerts { alerts }) => alerts.into_iter().find(|a| a.id == alert),
        _ => None,
    };
    ctx.command(Command::AckAlert { alert }).await?;
    let what = known.as_ref().map(|a| format!(" ({} on {}, {})", a.rule, a.run, alert_state_name(a.state))).unwrap_or_default();
    Ok(Answer { text: format!("Acknowledged alert {alert}{what}. It won't repeat."), data: json!({ "acked": alert, "ok": true }) })
}

/// `mute`: silence a run, a source or a rule for a while (or unmute).
pub async fn mute(
    ctx: &Ctx<'_>,
    cwd: Option<&str>,
    project: Option<&str>,
    target: &str,
    kind: Option<&str>,
    for_: Option<&str>,
    unmute: bool,
) -> Result<Answer, Fail> {
    let target = target.trim();
    let kind = kind.map(|k| k.trim().to_lowercase()).filter(|k| !k.is_empty());
    let (kind, value) = match (kind, target.split_once(':')) {
        (Some(k), _) => (k, target.to_owned()),
        (None, Some((k, v))) if matches!(k.trim(), "run" | "source" | "rule") => (k.trim().to_owned(), v.trim().to_owned()),
        (None, _) if target.contains('/') => ("run".to_owned(), target.to_owned()),
        (None, _) => {
            // A rule name, a source, or a run search, in that order.
            let rules: Vec<String> = match ctx.query(Query::AlertRules).await {
                Ok(Reply::AlertRules { rules }) => rules.into_iter().map(|r| r.name).collect(),
                _ => Vec::new(),
            };
            if let Some(r) = rules.iter().find(|r| r.eq_ignore_ascii_case(target)) {
                ("rule".to_owned(), r.clone())
            } else if Source::new(target).is_ok()
                && !ctx.runs(RunFilter { source: Some(target.to_owned()), limit: Some(1), archived: ArchivedFilter::Include, ..Default::default() }).await?.is_empty()
            {
                ("source".to_owned(), target.to_owned())
            } else {
                ("run".to_owned(), target.to_owned())
            }
        }
    };
    let mt = match kind.as_str() {
        "rule" => MuteTarget::Rule { rule: value.clone() },
        "source" => MuteTarget::Source { source: Source::new(value.as_str()).map_err(|e| format!("bad source `{value}`: {e}"))? },
        "run" => {
            let projects = ctx.projects().await?;
            let scope = match resolve_scope(ctx, &projects, cwd, project) {
                Ok(s) => s,
                Err(a) => return Ok(a),
            };
            match find_run(ctx, &scope, &value, true).await? {
                Found::Run { detail, .. } => MuteTarget::Run { run: detail.summary.run },
                Found::Stop(a) => return Ok(a),
            }
        }
        other => return Err(format!("unknown mute kind `{other}`: use run, source or rule")),
    };
    let desc = match &mt {
        MuteTarget::Run { run } => format!("run {run}"),
        MuteTarget::Source { source } => format!("source {source}"),
        MuteTarget::Rule { rule } => format!("rule “{rule}”"),
    };
    if unmute {
        ctx.command(Command::Unmute { target: mt.clone() }).await?;
        return Ok(Answer { text: format!("Unmuted {desc}."), data: json!({ "unmuted": mt, "ok": true }) });
    }
    let f = for_.map(str::trim).filter(|s| !s.is_empty()).unwrap_or("1h");
    let d: Duration = f.parse().map_err(|e| format!("bad duration `{f}` ({e}); use e.g. \"30m\", \"2h\""))?;
    ctx.command(Command::Mute { target: mt.clone(), for_: d }).await?;
    let until = ctx.now.checked_add(jiff::SignedDuration::try_from(d.as_std()).unwrap_or_default()).unwrap_or(ctx.now);
    Ok(Answer {
        text: format!("Muted {desc} for {d} (until {}). Alerts are still recorded; notifications are not sent.", ctx.clock(until)),
        data: json!({ "muted": mt, "for": d, "until": fmt::rfc3339(until), "ok": true }),
    })
}

/// `archive_run`: hide a run from the overview (data kept), or bring it back.
pub async fn archive_run(ctx: &Ctx<'_>, cwd: Option<&str>, project: Option<&str>, run: &str, archived: bool) -> Result<Answer, Fail> {
    let projects = ctx.projects().await?;
    let scope = match resolve_scope(ctx, &projects, cwd, project) {
        Ok(s) => s,
        Err(a) => return Ok(a),
    };
    let detail = match find_run(ctx, &scope, run, true).await? {
        Found::Run { detail, .. } => detail,
        Found::Stop(a) => return Ok(a),
    };
    let r = &detail.summary;
    ctx.command(Command::ArchiveRun { run: r.run.clone(), archived }).await?;
    let text = if archived {
        format!("Archived {}: hidden from the overview and “needs you”; data kept. Undo with archive_run archived=false.", run_label(r))
    } else {
        format!("Unarchived {}. {}", run_label(r), ctx.links.run(&r.run.to_string()))
    };
    Ok(Answer { text, data: json!({ "run": r.run.to_string(), "archived": archived, "ok": true }) })
}
