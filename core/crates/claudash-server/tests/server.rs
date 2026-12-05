//! End-to-end tests: a real server on an ephemeral port with a temp data
//! dir, driven over HTTP and WebSocket.

use claudash_proto::api::{LeaseState, Reply, Response, RunStatus, SeriesData, Update};
use claudash_proto::ws::ServerFrame;
use claudash_server::Server;
use claudash_server::clock::{Clock, ManualClock, SystemClock};
use claudash_server::config::Config;
use futures_util::{SinkExt, StreamExt};
use serde_json::{Value as J, json};
use std::path::Path;
use std::sync::Arc;
use std::time::Duration;
use tokio_tungstenite::tungstenite::Message;
use tokio_tungstenite::tungstenite::client::IntoClientRequest;

fn config(dir: &Path) -> Config {
  let mut c = Config { bind: "127.0.0.1:0".parse().unwrap(), data_dir: dir.to_path_buf(), ..Default::default() };
  c.alerts.retry_delay = claudash_proto::Duration::from_millis(10);
  c
}

async fn start(dir: &Path) -> Server {
  Server::start(config(dir), Arc::new(SystemClock)).await.unwrap()
}

struct Client {
  http: reqwest::Client,
  base: String,
  token: String,
}

impl Client {
  fn new(s: &Server) -> Client {
    Client { http: reqwest::Client::new(), base: format!("http://{}", s.addr), token: s.tokens.ui.clone() }
  }

  fn with_token(s: &Server, token: &str) -> Client {
    Client { token: token.to_owned(), ..Client::new(s) }
  }

  async fn rpc_raw(&self, body: J) -> (u16, Response) {
    let r = self.http.post(format!("{}/api/v1/rpc", self.base)).bearer_auth(&self.token).json(&body).send().await.unwrap();
    let status = r.status().as_u16();
    (status, r.json().await.unwrap())
  }

  async fn rpc(&self, body: J) -> Reply {
    match self.rpc_raw(body.clone()).await {
      (200, Response::Ok(r)) => r,
      other => panic!("{body}: {other:?}"),
    }
  }

  async fn ingest(&self, ndjson: &str) -> Reply {
    let r = self.http.post(format!("{}/api/v1/ingest", self.base)).bearer_auth(&self.token).body(ndjson.to_owned()).send().await.unwrap();
    assert_eq!(r.status(), 200);
    match r.json::<Response>().await.unwrap() {
      Response::Ok(r) => r,
      e => panic!("{e:?}"),
    }
  }

  async fn runs(&self, filter: J) -> Vec<claudash_proto::api::RunSummary> {
    let mut q = json!({"q": "runs"});
    q.as_object_mut().unwrap().extend(filter.as_object().unwrap().clone());
    match self.rpc(json!({"query": q})).await {
      Reply::Runs { runs } => runs,
      r => panic!("{r:?}"),
    }
  }
}

type Ws = tokio_tungstenite::WebSocketStream<tokio_tungstenite::MaybeTlsStream<tokio::net::TcpStream>>;

async fn ws_connect(s: &Server, header: (&'static str, String)) -> Ws {
  let mut req = format!("ws://{}/api/v1/ws", s.addr).into_client_request().unwrap();
  req.headers_mut().insert(header.0, header.1.parse().unwrap());
  let (mut ws, _) = tokio_tungstenite::connect_async(req).await.unwrap();
  let hello = next_frame(&mut ws).await;
  assert!(matches!(hello, ServerFrame::Hello { protocol: 1, .. }), "{hello:?}");
  ws
}

async fn next_frame(ws: &mut Ws) -> ServerFrame {
  loop {
    let m = tokio::time::timeout(Duration::from_secs(10), ws.next()).await.expect("frame in time").unwrap().unwrap();
    if let Message::Text(t) = m {
      return serde_json::from_str(&t).unwrap();
    }
  }
}

async fn send(ws: &mut Ws, frame: J) {
  ws.send(Message::Text(frame.to_string().into())).await.unwrap();
}

#[tokio::test]
async fn link_hosts_come_from_the_config_and_the_ui_and_persist() {
  let dir = tempfile::tempdir().unwrap();
  let mut cfg = config(dir.path());
  cfg.links.allowed_hosts = Some(vec!["https://Claude.ai/".into(), "chatgpt.com".into()]);
  let hosts = |r: Reply| match r {
    Reply::LinkHosts { hosts } => hosts.into_iter().map(|h| (h.host, h.builtin)).collect::<Vec<_>>(),
    r => panic!("{r:?}"),
  };
  let q = json!({"query": {"q": "link_hosts"}});
  let s = Server::start(cfg.clone(), Arc::new(SystemClock)).await.unwrap();
  let c = Client::new(&s);
  assert_eq!(hosts(c.rpc(q.clone()).await), [("claude.ai".into(), true), ("chatgpt.com".into(), true)], "normalized");
  c.rpc(json!({"command": {"cmd": "set_link_host", "host": "https://Agents.Example.dev/x", "allowed": true}})).await;
  let (status, _) = c.rpc_raw(json!({"command": {"cmd": "set_link_host", "host": "claude.ai", "allowed": false}})).await;
  assert_eq!(status, 400, "the config's hosts stay");
  let (status, _) = c.rpc_raw(json!({"command": {"cmd": "set_link_host", "host": "not a host", "allowed": true}})).await;
  assert_eq!(status, 400);
  drop(c);
  s.stop().await;

  let s = Server::start(cfg, Arc::new(SystemClock)).await.unwrap();
  let c = Client::new(&s);
  let want = [("claude.ai".to_owned(), true), ("chatgpt.com".into(), true), ("agents.example.dev".into(), false)];
  assert_eq!(hosts(c.rpc(q.clone()).await), want, "the added host survives a restart");
  c.rpc(json!({"command": {"cmd": "set_link_host", "host": "agents.example.dev", "allowed": false}})).await;
  assert_eq!(hosts(c.rpc(q).await).len(), 2);
}

#[tokio::test]
async fn a_forked_session_adopts_its_parents_open_jobs() {
  let dir = tempfile::tempdir().unwrap();
  let s = start(dir.path()).await;
  let c = Client::new(&s);
  let ing = Client::with_token(&s, &s.tokens.ingest[0].token);
  let state = |run: &str, owner: Option<&str>, st: &str| {
    let mut m = json!({"kind": "state", "run": run, "level": "info", "state": st});
    if let Some(o) = owner {
      m["owner"] = o.into();
    }
    line(m)
  };
  let mut body = String::new();
  body += &state("claude-code/old", None, "idle");
  body += &state("claude-code/new", None, "running");
  body += &state("train/a", Some("claude-code/old"), "running");
  body += &state("train/b", Some("claude-code/old"), "running");
  body += &state("train/b", Some("claude-code/old"), "done");
  body += &state("train/archived", Some("claude-code/old"), "running");
  ing.ingest(&body).await;
  c.rpc(json!({"command": {"cmd": "archive_run", "run": "train/archived", "archived": true}})).await;
  let owner = |runs: &[claudash_proto::api::RunSummary], name: &str| {
    runs.iter().find(|r| r.run.to_string() == name).unwrap().owner.as_ref().map(ToString::to_string)
  };

  // The relay of the fork (ingest token) moves the open job, not the finished one.
  let adopt = json!({"command": {"cmd": "adopt_runs", "from": "claude-code/old", "to": "claude-code/new"}});
  assert_eq!(ing.rpc(adopt.clone()).await, Reply::Adopted { runs: 1 });
  let runs = c.runs(json!({"archived": "include"})).await;
  assert_eq!(owner(&runs, "train/a").as_deref(), Some("claude-code/new"));
  assert_eq!(owner(&runs, "train/b").as_deref(), Some("claude-code/old"), "finished: left alone");
  assert_eq!(owner(&runs, "train/archived").as_deref(), Some("claude-code/old"), "archived: left alone");

  // The job keeps naming its old owner: it stays adopted, without conflicts.
  // A new job naming the old session goes to the adopter.
  ing.ingest(&(state("train/a", Some("claude-code/old"), "running") + &state("train/c", Some("claude-code/old"), "running"))).await;
  let runs = c.runs(json!({})).await;
  assert_eq!(owner(&runs, "train/a").as_deref(), Some("claude-code/new"));
  assert_eq!(owner(&runs, "train/c").as_deref(), Some("claude-code/new"), "redirected");
  let Reply::Events { events } = c.rpc(json!({"query": {"q": "events", "run": "train/a"}})).await else { panic!() };
  assert!(events.iter().any(|e| e.event.name.as_deref() == Some("adopted")));
  assert!(!events.iter().any(|e| e.event.name.as_deref() == Some("owner_conflict")), "{events:#?}");

  // Nothing left to move; bad requests.
  assert_eq!(ing.rpc(adopt).await, Reply::Adopted { runs: 0 });
  let (status, _) = c.rpc_raw(json!({"command": {"cmd": "adopt_runs", "from": "claude-code/new", "to": "claude-code/new"}})).await;
  assert_eq!(status, 400);
  let (status, _) = c.rpc_raw(json!({"command": {"cmd": "adopt_runs", "from": "claude-code/nope", "to": "claude-code/new"}})).await;
  assert_eq!(status, 404);
}

#[tokio::test]
async fn runs_get_the_sending_relays_host() {
  let dir = tempfile::tempdir().unwrap();
  let s = start(dir.path()).await;
  let c = Client::new(&s);
  c.ingest(
    "{\"origin\":{\"relay\":\"r-2\",\"host\":\"laptop\"}}\n\
     {\"kind\":\"record\",\"run\":\"watch/a\",\"level\":\"info\",\"fields\":{\"step\":1}}\n\
     {\"kind\":\"run\",\"run\":\"wrap/b\",\"level\":\"info\",\"attrs\":{\"host\":\"wsl-box\"}}\n",
  )
  .await;
  c.ingest("{\"kind\":\"record\",\"run\":\"send/c\",\"level\":\"info\",\"fields\":{\"x\":1}}\n").await;
  let host =
    |runs: &[claudash_proto::api::RunSummary], r: &str| runs.iter().find(|x| x.run.to_string() == r).unwrap().attrs.get("host").cloned();
  let runs = c.runs(json!({})).await;
  assert_eq!(host(&runs, "watch/a"), Some(json!("laptop")), "from the batch origin");
  assert_eq!(host(&runs, "wrap/b"), Some(json!("wsl-box")), "a run's own host attr wins");
  assert_eq!(host(&runs, "send/c"), None, "no origin, no host");
}

#[tokio::test]
async fn ingest_query_and_watch_series() {
  let dir = tempfile::tempdir().unwrap();
  let s = start(dir.path()).await;
  let c = Client::new(&s);

  let body = "{\"origin\":{\"relay\":\"r-1\",\"host\":\"pc\"}}\n\
        {\"seq\":1,\"kind\":\"run\",\"run\":\"claude-code/s1\",\"level\":\"info\",\"title\":\"session\"}\n\
        {\"seq\":2,\"kind\":\"record\",\"run\":\"train-seg/a\",\"level\":\"info\",\"owner\":\"claude-code/s1\",\"fields\":{\"step\":1,\"loss\":0.5,\"phase\":\"warmup\",\"time\":1795428000}}\n\
        {\"seq\":3,\"kind\":\"record\",\"run\":\"train-seg/a\",\"level\":\"info\",\"owner\":\"claude-code/s1\",\"fields\":{\"step\":2,\"loss\":\"NaN\",\"phase\":\"main\"}}\n\
        not json\n";
  let Reply::Ingested { accepted, duplicates, rejected } = c.ingest(body).await else { panic!() };
  assert_eq!((accepted, duplicates), (3, 0));
  assert_eq!(rejected.len(), 1);
  assert_eq!(rejected[0].index, 4, "rejected lines are reported by line number");

  // Re-sending the same batch: all duplicates.
  let Reply::Ingested { accepted, duplicates, .. } = c.ingest(body).await else { panic!() };
  assert_eq!((accepted, duplicates), (0, 3));

  let runs = c.runs(json!({"descendants_of": "claude-code/s1"})).await;
  assert_eq!(runs.len(), 1);
  let r = &runs[0];
  assert_eq!(r.run.to_string(), "train-seg/a");
  assert_eq!(r.owner.as_ref().unwrap().to_string(), "claude-code/s1");
  assert_eq!(r.n, 2);
  assert_eq!(r.attrs["phase"], "main");
  assert!(r.latest[&"loss".parse().unwrap()].as_f64().is_nan());
  assert_eq!(c.runs(json!({"attrs": [{"path": ["phase"], "op": "eq", "value": "main"}]})).await.len(), 1);
  assert_eq!(c.runs(json!({"source": "claude-*"})).await.len(), 1);

  // Field catalog: the numeric `time` is suggested as a unix timestamp.
  let Reply::Fields { fields } = c.rpc(json!({"query": {"q": "fields", "source": "train-seg"}})).await else { panic!() };
  let time = fields.iter().find(|f| f.field.as_str() == "time").unwrap();
  assert_eq!(serde_json::to_value(&time.suggestion).unwrap(), json!({"as": "timestamp", "unit": "unix_s"}));

  // Events: attr_changed for phase, status events are not there (still running).
  let Reply::Events { events } = c.rpc(json!({"query": {"q": "events", "run": "train-seg/a", "name": "attr_changed"}})).await else {
    panic!()
  };
  assert_eq!(events.len(), 2);

  // Watch the series over WebSocket and receive new points.
  let mut ws = ws_connect(&s, ("Authorization", format!("Bearer {}", s.tokens.ui))).await;
  send(&mut ws, json!({"op": "watch", "id": 7, "query": {"q": "series", "run": "train-seg/a", "names": ["loss"]}})).await;
  let ServerFrame::Reply { id: 7, response: Response::Ok(Reply::Series { series }) } = next_frame(&mut ws).await else { panic!() };
  let SeriesData::Raw { n, .. } = &series[0] else { panic!() };
  assert_eq!(n, &[0, 1]);
  send(&mut ws, json!({"op": "watch", "id": 8, "query": {"q": "runs", "source": "train-seg"}})).await;
  let ServerFrame::Reply { id: 8, .. } = next_frame(&mut ws).await else { panic!() };

  c.ingest("{\"kind\":\"metric\",\"run\":\"train-seg/a\",\"level\":\"info\",\"step\":3,\"values\":{\"loss\":0.25,\"acc\":0.9}}\n").await;
  let mut got_points = false;
  let mut got_run = false;
  while !(got_points && got_run) {
    match next_frame(&mut ws).await {
      ServerFrame::Update { id: 7, update: Update::Points(SeriesData::Raw { n, value, step, .. }) } => {
        assert_eq!(n, [2]);
        assert_eq!(value[0].as_f64(), 0.25);
        assert_eq!(step, [Some(3.0)]);
        got_points = true;
      }
      ServerFrame::Update { id: 8, update: Update::Run(r) } => {
        assert_eq!(r.n, 3);
        got_run = true;
      }
      f => panic!("unexpected {f:?}"),
    }
  }
  // An `active` runs watch drops a run that finishes.
  send(&mut ws, json!({"op": "watch", "id": 10, "query": {"q": "runs", "active": true, "source": "train-seg"}})).await;
  let ServerFrame::Reply { id: 10, response: Response::Ok(Reply::Runs { runs }) } = next_frame(&mut ws).await else { panic!() };
  let rid = runs[0].id;
  c.ingest(
    "{\"kind\":\"state\",\"run\":\"train-seg/a\",\"level\":\"info\",\"state\":\"done\"}
",
  )
  .await;
  loop {
    match next_frame(&mut ws).await {
      ServerFrame::Update { id: 10, update: Update::RunRemoved { id } } => {
        assert_eq!(id, rid);
        break;
      }
      ServerFrame::Update { id: 8 | 7, .. } => {}
      f => panic!("unexpected {f:?}"),
    }
  }
  // A call over the same socket, then cancel.
  send(&mut ws, json!({"op": "call", "id": 9, "request": {"query": {"q": "server"}}})).await;
  let ServerFrame::Reply { id: 9, response: Response::Ok(Reply::Server(info)) } = next_frame(&mut ws).await else { panic!() };
  assert_eq!(info.instance_id, s.health.instance_id);
  send(&mut ws, json!({"op": "cancel", "id": 7})).await;
  assert!(matches!(next_frame(&mut ws).await, ServerFrame::Ended { id: 7, .. }));
  send(&mut ws, json!({"op": "ping"})).await;
  assert!(matches!(next_frame(&mut ws).await, ServerFrame::Pong));

  // Run detail.
  let Reply::Run(d) = c.rpc(json!({"query": {"q": "run", "run": "train-seg/a"}})).await else { panic!() };
  assert_eq!(d.series.iter().map(|s| s.name.as_str()).collect::<Vec<_>>(), ["acc", "loss", "step", "time"]);
  assert_eq!(d.ancestors.len(), 1);
  let (status, _) = c.rpc_raw(json!({"query": {"q": "run", "run": "nope/x"}})).await;
  assert_eq!(status, 404);
  s.stop().await;
}

#[tokio::test]
async fn auth_tokens_cookie_and_health() {
  let dir = tempfile::tempdir().unwrap();
  let s = start(dir.path()).await;
  let base = format!("http://{}", s.addr);
  let http = reqwest::Client::new();
  let h: J = http.get(format!("{base}/api/health")).send().await.unwrap().json().await.unwrap();
  assert_eq!(h["app"], "claudash");
  assert!(dir.path().join("tokens.toml").exists());
  assert!(h["data_dir"].is_string(), "a direct loopback caller sees the data dir");
  let h: J = http.get(format!("{base}/api/health")).header("X-Forwarded-For", "203.0.113.9").send().await.unwrap().json().await.unwrap();
  assert!(h.get("data_dir").is_none(), "through a proxy it's hidden: {h}");

  let r = http.post(format!("{base}/api/v1/rpc")).json(&json!({"query": {"q": "server"}})).send().await.unwrap();
  assert_eq!(r.status(), 401);
  let ingest = Client::with_token(&s, &s.tokens.ingest[0].token);
  let (status, _) = ingest.rpc_raw(json!({"query": {"q": "runs"}})).await;
  assert_eq!(status, 401, "ingest tokens can't read runs");
  ingest.ingest("{\"kind\":\"state\",\"run\":\"t/a\",\"level\":\"info\",\"state\":\"running\"}\n").await;

  // Login swaps the UI token for a cookie.
  let r = http.post(format!("{base}/api/v1/login")).json(&json!({"token": "wrong"})).send().await.unwrap();
  assert_eq!(r.status(), 401);
  let r = http.post(format!("{base}/api/v1/login")).json(&json!({"token": s.tokens.ui})).send().await.unwrap();
  assert_eq!(r.status(), 204);
  let cookie = r.headers()["set-cookie"].to_str().unwrap().to_owned();
  assert!(cookie.contains("HttpOnly") && cookie.contains("SameSite=Strict"));
  assert!(!cookie.contains("Secure"), "plain HTTP: the browser would drop a Secure cookie");
  let r = http
    .post(format!("{base}/api/v1/login"))
    .header("X-Forwarded-Proto", "https")
    .json(&json!({"token": s.tokens.ui}))
    .send()
    .await
    .unwrap();
  assert!(r.headers()["set-cookie"].to_str().unwrap().contains("; Secure"), "behind a TLS proxy the cookie is Secure");
  let pair = cookie.split(';').next().unwrap().to_owned();
  let r = http.post(format!("{base}/api/v1/rpc")).header("Cookie", &pair).json(&json!({"query": {"q": "runs"}})).send().await.unwrap();
  assert_eq!(r.status(), 200);
  let sess: J = http.get(format!("{base}/api/v1/session")).header("Cookie", &pair).send().await.unwrap().json().await.unwrap();
  assert_eq!(sess["authenticated"], true);
  // The WebSocket accepts the cookie.
  let mut ws = ws_connect(&s, ("Cookie", pair.clone())).await;
  send(&mut ws, json!({"op": "call", "id": 1, "request": {"query": {"q": "runs"}}})).await;
  let ServerFrame::Reply { id: 1, response: Response::Ok(Reply::Runs { runs }) } = next_frame(&mut ws).await else { panic!() };
  assert_eq!(runs.len(), 1);
  let r = http.post(format!("{base}/api/v1/logout")).header("Cookie", &pair).send().await.unwrap();
  assert_eq!(r.status(), 204);
  let r = http.post(format!("{base}/api/v1/rpc")).header("Cookie", &pair).json(&json!({"query": {"q": "runs"}})).send().await.unwrap();
  assert_eq!(r.status(), 401);

  // The UI (placeholder or built) is served for app routes, not for /api.
  for route in ["/run?r=t/a", "/fields/my.source", "/"] {
    let r = http.get(format!("{base}{route}")).send().await.unwrap();
    assert_eq!(r.status(), 200, "{route}");
    assert!(r.headers()["content-type"].to_str().unwrap().starts_with("text/html"), "{route}");
  }
  let r = http.get(format!("{base}/api/nope")).send().await.unwrap();
  assert_eq!(r.status(), 404);
  s.stop().await;
}

#[tokio::test]
async fn second_instance_refuses() {
  let dir = tempfile::tempdir().unwrap();
  let s = start(dir.path()).await;
  let e = Server::start(config(dir.path()), Arc::new(SystemClock)).await.err().unwrap().to_string();
  assert!(e.contains("already running on this data dir"), "{e}");
  assert!(e.contains(&format!("port {}", s.addr.port())), "{e}");
  // Another data dir on the same port is caught by the health probe.
  let other = tempfile::tempdir().unwrap();
  let mut c = config(other.path());
  c.bind = s.addr;
  let e = Server::start(c, Arc::new(SystemClock)).await.err().unwrap().to_string();
  assert!(e.contains("another claudash"), "{e}");
  s.stop().await;
  // Free again after stopping.
  let s2 = start(dir.path()).await;
  s2.stop().await;
}

#[tokio::test]
async fn locks_queue_wait_and_release() {
  let dir = tempfile::tempdir().unwrap();
  let mut cfg = config(dir.path());
  cfg.resources.insert("gpu0".into(), claudash_server::config::ResourceConfig { capacity: 1 });
  let s = Server::start(cfg, Arc::new(SystemClock)).await.unwrap();
  let c = Client::new(&s);
  let acquire = |holder: &str, wait: Option<&str>| {
    let mut a = json!({"cmd": "acquire", "resource": "gpu0", "mode": "exclusive", "holder": holder, "note": "bench"});
    if let Some(w) = wait {
      a["wait"] = json!(w);
    }
    json!({"command": a})
  };
  let Reply::Lease(a) = c.rpc(acquire("bench/a", None)).await else { panic!() };
  let LeaseState::Granted { fence: fa, .. } = a.state else { panic!("{a:?}") };
  let Reply::Lease(b) = c.rpc(acquire("bench/b", None)).await else { panic!() };
  assert_eq!(b.state, LeaseState::Queued { position: 1 });

  // A wait that runs out returns the lease, still queued (200), so the
  // caller can cancel it.
  let (status, r) = c.rpc_raw(acquire("bench/c", Some("200ms"))).await;
  assert_eq!(status, 200, "{r:?}");
  let Response::Ok(Reply::Lease(cl)) = r else { panic!() };
  assert_eq!(cl.state, LeaseState::Queued { position: 2 });

  // B waits over WebSocket (watch the lease); D waits over HTTP.
  let mut ws = ws_connect(&s, ("Authorization", format!("Bearer {}", s.tokens.ui))).await;
  send(&mut ws, json!({"op": "watch", "id": 1, "query": {"q": "lease", "lease": b.id}})).await;
  let ServerFrame::Reply { id: 1, response: Response::Ok(Reply::Lease(_)) } = next_frame(&mut ws).await else { panic!() };

  // Release C's queued request so B is next, then release A.
  let Reply::Resources { resources } = c.rpc(json!({"query": {"q": "resources"}})).await else { panic!() };
  assert_eq!(resources[0].holders.len(), 1);
  assert_eq!(resources[0].queue.len(), 2);
  let cid = resources[0].queue[1].id;
  c.rpc(json!({"command": {"cmd": "release", "lease": cid}})).await;
  c.rpc(json!({"command": {"cmd": "release", "lease": a.id}})).await;
  loop {
    if let ServerFrame::Update { id: 1, update: Update::Lease(l) } = next_frame(&mut ws).await
      && let LeaseState::Granted { fence, .. } = l.state
    {
      assert!(fence > fa);
      break;
    }
  }
  // D blocks over HTTP until B releases.
  let c2 = Client::new(&s);
  let waiter = tokio::spawn(async move { c2.rpc(acquire("bench/d", Some("10s"))).await });
  tokio::time::sleep(Duration::from_millis(200)).await;
  assert!(!waiter.is_finished());
  // Renew, then release.
  let Reply::Lease(rb) = c.rpc(json!({"command": {"cmd": "renew", "lease": b.id}})).await else { panic!() };
  assert!(rb.expires.is_some());
  c.rpc(json!({"command": {"cmd": "release", "lease": b.id}})).await;
  let Reply::Lease(d) = waiter.await.unwrap() else { panic!() };
  assert!(matches!(d.state, LeaseState::Granted { .. }));
  let (status, _) = c.rpc_raw(json!({"command": {"cmd": "renew", "lease": b.id}})).await;
  assert_eq!(status, 409, "renewing a released lease");

  // The holder run finishing releases its lease.
  c.ingest("{\"kind\":\"state\",\"run\":\"bench/d\",\"level\":\"info\",\"state\":\"done\"}\n").await;
  let Reply::Lease(d2) = c.rpc(json!({"query": {"q": "lease", "lease": d.id}})).await else { panic!() };
  assert_eq!(d2.state, LeaseState::Expired);

  // Durable: restart and the stored lease state is still there.
  let Reply::Lease(e) = c.rpc(acquire("bench/e", None)).await else { panic!() };
  s.stop().await;
  let mut cfg = config(dir.path());
  cfg.resources.insert("gpu0".into(), claudash_server::config::ResourceConfig { capacity: 1 });
  let s = Server::start(cfg, Arc::new(SystemClock)).await.unwrap();
  let c = Client::new(&s);
  let Reply::Lease(e2) = c.rpc(json!({"query": {"q": "lease", "lease": e.id}})).await else { panic!() };
  assert!(matches!(e2.state, LeaseState::Granted { .. }));
  let Reply::Lease(f) = c.rpc(acquire("bench/f", None)).await else { panic!() };
  assert!(f.id > e.id, "ids continue after a restart");
  assert_eq!(f.state, LeaseState::Queued { position: 1 });
  s.stop().await;
}

/// A webhook receiver for notification tests.
async fn webhook_sink() -> (String, tokio::sync::mpsc::Receiver<J>) {
  use axum::routing::post;
  let (tx, rx) = tokio::sync::mpsc::channel(16);
  let app = axum::Router::new().route(
    "/hook",
    post(move |body: axum::body::Bytes| {
      let tx = tx.clone();
      async move {
        let _ = tx.send(serde_json::from_slice::<J>(&body).unwrap_or(J::Null)).await;
        "ok"
      }
    }),
  );
  let l = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
  let url = format!("http://{}/hook", l.local_addr().unwrap());
  tokio::spawn(async move { axum::serve(l, app).await.unwrap() });
  (url, rx)
}

#[tokio::test]
async fn state_machine_and_alerts_with_a_manual_clock() {
  let dir = tempfile::tempdir().unwrap();
  let (hook, mut hooks) = webhook_sink().await;
  let clock = Arc::new(ManualClock::new("2026-11-23T10:00:00Z".parse().unwrap()));
  let mut cfg = config(dir.path());
  cfg.runs.tick = claudash_proto::Duration::from_secs(0);
  cfg.channels.insert(
    "phone".into(),
    claudash_server::config::ChannelConfig::Webhook {
      url: claudash_server::config::Secret(hook),
      template: claudash_server::config::WebhookTemplate::Json,
      body: None,
      headers: Default::default(),
    },
  );
  let s = Server::start(cfg, clock.clone() as Arc<dyn Clock>).await.unwrap();
  let c = Client::new(&s);
  let status = |runs: &[claudash_proto::api::RunSummary], name: &str| runs.iter().find(|r| r.run.to_string() == name).unwrap().status;

  c.ingest(
    "{\"kind\":\"run\",\"run\":\"claude-code/s1\",\"level\":\"info\",\"attrs\":{\"agent\":true}}\n\
         {\"kind\":\"state\",\"run\":\"claude-code/s1\",\"level\":\"warn\",\"state\":\"needs_input\",\"reason\":\"Bash(cargo build)\"}\n\
         {\"kind\":\"heartbeat\",\"run\":\"train-seg/a\",\"level\":\"trace\",\"expect\":\"10s\",\"alive\":true}\n\
         {\"kind\":\"state\",\"run\":\"train-seg/a\",\"level\":\"info\",\"state\":\"running\"}\n",
  )
  .await;
  c.rpc(json!({"command": {"cmd": "acquire", "resource": "gpu0", "mode": "exclusive", "holder": "train-seg/a"}})).await;
  let Reply::Alerts { alerts } = c.rpc(json!({"query": {"q": "alerts", "open_only": true}})).await else { panic!() };
  assert_eq!(alerts.len(), 1);
  assert_eq!(alerts[0].state, claudash_proto::api::AlertState::Pending);

  clock.advance(Duration::from_secs(31));
  s.engine.tick().await;
  let runs = c.runs(json!({})).await;
  assert_eq!(status(&runs, "train-seg/a"), RunStatus::Lost, "3x expect without messages");
  let Reply::Resources { resources } = c.rpc(json!({"query": {"q": "resources"}})).await else { panic!() };
  assert!(resources[0].holders.is_empty(), "a lost holder loses its lease");
  let Reply::Alerts { alerts } = c.rpc(json!({"query": {"q": "alerts", "open_only": true}})).await else { panic!() };
  let firing: Vec<_> = alerts.iter().filter(|a| a.state == claudash_proto::api::AlertState::Firing).map(|a| a.rule.as_str()).collect();
  assert!(firing.contains(&"agent needs me") && firing.contains(&"run went quiet"), "{alerts:?}");
  let mut rules = Vec::new();
  for _ in 0..2 {
    let n = tokio::time::timeout(Duration::from_secs(10), hooks.recv()).await.unwrap().unwrap();
    assert_eq!(n["state"], "firing");
    rules.push(n["rule"].as_str().unwrap().to_owned());
  }
  rules.sort();
  assert_eq!(rules, ["agent needs me", "run went quiet"]);

  // A heartbeat brings it back; the alert resolves.
  c.ingest("{\"kind\":\"heartbeat\",\"run\":\"train-seg/a\",\"level\":\"trace\",\"alive\":true}\n").await;
  assert_eq!(status(&c.runs(json!({})).await, "train-seg/a"), RunStatus::Running);
  // Alive but quiet for 5 minutes (heartbeats only): silent.
  for _ in 0..30 {
    clock.advance(Duration::from_secs(10));
    c.ingest("{\"kind\":\"heartbeat\",\"run\":\"train-seg/a\",\"level\":\"trace\",\"alive\":true}\n").await;
  }
  s.engine.tick().await;
  assert_eq!(status(&c.runs(json!({})).await, "train-seg/a"), RunStatus::Silent);
  // Done: later records, metrics, events, heartbeats and run metadata are
  // stored but leave it closed; only an explicit state reopens it.
  c.ingest("{\"kind\":\"state\",\"run\":\"train-seg/a\",\"level\":\"info\",\"state\":\"done\"}\n").await;
  assert_eq!(status(&c.runs(json!({"active": false})).await, "train-seg/a"), RunStatus::Done);
  assert!(c.runs(json!({"active": true, "source": "train-seg"})).await.is_empty());
  c.ingest(
    "{\"kind\":\"metric\",\"run\":\"train-seg/a\",\"level\":\"info\",\"values\":{\"loss\":1}}\n\
         {\"kind\":\"record\",\"run\":\"train-seg/a\",\"level\":\"info\",\"msg\":\"late note\"}\n\
         {\"kind\":\"event\",\"run\":\"train-seg/a\",\"level\":\"info\",\"name\":\"x\"}\n\
         {\"kind\":\"heartbeat\",\"run\":\"train-seg/a\",\"level\":\"trace\",\"alive\":true}\n\
         {\"kind\":\"run\",\"run\":\"train-seg/a\",\"level\":\"info\",\"title\":\"t\"}\n",
  )
  .await;
  clock.advance(Duration::from_secs(3600));
  s.engine.tick().await;
  let a = c.runs(json!({})).await.into_iter().find(|r| r.run.to_string() == "train-seg/a").unwrap();
  assert_eq!(a.status, RunStatus::Done, "stays closed");
  assert_eq!(a.n, 2, "but the late data is stored");
  let Reply::Events { events } = c.rpc(json!({"query": {"q": "events", "run": "train-seg/a", "name": "log"}})).await else { panic!() };
  assert_eq!(events[0].event.msg.as_deref(), Some("late note"));
  c.ingest("{\"kind\":\"state\",\"run\":\"train-seg/a\",\"level\":\"info\",\"state\":\"running\"}\n").await;
  assert_eq!(status(&c.runs(json!({})).await, "train-seg/a"), RunStatus::Running);
  let Reply::Events { events } = c.rpc(json!({"query": {"q": "events", "run": "train-seg/a", "name": "status"}})).await else { panic!() };
  let trail: Vec<String> = events.iter().rev().map(|e| e.event.attrs["status"].as_str().unwrap().to_owned()).collect();
  assert_eq!(trail, ["running", "lost", "running", "silent", "done", "running"]);
  assert!(events.last().unwrap().event.attrs["from"].is_null(), "the first status event has from: null");
  let Reply::Events { events } = c.rpc(json!({"query": {"q": "events", "run": "train-seg/a", "name": "reopened"}})).await else { panic!() };
  assert_eq!(events.len(), 1);

  // Ack and mute.
  let Reply::Alerts { alerts } = c.rpc(json!({"query": {"q": "alerts", "open_only": true}})).await else { panic!() };
  let a = alerts.iter().find(|a| a.rule == "agent needs me").unwrap();
  c.rpc(json!({"command": {"cmd": "ack_alert", "alert": a.id}})).await;
  let (st, _) = c.rpc_raw(json!({"command": {"cmd": "ack_alert", "alert": 9999}})).await;
  assert_eq!(st, 404);
  assert!(a.notify == ["phone", "browser"] && a.browser, "{a:?}");

  let mut ws = ws_connect(&s, ("Authorization", format!("Bearer {}", s.tokens.ui))).await;
  send(&mut ws, json!({"op": "watch", "id": 1, "query": {"q": "mutes"}})).await;
  let ServerFrame::Reply { id: 1, response: Response::Ok(Reply::Mutes { mutes }) } = next_frame(&mut ws).await else { panic!() };
  assert!(mutes.is_empty());
  let target = json!({"mute": "source", "source": "claude-code"});
  c.rpc(json!({"command": {"cmd": "mute", "target": target, "for": "1h"}})).await;
  let ServerFrame::Update { id: 1, update: Update::Mute(m) } = next_frame(&mut ws).await else { panic!() };
  assert_eq!(m.until, clock.now() + jiff::SignedDuration::from_secs(3600));
  let Reply::Mutes { mutes } = c.rpc(json!({"query": {"q": "mutes"}})).await else { panic!() };
  assert_eq!(mutes.len(), 1);
  c.rpc(json!({"command": {"cmd": "unmute", "target": target}})).await;
  assert!(matches!(next_frame(&mut ws).await, ServerFrame::Update { id: 1, update: Update::Unmuted { .. } }));
  // A mute that runs out is sent as `unmuted`.
  c.rpc(json!({"command": {"cmd": "mute", "target": {"mute": "rule", "rule": "run went quiet"}, "for": "1m"}})).await;
  assert!(matches!(next_frame(&mut ws).await, ServerFrame::Update { id: 1, update: Update::Mute(_) }));
  clock.advance(Duration::from_secs(61));
  s.engine.tick().await;
  let ServerFrame::Update { id: 1, update: Update::Unmuted { target } } = next_frame(&mut ws).await else { panic!() };
  assert_eq!(serde_json::to_value(target).unwrap(), json!({"mute": "rule", "rule": "run went quiet"}));
  let Reply::Mutes { mutes } = c.rpc(json!({"query": {"q": "mutes"}})).await else { panic!() };
  assert!(mutes.is_empty());

  // The rules in effect, read-only.
  let Reply::AlertRules { rules } = c.rpc(json!({"query": {"q": "alert_rules"}})).await else { panic!() };
  assert_eq!(rules.len(), 5);
  assert!(rules[0].browser && rules[0].rule["when"]["state"][0] == "needs_input");
  s.stop().await;
}

#[tokio::test]
async fn rules_views_indexes_and_delete() {
  let dir = tempfile::tempdir().unwrap();
  let s = start(dir.path()).await;
  let c = Client::new(&s);
  c.rpc(json!({"command": {"cmd": "put_ingest_rules", "source": "train-seg", "fields": {
        "time": {"use": {"as": "timestamp", "unit": "unix_s"}},
        "it": {"use": {"as": "step"}},
        "val/loss": {"use": {"as": "metric"}, "rename": "loss.val"}}}}))
    .await;
  c.ingest(
    "{\"kind\":\"record\",\"run\":\"train-seg/b\",\"level\":\"info\",\"fields\":{\"time\":1795428000,\"it\":5,\"val/loss\":\"0.5\"}}\n",
  )
  .await;
  let Reply::Series { series } = c.rpc(json!({"query": {"q": "series", "run": "train-seg/b", "names": ["loss.val"]}})).await else {
    panic!()
  };
  let SeriesData::Raw { ts_us, step, value, .. } = &series[0] else { panic!() };
  assert_eq!(ts_us, &[1_795_428_000_000_000]);
  assert_eq!(step, &[Some(5.0)]);
  assert_eq!(value[0].as_f64(), 0.5);
  let Reply::IngestRules(r) = c.rpc(json!({"query": {"q": "ingest_rules", "source": "train-seg"}})).await else { panic!() };
  assert_eq!(r.fields.len(), 3);

  let mut ws = ws_connect(&s, ("Authorization", format!("Bearer {}", s.tokens.ui))).await;
  send(&mut ws, json!({"op": "watch", "id": 1, "query": {"q": "views", "scope": null}})).await;
  let ServerFrame::Reply { id: 1, .. } = next_frame(&mut ws).await else { panic!() };
  c.rpc(json!({"command": {"cmd": "put_view", "scope": {"scope": "source", "source": "train-seg"}, "x_axis": {"x": "step"}}})).await;
  assert!(matches!(next_frame(&mut ws).await, ServerFrame::Update { id: 1, update: Update::View(_) }));
  let Reply::Views { views } = c.rpc(json!({"query": {"q": "views", "scope": {"scope": "run", "run": "train-seg/b"}}})).await else {
    panic!()
  };
  assert_eq!(views.len(), 1, "a run's views include its source's view");
  c.rpc(json!({"command": {"cmd": "delete_view", "scope": {"scope": "source", "source": "train-seg"}}})).await;
  let ServerFrame::Update { id: 1, update: Update::ViewRemoved { scope } } = next_frame(&mut ws).await else { panic!() };
  assert_eq!(serde_json::to_value(scope).unwrap(), json!({"scope": "source", "source": "train-seg"}));

  let since = jiff::Timestamp::now() - jiff::SignedDuration::from_secs(60);
  assert_eq!(c.runs(json!({"last_seen_after": since, "source": "train-seg"})).await.len(), 1);
  assert!(c.runs(json!({"last_seen_after": jiff::Timestamp::now() + jiff::SignedDuration::from_secs(60)})).await.is_empty());

  c.rpc(json!({"command": {"cmd": "create_attr_index", "path": ["opt", "lr"]}})).await;
  let Reply::AttrIndexes { paths } = c.rpc(json!({"query": {"q": "attr_indexes"}})).await else { panic!() };
  assert_eq!(paths, vec![vec!["opt".to_owned(), "lr".to_owned()]]);
  let (st, _) = c.rpc_raw(json!({"command": {"cmd": "create_attr_index", "path": ["x'); drop table runs; --"]}})).await;
  assert_eq!(st, 400);
  c.rpc(json!({"command": {"cmd": "drop_attr_index", "path": ["opt", "lr"]}})).await;
  let (st, _) = c.rpc_raw(json!({"command": {"cmd": "drop_attr_index", "path": ["opt", "lr"]}})).await;
  assert_eq!(st, 404);

  c.rpc(json!({"command": {"cmd": "delete_run", "run": "train-seg/b"}})).await;
  assert!(c.runs(json!({"source": "train-seg"})).await.is_empty());
  let (st, _) = c.rpc_raw(json!({"query": {"q": "series", "run": "train-seg/b", "names": ["loss.val"]}})).await;
  assert_eq!(st, 404);

  // Backup while running.
  let dest = dir.path().join("backup.db");
  s.engine.store().backup(&dest).await.unwrap();
  assert!(dest.exists());
  s.stop().await;
}

/// Binding 0.0.0.0 makes Windows Firewall pop up a prompt for every rebuilt
/// test binary, so this only runs with `CLAUDASH_TEST_LAN=1` (CI, Docker).
#[tokio::test]
async fn bind_all_interfaces_requires_auth() {
  if std::env::var("CLAUDASH_TEST_LAN").as_deref() != Ok("1") {
    eprintln!("skipped: set CLAUDASH_TEST_LAN=1 to test binding 0.0.0.0");
    return;
  }
  let dir = tempfile::tempdir().unwrap();
  let mut cfg = config(dir.path());
  cfg.bind = "0.0.0.0:0".parse().unwrap();
  let s = Server::start(cfg, Arc::new(SystemClock)).await.unwrap();
  assert!(s.addr.ip().is_unspecified());
  let base = format!("http://127.0.0.1:{}", s.addr.port());
  let http = reqwest::Client::new();
  assert_eq!(http.get(format!("{base}/api/health")).send().await.unwrap().status(), 200);
  let r = http.post(format!("{base}/api/v1/rpc")).json(&json!({"query": {"q": "runs"}})).send().await.unwrap();
  assert_eq!(r.status(), 401);
  let r = http.post(format!("{base}/api/v1/rpc")).bearer_auth(&s.tokens.ui).json(&json!({"query": {"q": "runs"}})).send().await.unwrap();
  assert_eq!(r.status(), 200);
  let urls = claudash_server::reachable_urls(s.addr);
  assert!(urls[0].0.starts_with("http://127.0.0.1:"), "{urls:?}");
  s.stop().await;
}

/// Refused before anything is bound, so it's safe to run everywhere.
#[tokio::test]
async fn bind_all_interfaces_without_auth_is_refused() {
  let dir = tempfile::tempdir().unwrap();
  let mut cfg = config(dir.path());
  cfg.bind = "0.0.0.0:0".parse().unwrap();
  cfg.auth.disabled = true;
  let e = Server::start(cfg, Arc::new(SystemClock)).await.err().unwrap().to_string();
  assert!(e.contains("CLAUDASH_BIND=127.0.0.1:") && e.contains("CLAUDASH_AUTH__DISABLED=false"), "{e}");
}

fn line(kind_json: J) -> String {
  format!("{kind_json}\n")
}

fn project_of(runs: &[claudash_proto::api::RunSummary], name: &str) -> Option<String> {
  runs.iter().find(|r| r.run.to_string() == name).unwrap().project.clone()
}

#[tokio::test]
async fn projects_inherit_filter_count_and_persist() {
  let dir = tempfile::tempdir().unwrap();
  let s = start(dir.path()).await;
  let c = Client::new(&s);
  let claudash = "github.com/me/claudash";
  let other = "github.com/me/other";

  let mut ws = ws_connect(&s, ("Authorization", format!("Bearer {}", s.tokens.ui))).await;
  send(&mut ws, json!({"op": "watch", "id": 1, "query": {"q": "runs", "project": claudash}})).await;
  let ServerFrame::Reply { id: 1, response: Response::Ok(Reply::Runs { runs }) } = next_frame(&mut ws).await else { panic!() };
  assert!(runs.is_empty());
  send(&mut ws, json!({"op": "watch", "id": 2, "query": {"q": "projects"}})).await;
  let ServerFrame::Reply { id: 2, response: Response::Ok(Reply::Projects { projects }) } = next_frame(&mut ws).await else { panic!() };
  assert!(projects.is_empty());

  // Children arrive before their parent says which project it's in.
  let mut body = String::new();
  body += &line(json!({"kind": "state", "run": "train-seg/a", "level": "info", "owner": "claude-code/s1", "state": "running"}));
  body += &line(json!({"kind": "state", "run": "bench/b", "level": "info", "owner": "train-seg/a", "state": "running"}));
  body += &line(
    json!({"kind": "run", "run": "bench/own", "level": "info", "owner": "train-seg/a", "attrs": {"project": other, "project_name": "other"}}),
  );
  c.ingest(&body).await;
  let runs = c.runs(json!({})).await;
  assert_eq!(project_of(&runs, "bench/b"), None);
  assert_eq!(project_of(&runs, "bench/own").as_deref(), Some(other));

  c.ingest(&line(json!({"kind": "run", "run": "claude-code/s1", "level": "info",
        "attrs": {"project": claudash, "project_name": "claudash", "project_root": "c:/prog/claudash"}})))
    .await;
  let runs = c.runs(json!({})).await;
  for r in ["claude-code/s1", "train-seg/a", "bench/b"] {
    assert_eq!(project_of(&runs, r).as_deref(), Some(claudash), "{r} inherits the late parent's project");
  }
  assert_eq!(project_of(&runs, "bench/own").as_deref(), Some(other), "its own attr wins");
  let mut names: Vec<String> = c.runs(json!({"project": claudash})).await.into_iter().map(|r| r.run.to_string()).collect();
  names.sort();
  assert_eq!(names, ["bench/b", "claude-code/s1", "train-seg/a"]);

  // The watch saw all three enter, and the projects watch saw counts.
  let mut entered = std::collections::BTreeSet::new();
  let mut saw_project = false;
  while entered.len() < 3 || !saw_project {
    match next_frame(&mut ws).await {
      ServerFrame::Update { id: 1, update: Update::Run(r) } => {
        entered.insert(r.run.to_string());
      }
      ServerFrame::Update { id: 2, update: Update::Project(p) } if p.id == claudash && p.runs == 3 => saw_project = true,
      ServerFrame::Update { id: 2, .. } => {}
      f => panic!("unexpected {f:?}"),
    }
  }

  // Counts and order: needs_input and an idle agent need you.
  // The agent finished a turn (the relay sets turn_ended at Stop), then waits.
  c.ingest(&line(json!({"kind": "run", "run": "claude-code/s1", "level": "info", "attrs": {"agent": true, "turn_ended": true}}))).await;
  c.ingest(&line(json!({"kind": "state", "run": "claude-code/s1", "level": "warn", "state": "idle"}))).await;
  c.ingest(&line(json!({"kind": "state", "run": "bench/b", "level": "info", "state": "done"}))).await;
  c.ingest(&line(json!({"kind": "state", "run": "train-seg/a", "level": "error", "state": "error"}))).await;
  c.ingest(&line(json!({"kind": "state", "run": "bench/own", "level": "warn", "state": "needs_input"}))).await;
  let Reply::Projects { projects } = c.rpc(json!({"query": {"q": "projects"}})).await else { panic!() };
  let ids: Vec<&str> = projects.iter().map(|p| p.id.as_str()).collect();
  assert_eq!(ids, [claudash, other], "more runs needing you beats more recent");
  let d = &projects[0];
  assert_eq!((d.runs, d.active, d.needs_you, d.name.as_str()), (3, 1, 2, "claudash"));
  assert_eq!(d.roots, ["c:/prog/claudash"]);
  c.rpc(json!({"command": {"cmd": "put_project", "id": other, "priority": "pinned", "label": "Other!"}})).await;
  let Reply::Projects { projects } = c.rpc(json!({"query": {"q": "projects"}})).await else { panic!() };
  assert_eq!(projects[0].id, other, "pinned first");
  assert_eq!(projects[0].name, "Other!");
  c.rpc(json!({"command": {"cmd": "put_project", "id": claudash, "priority": "hidden"}})).await;
  let Reply::Projects { projects } = c.rpc(json!({"query": {"q": "projects"}})).await else { panic!() };
  assert_eq!(projects.last().unwrap().id, claudash, "hidden last");
  loop {
    if let ServerFrame::Update { id: 2, update: Update::Project(p) } = next_frame(&mut ws).await
      && p.id == claudash
      && p.priority == claudash_proto::api::ProjectPriority::Hidden
    {
      break;
    }
  }

  // The parent moves to another project: inheriting children follow and leave the filter.
  c.ingest(&line(json!({"kind": "run", "run": "claude-code/s1", "level": "info", "attrs": {"project": "github.com/me/new"}}))).await;
  let runs = c.runs(json!({})).await;
  assert_eq!(project_of(&runs, "bench/b").as_deref(), Some("github.com/me/new"));
  assert!(c.runs(json!({"project": claudash})).await.is_empty());
  let mut left = 0;
  while left < 3 {
    match next_frame(&mut ws).await {
      ServerFrame::Update { id: 1, update: Update::RunRemoved { .. } } => left += 1,
      ServerFrame::Update { id: 1 | 2, .. } => {}
      f => panic!("unexpected {f:?}"),
    }
  }
  // Removing the attr: back to no project.
  c.ingest(&line(json!({"kind": "run", "run": "claude-code/s1", "level": "info", "attrs": {"project": null}}))).await;
  assert_eq!(project_of(&c.runs(json!({})).await, "train-seg/a"), None);
  c.ingest(&line(json!({"kind": "run", "run": "claude-code/s1", "level": "info", "attrs": {"project": claudash}}))).await;
  s.stop().await;

  // Restart: settings and the project column are still there.
  let s = start(dir.path()).await;
  let c = Client::new(&s);
  let Reply::Projects { projects } = c.rpc(json!({"query": {"q": "projects"}})).await else { panic!() };
  let ids: Vec<&str> = projects.iter().map(|p| p.id.as_str()).collect();
  assert_eq!(ids, [other, claudash]);
  assert_eq!(projects[0].label.as_deref(), Some("Other!"));
  assert_eq!(c.runs(json!({"project": claudash})).await.len(), 3);
  s.stop().await;
}

#[tokio::test]
async fn renewing_a_lease_keeps_a_lock_only_holder_alive() {
  let dir = tempfile::tempdir().unwrap();
  let clock = Arc::new(ManualClock::new("2026-11-23T10:00:00Z".parse().unwrap()));
  let mut cfg = config(dir.path());
  cfg.runs.tick = claudash_proto::Duration::from_secs(0);
  cfg.resources.insert("gpu0".into(), claudash_server::config::ResourceConfig { capacity: 1 });
  let s = Server::start(cfg, clock.clone() as Arc<dyn Clock>).await.unwrap();
  let c = Client::new(&s);
  // What `relay acquire` sends, then a renewal every minute (adfucker's with_gpu_lock).
  c.ingest(&line(json!({"kind": "run", "run": "brandmask/job", "level": "info", "attrs": {"cwd": "c:/x"}}))).await;
  let Reply::Lease(l) =
    c.rpc(json!({"command": {"cmd": "acquire", "resource": "gpu0", "mode": "exclusive", "holder": "brandmask/job", "ttl": "5m"}})).await
  else {
    panic!()
  };
  for _ in 0..10 {
    clock.advance(Duration::from_secs(60));
    c.rpc(json!({"command": {"cmd": "renew", "lease": l.id}})).await;
    s.engine.tick().await;
  }
  let runs = c.runs(json!({})).await;
  let r = runs.iter().find(|r| r.run.to_string() == "brandmask/job").unwrap();
  assert_eq!(r.status, RunStatus::Running, "renewals are signs of life");
  s.stop().await;
}

#[tokio::test]
async fn archiving_resolves_alerts_records_when_and_titles_are_editable() {
  let dir = tempfile::tempdir().unwrap();
  let clock = Arc::new(ManualClock::new("2026-11-23T10:00:00Z".parse().unwrap()));
  let mut cfg = config(dir.path());
  cfg.runs.tick = claudash_proto::Duration::from_secs(0);
  let s = Server::start(cfg, clock.clone() as Arc<dyn Clock>).await.unwrap();
  let c = Client::new(&s);
  let open = || async {
    let Reply::Alerts { alerts } = c.rpc(json!({"query": {"q": "alerts", "open_only": true}})).await else { panic!() };
    alerts.into_iter().filter(|a| a.run.to_string() == "claude-code/s1").count()
  };
  let summary = || async {
    let runs = c.runs(json!({"archived": "include"})).await;
    runs.into_iter().find(|r| r.run.to_string() == "claude-code/s1").unwrap()
  };
  // An agent waits for its user: an alert opens.
  c.ingest(&line(json!({"kind": "run", "run": "claude-code/s1", "level": "info", "title": "wyd rn", "attrs": {"agent": true}}))).await;
  c.ingest(&line(json!({"kind": "state", "run": "claude-code/s1", "level": "warn", "state": "needs_input"}))).await;
  clock.advance(Duration::from_secs(40));
  s.engine.tick().await;
  assert_eq!(open().await, 1);

  // Archive it: the alert resolves, and the time is kept.
  clock.advance(Duration::from_secs(5));
  c.rpc(json!({"command": {"cmd": "archive_run", "run": "claude-code/s1", "archived": true}})).await;
  assert_eq!(open().await, 0, "archived runs have no open alerts");
  let r = summary().await;
  assert_eq!(r.archived_at.map(|t| t.to_string()).as_deref(), Some("2026-11-23T10:00:45Z"));
  clock.advance(Duration::from_secs(60));
  s.engine.tick().await;
  assert_eq!(open().await, 0, "and none open while it stays archived");
  // Unarchive: re-checked, still waiting, so it alerts again.
  c.rpc(json!({"command": {"cmd": "archive_run", "run": "claude-code/s1", "archived": false}})).await;
  clock.advance(Duration::from_secs(40));
  s.engine.tick().await;
  assert_eq!(open().await, 1);
  assert_eq!(summary().await.archived_at, None);

  // Rename: the user's title wins over the producer's, even a later one.
  c.rpc(json!({"command": {"cmd": "set_run_title", "run": "claude-code/s1", "title": "  Build   claudash "}})).await;
  c.ingest(&line(json!({"kind": "run", "run": "claude-code/s1", "level": "info", "title": "from describe"}))).await;
  let r = summary().await;
  assert_eq!((r.title.as_deref(), r.title_by_user), (Some("Build claudash"), true));
  // Audited on the run itself: no `claudash/server` run appears for it.
  let all = c.runs(json!({"archived": "include"})).await;
  assert!(!all.iter().any(|r| r.run.to_string() == "claudash/server"), "{:?}", all.iter().map(|r| r.run.to_string()).collect::<Vec<_>>());
  assert!(audits(&c, "claude-code/s1").await.iter().any(|e| e.event.attrs["cmd"] == "set_run_title"));
  // Clearing it brings back the producer's latest.
  c.rpc(json!({"command": {"cmd": "set_run_title", "run": "claude-code/s1", "title": null}})).await;
  let r = summary().await;
  assert_eq!((r.title.as_deref(), r.title_by_user), (Some("from describe"), false));
  let (status, _) = c.rpc_raw(json!({"command": {"cmd": "set_run_title", "run": "claude-code/s1", "title": "x".repeat(201)}})).await;
  assert_eq!(status, 400);
  s.stop().await;
}

#[tokio::test(flavor = "multi_thread")]
async fn a_dismissed_run_stops_needing_you_until_its_status_changes() {
  let dir = tempfile::tempdir().unwrap();
  let clock = Arc::new(ManualClock::new("2026-11-23T10:00:00Z".parse().unwrap()));
  let mut cfg = config(dir.path());
  cfg.runs.tick = claudash_proto::Duration::from_secs(0);
  let s = Server::start(cfg, clock.clone() as Arc<dyn Clock>).await.unwrap();
  let c = Client::new(&s);
  let open = || async {
    let Reply::Alerts { alerts } = c.rpc(json!({"query": {"q": "alerts", "open_only": true}})).await else { panic!() };
    alerts.into_iter().filter(|a| a.run.to_string() == "claude-code/s1").count()
  };
  let needs = || async {
    let Reply::Projects { projects } = c.rpc(json!({"query": {"q": "projects"}})).await else { panic!() };
    projects.iter().find(|p| p.id == "p").map_or(0, |p| p.needs_you)
  };
  let dismissed = || async { c.runs(json!({})).await.into_iter().find(|r| r.run.to_string() == "claude-code/s1").unwrap().dismissed };
  let state = |st: &str| line(json!({"kind": "state", "run": "claude-code/s1", "level": "info", "state": st}));
  c.ingest(&line(json!({"kind": "run", "run": "claude-code/s1", "level": "info", "attrs": {"project": "p", "agent": true}}))).await;
  c.ingest(&state("needs_input")).await;
  clock.advance(Duration::from_secs(40));
  s.engine.tick().await;
  assert_eq!((open().await, needs().await), (1, 1));

  // Dismiss: the alert resolves, the project stops counting it, and it stays so.
  c.rpc(json!({"command": {"cmd": "dismiss_run", "run": "claude-code/s1", "dismissed": true}})).await;
  assert_eq!((open().await, needs().await, dismissed().await), (0, 0, true));
  clock.advance(Duration::from_secs(60));
  s.engine.tick().await;
  assert_eq!((open().await, needs().await), (0, 0));

  // A new status ends the dismissal: the next wait for you counts again.
  c.ingest(&state("running")).await;
  assert!(!dismissed().await);
  c.ingest(&state("needs_input")).await;
  clock.advance(Duration::from_secs(40));
  s.engine.tick().await;
  assert_eq!((open().await, needs().await), (1, 1));

  // A note (an agent saying what it did) is kept as an event.
  c.rpc(json!({"command": {"cmd": "dismiss_run", "run": "claude-code/s1", "dismissed": true, "note": "re-ran it as s2"}})).await;
  let Reply::Events { events } = c.rpc(json!({"query": {"q": "events", "text": "re-ran"}})).await else { panic!() };
  assert_eq!(events.len(), 1);
  assert_eq!(events[0].event.name.as_deref(), Some("dismissed"));
  assert_eq!(events[0].event.msg.as_deref(), Some("dismissed from needs you: re-ran it as s2"));

  // Undo brings it straight back.
  c.rpc(json!({"command": {"cmd": "dismiss_run", "run": "claude-code/s1", "dismissed": false}})).await;
  clock.advance(Duration::from_secs(40));
  s.engine.tick().await;
  assert_eq!((open().await, needs().await, dismissed().await), (1, 1, false));
  s.stop().await;
}

/// One rule, one flag: `RunSummary.needs_you`, the `needs_you` filter and the
/// project count always agree, failures age out on the server's own
/// setting, and an open alert counts until it's acknowledged.
#[tokio::test(flavor = "multi_thread")]
async fn needs_you_is_one_flag_the_counts_and_filters_agree_on() {
  let dir = tempfile::tempdir().unwrap();
  let clock = Arc::new(ManualClock::new("2026-11-23T10:00:00Z".parse().unwrap()));
  let mut cfg = config(dir.path());
  cfg.runs.tick = claudash_proto::Duration::from_secs(0);
  let s = Server::start(cfg, clock.clone() as Arc<dyn Clock>).await.unwrap();
  let c = Client::new(&s);
  let flagged = || async {
    let mut all: Vec<String> = c.runs(json!({})).await.into_iter().filter(|r| r.needs_you).map(|r| r.run.to_string()).collect();
    let mut asked: Vec<String> = c.runs(json!({"needs_you": true})).await.into_iter().map(|r| r.run.to_string()).collect();
    all.sort();
    asked.sort();
    assert_eq!(all, asked, "the filter is the flag");
    let Reply::Projects { projects } = c.rpc(json!({"query": {"q": "projects"}})).await else { panic!() };
    let counted: u32 = projects.iter().map(|p| p.needs_you).sum();
    assert_eq!(counted as usize, all.len(), "the project counts are the flag");
    all
  };
  let run = |r: &str, attrs: J| line(json!({"kind": "run", "run": r, "level": "info", "attrs": attrs}));
  let state = |r: &str, st: &str| line(json!({"kind": "state", "run": r, "level": "info", "state": st}));
  c.ingest(&run("train/fail", json!({"project": "p"}))).await;
  c.ingest(&state("train/fail", "error")).await;
  c.ingest(&run("claude-code/s", json!({"project": "p", "agent": true}))).await;
  c.ingest(&state("claude-code/s", "idle")).await;
  c.ingest(&run("train/ok", json!({"project": "q"}))).await;
  c.ingest(&state("train/ok", "done")).await;
  assert_eq!(flagged().await, ["train/fail"], "an agent that hasn't ended a turn waits quietly");

  // The default: a failure stays 3 h.
  let Reply::Settings(set) = c.rpc(json!({"query": {"q": "settings"}})).await else { panic!() };
  assert_eq!(set.needs_you_for, claudash_proto::api::DEFAULT_NEEDS_YOU_FOR);
  clock.advance(Duration::from_secs(2 * 3600));
  s.engine.tick().await;
  assert_eq!(flagged().await, ["train/fail"]);
  clock.advance(Duration::from_secs(3600));
  s.engine.tick().await;
  assert!(flagged().await.is_empty(), "aged out without anything happening to it");

  // Longer on the server's setting (every device sees the same), within limits.
  let (code, _) = c.rpc_raw(json!({"command": {"cmd": "put_settings", "needs_you_for": "72h"}})).await;
  assert_eq!(code, 400, "at most 48 h");
  c.rpc(json!({"command": {"cmd": "put_settings", "needs_you_for": "1d"}})).await;
  assert_eq!(flagged().await, ["train/fail"]);

  // An agent's turn ended: it waits for you.
  c.ingest(&run("claude-code/s", json!({"turn_ended": true}))).await;
  assert_eq!(flagged().await, ["claude-code/s", "train/fail"]);
  c.ingest(&state("claude-code/s", "running")).await;

  // An open alert counts, whatever the status, until it's acknowledged.
  c.ingest(&run("train-seg/nan", json!({"project": "q"}))).await;
  c.ingest(&state("train-seg/nan", "running")).await;
  c.ingest(&line(json!({"kind": "record", "run": "train-seg/nan", "level": "info", "fields": {"loss": "NaN"}}))).await;
  s.engine.tick().await;
  assert_eq!(flagged().await, ["train-seg/nan", "train/fail"], "running, but its loss blew up");
  let Reply::Alerts { alerts } = c.rpc(json!({"query": {"q": "alerts", "open_only": true}})).await else { panic!() };
  let a = alerts.iter().find(|a| a.run.to_string() == "train-seg/nan").unwrap();
  c.rpc(json!({"command": {"cmd": "ack_alert", "alert": a.id}})).await;
  assert_eq!(flagged().await, ["train/fail"]);

  // Kept across a restart.
  s.stop().await;
  let mut cfg = config(dir.path());
  cfg.runs.tick = claudash_proto::Duration::from_secs(0);
  let s = Server::start(cfg, clock.clone() as Arc<dyn Clock>).await.unwrap();
  let c = Client::new(&s);
  let Reply::Settings(set) = c.rpc(json!({"query": {"q": "settings"}})).await else { panic!() };
  assert_eq!(set.needs_you_for.to_string(), "1day");
  assert_eq!(c.runs(json!({"needs_you": true})).await.len(), 1);
  s.stop().await;
}

#[tokio::test(flavor = "multi_thread")]
async fn waiting_in_the_queue_keeps_the_holder_alive() {
  let dir = tempfile::tempdir().unwrap();
  let clock = Arc::new(ManualClock::new("2026-11-23T10:00:00Z".parse().unwrap()));
  let mut cfg = config(dir.path());
  cfg.runs.tick = claudash_proto::Duration::from_secs(0);
  cfg.runs.queued_keepalive = claudash_proto::Duration::from_millis(20);
  cfg.resources.insert("gpu0".into(), claudash_server::config::ResourceConfig { capacity: 1 });
  let s = Server::start(cfg, clock.clone() as Arc<dyn Clock>).await.unwrap();
  let c = Client::new(&s);
  let acquire = |holder: &str, wait: &str| json!({"command": {"cmd": "acquire", "resource": "gpu0", "mode": "exclusive", "holder": holder, "ttl": "5m", "wait": wait}});
  let Reply::Lease(a) = c.rpc(acquire("train/a", "0s")).await else { panic!() };
  // As `relay acquire` does: describe the holder, then ask.
  c.ingest(&line(json!({"kind": "run", "run": "brandmask/b", "level": "info", "attrs": {"cwd": "c:/x"}}))).await;
  // b waits on its connection while a trains for 8 (manual-clock) minutes.
  let waiter = {
    let c = Client::new(&s);
    let req = acquire("brandmask/b", "30s");
    tokio::spawn(async move { c.rpc(req).await })
  };
  for _ in 0..16 {
    tokio::time::sleep(Duration::from_millis(60)).await;
    clock.advance(Duration::from_secs(30));
    c.rpc(json!({"command": {"cmd": "renew", "lease": a.id}})).await;
    s.engine.tick().await;
  }
  let runs = c.runs(json!({})).await;
  let b = runs.iter().find(|r| r.run.to_string() == "brandmask/b").unwrap();
  assert_eq!(b.status, RunStatus::Queued, "waiting on its connection: alive, and queued");
  c.rpc(json!({"command": {"cmd": "release", "lease": a.id}})).await;
  let Reply::Lease(got) = waiter.await.unwrap() else { panic!() };
  assert!(matches!(got.state, LeaseState::Granted { .. }), "{got:?}");
  s.stop().await;
}

#[tokio::test(flavor = "multi_thread")]
async fn a_run_waiting_for_a_lock_is_queued_not_quiet_or_idle() {
  let dir = tempfile::tempdir().unwrap();
  let clock = Arc::new(ManualClock::new("2026-11-23T10:00:00Z".parse().unwrap()));
  let mut cfg = config(dir.path());
  cfg.runs.tick = claudash_proto::Duration::from_secs(0);
  cfg.resources.insert("gpu0".into(), claudash_server::config::ResourceConfig { capacity: 1 });
  let s = Server::start(cfg, clock.clone() as Arc<dyn Clock>).await.unwrap();
  let c = Client::new(&s);
  let acquire = |holder: &str| json!({"command": {"cmd": "acquire", "resource": "gpu0", "mode": "exclusive", "holder": holder, "ttl": "5m", "wait": "0s"}});
  let run = |name: &'static str| {
    let c = &c;
    async move { c.runs(json!({})).await.into_iter().find(|r| r.run.to_string() == name).unwrap() }
  };
  let open_alerts = || async {
    let Reply::Alerts { alerts } = c.rpc(json!({"query": {"q": "alerts", "open_only": true}})).await else { panic!() };
    alerts.into_iter().map(|a| format!("{} {}", a.rule, a.run)).collect::<Vec<_>>()
  };
  let Reply::Lease(a) = c.rpc(acquire("train/a")).await else { panic!() };
  // A job that's alive (heartbeats) but can't start: it waits for the GPU.
  let beat = line(json!({"kind": "heartbeat", "run": "job/b", "level": "trace", "alive": true}));
  c.ingest(&line(json!({"kind": "state", "run": "job/b", "level": "info", "state": "running"}))).await;
  c.ingest(&beat).await;
  let Reply::Lease(b) = c.rpc(acquire("job/b")).await else { panic!() };
  // An agent whose turn ended while its own lock request waits.
  c.ingest(&line(json!({"kind": "run", "run": "claude-code/s", "level": "info", "attrs": {"agent": true, "turn_ended": true}}))).await;
  c.ingest(&line(json!({"kind": "state", "run": "claude-code/s", "level": "info", "state": "idle"}))).await;
  let Reply::Lease(sl) = c.rpc(acquire("claude-code/s")).await else { panic!() };
  // Ten minutes: past `silent_after`, and the idle alert's 30 s.
  for _ in 0..20 {
    clock.advance(Duration::from_secs(30));
    c.ingest(&beat).await;
    for l in [a.id, b.id, sl.id] {
      c.rpc(json!({"command": {"cmd": "renew", "lease": l}})).await;
    }
    s.engine.tick().await;
  }
  let jb = run("job/b").await;
  assert_eq!(jb.status, RunStatus::Queued, "not silent: it's waiting for gpu0");
  let lock = jb.lock.clone().unwrap();
  assert_eq!((lock.resource.as_str(), lock.holding, lock.position), ("gpu0", false, Some(1)));
  assert_eq!(run("claude-code/s").await.status, RunStatus::Queued, "not idle: it waits for gpu0");
  assert_eq!(run("train/a").await.lock.map(|l| (l.resource.to_string(), l.holding)), Some(("gpu0".into(), true)));
  assert_eq!(open_alerts().await, Vec::<String>::new(), "no quiet or idle alerts while waiting for a lock");

  // The GPU frees up: b gets it and runs again, holding it.
  c.rpc(json!({"command": {"cmd": "release", "lease": a.id}})).await;
  let jb = run("job/b").await;
  assert_eq!(jb.status, RunStatus::Running);
  assert_eq!(jb.lock.map(|l| (l.holding, l.position)), Some((true, None)));
  assert_eq!(run("claude-code/s").await.lock.and_then(|l| l.position), Some(1), "next in line now");
  assert!(run("train/a").await.lock.is_none());
  // b releases: nothing left; the agent is granted and back to idle (it needs you again).
  c.rpc(json!({"command": {"cmd": "release", "lease": b.id}})).await;
  assert!(run("job/b").await.lock.is_none());
  assert_eq!(run("claude-code/s").await.status, RunStatus::Idle);
  s.stop().await;
}

#[tokio::test]
async fn a_message_sent_twice_is_taken_once() {
  let dir = tempfile::tempdir().unwrap();
  let s = start(dir.path()).await;
  let c = Client::new(&s);
  let ev = |id: Option<&str>| {
    let mut m = json!({"kind": "event", "run": "claude-code/s", "level": "info", "name": "tool_use", "msg": "Bash: ls"});
    if let Some(id) = id {
      m["id"] = json!(id);
    }
    line(m)
  };
  let ingested = |r: Reply| match r {
    Reply::Ingested { accepted, duplicates, .. } => (accepted, duplicates),
    r => panic!("{r:?}"),
  };
  // A hook's direct send, then its queued copy with the next hook.
  assert_eq!(ingested(c.ingest(&ev(Some("a1b2"))).await), (1, 0));
  assert_eq!(ingested(c.ingest(&(ev(Some("a1b2")) + &ev(Some("c3d4")))).await), (1, 1));
  // Without an id nothing changes: both count.
  assert_eq!(ingested(c.ingest(&(ev(None) + &ev(None))).await), (2, 0));
  let Reply::Events { events } = c.rpc(json!({"query": {"q": "events", "run": "claude-code/s", "name": "tool_use"}})).await else {
    panic!()
  };
  assert_eq!(events.len(), 4, "a1b2 once, c3d4, and the two without ids");
  s.stop().await;
}

#[tokio::test]
async fn an_agent_waiting_on_its_job_is_waiting_not_needing_you() {
  let dir = tempfile::tempdir().unwrap();
  let clock = Arc::new(ManualClock::new("2026-11-23T10:00:00Z".parse().unwrap()));
  let mut cfg = config(dir.path());
  cfg.runs.tick = claudash_proto::Duration::from_secs(0);
  let s = Server::start(cfg, clock.clone() as Arc<dyn Clock>).await.unwrap();
  let c = Client::new(&s);
  let summary = |runs: &[claudash_proto::api::RunSummary], name: &str| runs.iter().find(|r| r.run.to_string() == name).unwrap().clone();
  let alerts = || async {
    let Reply::Alerts { alerts } = c.rpc(json!({"query": {"q": "alerts", "open_only": true}})).await else { panic!() };
    alerts.iter().filter(|a| a.run.to_string() == "claude-code/s").count()
  };
  let job = |name: &str, awaited: bool| {
    line(json!({"kind": "run", "run": name, "owner": "claude-code/s", "level": "info", "attrs": {"awaited": awaited, "project": "p"}}))
      + &line(json!({"kind": "heartbeat", "run": name, "level": "trace", "expect": "30s", "alive": true}))
      + &line(json!({"kind": "state", "run": name, "level": "info", "state": "running"}))
  };
  // The agent starts a job it needs, then ends its turn.
  c.ingest(&line(json!({"kind": "run", "run": "claude-code/s", "level": "info", "attrs": {"project": "p", "agent": true}}))).await;
  c.ingest(&job("train/needed", true)).await;
  c.ingest(&job("web/dev-server", false)).await;
  c.ingest(&line(json!({"kind": "run", "run": "claude-code/s", "level": "info", "attrs": {"agent": true, "turn_ended": true}}))).await;
  c.ingest(&line(json!({"kind": "state", "run": "claude-code/s", "level": "info", "state": "idle"}))).await;
  for _ in 0..4 {
    clock.advance(Duration::from_secs(20));
    c.ingest(&line(json!({"kind": "heartbeat", "run": "train/needed", "level": "trace", "alive": true}))).await;
    c.ingest(&line(json!({"kind": "heartbeat", "run": "web/dev-server", "level": "trace", "alive": true}))).await;
    s.engine.tick().await;
  }
  let runs = c.runs(json!({})).await;
  let agent = summary(&runs, "claude-code/s");
  assert_eq!(agent.status, RunStatus::Waiting);
  assert_eq!(agent.waiting_on.map(|r| r.to_string()).as_deref(), Some("train/needed"), "the awaited job, not the service");
  assert_eq!(alerts().await, 0, "no 'finished its turn' while it waits");
  let Reply::Projects { projects } = c.rpc(json!({"query": {"q": "projects"}})).await else { panic!() };
  assert_eq!(projects[0].needs_you, 0);

  // The job finishes: the agent is idle again, needs you, and alerts after the debounce.
  c.ingest(&line(json!({"kind": "state", "run": "train/needed", "level": "info", "state": "done"}))).await;
  let runs = c.runs(json!({})).await;
  assert_eq!(summary(&runs, "claude-code/s").status, RunStatus::Idle);
  clock.advance(Duration::from_secs(40));
  s.engine.tick().await;
  assert_eq!(alerts().await, 1);
  s.stop().await;
}

#[tokio::test(flavor = "multi_thread")]
async fn an_agent_keeps_waiting_while_its_job_is_queued_for_the_gpu() {
  let dir = tempfile::tempdir().unwrap();
  let clock = Arc::new(ManualClock::new("2026-11-24T10:00:00Z".parse().unwrap()));
  let mut cfg = config(dir.path());
  cfg.runs.tick = claudash_proto::Duration::from_secs(0);
  cfg.resources.insert("gpu0".into(), claudash_server::config::ResourceConfig { capacity: 1 });
  let s = Server::start(cfg, clock.clone() as Arc<dyn Clock>).await.unwrap();
  let c = Client::new(&s);
  let status = |name: &'static str| {
    let c = &c;
    async move { c.runs(json!({})).await.into_iter().find(|r| r.run.to_string() == name).unwrap().status }
  };
  let acquire = |holder: &str| json!({"command": {"cmd": "acquire", "resource": "gpu0", "mode": "exclusive", "holder": holder, "ttl": "5m", "wait": "0s"}});
  let Reply::Lease(other) = c.rpc(acquire("train/other")).await else { panic!() };
  // The agent starts a job it needs, then ends its turn.
  c.ingest(&line(json!({"kind": "run", "run": "claude-code/s", "level": "info", "attrs": {"agent": true, "turn_ended": true}}))).await;
  c.ingest(&line(json!({"kind": "state", "run": "claude-code/s", "level": "info", "state": "idle"}))).await;
  c.ingest(&line(json!({"kind": "run", "run": "train/needed", "owner": "claude-code/s", "level": "info", "attrs": {"awaited": true}})))
    .await;
  c.ingest(&line(json!({"kind": "heartbeat", "run": "train/needed", "level": "trace", "expect": "30s", "alive": true}))).await;
  c.ingest(&line(json!({"kind": "state", "run": "train/needed", "level": "info", "state": "running"}))).await;
  assert_eq!(status("claude-code/s").await, RunStatus::Waiting);
  // The job queues for the GPU: the agent still waits on it (it used to look idle and need you).
  let Reply::Lease(mine) = c.rpc(acquire("train/needed")).await else { panic!() };
  assert_eq!(status("train/needed").await, RunStatus::Queued);
  assert_eq!(status("claude-code/s").await, RunStatus::Waiting);
  // It gets the GPU, runs, and finishes: then the agent needs you again.
  c.rpc(json!({"command": {"cmd": "release", "lease": other.id}})).await;
  assert_eq!(status("train/needed").await, RunStatus::Running);
  assert_eq!(status("claude-code/s").await, RunStatus::Waiting);
  c.rpc(json!({"command": {"cmd": "release", "lease": mine.id}})).await;
  c.ingest(&line(json!({"kind": "state", "run": "train/needed", "level": "info", "state": "done"}))).await;
  assert_eq!(status("claude-code/s").await, RunStatus::Idle);
  s.stop().await;
}

#[tokio::test(flavor = "multi_thread")]
async fn an_agent_keeps_waiting_while_its_job_is_silent_but_not_once_it_is_lost() {
  let dir = tempfile::tempdir().unwrap();
  let clock = Arc::new(ManualClock::new("2026-11-25T10:00:00Z".parse().unwrap()));
  let mut cfg = config(dir.path());
  cfg.runs.tick = claudash_proto::Duration::from_secs(0);
  let s = Server::start(cfg, clock.clone() as Arc<dyn Clock>).await.unwrap();
  let c = Client::new(&s);
  let status = |name: &'static str| {
    let c = &c;
    async move { c.runs(json!({})).await.into_iter().find(|r| r.run.to_string() == name).unwrap().status }
  };
  let beat = || line(json!({"kind": "heartbeat", "run": "train/needed", "level": "trace", "alive": true}));
  c.ingest(&line(json!({"kind": "run", "run": "claude-code/s", "level": "info", "attrs": {"agent": true, "turn_ended": true}}))).await;
  c.ingest(&line(json!({"kind": "state", "run": "claude-code/s", "level": "info", "state": "idle"}))).await;
  c.ingest(&line(json!({"kind": "run", "run": "train/needed", "owner": "claude-code/s", "level": "info", "attrs": {"awaited": true}})))
    .await;
  c.ingest(&line(json!({"kind": "heartbeat", "run": "train/needed", "level": "trace", "expect": "30s", "alive": true}))).await;
  c.ingest(&line(json!({"kind": "state", "run": "train/needed", "level": "info", "state": "running"}))).await;
  assert_eq!(status("claude-code/s").await, RunStatus::Waiting);
  // Alive but quiet for over 5 min: the job is silent, and the agent still waits on it.
  for _ in 0..16 {
    clock.advance(Duration::from_secs(20));
    c.ingest(&beat()).await;
    s.engine.tick().await;
  }
  assert_eq!(status("train/needed").await, RunStatus::Silent);
  assert_eq!(status("claude-code/s").await, RunStatus::Waiting, "a quiet job is still going");
  // No more heartbeats: the job is lost, and the agent needs you again.
  clock.advance(Duration::from_secs(120));
  s.engine.tick().await;
  assert_eq!(status("train/needed").await, RunStatus::Lost);
  assert_eq!(status("claude-code/s").await, RunStatus::Idle);
  s.stop().await;
}

#[tokio::test]
async fn a_repeated_done_keeps_a_run_archived() {
  let dir = tempfile::tempdir().unwrap();
  let s = start(dir.path()).await;
  let c = Client::new(&s);
  let state = |st: &str| line(json!({"kind": "state", "run": "train/a", "level": "info", "state": st}));
  let run = || async { c.runs(json!({"archived": "include"})).await.into_iter().find(|r| r.run.to_string() == "train/a").unwrap() };
  let reopened = || async {
    let Reply::Events { events } = c.rpc(json!({"query": {"q": "events", "run": "train/a", "name": "reopened"}})).await else { panic!() };
    events.len()
  };
  c.ingest(&state("running")).await;
  c.ingest(&state("done")).await;
  c.rpc(json!({"command": {"cmd": "archive_run", "run": "train/a", "archived": true}})).await;
  // The job reports its end again (or fails afterwards): still finished and archived.
  c.ingest(&state("done")).await;
  let r = run().await;
  assert_eq!((r.status, r.archived), (RunStatus::Done, true));
  c.ingest(&state("error")).await;
  let r = run().await;
  assert_eq!((r.status, r.archived), (RunStatus::Error, true));
  assert_eq!(reopened().await, 0, "an end isn't a reopening");
  // It starts again: that reopens it and brings it back from the archive.
  c.ingest(&state("running")).await;
  let r = run().await;
  assert_eq!((r.status, r.archived), (RunStatus::Running, false));
  assert_eq!(reopened().await, 1);
  s.stop().await;
}

#[tokio::test]
async fn a_job_with_a_busy_step_is_not_silent() {
  let dir = tempfile::tempdir().unwrap();
  let clock = Arc::new(ManualClock::new("2026-11-23T10:00:00Z".parse().unwrap()));
  let mut cfg = config(dir.path());
  cfg.runs.tick = claudash_proto::Duration::from_secs(0);
  let s = Server::start(cfg, clock.clone() as Arc<dyn Clock>).await.unwrap();
  let c = Client::new(&s);
  let status = |runs: &[claudash_proto::api::RunSummary], name: &str| runs.iter().find(|r| r.run.to_string() == name).unwrap().status;
  // A wrapped job (alive, running) whose step (a nested relay run) does the talking.
  let alive = |run: &str| line(json!({"kind": "heartbeat", "run": run, "level": "trace", "expect": "2m", "alive": true}));
  c.ingest(&(alive("job/outer") + &line(json!({"kind": "state", "run": "job/outer", "level": "info", "state": "running"})))).await;
  c.ingest(&line(json!({"kind": "state", "run": "train/step", "owner": "job/outer", "level": "info", "state": "running"}))).await;
  c.ingest(&alive("job/lonely")).await;
  c.ingest(&line(json!({"kind": "state", "run": "job/lonely", "level": "info", "state": "running"}))).await;
  for minute in 1..=8 {
    clock.advance(Duration::from_secs(60));
    let step = line(json!({"kind": "record", "run": "train/step", "level": "info", "fields": {"loss": 1.0 / minute as f64}}));
    c.ingest(&(alive("job/outer") + &alive("job/lonely") + &step)).await;
    s.engine.tick().await;
  }
  let runs = c.runs(json!({})).await;
  assert_eq!(status(&runs, "job/outer"), RunStatus::Running, "its step is busy");
  assert_eq!(status(&runs, "job/lonely"), RunStatus::Silent, "nothing below it: still silent after 5 min");
  s.stop().await;
}

#[tokio::test]
async fn a_run_that_only_holds_locks_ends_when_released() {
  let dir = tempfile::tempdir().unwrap();
  let mut cfg = config(dir.path());
  cfg.resources.insert("gpu0".into(), claudash_server::config::ResourceConfig { capacity: 2 });
  let s = Server::start(cfg, Arc::new(SystemClock)).await.unwrap();
  let c = Client::new(&s);
  let acquire = |holder: &str| json!({"command": {"cmd": "acquire", "resource": "gpu0", "mode": "shared", "holder": holder}});
  let lease = |r: Reply| match r {
    Reply::Lease(l) => l.id,
    r => panic!("{r:?}"),
  };
  let status = |runs: &[claudash_proto::api::RunSummary], name: &str| {
    let r = runs.iter().find(|r| r.run.to_string() == name).unwrap();
    (r.status, r.reason.clone())
  };
  // What `relay acquire` sends: run metadata, then the lease.
  c.ingest(&line(json!({"kind": "run", "run": "brandmask/hold", "level": "info", "attrs": {"cwd": "c:/x"}}))).await;
  let l1 = lease(c.rpc(acquire("brandmask/hold")).await);
  let l2 = lease(c.rpc(acquire("brandmask/hold")).await);
  // A job that also reports something isn't lock-only.
  c.ingest(&line(json!({"kind": "record", "run": "train/real", "level": "info", "fields": {"step": 1}}))).await;
  let l3 = lease(c.rpc(acquire("train/real")).await);

  c.rpc(json!({"command": {"cmd": "release", "lease": l1}})).await;
  assert_eq!(status(&c.runs(json!({})).await, "brandmask/hold").0, RunStatus::Running, "still holds l2");
  c.rpc(json!({"command": {"cmd": "release", "lease": l2}})).await;
  c.rpc(json!({"command": {"cmd": "release", "lease": l3}})).await;
  let runs = c.runs(json!({})).await;
  assert_eq!(status(&runs, "brandmask/hold"), (RunStatus::Done, Some("lease released".into())));
  assert_eq!(status(&runs, "train/real").0, RunStatus::Running, "it reports its own state");

  // The next lease starts it over; releasing ends it again.
  let l4 = lease(c.rpc(acquire("brandmask/hold")).await);
  assert_eq!(status(&c.runs(json!({})).await, "brandmask/hold").0, RunStatus::Running);
  c.rpc(json!({"command": {"cmd": "release", "lease": l4}})).await;
  assert_eq!(status(&c.runs(json!({})).await, "brandmask/hold").0, RunStatus::Done);
  s.stop().await;
}

#[tokio::test]
async fn a_project_continues_when_its_folder_gets_git_and_a_renamed_remote() {
  let dir = tempfile::tempdir().unwrap();
  let s = start(dir.path()).await;
  let c = Client::new(&s);
  let loc = "pc:c:/users/me/prog/idea";
  let (origin, renamed) = ("github.com/me/idea", "github.com/me/better-idea");
  let session = |run: &str, project: &str| {
    line(json!({"kind": "run", "run": run, "level": "info",
            "attrs": {"project": project, "project_name": "idea", "project_root": "C:/Users/me/prog/idea", "project_loc": loc}}))
  };

  // Before git: the location is the project. The user pins it.
  c.ingest(&session("claude-code/s1", loc)).await;
  c.ingest(&line(json!({"kind": "state", "run": "bench/b", "level": "info", "owner": "claude-code/s1", "state": "running"}))).await;
  c.rpc(json!({"command": {"cmd": "put_project", "id": loc, "priority": "pinned"}})).await;
  assert_eq!(project_of(&c.runs(json!({})).await, "bench/b").as_deref(), Some(loc));

  // git init + remote: a new session there reports the origin. Same project, new id.
  c.ingest(&session("claude-code/s2", origin)).await;
  let runs = c.runs(json!({})).await;
  for r in ["claude-code/s1", "bench/b", "claude-code/s2"] {
    assert_eq!(project_of(&runs, r).as_deref(), Some(origin), "{r}");
  }
  let Reply::Projects { projects } = c.rpc(json!({"query": {"q": "projects"}})).await else { panic!() };
  let ids: Vec<&str> = projects.iter().filter(|p| p.id != "claudash/server").map(|p| p.id.as_str()).collect();
  assert_eq!(ids, [origin], "the folder's project is gone, not a second one");
  assert_eq!((projects[0].runs, projects[0].priority), (3, claudash_proto::api::ProjectPriority::Pinned), "settings moved");
  // Old links still work.
  assert_eq!(c.runs(json!({"project": loc})).await.len(), 3);
  let Reply::Events { events } = c.rpc(json!({"query": {"q": "events", "name": "project_moved", "limit": 5}})).await else { panic!() };
  assert_eq!(events[0].event.attrs["to"], origin);

  // The remote is renamed: the project follows again, and the old origin resolves.
  c.ingest(&session("claude-code/s2", renamed)).await;
  assert_eq!(c.runs(json!({"project": renamed})).await.len(), 3);
  assert_eq!(c.runs(json!({"project": origin})).await.len(), 3);
  // A checkout elsewhere still on the old remote joins the same project.
  c.ingest(&line(json!({"kind": "run", "run": "claude-code/laptop", "level": "info",
        "attrs": {"project": origin, "project_loc": "laptop:/home/me/idea"}})))
    .await;
  assert_eq!(project_of(&c.runs(json!({})).await, "claude-code/laptop").as_deref(), Some(renamed));
  s.stop().await;

  // Restart: the map is stored.
  let s = start(dir.path()).await;
  let c = Client::new(&s);
  assert_eq!(c.runs(json!({"project": loc})).await.len(), 4);
  c.ingest(&session("claude-code/s3", origin)).await;
  assert_eq!(project_of(&c.runs(json!({})).await, "claude-code/s3").as_deref(), Some(renamed), "an old id after restart");
  // Deleting the project forgets its locations: the folder starts afresh.
  let Reply::Deleted { runs } = c.rpc(json!({"command": {"cmd": "delete_project", "id": origin}})).await else { panic!() };
  assert_eq!(runs, 5);
  c.ingest(&session("claude-code/s4", loc)).await;
  assert_eq!(project_of(&c.runs(json!({})).await, "claude-code/s4").as_deref(), Some(loc));
  s.stop().await;
}

#[tokio::test]
async fn hidden_projects_are_quiet() {
  let dir = tempfile::tempdir().unwrap();
  let (hook, mut hooks) = webhook_sink().await;
  let clock = Arc::new(ManualClock::new("2026-11-23T10:00:00Z".parse().unwrap()));
  let mut cfg = config(dir.path());
  cfg.runs.tick = claudash_proto::Duration::from_secs(0);
  cfg.channels.insert(
    "phone".into(),
    claudash_server::config::ChannelConfig::Webhook {
      url: claudash_server::config::Secret(hook),
      template: claudash_server::config::WebhookTemplate::Json,
      body: None,
      headers: Default::default(),
    },
  );
  let s = Server::start(cfg, clock.clone() as Arc<dyn Clock>).await.unwrap();
  let c = Client::new(&s);
  c.rpc(json!({"command": {"cmd": "put_project", "id": "github.com/me/secret", "priority": "hidden"}})).await;
  let mut body = String::new();
  for (run, project) in [("claude-code/quiet", "github.com/me/secret"), ("claude-code/loud", "github.com/me/claudash")] {
    body += &line(json!({"kind": "run", "run": run, "level": "info", "attrs": {"project": project, "agent": true}}));
    body += &line(json!({"kind": "state", "run": run, "level": "warn", "state": "needs_input"}));
  }
  c.ingest(&body).await;
  clock.advance(Duration::from_secs(31));
  s.engine.tick().await;
  let Reply::Alerts { alerts } = c.rpc(json!({"query": {"q": "alerts", "open_only": true}})).await else { panic!() };
  let by = |run: &str| alerts.iter().find(|a| a.run.to_string() == run).unwrap().clone();
  let (quiet, loud) = (by("claude-code/quiet"), by("claude-code/loud"));
  assert_eq!(quiet.state, claudash_proto::api::AlertState::Firing, "still recorded");
  assert!(!quiet.browser && loud.browser);
  let n = tokio::time::timeout(Duration::from_secs(10), hooks.recv()).await.unwrap().unwrap();
  assert_eq!(n["run"], "claude-code/loud");
  assert!(tokio::time::timeout(Duration::from_millis(500), hooks.recv()).await.is_err(), "nothing sent for the hidden project");
  let Reply::Events { events } = c.rpc(json!({"query": {"q": "events", "run": "claude-code/quiet", "name": "alert"}})).await else {
    panic!()
  };
  assert!(!events.is_empty(), "the transition is still an event");
  // Un-hiding doesn't send the old alert.
  c.rpc(json!({"command": {"cmd": "put_project", "id": "github.com/me/secret", "priority": "normal"}})).await;
  clock.advance(Duration::from_secs(60));
  s.engine.tick().await;
  assert!(tokio::time::timeout(Duration::from_millis(500), hooks.recv()).await.is_err());
  s.stop().await;
}

fn names(runs: &[claudash_proto::api::RunSummary]) -> Vec<String> {
  let mut v: Vec<String> = runs.iter().map(|r| r.run.to_string()).collect();
  v.sort();
  v
}

async fn events(c: &Client, q: J) -> Vec<claudash_proto::api::EventView> {
  let mut query = json!({"q": "events"});
  query.as_object_mut().unwrap().extend(q.as_object().unwrap().clone());
  match c.rpc(json!({"query": query})).await {
    Reply::Events { events } => events,
    r => panic!("{r:?}"),
  }
}

async fn projects(c: &Client, include_archived: bool) -> Vec<claudash_proto::api::ProjectInfo> {
  match c.rpc(json!({"query": {"q": "projects", "include_archived": include_archived}})).await {
    Reply::Projects { projects } => projects,
    r => panic!("{r:?}"),
  }
}

#[tokio::test]
async fn archive_delete_and_logs() {
  let dir = tempfile::tempdir().unwrap();
  let s = start(dir.path()).await;
  let c = Client::new(&s);
  let (p, q) = ("github.com/me/p", "github.com/me/q");
  let mut body = String::new();
  body += &line(json!({"kind": "run", "run": "claude-code/s1", "level": "info", "attrs": {"project": p}}));
  body += &line(json!({"kind": "state", "run": "claude-code/s1", "level": "warn", "state": "needs_input"}));
  body += &line(json!({"kind": "record", "run": "train-seg/a", "level": "info", "owner": "claude-code/s1", "msg": "step BOOM one"}));
  body += &line(json!({"kind": "run", "run": "bench/q", "level": "info", "attrs": {"project": q}}));
  body += &line(json!({"kind": "record", "run": "bench/q", "level": "error", "msg": "boom in q"}));
  body += &line(json!({"kind": "run", "run": "bench/own", "level": "info", "owner": "bench/q", "attrs": {"project": "github.com/me/r"}}));
  body += &line(json!({"kind": "record", "run": "t/x", "level": "info", "msg": "100%_done"}));
  c.ingest(&body).await;

  // ---- logs across runs
  let all = events(&c, json!({"name": "log"})).await;
  assert_eq!(all.len(), 3);
  assert_eq!(all[0].run.to_string(), "t/x", "newest first");
  let boom = events(&c, json!({"text": "boom"})).await;
  assert_eq!(names_of(&boom), ["bench/q", "train-seg/a"], "case-insensitive substring");
  assert_eq!(events(&c, json!({"text": "%_"})).await.len(), 1, "% and _ are literal");
  assert_eq!(names_of(&events(&c, json!({"text": "boom", "project": p})).await), ["train-seg/a"]);
  assert_eq!(names_of(&events(&c, json!({"text": "boom", "source": "bench*"})).await), ["bench/q"]);
  assert_eq!(names_of(&events(&c, json!({"name": "log", "run": "claude-code/s1", "descendants": true})).await), ["train-seg/a"]);
  assert!(events(&c, json!({"name": "log", "run": "claude-code/s1"})).await.is_empty());
  assert_eq!(events(&c, json!({"min_level": "error", "name": "log"})).await.len(), 1);
  let older = events(&c, json!({"name": "log", "before": all[0].ts, "limit": 1})).await;
  assert!(older.iter().all(|e| e.ts < all[0].ts), "`before` pages back");

  let mut ws = ws_connect(&s, ("Authorization", format!("Bearer {}", s.tokens.ui))).await;
  send(&mut ws, json!({"op": "watch", "id": 1, "query": {"q": "runs"}})).await;
  let ServerFrame::Reply { id: 1, .. } = next_frame(&mut ws).await else { panic!() };
  send(&mut ws, json!({"op": "watch", "id": 2, "query": {"q": "runs", "archived": "only"}})).await;
  let ServerFrame::Reply { id: 2, response: Response::Ok(Reply::Runs { runs }) } = next_frame(&mut ws).await else { panic!() };
  assert!(runs.is_empty());
  send(&mut ws, json!({"op": "watch", "id": 3, "query": {"q": "events", "project": p, "text": "boom"}})).await;
  let ServerFrame::Reply { id: 3, .. } = next_frame(&mut ws).await else { panic!() };
  c.ingest(
    &(line(json!({"kind": "record", "run": "bench/q", "level": "info", "msg": "boom elsewhere"}))
      + &line(json!({"kind": "record", "run": "train-seg/a", "level": "info", "msg": "Boom again"}))),
  )
  .await;
  loop {
    match next_frame(&mut ws).await {
      ServerFrame::Update { id: 3, update: Update::Event(e) } => {
        assert_eq!(e.event.msg.as_deref(), Some("Boom again"), "only matching events are pushed");
        break;
      }
      ServerFrame::Update { id: 1, .. } => {}
      f => panic!("unexpected {f:?}"),
    }
  }

  // ---- archive a run
  c.rpc(json!({"command": {"cmd": "archive_run", "run": "train-seg/a", "archived": true}})).await;
  let (mut removed, mut archived) = (false, false);
  while !(removed && archived) {
    match next_frame(&mut ws).await {
      ServerFrame::Update { id: 1, update: Update::RunRemoved { .. } } => removed = true,
      ServerFrame::Update { id: 2, update: Update::Run(r) } => {
        assert!(r.archived && r.run.to_string() == "train-seg/a");
        archived = true;
      }
      ServerFrame::Update { id: 1 | 3, .. } => {}
      f => panic!("unexpected {f:?}"),
    }
  }
  assert!(!names(&c.runs(json!({})).await).contains(&"train-seg/a".to_owned()));
  assert_eq!(names(&c.runs(json!({"archived": "only"})).await), ["train-seg/a"]);
  assert!(events(&c, json!({"run": "train-seg/a", "name": "log"})).await.is_empty(), "archived runs' events are left out");
  assert_eq!(events(&c, json!({"run": "train-seg/a", "name": "log", "archived": "include"})).await.len(), 2);
  // A state on an open run doesn't unarchive; reopening does.
  c.ingest(&line(json!({"kind": "state", "run": "train-seg/a", "level": "info", "state": "running"}))).await;
  assert_eq!(c.runs(json!({"archived": "only"})).await.len(), 1);
  c.ingest(&line(json!({"kind": "state", "run": "train-seg/a", "level": "info", "state": "done"}))).await;
  c.ingest(&line(json!({"kind": "state", "run": "train-seg/a", "level": "info", "state": "running"}))).await;
  assert!(c.runs(json!({"archived": "only"})).await.is_empty(), "reopening unarchives");
  let ev = events(&c, json!({"run": "train-seg/a", "name": "archived"})).await;
  assert_eq!(ev[0].event.attrs["by"], "reopened");
  assert_eq!(ev[1].event.attrs["by"], "user");

  // ---- archive a project
  c.rpc(json!({"command": {"cmd": "archive_project", "id": p, "archived": true}})).await;
  assert!(!projects(&c, false).await.iter().any(|x| x.id == p));
  let pi = projects(&c, true).await.into_iter().find(|x| x.id == p).unwrap();
  assert!(pi.archived);
  assert_eq!((pi.runs, pi.active, pi.needs_you), (2, 0, 0), "archived runs don't need you");
  assert_eq!(names(&c.runs(json!({"archived": "only"})).await), ["claude-code/s1", "train-seg/a"]);
  // PutProject keeps `archived`.
  c.rpc(json!({"command": {"cmd": "put_project", "id": p, "priority": "high"}})).await;
  assert!(projects(&c, true).await.iter().any(|x| x.id == p && x.archived));
  // A new run in the archived project brings it back.
  c.ingest(&line(json!({"kind": "run", "run": "bench/new", "level": "info", "attrs": {"project": p}}))).await;
  let pi = projects(&c, false).await.into_iter().find(|x| x.id == p).unwrap();
  assert!(!pi.archived && pi.needs_you == 1 && pi.priority == claudash_proto::api::ProjectPriority::High);
  let ev = events(&c, json!({"run": "bench/new", "name": "archived"})).await;
  assert_eq!(ev[0].event.attrs["by"], "new_run");

  // ---- delete a project
  c.rpc(json!({"command": {"cmd": "acquire", "resource": "gpu0", "mode": "exclusive", "holder": "bench/q"}})).await;
  send(&mut ws, json!({"op": "watch", "id": 4, "query": {"q": "projects"}})).await;
  while !matches!(next_frame(&mut ws).await, ServerFrame::Reply { id: 4, .. }) {}
  let Reply::Deleted { runs } = c.rpc(json!({"command": {"cmd": "delete_project", "id": q}})).await else { panic!() };
  assert_eq!(runs, 1);
  let left = c.runs(json!({"archived": "include"})).await;
  assert!(!names(&left).contains(&"bench/q".to_owned()));
  let own = left.iter().find(|r| r.run.to_string() == "bench/own").unwrap();
  assert!(own.owner.is_none(), "runs in other projects lose the owner link");
  assert_eq!(own.project.as_deref(), Some("github.com/me/r"));
  assert!(events(&c, json!({"text": "boom in q", "archived": "include"})).await.is_empty());
  let Reply::Resources { resources } = c.rpc(json!({"query": {"q": "resources"}})).await else { panic!() };
  assert!(resources[0].holders.is_empty(), "its leases are released");
  loop {
    match next_frame(&mut ws).await {
      ServerFrame::Update { id: 4, update: Update::Project(x) } if x.id == q => {
        assert_eq!(x.runs, 0);
        break;
      }
      ServerFrame::Update { .. } => {}
      f => panic!("unexpected {f:?}"),
    }
  }
  assert!(!projects(&c, true).await.iter().any(|x| x.id == q));
  let (st, _) = c.rpc_raw(json!({"query": {"q": "events", "run": "bench/q"}})).await;
  assert_eq!(st, 404);
  s.stop().await;
}

fn names_of(events: &[claudash_proto::api::EventView]) -> Vec<String> {
  let mut v: Vec<String> = events.iter().map(|e| e.run.to_string()).collect();
  v.sort();
  v.dedup();
  v
}

#[tokio::test]
async fn heartbeat_stats_are_series_but_not_activity() {
  let dir = tempfile::tempdir().unwrap();
  let clock = Arc::new(ManualClock::new("2026-11-23T10:00:00Z".parse().unwrap()));
  let mut cfg = config(dir.path());
  cfg.runs.tick = claudash_proto::Duration::from_secs(0);
  let s = Server::start(cfg, clock.clone() as Arc<dyn Clock>).await.unwrap();
  let c = Client::new(&s);
  c.ingest(
    &(line(json!({"kind": "state", "run": "train-seg/a", "level": "info", "state": "running"}))
      + &line(json!({"kind": "metric", "run": "train-seg/a", "level": "info", "values": {"loss": 1}}))),
  )
  .await;
  for i in 0..31 {
    clock.advance(Duration::from_secs(10));
    c.ingest(&line(json!({"kind": "heartbeat", "run": "train-seg/a", "level": "trace", "alive": true,
            "stats": {"proc.rss_bytes": 1000 + i, "proc.cpu_cores": 0.5}})))
      .await;
  }
  let r = c.runs(json!({})).await.remove(0);
  assert_eq!(r.status, RunStatus::Silent, "stats alone don't count as activity");
  assert_eq!(r.n, 1, "stats don't advance n");
  assert_eq!(r.latest[&"proc.rss_bytes".parse().unwrap()].as_f64(), 1030.0);
  let Reply::Series { series } = c.rpc(json!({"query": {"q": "series", "run": "train-seg/a", "names": ["proc.rss_bytes"]}})).await else {
    panic!()
  };
  let SeriesData::Raw { n, step, value, .. } = &series[0] else { panic!() };
  assert_eq!(value.len(), 31);
  assert!(n.iter().all(|n| *n == 1) && step.iter().all(Option::is_none));
  s.stop().await;
}

#[tokio::test]
async fn colliding_points_are_kept() {
  let dir = tempfile::tempdir().unwrap();
  let s = start(dir.path()).await;
  let c = Client::new(&s);
  let t = "2026-11-23T10:00:00Z";
  let mut body = String::new();
  // `a/b` and `a.b` both clean to the series `a.b`, in one message (one n).
  body += &line(json!({"kind": "record", "run": "t/a", "level": "info", "ts": t, "fields": {"a/b": 1, "a.b": 2}}));
  // Two heartbeats at the same instant with stats: same n, same ts.
  for v in [10, 11] {
    body += &line(json!({"kind": "heartbeat", "run": "t/a", "level": "trace", "ts": t, "stats": {"proc.rss_bytes": v}}));
  }
  c.ingest(&body).await;
  // And again in a later batch, with the same timestamps.
  c.ingest(&line(json!({"kind": "heartbeat", "run": "t/a", "level": "trace", "ts": t, "stats": {"proc.rss_bytes": 12}}))).await;
  let Reply::Series { series } = c.rpc(json!({"query": {"q": "series", "run": "t/a", "names": ["a.b", "proc.rss_bytes"]}})).await else {
    panic!()
  };
  let base = 1_795_428_000_000_000i64;
  let SeriesData::Raw { ts_us, value, .. } = &series[0] else { panic!() };
  assert_eq!(ts_us, &[base, base + 1]);
  assert_eq!(value.len(), 2);
  let SeriesData::Raw { ts_us, n, value, .. } = &series[1] else { panic!() };
  assert_eq!(ts_us, &[base, base + 1, base + 2]);
  assert_eq!(n, &[1, 1, 1]);
  assert_eq!(value.iter().map(|v| v.as_f64()).collect::<Vec<_>>(), [10.0, 11.0, 12.0]);
  s.stop().await;
}

/// Raw JSON-RPC over Streamable HTTP, as Claude Code sends it.
async fn mcp_post(s: &Server, token: Option<&str>, body: J) -> reqwest::Response {
  let mut r = reqwest::Client::new()
    .post(format!("http://{}/mcp", s.addr))
    .header("Content-Type", "application/json")
    .header("Accept", "application/json, text/event-stream")
    .header("MCP-Protocol-Version", "2025-06-18")
    .json(&body);
  if let Some(t) = token {
    r = r.bearer_auth(t);
  }
  r.send().await.unwrap()
}

async fn mcp_rpc(s: &Server, token: &str, id: u64, method: &str, params: J) -> J {
  let resp = mcp_post(s, Some(token), json!({"jsonrpc": "2.0", "id": id, "method": method, "params": params})).await;
  assert_eq!(resp.status(), 200, "{method}");
  let sse = resp.headers().get("content-type").and_then(|v| v.to_str().ok()).unwrap_or("").contains("event-stream");
  let body = resp.text().await.unwrap();
  let msg = if sse {
    body.lines().filter_map(|l| l.strip_prefix("data:")).map(str::trim).rfind(|d| !d.is_empty()).unwrap().to_owned()
  } else {
    body
  };
  let v: J = serde_json::from_str(&msg).unwrap();
  assert!(v.get("error").is_none(), "{method}: {v}");
  v["result"].clone()
}

async fn audits(c: &Client, run: &str) -> Vec<claudash_proto::api::EventView> {
  events(c, json!({"run": run, "name": "audit", "archived": "include"})).await
}

#[tokio::test]
async fn mcp_is_mounted_behind_the_agent_token() {
  let dir = tempfile::tempdir().unwrap();
  let s = start(dir.path()).await;
  let agent = s.tokens.agent[0].token.clone();
  let init = json!({"protocolVersion": "2025-06-18", "capabilities": {}, "clientInfo": {"name": "test", "version": "1"}});

  // No token, an ingest token, or a wrong one: 401 with WWW-Authenticate.
  for token in [None, Some(s.tokens.ingest[0].token.as_str()), Some("nope")] {
    let r = mcp_post(&s, token, json!({"jsonrpc": "2.0", "id": 1, "method": "initialize", "params": init})).await;
    assert_eq!(r.status(), 401, "{token:?}");
    assert_eq!(r.headers()["www-authenticate"], "Bearer");
  }
  // The agent token doesn't open the rest of the API.
  let r = reqwest::Client::new()
    .post(format!("http://{}/api/v1/rpc", s.addr))
    .bearer_auth(&agent)
    .json(&json!({"query": {"q": "server"}}))
    .send()
    .await
    .unwrap();
  assert_eq!(r.status(), 401);
  let r = reqwest::Client::new().post(format!("http://{}/api/v1/ingest", s.addr)).bearer_auth(&agent).body("").send().await.unwrap();
  assert_eq!(r.status(), 401);

  // With the agent token: initialize, list tools, answer a question.
  let r = mcp_rpc(&s, &agent, 1, "initialize", init.clone()).await;
  assert_eq!(r["serverInfo"]["name"], "claudash");
  let n = mcp_post(&s, Some(&agent), json!({"jsonrpc": "2.0", "method": "notifications/initialized"})).await;
  assert!(n.status().is_success());
  let tools = mcp_rpc(&s, &agent, 2, "tools/list", json!({})).await;
  assert!(tools["tools"].as_array().unwrap().iter().any(|t| t["name"] == "needs_attention"));

  let c = Client::new(&s);
  c.ingest(
    &(line(json!({"kind": "run", "run": "claude-code/s1", "level": "info",
        "attrs": {"project": "github.com/me/claudash", "project_name": "claudash", "project_root": "/home/me/claudash"}}))
      + &line(json!({"kind": "state", "run": "claude-code/s1", "level": "warn", "state": "needs_input", "reason": "Bash(rm)"}))),
  )
  .await;
  let r = mcp_rpc(&s, &agent, 3, "tools/call", json!({"name": "needs_attention", "arguments": {"cwd": "/home/me/claudash/src"}})).await;
  assert_ne!(r["isError"], true, "{r}");
  assert!(r["content"][0]["text"].as_str().unwrap().contains("claude-code/s1"), "{r}");
  // The UI token works on /mcp too.
  mcp_rpc(&s, &s.tokens.ui, 4, "tools/list", json!({})).await;

  // A safe action through MCP is audited on its run.
  let r =
    mcp_rpc(&s, &agent, 5, "tools/call", json!({"name": "archive_run", "arguments": {"run": "claude-code/s1", "archived": true}})).await;
  assert_ne!(r["isError"], true, "{r}");
  let a = audits(&c, "claude-code/s1").await;
  assert_eq!(a.len(), 1);
  assert_eq!(a[0].event.attrs["cmd"], "archive_run");
  assert_eq!(a[0].event.attrs["via"], "agent-token");
  assert_eq!(a[0].event.attrs["mcp"], true);

  // Anything else is refused at the handle, before the dispatcher.
  let api = claudash_server::http::McpApi { engine: s.engine.clone(), public_url: None };
  let r = claudash_mcp::ApiHandle::call(
    &api,
    claudash_proto::api::Request::Command(claudash_proto::api::Command::DeleteRun { run: "claude-code/s1".parse().unwrap() }),
  )
  .await;
  let Response::Error(e) = r else { panic!("{r:?}") };
  assert_eq!(e.code, claudash_proto::api::ErrorCode::Unauthorized);
  assert_eq!(c.runs(json!({"archived": "include"})).await.len(), 1, "not deleted");
  s.stop().await;
}

#[tokio::test]
async fn commands_are_audited() {
  let dir = tempfile::tempdir().unwrap();
  let s = start(dir.path()).await;
  let c = Client::new(&s);
  // PutProject with the UI token: on the system run claudash/server.
  let r = reqwest::Client::new()
    .post(format!("http://{}/api/v1/rpc", s.addr))
    .bearer_auth(&s.tokens.ui)
    .header("User-Agent", "claudash-test/1")
    .json(&json!({"command": {"cmd": "put_project", "id": "github.com/me/claudash", "priority": "high"}}))
    .send()
    .await
    .unwrap();
  assert_eq!(r.status(), 200);
  let a = audits(&c, "claudash/server").await;
  assert_eq!(a.len(), 1);
  let at = &a[0].event.attrs;
  assert_eq!(at["cmd"], "put_project");
  assert_eq!(at["id"], "github.com/me/claudash");
  assert_eq!(at["priority"], "high");
  assert_eq!(at["via"], "ui-token");
  assert_eq!(at["ok"], true);
  assert_eq!(at["user_agent"], "claudash-test/1");
  assert!(at["remote"].as_str().unwrap().starts_with("127.0.0.1:"), "{at:?}");
  assert!(a[0].event.msg.as_deref().unwrap().starts_with("put_project via ui-token"));

  // Over the WebSocket with the session cookie; on the target run; failures too.
  c.ingest(&line(json!({"kind": "state", "run": "t/a", "level": "info", "state": "running"}))).await;
  let r = reqwest::Client::new().post(format!("http://{}/api/v1/login", s.addr)).json(&json!({"token": s.tokens.ui})).send().await.unwrap();
  let pair = r.headers()["set-cookie"].to_str().unwrap().split(';').next().unwrap().to_owned();
  let mut ws = ws_connect(&s, ("Cookie", pair)).await;
  send(&mut ws, json!({"op": "call", "id": 1, "request": {"command": {"cmd": "archive_run", "run": "t/a", "archived": true}}})).await;
  let ServerFrame::Reply { id: 1, response: Response::Ok(_) } = next_frame(&mut ws).await else { panic!() };
  send(&mut ws, json!({"op": "call", "id": 2, "request": {"command": {"cmd": "ack_alert", "alert": 999}}})).await;
  let ServerFrame::Reply { id: 2, response: Response::Error(_) } = next_frame(&mut ws).await else { panic!() };
  let a = audits(&c, "t/a").await;
  assert_eq!((a[0].event.attrs["cmd"].as_str(), a[0].event.attrs["via"].as_str()), (Some("archive_run"), Some("ui-cookie")));
  let a = audits(&c, "claudash/server").await;
  assert_eq!(a[0].event.attrs["cmd"], "ack_alert");
  assert_eq!(a[0].event.attrs["ok"], false);
  assert!(a[0].event.attrs["error"].as_str().unwrap().contains("999"));

  // Ingest isn't audited; an ingest token's lease commands are, on the holder.
  c.ingest(&line(json!({"kind": "metric", "run": "t/a", "level": "info", "values": {"x": 1}}))).await;
  let ing = Client::with_token(&s, &s.tokens.ingest[0].token);
  let Reply::Lease(l) = ing.rpc(json!({"command": {"cmd": "acquire", "resource": "gpu0", "mode": "exclusive", "holder": "t/b"}})).await
  else {
    panic!()
  };
  ing.rpc(json!({"command": {"cmd": "release", "lease": l.id}})).await;
  let a = audits(&c, "t/b").await;
  let cmds: Vec<&str> = a.iter().map(|e| e.event.attrs["cmd"].as_str().unwrap()).collect();
  assert_eq!(cmds, ["release", "acquire"]);
  assert!(a.iter().all(|e| e.event.attrs["via"] == "ingest-token"));
  assert_eq!(audits(&c, "t/a").await.len(), 1, "ingest wasn't audited");
  s.stop().await;
}

#[test]
fn mcp_add_line() {
  assert_eq!(
    claudash_server::mcp_add_command("http://127.0.0.1:7700/", "claudash_ag_x"),
    "claude mcp add --transport http claudash http://127.0.0.1:7700/mcp --header \"Authorization: Bearer claudash_ag_x\""
  );
}

#[tokio::test]
async fn expired_leases_are_audited_renewals_are_not() {
  let dir = tempfile::tempdir().unwrap();
  let clock = Arc::new(ManualClock::new("2026-11-23T10:00:00Z".parse().unwrap()));
  let mut cfg = config(dir.path());
  cfg.runs.tick = claudash_proto::Duration::from_secs(0);
  let s = Server::start(cfg, clock.clone() as Arc<dyn Clock>).await.unwrap();
  let c = Client::new(&s);
  let acquire =
    |res: &str, holder: &str| json!({"command": {"cmd": "acquire", "resource": res, "mode": "exclusive", "holder": holder, "ttl": "60s"}});
  let Reply::Lease(x) = c.rpc(acquire("gpu0", "t/x")).await else { panic!() };
  c.rpc(json!({"command": {"cmd": "renew", "lease": x.id}})).await;
  c.ingest(&line(json!({"kind": "state", "run": "t/y", "level": "info", "state": "running"}))).await;
  c.rpc(acquire("gpu1", "t/y")).await;

  // The holder finishes: its lease ends with it.
  c.ingest(&line(json!({"kind": "state", "run": "t/y", "level": "info", "state": "done"}))).await;
  let a = audits(&c, "t/y").await;
  assert_eq!(a[0].event.attrs["cmd"], "lease_expired");
  assert_eq!(a[0].event.attrs["reason"], "holder run is done");
  assert_eq!(a[0].event.attrs["via"], "server");

  // Not renewed in time.
  clock.advance(Duration::from_secs(61));
  s.engine.tick().await;
  let a = audits(&c, "t/x").await;
  let cmds: Vec<&str> = a.iter().map(|e| e.event.attrs["cmd"].as_str().unwrap()).collect();
  assert_eq!(cmds, ["lease_expired", "acquire"], "renew isn't audited");
  assert_eq!(a[0].event.attrs["reason"], "not renewed in time");
  assert_eq!(a[0].event.attrs["resource"], "gpu0");
  assert_eq!(a[0].event.attrs["was"], "granted");
  s.stop().await;
}

/// A stand-in for Vite: `/` says who it is (and the Host it saw), `/hmr`
/// echoes on a `vite-hmr` WebSocket.
async fn fake_vite() -> (std::net::SocketAddr, tokio::task::JoinHandle<()>) {
  use axum::extract::ws::{Message as AxMsg, WebSocketUpgrade};
  let app = axum::Router::new()
    .route("/", axum::routing::get(|h: axum::http::HeaderMap| async move { format!("vite page, host {}", h["host"].to_str().unwrap()) }))
    .route(
      "/hmr",
      axum::routing::get(|u: WebSocketUpgrade| async move {
        u.protocols(["vite-hmr"]).on_upgrade(|mut ws| async move {
          while let Some(Ok(AxMsg::Text(t))) = ws.next().await {
            let _ = ws.send(AxMsg::text(format!("echo {}", t.as_str()))).await;
          }
        })
      }),
    );
  let l = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
  let addr = l.local_addr().unwrap();
  (addr, tokio::spawn(async move { axum::serve(l, app).await.unwrap() }))
}

#[tokio::test]
async fn ui_dev_serves_the_dev_server_to_logged_in_browsers_while_it_runs() {
  let (vite, vite_task) = fake_vite().await;
  let dir = tempfile::tempdir().unwrap();
  let mut cfg = config(dir.path());
  cfg.ui_dev = Some(format!("http://{vite}"));
  let s = Server::start(cfg, Arc::new(SystemClock)).await.unwrap();
  let (http, base) = (reqwest::Client::new(), format!("http://{}", s.addr));
  let page = |cookie: Option<String>| {
    let r = http.get(format!("{base}/"));
    let r = match cookie {
      Some(c) => r.header("Cookie", c),
      None => r,
    };
    async move { r.send().await.unwrap().text().await.unwrap() }
  };

  assert!(!page(None).await.contains("vite page"), "logged out: the embedded UI (and its login)");
  let r = http.post(format!("{base}/api/v1/login")).json(&json!({"token": s.tokens.ui})).send().await.unwrap();
  let pair = r.headers()["set-cookie"].to_str().unwrap().split(';').next().unwrap().to_owned();
  assert_eq!(page(Some(pair.clone())).await, format!("vite page, host {vite}"), "logged in: the dev server, with its own Host");

  // The HMR socket goes through, subprotocol and all.
  let mut req = format!("ws://{}/hmr", s.addr).into_client_request().unwrap();
  req.headers_mut().insert("Cookie", pair.parse().unwrap());
  req.headers_mut().insert("Sec-WebSocket-Protocol", "vite-hmr".parse().unwrap());
  let (mut ws, resp) = tokio_tungstenite::connect_async(req).await.unwrap();
  assert_eq!(resp.headers()["sec-websocket-protocol"], "vite-hmr");
  ws.send(Message::text("ping")).await.unwrap();
  let m = tokio::time::timeout(Duration::from_secs(5), ws.next()).await.unwrap().unwrap().unwrap();
  assert_eq!(m.into_text().unwrap().as_str(), "echo ping");

  // Dev server stopped: back to the embedded UI.
  vite_task.abort();
  let _ = vite_task.await;
  assert!(!page(Some(pair)).await.contains("vite page"));
}

#[tokio::test(flavor = "multi_thread")]
async fn a_rerun_supersedes_older_attempts_in_trouble() {
  let dir = tempfile::tempdir().unwrap();
  let clock = Arc::new(ManualClock::new("2026-12-05T10:00:00Z".parse().unwrap()));
  let mut cfg = config(dir.path());
  cfg.runs.tick = claudash_proto::Duration::from_secs(0);
  let s = Server::start(cfg, clock.clone() as Arc<dyn Clock>).await.unwrap();
  let c = Client::new(&s);
  let job = |run: &str, owner: &str, title: &str| {
    line(json!({"kind": "run", "run": run, "owner": owner, "level": "info", "title": title, "attrs": {"project": "p"}}))
  };
  let state = |run: &str, st: &str| line(json!({"kind": "state", "run": run, "level": "info", "state": st}));
  let get = |name: &'static str| {
    let c = &c;
    async move { c.runs(json!({})).await.into_iter().find(|r| r.run.to_string() == name).unwrap() }
  };
  c.ingest(&line(json!({"kind": "run", "run": "claude-code/s", "level": "info", "attrs": {"agent": true, "project": "p"}}))).await;

  // Attempt 1 dies (lost); a failed attempt 0 came before it.
  c.ingest(&(job("train/a0", "claude-code/s", "Train UNet") + &state("train/a0", "error"))).await;
  clock.advance(Duration::from_secs(1));
  c.ingest(&job("train/a1", "claude-code/s", "Train UNet")).await;
  c.ingest(&line(json!({"kind": "heartbeat", "run": "train/a1", "level": "trace", "expect": "10s", "alive": true}))).await;
  c.ingest(&state("train/a1", "running")).await;
  // Not the same job: another title, another owner, another source.
  c.ingest(&(job("train/other", "claude-code/s", "Eval") + &state("train/other", "error"))).await;
  c.ingest(&(job("train/elsewhere", "claude-code/t", "Train UNet") + &state("train/elsewhere", "error"))).await;
  c.ingest(&(job("bench/a", "claude-code/s", "Train UNet") + &state("bench/a", "error"))).await;
  clock.advance(Duration::from_secs(31));
  s.engine.tick().await;
  assert_eq!(get("train/a1").await.status, RunStatus::Lost);

  // A restart that is running clears the lost attempt, not the failed one.
  clock.advance(Duration::from_secs(1));
  c.ingest(&(job("train/a2", "claude-code/s", "Train UNet") + &state("train/a2", "running"))).await;
  assert!(get("train/a1").await.dismissed, "lost, superseded by a running restart");
  assert!(!get("train/a0").await.dismissed, "a failure waits for a run that succeeds");

  // It succeeds: the failed attempt goes too, with an event saying why.
  c.ingest(&state("train/a2", "done")).await;
  assert!(get("train/a0").await.dismissed);
  for other in ["train/other", "train/elsewhere", "bench/a"] {
    assert!(!get(other).await.dismissed, "{other} is another job");
  }
  let Reply::Events { events } = c.rpc(json!({"query": {"q": "events", "text": "superseded"}})).await else { panic!() };
  let mut msgs: Vec<String> = events.iter().map(|e| format!("{}: {}", e.run, e.event.msg.clone().unwrap_or_default())).collect();
  msgs.sort();
  assert_eq!(
    msgs,
    [
      "train/a0: dismissed from needs you: superseded by train/a2, which succeeded",
      "train/a1: dismissed from needs you: superseded by train/a2, which is running",
    ]
  );
  s.stop().await;
}
