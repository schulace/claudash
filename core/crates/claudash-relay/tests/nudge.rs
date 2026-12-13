//! A nudge end to end through the daemon, to a harness's `http-inbox`: the
//! plugin registers its inbox at the daemon's `POST /inbox`, the daemon
//! finds a job in trouble under the session (on a fake server) and posts the
//! nudge to the inbox. Its own test binary: adapters are registered once per
//! process.

use claudash_proto::api::{RunStatus, RunSummary};
use claudash_proto::ingest::Body;
use claudash_proto::{RunRef, Timestamp};
use claudash_relay::GlobalOpts;
use claudash_relay::agents::http_inbox::HttpInbox;
use claudash_relay::testkit::{Fake, TestEnv, for_run};
use std::io::{Read, Write};
use std::path::Path;
use std::time::{Duration, Instant};

fn global(state: &Path, server: &str) -> GlobalOpts {
  GlobalOpts { server: Some(server.into()), config: Some(state.join("relay.toml")), state_dir: Some(state.to_owned()) }
}

fn job(run: &str, owner: &str, status: RunStatus, since: Timestamp) -> RunSummary {
  RunSummary {
    id: 1,
    run: run.parse().unwrap(),
    title: Some("Train the UNet".into()),
    title_by_user: false,
    owner: Some(owner.parse().unwrap()),
    project: None,
    archived: false,
    archived_at: None,
    waiting_on: None,
    dismissed: false,
    needs_you: false,
    lock: None,
    status,
    status_since: since,
    reason: None,
    first_seen: since,
    last_seen: since,
    n: 1,
    attrs: Default::default(),
    latest: Default::default(),
  }
}

/// An inbox like a harness plugin's: one request on loopback, answered 204.
fn plugin_inbox() -> (String, std::sync::mpsc::Receiver<String>) {
  let l = std::net::TcpListener::bind("127.0.0.1:0").unwrap();
  let base = format!("http://{}", l.local_addr().unwrap());
  let (tx, rx) = std::sync::mpsc::channel();
  std::thread::spawn(move || {
    let (mut c, _) = l.accept().unwrap();
    c.set_read_timeout(Some(Duration::from_secs(5))).unwrap();
    let mut got = Vec::new();
    let mut buf = [0u8; 4096];
    while !got.ends_with(b"}") {
      let n = c.read(&mut buf).unwrap();
      if n == 0 {
        break;
      }
      got.extend_from_slice(&buf[..n]);
    }
    c.write_all(b"HTTP/1.1 204 No Content\r\nContent-Length: 0\r\nConnection: close\r\n\r\n").unwrap();
    tx.send(String::from_utf8(got).unwrap()).unwrap();
  });
  (base, rx)
}

type Daemon = (tokio::sync::watch::Sender<bool>, tokio::task::JoinHandle<anyhow::Result<()>>, String);

/// Starts a daemon on `state` and waits for its HTTP address.
async fn start_daemon(state: &Path, server: &str) -> Daemon {
  let _ = std::fs::remove_file(state.join("daemon.json"));
  let ctx = claudash_relay::context::Ctx::load(&global(state, server), &TestEnv::new(&[])).unwrap();
  let (tx, rx) = tokio::sync::watch::channel(false);
  let task = tokio::spawn(async move { claudash_relay::daemon::daemon(&ctx, &TestEnv::new(&[]), Some(rx)).await });
  let deadline = Instant::now() + Duration::from_secs(10);
  let http = loop {
    if let Ok(t) = std::fs::read_to_string(state.join("daemon.json"))
      && let Ok(v) = serde_json::from_str::<serde_json::Value>(&t)
    {
      break v["http"].as_str().unwrap().to_owned();
    }
    assert!(Instant::now() < deadline, "daemon didn't start");
    tokio::time::sleep(Duration::from_millis(20)).await;
  };
  (tx, task, http)
}

#[tokio::test(flavor = "multi_thread")]
async fn the_daemon_nudges_an_http_inbox() {
  claudash_relay::agents::register(&[&HttpInbox]);
  let fake = Fake::start().await;
  let d = tempfile::tempdir().unwrap();
  std::fs::write(d.path().join("relay.toml"), "udp = \"127.0.0.1:0\"\nhttp = \"127.0.0.1:0\"\n").unwrap();
  let session: RunRef = "openclaw/main".parse().unwrap();
  let (base, got) = plugin_inbox();
  let url = format!("{base}/nudge/agent%3Amain%3Amain");

  let (tx, task, http) = start_daemon(d.path(), &fake.url).await;
  let reg = serde_json::json!({"run": session.to_string(), "adapter": "http-inbox", "address": {"url": url, "token": "tok-9"}});

  // A web page that rebound its name to 127.0.0.1 sends that name as Host:
  // refused.
  let body = reg.to_string();
  let rebound = tokio::task::spawn_blocking({
    let http = http.clone();
    move || {
      let mut c = std::net::TcpStream::connect(&http).unwrap();
      let req = format!(
        "POST /inbox HTTP/1.1\r\nHost: evil.example:7702\r\nContent-Type: application/json\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{body}",
        body.len()
      );
      c.write_all(req.as_bytes()).unwrap();
      let mut resp = String::new();
      c.read_to_string(&mut resp).unwrap();
      resp
    }
  })
  .await
  .unwrap();
  assert!(rebound.starts_with("HTTP/1.1 403"), "{rebound}");
  assert!(claudash_relay::nudge::inboxes(d.path()).is_empty());

  // The plugin registers its inbox, exactly as a harness plugin does.
  let resp = reqwest::Client::new().post(format!("http://{http}/inbox")).json(&reg).send().await.unwrap();
  assert_eq!(resp.status(), 204);
  let inboxes = claudash_relay::nudge::inboxes(d.path());
  assert_eq!(inboxes.len(), 1);
  assert_eq!((inboxes[0].adapter.as_str(), &inboxes[0].run), ("http-inbox", &session));

  // A job under the session goes silent after that.
  tokio::time::sleep(Duration::from_millis(20)).await;
  fake.state.lock().unwrap().runs = vec![job("train/unet", "openclaw/main", RunStatus::Silent, Timestamp::now())];
  // The daemon looks every 20 s, first when it starts: a restart is the
  // quick way to a pass (the inbox is kept on disk).
  tx.send(true).unwrap();
  task.await.unwrap().unwrap();
  let (tx, task, _) = start_daemon(d.path(), &fake.url).await;

  let req = tokio::task::spawn_blocking(move || got.recv_timeout(Duration::from_secs(15)).expect("no nudge came")).await.unwrap();
  let (head, body) = req.split_once("\r\n\r\n").unwrap();
  let head = format!("{head}\r\n"); // every header line ends in CRLF
  assert!(head.starts_with("POST /nudge/agent%3Amain%3Amain HTTP/1.1\r\n"), "{head}");
  assert!(head.to_lowercase().contains("\r\nauthorization: bearer tok-9\r\n"), "{head}");
  let v: serde_json::Value = serde_json::from_str(body).unwrap();
  let text = v["text"].as_str().unwrap();
  assert!(text.starts_with("[claudash, automated] Your job needs a look:\n"), "{text}");
  assert!(text.contains("\"Train the UNet\" (train/unet) silent"), "{text}");
  assert_eq!(v.as_object().unwrap().len(), 1, "only text: {body}");

  // The dashboard records it on the job.
  let msgs = fake
    .wait_for("the nudge event", Duration::from_secs(15), |m| {
      for_run(m, "train/unet").iter().any(|x| matches!(&x.body, Body::Event(e) if e.name.as_deref() == Some("nudged_agent")))
    })
    .await;
  let ev = for_run(&msgs, "train/unet").into_iter().find_map(|x| match &x.body {
    Body::Event(e) => Some(e.clone()),
    _ => None,
  });
  assert_eq!(ev.unwrap().attrs["agent"], "openclaw/main");

  // `address: null` forgets the inbox.
  let http = std::fs::read_to_string(d.path().join("daemon.json")).unwrap();
  let http = serde_json::from_str::<serde_json::Value>(&http).unwrap()["http"].as_str().unwrap().to_owned();
  let bye = serde_json::json!({"run": session.to_string(), "adapter": "http-inbox", "address": null});
  let resp = reqwest::Client::new().post(format!("http://{http}/inbox")).json(&bye).send().await.unwrap();
  assert_eq!(resp.status(), 204);
  assert!(claudash_relay::nudge::inboxes(d.path()).is_empty());
  tx.send(true).unwrap();
  task.await.unwrap().unwrap();
}
