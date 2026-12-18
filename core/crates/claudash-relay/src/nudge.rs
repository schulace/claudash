//! Nudges: the relay daemon tells an agent session when one of its jobs
//! goes wrong (silent, lost or failed), so an agent that is idle, or busy
//! with something else, finds out without the user passing it on.
//!
//! - An adapter's hook [`register`]s the session's inbox (where the agent
//!   takes messages, e.g. Claude Code's per-session pipe) in
//!   `<state>/inbox/<session>.json`, and [`unregister`]s it when the session
//!   ends. The inbox's address (and any token) stays on this machine.
//! - The daemon ([`nudge_loop`]) asks the server every [`NUDGE_EVERY`] for
//!   each registered session's jobs in trouble, picks the new ones
//!   ([`pick`]), and has the adapter deliver one message about them
//!   ([`message`]). Each job state is told once (`<state>/nudges.json`), and
//!   an event on the job's run records it on the dashboard.

use crate::agents::{self, Adapter};
use crate::client::Client;
use crate::ident;
use crate::ship::{Pipeline, wait_stop};
use crate::spool::write_atomic;
use claudash_proto::api::{Query, Reply, Request, RunFilter, RunStatus, RunSummary, attrs};
use claudash_proto::ingest::{Body, Event, Level};
use claudash_proto::{RunRef, Timestamp};
use serde::{Deserialize, Serialize};
use std::collections::{BTreeMap, HashMap, HashSet};
use std::fs;
use std::path::{Path, PathBuf};
use std::time::Duration;
use tokio::sync::watch;

/// How often the daemon looks for jobs in trouble.
pub const NUDGE_EVERY: Duration = Duration::from_secs(20);
/// Trouble older than this isn't worth a nudge (a session resumed days later).
const MAX_AGE: Duration = Duration::from_secs(3 * 3600);
/// A failure waits this long before a nudge: time for an agent that saw it
/// (its own command's exit code) to dismiss it first.
const ERROR_GRACE: Duration = Duration::from_secs(90);
/// Sent nudges are remembered this long.
const REMEMBER: Duration = Duration::from_secs(24 * 3600);
/// Deliveries that fail this many times in a row drop the inbox (the
/// session is gone without a goodbye).
const FAILURES_TO_FORGET: u32 = 3;
const QUERY_TIMEOUT: Duration = Duration::from_secs(10);

/// Where an agent session takes messages. `address` is the adapter's own
/// (e.g. a pipe path and its token).
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct Inbox {
  pub run: RunRef,
  /// The adapter that can deliver to it ([`Adapter::name`]).
  pub adapter: String,
  pub address: serde_json::Value,
  /// When this inbox was registered: trouble from before it isn't told.
  pub since: Timestamp,
}

fn inbox_dir(state_dir: &Path) -> PathBuf {
  state_dir.join("inbox")
}

fn inbox_path(state_dir: &Path, run: &RunRef) -> PathBuf {
  let safe: String = run.to_string().chars().map(|c| if c.is_ascii_alphanumeric() || c == '-' || c == '_' { c } else { '_' }).collect();
  inbox_dir(state_dir).join(format!("{safe}.json"))
}

fn read_inbox(path: &Path) -> Option<Inbox> {
  fs::read(path).ok().and_then(|b| serde_json::from_slice(&b).ok())
}

/// Records `run`'s inbox. Cheap when nothing changed (one read), so hooks
/// can call it on every event; a new address (a resumed session) restarts
/// `since`.
pub fn register(state_dir: &Path, run: &RunRef, adapter: &str, address: serde_json::Value) -> anyhow::Result<()> {
  let path = inbox_path(state_dir, run);
  if read_inbox(&path).is_some_and(|i| i.adapter == adapter && i.address == address) {
    return Ok(());
  }
  fs::create_dir_all(inbox_dir(state_dir))?;
  let inbox = Inbox { run: run.clone(), adapter: adapter.to_owned(), address, since: Timestamp::now() };
  write_atomic(&path, &serde_json::to_vec(&inbox)?)?;
  Ok(())
}

/// Forgets `run`'s inbox (the session ended).
pub fn unregister(state_dir: &Path, run: &RunRef) {
  let _ = fs::remove_file(inbox_path(state_dir, run));
}

/// Forgets `inbox` if it is still the one registered for its run (not
/// one the session registered again since).
fn unregister_if_same(state_dir: &Path, inbox: &Inbox) {
  let path = inbox_path(state_dir, &inbox.run);
  if read_inbox(&path).as_ref() == Some(inbox) {
    let _ = fs::remove_file(path);
  }
}

/// Failed deliveries in a row, per registration: a session that registers
/// a new address (a new `since`) starts again from none.
type Failures = HashMap<(RunRef, Timestamp), u32>;

/// Every registered inbox.
pub fn inboxes(state_dir: &Path) -> Vec<Inbox> {
  let Ok(rd) = fs::read_dir(inbox_dir(state_dir)) else { return Vec::new() };
  rd.flatten().filter(|e| e.path().extension().is_some_and(|x| x == "json")).filter_map(|e| read_inbox(&e.path())).collect()
}

/// What makes one nudge: a job in one state since one time. A job that
/// recovers and goes wrong again is told again.
pub fn key(r: &RunSummary) -> String {
  format!("{}|{:?}|{}", r.run, r.status, r.status_since)
}

fn is_trouble(s: RunStatus) -> bool {
  matches!(s, RunStatus::Silent | RunStatus::Lost | RunStatus::Error)
}

fn attr_true(r: &RunSummary, k: &str) -> bool {
  r.attrs.get(k).and_then(serde_json::Value::as_bool) == Some(true)
}

/// The jobs under `inbox`'s session worth telling it about now, from the
/// session's descendants: silent, lost or failed since the inbox was
/// registered (and within [`MAX_AGE`]), not told before, not dismissed on
/// the dashboard, not agents themselves (subagents have their own story),
/// and not a failure the agent already hears of (a background task Claude
/// Code wakes it for, or a foreground call it waited on). A failure waits
/// [`ERROR_GRACE`] first, so an agent that saw it can dismiss it before any
/// nudge. A job inside another job in trouble is left to the outer one.
pub fn pick<'a>(runs: &'a [RunSummary], inbox: &Inbox, told: &HashSet<String>, now: Timestamp) -> Vec<&'a RunSummary> {
  let max_age = jiff::SignedDuration::try_from(MAX_AGE).unwrap_or_default();
  let grace = jiff::SignedDuration::try_from(ERROR_GRACE).unwrap_or_default();
  let troubled: Vec<&RunSummary> = runs
    .iter()
    .filter(|r| is_trouble(r.status) && !r.archived && !r.dismissed && r.run != inbox.run)
    .filter(|r| !attrs::is_agent(&r.attrs))
    .filter(|r| !(r.status == RunStatus::Error && attr_true(r, attrs::WAKES_AGENT)))
    .filter(|r| r.status_since >= inbox.since && now.duration_since(r.status_since) <= max_age)
    .filter(|r| r.status != RunStatus::Error || now.duration_since(r.status_since) >= grace)
    .collect();
  let refs: HashSet<&RunRef> = troubled.iter().map(|r| &r.run).collect();
  troubled
    .into_iter()
    .filter(|r| !r.owner.as_ref().is_some_and(|o| o != &inbox.run && refs.contains(o)))
    .filter(|r| !told.contains(&key(r)))
    .collect()
}

/// `d` for people: "40 s", "7 min", "2 h 5 min".
fn human(d: Duration) -> String {
  let s = d.as_secs();
  match s {
    0..60 => format!("{s} s"),
    60..3600 => format!("{} min", s / 60),
    _ if s % 3600 / 60 == 0 => format!("{} h", s / 3600),
    _ => format!("{} h {} min", s / 3600, s % 3600 / 60),
  }
}

fn ago(t: Timestamp, now: Timestamp) -> String {
  human(Duration::try_from(now.duration_since(t)).unwrap_or_default())
}

/// A query value with the few characters that would break a URL escaped.
fn encode(v: &str) -> String {
  v.chars()
    .map(|c| match c {
      ' ' => "%20".to_owned(),
      '&' => "%26".to_owned(),
      '#' => "%23".to_owned(),
      '%' => "%25".to_owned(),
      '+' => "%2B".to_owned(),
      '?' => "%3F".to_owned(),
      c => c.to_string(),
    })
    .collect()
}

/// A run for people: `"Title" (source/run)`, or just the ref.
pub fn describe(r: &RunSummary) -> String {
  r.title.as_deref().map(|t| format!("\"{t}\" ({})", r.run)).unwrap_or_else(|| r.run.to_string())
}

/// The session's jobs that put it in the user's "needs you" now: silent,
/// lost or failed, not dismissed or archived, not agents (for `relay
/// dismiss` with no runs).
pub async fn open_trouble(client: &Client, session: &RunRef) -> anyhow::Result<Vec<RunSummary>> {
  let filter = RunFilter {
    descendants_of: Some(session.clone()),
    status: vec![RunStatus::Silent, RunStatus::Lost, RunStatus::Error],
    ..Default::default()
  };
  match client.call(&Request::Query(Query::Runs(filter)), QUERY_TIMEOUT).await? {
    Reply::Runs { runs } => Ok(
      runs
        .into_iter()
        .filter(|r| is_trouble(r.status) && !r.archived && !r.dismissed && &r.run != session && !attrs::is_agent(&r.attrs))
        .collect(),
    ),
    other => anyhow::bail!("unexpected reply: {other:?}"),
  }
}

/// The message for the agent, kept short (it lands in the agent's context):
/// one line per job with what happened, when and its link, then how to
/// clear it once dealt with (`exe`: this binary, for the command).
pub fn message(jobs: &[&RunSummary], server: &str, exe: &str, now: Timestamp) -> String {
  let base = server.trim_end_matches('/');
  let mut text = String::from("[claudash, automated] Your job needs a look:\n");
  if jobs.len() > 1 {
    text = format!("[claudash, automated] {} of your jobs need a look:\n", jobs.len());
  }
  for r in jobs {
    let when = ago(r.status_since, now);
    let what = match r.status {
      RunStatus::Silent => format!("silent {when} (alive, no output)"),
      RunStatus::Lost => format!("lost {when} ago (no heartbeats: died?)"),
      _ => format!("failed {when} ago"),
    };
    let reason = r.reason.as_deref().map(|s| format!(": {}", agents::truncate(s, 120))).unwrap_or_default();
    text.push_str(&format!("- {} {what}{reason} {base}/run?r={}\n", describe(r), encode(&r.run.to_string())));
  }
  let runs = if jobs.len() == 1 { jobs[0].run.to_string() } else { "<run>…".to_owned() };
  text.push_str(&format!(
    "Fix or restart it if it's yours, else tell the user; then clear it: \"{exe}\" relay dismiss {runs} --note \"<what you did>\". \
     Dismiss failures you see yourself right away, and this message won't come."
  ));
  text
}

/// Sent nudges, by [`key`], with when; kept in `<state>/nudges.json`.
#[derive(Debug, Default, Serialize, Deserialize)]
struct Told {
  keys: BTreeMap<String, Timestamp>,
}

impl Told {
  fn path(state_dir: &Path) -> PathBuf {
    state_dir.join("nudges.json")
  }
  fn load(state_dir: &Path) -> Self {
    fs::read(Self::path(state_dir)).ok().and_then(|b| serde_json::from_slice(&b).ok()).unwrap_or_default()
  }
  fn save(&mut self, state_dir: &Path, now: Timestamp) {
    let keep = jiff::SignedDuration::try_from(REMEMBER).unwrap_or_default();
    self.keys.retain(|_, t| now.duration_since(*t) <= keep);
    if let Ok(b) = serde_json::to_vec(self) {
      let _ = write_atomic(&Self::path(state_dir), &b);
    }
  }
  fn set(&self) -> HashSet<String> {
    self.keys.keys().cloned().collect()
  }
}

fn adapter_named(name: &str) -> Option<&'static dyn Adapter> {
  agents::adapters().iter().copied().find(|a| a.name() == name)
}

/// What one inbox's session has under it: its runs in trouble, and the
/// agent sessions under it (another adapter's session it started, e.g. pi
/// run from a Claude Code shell, or a subagent).
struct Under {
  troubles: Vec<RunSummary>,
  agents: HashSet<RunRef>,
}

async fn runs_under(client: &Client, session: &RunRef, filter: RunFilter) -> Option<Vec<RunSummary>> {
  let filter = RunFilter { descendants_of: Some(session.clone()), ..filter };
  match client.call(&Request::Query(Query::Runs(filter)), QUERY_TIMEOUT).await {
    Ok(Reply::Runs { runs }) => Some(runs),
    Ok(_) => None,
    Err(e) => {
      tracing::debug!(%session, "nudges: can't list the session's runs: {e}");
      None
    }
  }
}

/// Each job is told to the nearest session above it that has an inbox: an
/// inbox's troubles leave out those of any inbox's session under it (pi
/// started from a Claude Code shell tells pi, not the Claude session).
fn nearest_only(inbox: &RunRef, under: &HashMap<RunRef, Under>) -> Vec<RunSummary> {
  let Some(mine) = under.get(inbox) else { return Vec::new() };
  let theirs: HashSet<&RunRef> = under
    .iter()
    .filter(|(run, _)| *run != inbox && mine.agents.contains(*run))
    .flat_map(|(run, u)| std::iter::once(run).chain(u.troubles.iter().map(|r| &r.run)))
    .collect();
  mine.troubles.iter().filter(|r| !theirs.contains(&r.run)).cloned().collect()
}

/// One pass over the registered inboxes. `failures` counts failed
/// deliveries per inbox, across passes.
async fn nudge_once(client: &Client, server: &str, state_dir: &Path, pipeline: &Pipeline, failures: &mut Failures) {
  let mut told = Told::load(state_dir);
  let mut changed = false;
  let all = inboxes(state_dir);
  failures.retain(|(run, since), _| all.iter().any(|i| &i.run == run && &i.since == since));
  let mut under = HashMap::new();
  for inbox in &all {
    let trouble = RunFilter { status: vec![RunStatus::Silent, RunStatus::Lost, RunStatus::Error], ..Default::default() };
    let Some(troubles) = runs_under(client, &inbox.run, trouble).await else { continue };
    let agent = RunFilter {
      attrs: vec![claudash_proto::api::AttrFilter {
        path: vec![attrs::AGENT.into()],
        op: claudash_proto::api::AttrOp::Exists,
        value: serde_json::Value::Null,
      }],
      ..Default::default()
    };
    let agents = runs_under(client, &inbox.run, agent).await.unwrap_or_default().into_iter().map(|r| r.run).collect();
    under.insert(inbox.run.clone(), Under { troubles, agents });
  }
  for inbox in all {
    let Some(adapter) = adapter_named(&inbox.adapter) else { continue };
    if !under.contains_key(&inbox.run) {
      continue;
    }
    let runs = nearest_only(&inbox.run, &under);
    let now = Timestamp::now();
    let jobs = pick(&runs, &inbox, &told.set(), now);
    if jobs.is_empty() {
      continue;
    }
    let text = message(&jobs, server, &agents::exe(), now);
    let address = inbox.address.clone();
    let sent = tokio::task::spawn_blocking(move || adapter.deliver(&address, &text)).await;
    match sent {
      Ok(Ok(())) => {
        failures.remove(&(inbox.run.clone(), inbox.since));
        for r in &jobs {
          told.keys.insert(key(r), now);
          let status = format!("{:?}", r.status).to_lowercase();
          let mut a = claudash_proto::Attrs::new();
          a.insert("agent".into(), inbox.run.to_string().into());
          a.insert("status".into(), status.clone().into());
          let ev = Event {
            name: Some(claudash_proto::api::events::NUDGED_AGENT.into()),
            msg: Some(format!("told {} it is {status}", inbox.run)),
            attrs: a,
          };
          pipeline.push(ident::message(r.run.clone(), None, Level::Info, Body::Event(ev)));
        }
        changed = true;
        tracing::info!(session = %inbox.run, jobs = jobs.len(), "nudged an agent about its jobs");
      }
      Ok(Err(e)) => {
        let n = failures.entry((inbox.run.clone(), inbox.since)).or_default();
        *n += 1;
        tracing::warn!(session = %inbox.run, failures = *n, "nudges: can't reach the session: {e:#}");
        if *n >= FAILURES_TO_FORGET {
          tracing::info!(session = %inbox.run, "nudges: forgetting the session's inbox");
          unregister_if_same(state_dir, &inbox);
          failures.remove(&(inbox.run.clone(), inbox.since));
        }
      }
      Err(e) => tracing::error!("nudges: delivery task failed: {e}"),
    }
  }
  if changed {
    told.save(state_dir, Timestamp::now());
  }
}

/// The daemon's nudge task: a pass every [`NUDGE_EVERY`] until `stop`.
pub async fn nudge_loop(client: Client, server: String, state_dir: PathBuf, pipeline: Pipeline, mut stop: watch::Receiver<bool>) {
  let mut failures = Failures::new();
  loop {
    nudge_once(&client, &server, &state_dir, &pipeline, &mut failures).await;
    tokio::select! {
        _ = tokio::time::sleep(NUDGE_EVERY) => {}
        _ = wait_stop(&mut stop) => return,
    }
  }
}

#[cfg(test)]
mod tests {
  use super::*;

  fn t(s: &str) -> Timestamp {
    format!("2026-12-05T{s}Z").parse().unwrap()
  }

  fn job(run: &str, owner: &str, status: RunStatus, since: &str) -> RunSummary {
    RunSummary {
      id: 1,
      run: run.parse().unwrap(),
      title: None,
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
      status_since: t(since),
      reason: None,
      first_seen: t("09:00:00"),
      last_seen: t(since),
      n: 1,
      attrs: Default::default(),
      latest: Default::default(),
    }
  }

  fn inbox() -> Inbox {
    Inbox { run: "claude-code/s".parse().unwrap(), adapter: "x".into(), address: serde_json::json!({}), since: t("10:00:00") }
  }

  fn names(v: &[&RunSummary]) -> Vec<String> {
    v.iter().map(|r| r.run.to_string()).collect()
  }

  #[test]
  fn picks_new_trouble_under_the_session() {
    let s = "claude-code/s";
    let mut runs = vec![
      job("train/a", s, RunStatus::Silent, "10:30:00"),
      job("train/old", s, RunStatus::Error, "09:30:00"), // before the inbox
      job("train/ok", s, RunStatus::Running, "10:30:00"),
      job("train/b", s, RunStatus::Lost, "10:31:00"),
      job("train/b/step", "train/b", RunStatus::Lost, "10:31:00"), // inside a job in trouble
      job("train/c/step", "train/c", RunStatus::Error, "10:32:00"), // its job is fine
      job("claude-code/s/agent1", s, RunStatus::Lost, "10:33:00"), // a subagent
      job("train/woke", s, RunStatus::Error, "10:34:00"),          // Claude Code wakes the agent itself
      job("train/d", s, RunStatus::Error, "10:35:00"),
    ];
    runs[6].attrs.insert(attrs::AGENT.into(), true.into());
    runs[7].attrs.insert(attrs::WAKES_AGENT.into(), true.into());
    runs[8].dismissed = true;
    let now = t("10:40:00");
    assert_eq!(names(&pick(&runs, &inbox(), &HashSet::new(), now)), vec!["train/a", "train/b", "train/c/step"]);
    // Told once.
    let told: HashSet<String> = [key(&runs[0])].into();
    assert_eq!(names(&pick(&runs, &inbox(), &told, now)), vec!["train/b", "train/c/step"]);
    // Silent again later: a new state, told again.
    runs[0].status_since = t("10:39:00");
    assert_eq!(names(&pick(&runs, &inbox(), &told, now)), vec!["train/a", "train/b", "train/c/step"]);
    // Too old.
    assert!(pick(&runs, &inbox(), &HashSet::new(), t("15:00:00")).is_empty());
  }

  #[test]
  fn the_message_says_what_when_and_where() {
    let mut a = job("train/a", "claude-code/s", RunStatus::Silent, "10:30:00");
    a.title = Some("Train the UNet".into());
    let mut b = job("eval/b c", "claude-code/s", RunStatus::Error, "10:38:30");
    b.reason = Some("exit code 1".into());
    let text = message(&[&a, &b], "http://enclave:7700/", "claudash", t("10:40:00"));
    assert_eq!(
      text,
      "[claudash, automated] 2 of your jobs need a look:\n\
       - \"Train the UNet\" (train/a) silent 10 min (alive, no output) http://enclave:7700/run?r=train/a\n\
       - eval/b c failed 1 min ago: exit code 1 http://enclave:7700/run?r=eval/b%20c\n\
       Fix or restart it if it's yours, else tell the user; then clear it: \"claudash\" relay dismiss <run>… --note \"<what you did>\". \
       Dismiss failures you see yourself right away, and this message won't come."
    );
    let one = message(&[&a], "http://x", "claudash", t("12:35:00"));
    assert!(one.starts_with("[claudash, automated] Your job needs a look:\n") && one.contains("silent 2 h 5 min"), "{one}");
    assert!(one.contains("\"claudash\" relay dismiss train/a --note"), "{one}");
    assert!(one.len() < 400, "short: {} chars", one.len());
  }

  #[test]
  fn a_failure_waits_for_the_agent_to_clear_it_first() {
    let s = "claude-code/s";
    let runs = vec![job("train/f", s, RunStatus::Error, "10:30:00"), job("train/q", s, RunStatus::Silent, "10:30:00")];
    // Within the grace period only the silent job is told.
    assert_eq!(names(&pick(&runs, &inbox(), &HashSet::new(), t("10:31:00"))), vec!["train/q"]);
    assert_eq!(names(&pick(&runs, &inbox(), &HashSet::new(), t("10:31:31"))), vec!["train/f", "train/q"]);
  }

  /// pi started from a Claude Code shell: pi's job is told to pi only; the
  /// Claude session keeps its own job and one under its subagent (no inbox).
  #[test]
  fn the_nearest_session_with_an_inbox_is_told() {
    let claude: RunRef = "claude-code/s".parse().unwrap();
    let pi: RunRef = "pi/p".parse().unwrap();
    let own = job("train/own", "claude-code/s", RunStatus::Error, "10:30:00");
    let by_sub = job("train/sub", "claude-code/s/a1", RunStatus::Lost, "10:30:00");
    let pis = job("bash/pi-job", "pi/p", RunStatus::Error, "10:30:00");
    let mut under = HashMap::new();
    under.insert(
      claude.clone(),
      Under {
        troubles: vec![own.clone(), by_sub.clone(), pis.clone()],
        agents: ["pi/p", "claude-code/s/a1"].iter().map(|r| r.parse().unwrap()).collect(),
      },
    );
    under.insert(pi.clone(), Under { troubles: vec![pis.clone()], agents: HashSet::new() });
    let names = |v: Vec<RunSummary>| v.into_iter().map(|r| r.run.to_string()).collect::<Vec<_>>();
    assert_eq!(names(nearest_only(&claude, &under)), vec!["train/own", "train/sub"]);
    assert_eq!(names(nearest_only(&pi, &under)), vec!["bash/pi-job"]);
  }

  #[test]
  fn inbox_registry() {
    let d = tempfile::tempdir().unwrap();
    let run: RunRef = "claude-code/s1".parse().unwrap();
    register(d.path(), &run, "claude-code", serde_json::json!({"socket": "p1"})).unwrap();
    let first = inboxes(d.path());
    assert_eq!(first.len(), 1);
    // Same address: untouched (since kept).
    register(d.path(), &run, "claude-code", serde_json::json!({"socket": "p1"})).unwrap();
    assert_eq!(inboxes(d.path()), first);
    // New address: replaced.
    register(d.path(), &run, "claude-code", serde_json::json!({"socket": "p2"})).unwrap();
    assert_eq!(inboxes(d.path())[0].address["socket"], "p2");
    // Forgetting after failures spares a newer registration.
    let failed = inboxes(d.path()).remove(0);
    std::thread::sleep(std::time::Duration::from_millis(2));
    register(d.path(), &run, "claude-code", serde_json::json!({"socket": "p3"})).unwrap();
    unregister_if_same(d.path(), &failed);
    assert_eq!(inboxes(d.path())[0].address["socket"], "p3");
    unregister_if_same(d.path(), &inboxes(d.path())[0]);
    assert!(inboxes(d.path()).is_empty());
    register(d.path(), &run, "claude-code", serde_json::json!({"socket": "p4"})).unwrap();
    unregister(d.path(), &run);
    assert!(inboxes(d.path()).is_empty());
  }
}
