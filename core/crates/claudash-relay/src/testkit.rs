//! Test helpers for the relay and its adapters (not for use outside tests):
//! a tiny fake claudash server that records every `/api/v1/rpc` request, can
//! fail on purpose, drops duplicates by `origin.relay` + `seq` like the real
//! one, has toy leases, and answers run queries from a list of runs; and a
//! fake environment.

use axum::Router;
use axum::extract::State;
use axum::http::StatusCode;
use axum::response::{IntoResponse, Response as HttpResponse};
use axum::routing::post;
use claudash_proto::Timestamp;
use claudash_proto::api::{
  ApiError, AttrOp, Command, ErrorCode, LeaseState, LeaseView, LockMode, Query, Reply, Request, Response, RunFilter, RunSummary,
};
use claudash_proto::ingest::{Body, Message};
use std::collections::{HashMap, VecDeque};
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant};
use tokio::sync::Notify;

#[derive(Default)]
pub struct Leases {
  pub next_id: u64,
  pub fence: u64,
  pub all: HashMap<u64, LeaseView>,
  pub holders: HashMap<String, Vec<u64>>,
  pub queues: HashMap<String, VecDeque<u64>>,
  /// (lease, resource, event) in order: "granted", "released".
  pub log: Vec<(u64, String, &'static str)>,
}

#[derive(Default)]
pub struct FakeState {
  pub requests: Vec<Request>,
  /// Answer this many requests with HTTP 503 without looking at them.
  pub fail_next: u32,
  /// Take in this many batches, then answer 503 anyway (the relay
  /// retries; the second copy must be dropped as duplicates).
  pub fail_after_accept: u32,
  pub high_water: HashMap<String, u64>,
  pub accepted: Vec<Message>,
  pub duplicates: u64,
  pub leases: Leases,
  /// Renewals answer "expired".
  pub expire_on_renew: bool,
  /// What `Query::Runs` answers from (see [`runs_matching`]).
  pub runs: Vec<RunSummary>,
}

#[derive(Clone)]
pub struct Fake {
  pub url: String,
  pub state: Arc<Mutex<FakeState>>,
  pub changed: Arc<Notify>,
}

fn api_err(code: ErrorCode, message: &str) -> Response {
  Response::Error(ApiError { code, message: message.into() })
}

fn try_grant(l: &mut Leases, resource: &str) {
  loop {
    let Some(&front) = l.queues.get(resource).and_then(|q| q.front()) else { return };
    let holders = l.holders.entry(resource.into()).or_default();
    let mode = l.all[&front].mode;
    let ok = holders.is_empty() || (mode == LockMode::Shared && holders.iter().all(|h| l.all[h].mode == LockMode::Shared));
    if !ok {
      return;
    }
    l.queues.get_mut(resource).unwrap().pop_front();
    holders.push(front);
    l.fence += 1;
    let lease = l.all.get_mut(&front).unwrap();
    lease.state = LeaseState::Granted { fence: l.fence, granted: Timestamp::now() };
    l.log.push((front, resource.into(), "granted"));
  }
}

fn release(l: &mut Leases, id: u64) {
  let Some(lease) = l.all.get_mut(&id) else { return };
  let res = lease.resource.to_string();
  lease.state = LeaseState::Released;
  if let Some(h) = l.holders.get_mut(&res) {
    h.retain(|x| *x != id);
  }
  if let Some(q) = l.queues.get_mut(&res) {
    q.retain(|x| *x != id);
  }
  l.log.push((id, res.clone(), "released"));
  try_grant(l, &res);
}

async fn rpc(State(f): State<Fake>, body: String) -> HttpResponse {
  let req: Request = match serde_json::from_str(&body) {
    Ok(r) => r,
    Err(e) => {
      let r = api_err(ErrorCode::BadRequest, &e.to_string());
      return (StatusCode::BAD_REQUEST, axum::Json(r)).into_response();
    }
  };
  {
    let mut s = f.state.lock().unwrap();
    s.requests.push(req.clone());
    if s.fail_next > 0 {
      s.fail_next -= 1;
      return (StatusCode::SERVICE_UNAVAILABLE, "try later").into_response();
    }
  }
  let resp = match req {
    Request::Command(Command::Ingest(batch)) => {
      let mut s = f.state.lock().unwrap();
      let (mut accepted, mut dups) = (0u32, 0u32);
      let relay = batch.origin.as_ref().map(|o| o.relay.clone()).unwrap_or_default();
      for m in batch.messages {
        if let Some(seq) = m.seq {
          let hw = s.high_water.entry(relay.clone()).or_default();
          if seq <= *hw {
            dups += 1;
            continue;
          }
          *hw = seq;
        }
        accepted += 1;
        s.accepted.push(m);
      }
      s.duplicates += dups as u64;
      f.changed.notify_waiters();
      if s.fail_after_accept > 0 {
        s.fail_after_accept -= 1;
        return (StatusCode::SERVICE_UNAVAILABLE, "lost the answer").into_response();
      }
      Response::Ok(Reply::Ingested { accepted, duplicates: dups, rejected: vec![] })
    }
    Request::Command(Command::Acquire(a)) => {
      let res = a.resource.to_string();
      let id = {
        let mut s = f.state.lock().unwrap();
        let l = &mut s.leases;
        l.next_id += 1;
        let id = l.next_id;
        l.all.insert(
          id,
          LeaseView {
            id,
            resource: a.resource.clone(),
            scope: a.scope.clone().unwrap_or_default(),
            mode: a.mode,
            holder: a.holder.clone(),
            state: LeaseState::Queued { position: 0 },
            priority: a.priority,
            note: a.note.clone(),
            requested: Timestamp::now(),
            expires: None,
          },
        );
        l.queues.entry(res.clone()).or_default().push_back(id);
        try_grant(l, &res);
        id
      };
      let deadline = Instant::now() + a.wait.map(|w| w.as_std()).unwrap_or_default();
      loop {
        let notified = f.changed.notified();
        {
          let s = f.state.lock().unwrap();
          let lease = &s.leases.all[&id];
          if matches!(lease.state, LeaseState::Granted { .. }) || Instant::now() >= deadline {
            // Granted, or the wait ran out: the lease as it is
            // (still queued, with its 1-based position).
            let mut view = lease.clone();
            if let LeaseState::Queued { position } = &mut view.state {
              let q = &s.leases.queues[&res];
              *position = q.iter().position(|x| *x == id).map_or(0, |p| p as u32 + 1);
            }
            break Response::Ok(Reply::Lease(view));
          }
        }
        let left = deadline.saturating_duration_since(Instant::now());
        let _ = tokio::time::timeout(left.min(Duration::from_millis(50)), notified).await;
      }
    }
    Request::Command(Command::Renew { lease }) => {
      let mut s = f.state.lock().unwrap();
      let expire = s.expire_on_renew;
      match s.leases.all.get_mut(&lease) {
        Some(l) => {
          if expire {
            l.state = LeaseState::Expired;
          }
          Response::Ok(Reply::Lease(l.clone()))
        }
        None => api_err(ErrorCode::NotFound, "no such lease"),
      }
    }
    Request::Command(Command::Release { lease }) => {
      let mut s = f.state.lock().unwrap();
      release(&mut s.leases, lease);
      f.changed.notify_waiters();
      Response::Ok(Reply::Ok)
    }
    // Recorded in `requests`; the fake has no runs to move.
    Request::Command(Command::AdoptRuns { .. }) => Response::Ok(Reply::Adopted { runs: 0 }),
    Request::Query(Query::Runs(filter)) => Response::Ok(Reply::Runs { runs: runs_matching(&f.state.lock().unwrap().runs, &filter) }),
    _ => api_err(ErrorCode::BadRequest, "not in the fake"),
  };
  (StatusCode::OK, axum::Json(resp)).into_response()
}

/// The runs the fake answers `filter` with. Only what the relay asks:
/// `descendants_of` (through `owner`), `status`, and `exists` attr filters.
pub fn runs_matching(runs: &[RunSummary], filter: &RunFilter) -> Vec<RunSummary> {
  let under = |r: &RunSummary, top: &claudash_proto::RunRef| {
    let mut owner = r.owner.clone();
    for _ in 0..runs.len() + 1 {
      match owner {
        Some(o) if &o == top => return true,
        Some(o) => owner = runs.iter().find(|x| x.run == o).and_then(|x| x.owner.clone()),
        None => return false,
      }
    }
    false
  };
  runs
    .iter()
    .filter(|r| filter.descendants_of.as_ref().is_none_or(|top| under(r, top)))
    .filter(|r| filter.status.is_empty() || filter.status.contains(&r.status))
    .filter(|r| filter.attrs.iter().all(|a| a.op != AttrOp::Exists || a.path.first().is_some_and(|k| r.attrs.contains_key(k.as_str()))))
    .cloned()
    .collect()
}

impl Fake {
  pub async fn start() -> Self {
    let l = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
    let url = format!("http://{}", l.local_addr().unwrap());
    let f = Fake { url, state: Arc::default(), changed: Arc::new(Notify::new()) };
    let app = Router::new().route("/api/v1/rpc", post(rpc)).with_state(f.clone());
    tokio::spawn(async move { axum::serve(l, app).await.unwrap() });
    f
  }

  pub fn accepted(&self) -> Vec<Message> {
    self.state.lock().unwrap().accepted.clone()
  }

  /// Waits until `pred` holds for the accepted messages.
  pub async fn wait_for(&self, what: &str, timeout: Duration, pred: impl Fn(&[Message]) -> bool) -> Vec<Message> {
    let deadline = Instant::now() + timeout;
    loop {
      let notified = self.changed.notified();
      let msgs = self.accepted();
      if pred(&msgs) {
        return msgs;
      }
      if Instant::now() >= deadline {
        panic!("timed out waiting for {what}; got {} messages: {:#?}", msgs.len(), summarize(&msgs));
      }
      let _ = tokio::time::timeout(Duration::from_millis(50), notified).await;
    }
  }
}

pub fn summarize(msgs: &[Message]) -> Vec<String> {
  msgs.iter().map(|m| format!("{} {:?} {}", m.run, m.level, serde_json::to_string(&m.body).unwrap())).collect()
}

pub fn for_run<'a>(msgs: &'a [Message], run: &str) -> Vec<&'a Message> {
  msgs.iter().filter(|m| m.run.to_string() == run).collect()
}

pub fn is_kind(m: &Message, kind: &str) -> bool {
  let k = match &m.body {
    Body::Record(_) => "record",
    Body::Metric(_) => "metric",
    Body::State(_) => "state",
    Body::Event(_) => "event",
    Body::Heartbeat(_) => "heartbeat",
    Body::Run(_) => "run",
  };
  k == kind
}

/// A test environment: only what the test sets.
pub struct TestEnv(pub HashMap<String, String>);

impl TestEnv {
  pub fn new(pairs: &[(&str, &str)]) -> Self {
    Self(pairs.iter().map(|(k, v)| (k.to_string(), v.to_string())).collect())
  }
}

impl crate::config::Env for TestEnv {
  fn var(&self, name: &str) -> Option<String> {
    self.0.get(name).cloned().filter(|v| !v.is_empty())
  }
}

/// A stand-in agent adapter for the relay's own tests: its session is
/// `fake-agent/<$FAKE_AGENT_SESSION>`.
pub struct FakeAgent;

impl crate::agents::Adapter for FakeAgent {
  fn session_from_env(&self, env: &dyn crate::config::Env) -> Option<claudash_proto::RunRef> {
    env.var("FAKE_AGENT_SESSION").map(|id| crate::ident::run_ref("fake-agent", &id))
  }
}

/// Registers [`FakeAgent`] as this process's only adapter.
pub fn register_fake_agent() {
  crate::agents::register(&[&FakeAgent]);
}
