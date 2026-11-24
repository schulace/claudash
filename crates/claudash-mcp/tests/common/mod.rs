//! A fake [`ApiHandle`] with fixture data: two projects (a Windows root and
//! a WSL-style root) plus a hidden one, runs in every status, a training
//! run with `epoch`/`epoch_total` history and process stats, Claude
//! sessions with `todo.*` and chat links, a lock with a queue, and alerts.
#![allow(dead_code)]

use claudash_mcp::ApiHandle;
use claudash_mcp::answers::Ctx;
use claudash_mcp::format::Links;
use claudash_proto::api::*;
use claudash_proto::ingest::{Event, Level, Value};
use claudash_proto::{MetricName, RunRef};
use jiff::Timestamp;
use jiff::tz::TimeZone;
use std::collections::BTreeMap;
use std::sync::Mutex;

pub const NOW: &str = "2026-11-23T14:26:00Z";
pub const ADF: &str = "github.com/me/adfucker";
pub const DASH: &str = "github.com/me/claudash";
pub const OLD: &str = "github.com/me/old";

pub fn now() -> Timestamp {
    NOW.parse().unwrap()
}

pub fn ago(min: f64) -> Timestamp {
    now().checked_sub(jiff::SignedDuration::from_secs_f64(min * 60.0)).unwrap()
}

fn rr(s: &str) -> RunRef {
    s.parse().unwrap()
}

fn m(s: &str) -> MetricName {
    MetricName::new(s).unwrap()
}

fn project(id: &str, name: &str, prio: ProjectPriority, roots: &[&str], counts: (u32, u32, u32)) -> ProjectInfo {
    ProjectInfo {
        id: id.into(),
        name: name.into(),
        priority: prio,
        label: None,
        roots: roots.iter().map(|s| s.to_string()).collect(),
        runs: counts.0,
        active: counts.1,
        needs_you: counts.2,
        last_seen: Some(ago(1.0)),
        archived: false,
    }
}

struct RunSpec<'a> {
    run: &'a str,
    project: &'a str,
    status: RunStatus,
    since_min: f64,
    started_min: f64,
    owner: Option<&'a str>,
    reason: Option<&'a str>,
    title: Option<&'a str>,
    latest: &'a [(&'a str, f64)],
    attrs: serde_json::Value,
}

fn run(s: RunSpec) -> RunSummary {
    RunSummary {
        id: 0,
        run: rr(s.run),
        title: s.title.map(str::to_owned),
        title_by_user: false,
        dismissed: false,
        lock: None,
        owner: s.owner.map(rr),
        project: Some(s.project.to_owned()),
        archived: false,
        archived_at: None,
        waiting_on: None,
        status: s.status,
        status_since: ago(s.since_min),
        reason: s.reason.map(str::to_owned),
        first_seen: ago(s.started_min),
        last_seen: ago(s.since_min.min(0.1)),
        n: 100,
        attrs: s.attrs.as_object().cloned().unwrap_or_default(),
        latest: s.latest.iter().map(|(k, v)| (m(k), Value::Num(*v))).collect(),
    }
}

pub fn runs() -> Vec<RunSummary> {
    let gib = 1024.0 * 1024.0 * 1024.0;
    let mut v = vec![
        run(RunSpec {
            run: "claude-code/8c1e",
            project: ADF,
            status: RunStatus::NeedsInput,
            since_min: 4.0,
            started_min: 50.0,
            owner: None,
            reason: Some("Permission: Bash(git push)"),
            title: None,
            latest: &[("todo.done", 3.0), ("todo.total", 7.0)],
            attrs: serde_json::json!({
                "claude_url": "https://claude.ai/code/session_abc", "claude_title": "fix the tests",
                "claude_surface": "remote_control", "claude_resume": "claude --resume 8c1e", "todo.current": "Write the golden tests"
            }),
        }),
        run(RunSpec {
            run: "train-seg/seg-23a",
            project: ADF,
            status: RunStatus::Running,
            since_min: 23.0,
            started_min: 40.0,
            owner: Some("claude-code/8c1e"),
            reason: None,
            title: Some("Segmenter training"),
            latest: &[
                ("epoch", 18.0),
                ("epoch_total", 30.0),
                ("loss", 0.314),
                ("lr", 0.0003),
                ("proc.rss_bytes", 6.9 * gib),
                ("proc.cpu_cores", 1.8),
                ("gpu.0.util", 0.87),
            ],
            attrs: serde_json::json!({}),
        }),
        run(RunSpec {
            run: "bench/detector",
            project: ADF,
            status: RunStatus::Done,
            since_min: 60.0,
            started_min: 70.0,
            owner: None,
            reason: None,
            title: None,
            latest: &[("items", 1000.0)],
            attrs: serde_json::json!({}),
        }),
        run(RunSpec {
            run: "bench/next",
            project: ADF,
            status: RunStatus::Running,
            since_min: 5.0,
            started_min: 5.0,
            owner: None,
            reason: None,
            title: Some("detector benchmark"),
            latest: &[],
            attrs: serde_json::json!({}),
        }),
        run(RunSpec {
            run: "claude-code/77aa",
            project: DASH,
            status: RunStatus::Idle,
            since_min: 2.0,
            started_min: 30.0,
            owner: None,
            reason: None,
            title: None,
            latest: &[],
            attrs: serde_json::json!({ "claude_turn_ended": true, "claude_resume": "claude --resume 77aa", "claude_surface": "claude-desktop", "claude_title": "refactor relay",
                "claude_url": "https://evil.example/claude.ai/" }),
        }),
        run(RunSpec {
            run: "build/ci",
            project: DASH,
            status: RunStatus::Error,
            since_min: 10.0,
            started_min: 15.0,
            owner: None,
            reason: Some("exit 101"),
            title: None,
            latest: &[],
            attrs: serde_json::json!({}),
        }),
        run(RunSpec {
            run: "train-seg/old-lost",
            project: DASH,
            status: RunStatus::Lost,
            since_min: 2.0 * 24.0 * 60.0,
            started_min: 3.0 * 24.0 * 60.0,
            owner: None,
            reason: None,
            title: None,
            latest: &[],
            attrs: serde_json::json!({}),
        }),
        run(RunSpec {
            run: "script/silent",
            project: DASH,
            status: RunStatus::Silent,
            since_min: 6.0,
            started_min: 20.0,
            owner: None,
            reason: None,
            title: None,
            latest: &[],
            attrs: serde_json::json!({}),
        }),
        run(RunSpec {
            run: "claude-code/hid",
            project: OLD,
            status: RunStatus::NeedsInput,
            since_min: 30.0,
            started_min: 40.0,
            owner: None,
            reason: Some("question"),
            title: None,
            latest: &[],
            attrs: serde_json::json!({}),
        }),
    ];
    for (i, r) in v.iter_mut().enumerate() {
        r.id = i as u64 + 1;
    }
    v
}

pub fn projects() -> Vec<ProjectInfo> {
    vec![
        project(ADF, "adfucker", ProjectPriority::Pinned, &[r"C:\Users\me\prog\adfucker"], (4, 3, 1)),
        project(DASH, "claudash", ProjectPriority::Normal, &["/mnt/c/Users/me/prog/claudash"], (4, 3, 3)),
        project(OLD, "old", ProjectPriority::Hidden, &["/home/me/old"], (1, 1, 1)),
    ]
}

/// `epoch` 9 → 18 over the last 30 minutes, one message a minute; `loss`
/// falling; `epoch_total` sent once.
fn history(name: &str) -> Option<SeriesData> {
    let ts = |i: i64| ago(29.0 - i as f64).as_microsecond();
    let (ts_us, n, value): (Vec<i64>, Vec<u64>, Vec<Value>) = match name {
        "epoch" => (0..30).map(|i| (ts(i), i as u64, Value::Num(9.0 + ((i * 10) / 30) as f64))).fold((vec![], vec![], vec![]), push3),
        "epoch_total" => (vec![ts(0)], vec![0], vec![Value::Num(30.0)]),
        "loss" => (0..30).map(|i| (ts(i), i as u64, Value::Num(0.9 - i as f64 * 0.02))).fold((vec![], vec![], vec![]), push3),
        _ => return None,
    };
    let len = n.len();
    Some(SeriesData::Raw { run: rr("train-seg/seg-23a"), name: m(name), ts_us, n, step: vec![None; len], value })
}

type Cols3 = (Vec<i64>, Vec<u64>, Vec<Value>);

fn push3(mut acc: Cols3, (t, n, v): (i64, u64, Value)) -> Cols3 {
    acc.0.push(t);
    acc.1.push(n);
    acc.2.push(v);
    acc
}

fn lease(id: u64, holder: &str, state: LeaseState, requested_min: f64, note: Option<&str>) -> LeaseView {
    LeaseView {
        id,
        resource: claudash_proto::ResourceName::new("gpu0").unwrap(),
        mode: LockMode::Exclusive,
        holder: rr(holder),
        state,
        priority: 0,
        note: note.map(str::to_owned),
        requested: ago(requested_min),
        expires: None,
    }
}

pub fn resources() -> Vec<ResourceView> {
    vec![ResourceView {
        name: claudash_proto::ResourceName::new("gpu0").unwrap(),
        capacity: 1,
        holders: vec![lease(1, "train-seg/seg-23a", LeaseState::Granted { fence: 3, granted: ago(20.0) }, 21.0, Some("python train.py"))],
        queue: vec![lease(2, "bench/next", LeaseState::Queued { position: 1 }, 5.0, Some("cargo bench"))],
    }]
}

pub fn alerts() -> Vec<AlertView> {
    let a = |id, rule: &str, run: &str, state, min, msg: &str| AlertView {
        id,
        rule: rule.into(),
        run: rr(run),
        state,
        since: ago(min),
        acked: false,
        message: msg.into(),
        notify: vec!["phone".into()],
        browser: false,
    };
    vec![
        a(42, "agent needs me", "claude-code/8c1e", AlertState::Firing, 3.0, "Permission: Bash(git push)"),
        a(43, "run went quiet", "script/silent", AlertState::Pending, 1.0, "silent for 6m"),
        a(41, "loss blew up", "train-seg/old-lost", AlertState::Resolved, 3000.0, "loss NaN"),
    ]
}

pub fn events() -> Vec<EventView> {
    let e = |run: &str, min, level, msg: &str| EventView {
        run: rr(run),
        ts: ago(min),
        level,
        event: Event { name: Some("log".into()), msg: Some(msg.into()), attrs: Default::default() },
    };
    vec![
        e("train-seg/seg-23a", 12.0, Level::Warn, "loss spike at step 4200"),
        e("train-seg/seg-23a", 1.0, Level::Info, &format!("epoch 18 done {}", "x".repeat(400))),
        e("build/ci", 10.0, Level::Error, "error[E0308]: mismatched types"),
        e("claude-code/8c1e", 4.0, Level::Info, "Bash(git push)"),
    ]
}

#[derive(Default)]
pub struct Fake {
    pub requests: Mutex<Vec<Request>>,
    pub public: Option<String>,
}

impl Fake {
    pub fn commands(&self) -> Vec<Command> {
        self.requests
            .lock()
            .unwrap()
            .iter()
            .filter_map(|r| match r {
                Request::Command(c) => Some(c.clone()),
                Request::Query(_) => None,
            })
            .collect()
    }

    fn detail(&self, run: &RunRef) -> Option<RunDetail> {
        let all = runs();
        let s = all.iter().find(|r| &r.run == run)?.clone();
        let mut ancestors = Vec::new();
        let mut cur = s.owner.clone();
        while let Some(o) = cur {
            cur = all.iter().find(|r| r.run == o).and_then(|r| r.owner.clone());
            ancestors.push(o);
        }
        let series = s
            .latest
            .iter()
            .map(|(k, v)| SeriesInfo { run: s.run.clone(), name: k.clone(), count: 30, first: s.first_seen, last: s.last_seen, last_value: *v })
            .collect();
        let children = all.iter().filter(|r| r.owner.as_ref() == Some(run)).cloned().collect();
        Some(RunDetail { summary: s, series, children, ancestors })
    }

    fn answer(&self, req: Request) -> Response {
        let ok = Response::Ok;
        match req {
            Request::Command(_) => ok(Reply::Ok),
            Request::Query(q) => match q {
                Query::Projects { .. } => ok(Reply::Projects { projects: projects() }),
                Query::Runs(f) => {
                    let mut rs: Vec<RunSummary> = runs()
                        .into_iter()
                        .filter(|r| f.project.as_ref().is_none_or(|p| r.project.as_ref() == Some(p)))
                        .filter(|r| f.status.is_empty() || f.status.contains(&r.status))
                        .filter(|r| !f.active || !matches!(r.status, RunStatus::Done | RunStatus::Error))
                        .filter(|r| f.source.as_ref().is_none_or(|s| r.run.source.as_str() == s))
                        .collect();
                    rs.sort_by_key(|r| std::cmp::Reverse(r.first_seen));
                    if let Some(l) = f.limit {
                        rs.truncate(l as usize);
                    }
                    ok(Reply::Runs { runs: rs })
                }
                Query::Run { run } => match self.detail(&run) {
                    Some(d) => ok(Reply::Run(Box::new(d))),
                    None => Response::Error(ApiError { code: ErrorCode::NotFound, message: format!("no run {run}") }),
                },
                Query::Series(q) => {
                    let all = runs();
                    let r = all.iter().find(|r| r.run == q.run);
                    let series = q
                        .names
                        .iter()
                        .filter_map(|n| {
                            if q.run.to_string() == "train-seg/seg-23a"
                                && let Some(h) = history(n.as_str())
                            {
                                return Some(h);
                            }
                            let v = *r?.latest.get(n)?;
                            Some(SeriesData::Raw {
                                run: q.run.clone(),
                                name: n.clone(),
                                ts_us: vec![ago(1.0).as_microsecond()],
                                n: vec![99],
                                step: vec![None],
                                value: vec![v],
                            })
                        })
                        .collect();
                    ok(Reply::Series { series })
                }
                Query::Events(q) => {
                    let mut es: Vec<EventView> = events()
                        .into_iter()
                        .filter(|e| q.run.as_ref().is_none_or(|r| &e.run == r))
                        .filter(|e| q.min_level.is_none_or(|l| e.level >= l))
                        .filter(|e| q.text.as_ref().is_none_or(|t| e.event.msg.as_deref().unwrap_or("").to_lowercase().contains(&t.to_lowercase())))
                        .filter(|e| {
                            q.project.as_ref().is_none_or(|p| runs().iter().any(|r| r.run == e.run && r.project.as_ref() == Some(p)))
                        })
                        .collect();
                    es.sort_by_key(|e| std::cmp::Reverse(e.ts));
                    es.truncate(q.limit as usize);
                    ok(Reply::Events { events: es })
                }
                Query::Alerts { open_only } => {
                    ok(Reply::Alerts { alerts: alerts().into_iter().filter(|a| !open_only || a.state != AlertState::Resolved).collect() })
                }
                Query::Resources => ok(Reply::Resources { resources: resources() }),
                Query::Views { .. } => ok(Reply::Views { views: vec![] }),
                Query::AlertRules => ok(Reply::AlertRules {
                    rules: vec![AlertRuleView {
                        name: "agent needs me".into(),
                        notify: vec![],
                        browser: false,
                        priority: None,
                        rule: serde_json::json!({}),
                    }],
                }),
                other => Response::Error(ApiError { code: ErrorCode::BadRequest, message: format!("fake: unsupported {other:?}") }),
            },
        }
    }
}

#[async_trait::async_trait]
impl ApiHandle for Fake {
    async fn call(&self, req: Request) -> Response {
        self.requests.lock().unwrap().push(req.clone());
        self.answer(req)
    }
    fn public_url(&self) -> Option<String> {
        self.public.clone()
    }
}

pub fn ctx(api: &Fake) -> Ctx<'_> {
    Ctx { api, links: Links::new("http://pc:7700"), now: now(), tz: TimeZone::UTC }
}

pub fn latest_map(pairs: &[(&str, f64)]) -> BTreeMap<MetricName, Value> {
    pairs.iter().map(|(k, v)| (m(k), Value::Num(*v))).collect()
}
