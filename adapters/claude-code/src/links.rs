//! Where a Claude Code session can be opened: claude.ai (cloud, Remote
//! Control), the desktop app, `claude --resume`, and its title in the app.
//! Read from an allowlist of environment variables ([`LINK_ENV_VARS`]) and
//! the CLI's session registry.

use super::hook::SessionState;
use super::{SOURCE, appsync, s};
use claudash_proto::api::attrs as keys;
use claudash_proto::ingest::{Body, Level, Message, RunMeta};
use claudash_proto::{Attrs, RunRef};
use claudash_relay::agents::owner_for;
use claudash_relay::config::Env;
use claudash_relay::ident;
use serde::Deserialize;
use serde_json::Value;
use std::fs;
use std::path::{Path, PathBuf};

/// The chat's title from the Claude app, when it's new or changed: before
/// [`super::hook::map_hook`] (so the first-prompt title doesn't apply), sent after it.
/// `find` locates the app's file for the chat once; its title is re-read
/// only when the file's mtime changes. The user's rename on the dashboard
/// still wins (the server keeps it apart).
pub fn app_title_update(
  p: &Value,
  st: &mut SessionState,
  env_owner: Option<RunRef>,
  find: &mut dyn FnMut() -> Option<PathBuf>,
) -> Option<Message> {
  let session_id = s(p, "session_id")?;
  if st.app_file.is_none() {
    st.app_file = find().map(|f| f.display().to_string());
  }
  let file = PathBuf::from(st.app_file.as_deref()?);
  let m = appsync::file_mtime_ms(&file)?;
  if st.app_mtime == Some(m) {
    return None;
  }
  st.app_mtime = Some(m);
  let title = appsync::read_app_title(&file)?;
  st.titled = true;
  if st.app_title.as_deref() == Some(title.as_str()) {
    return None;
  }
  st.app_title = Some(title.clone());
  let session = ident::run_ref(SOURCE, session_id);
  let owner = owner_for(env_owner, &session);
  let meta = RunMeta { title: Some(title), attrs: Attrs::new(), expect: None, silent_after: None };
  Some(ident::message(session, owner, Level::Info, Body::Run(meta)))
}

/// The only environment variables a hook reads for session links. The
/// environment also holds the user's email, account ids and tokens:
/// nothing outside this list is ever read for sending.
pub const LINK_ENV_VARS: [&str; 7] = [
  "CLAUDE_CODE_REMOTE",
  "CLAUDE_CODE_REMOTE_SESSION_ID",
  "CLAUDE_CODE_BRIDGE_SESSION_ID",
  "CLAUDE_CODE_ENTRYPOINT",
  "CLAUDE_CODE_HOST_SESSION_ID",
  // Where the CLI's session registry is (paths only; never sent).
  "CLAUDE_PID",
  "CLAUDE_CONFIG_DIR",
];

/// The two fields used from the CLI's live session registry entry,
/// `<claude dir>/sessions/<pid>.json` (undocumented). Serde reads only
/// these; the file's other fields aren't kept.
#[derive(Deserialize)]
struct SessionRegistry {
  #[serde(rename = "sessionId")]
  session_id: String,
  /// The Remote Control id, `session_…` (or `cse_…`); `null` while disconnected.
  #[serde(rename = "bridgeSessionId", default)]
  bridge: Option<String>,
}

/// Longest id suffix the Claude app accepts in a `claude.ai/code/` link.
const MAX_BRIDGE_ID: usize = 64;

/// A Remote Control id in URL form, `session_<id>`, from `session_…` or
/// `cse_…`, if it's well formed (`[A-Za-z0-9_]{1,64}` after the prefix).
pub fn bridge_url_id(raw: &str) -> Option<String> {
  let rest = raw.strip_prefix("session_").or_else(|| raw.strip_prefix("cse_"))?;
  let ok = (1..=MAX_BRIDGE_ID).contains(&rest.len()) && rest.chars().all(|c| c.is_ascii_alphanumeric() || c == '_');
  ok.then(|| format!("session_{rest}"))
}

/// This session's Remote Control id from the CLI's registry in
/// `sessions_dir`: the `$CLAUDE_PID` entry if it's this session's, else any
/// `*.json` entry that is. `None` if disconnected or not found.
pub fn registry_bridge(sessions_dir: &Path, pid: Option<&str>, session_id: &str) -> Option<String> {
  let read = |p: &Path| -> Option<SessionRegistry> { serde_json::from_slice(&fs::read(p).ok()?).ok() };
  let mine = |r: &SessionRegistry| r.session_id == session_id;
  let by_pid = pid
    .filter(|p| !p.is_empty() && p.bytes().all(|b| b.is_ascii_digit()))
    .and_then(|p| read(&sessions_dir.join(format!("{p}.json"))))
    .filter(mine);
  let entry = match by_pid {
    Some(e) => e,
    None => fs::read_dir(sessions_dir)
      .ok()?
      .filter_map(Result::ok)
      .map(|e| e.path())
      .filter(|p| p.extension().is_some_and(|x| x == "json"))
      .filter_map(|p| read(&p))
      .find(mine)?,
  };
  entry.bridge.as_deref().and_then(bridge_url_id)
}

/// What the allowlisted variables say about where the session runs.
#[derive(Debug, Clone, Default, PartialEq)]
pub struct LinkEnv {
  /// `CLAUDE_CODE_REMOTE=true`: a cloud session.
  pub remote: bool,
  /// `CLAUDE_CODE_REMOTE_SESSION_ID` (cloud, `cse_…`).
  pub remote_session: Option<String>,
  /// `CLAUDE_CODE_BRIDGE_SESSION_ID` (Remote Control, while connected).
  pub bridge_session: Option<String>,
  /// `CLAUDE_CODE_ENTRYPOINT` (undocumented): `cli`, `claude-desktop`, …
  pub entrypoint: Option<String>,
  /// `CLAUDE_CODE_HOST_SESSION_ID` (undocumented): the desktop app's own
  /// id for the session, `local_…`.
  pub host_session: Option<String>,
  /// `CLAUDE_PID`: names this session's registry entry.
  pub claude_pid: Option<String>,
  /// `CLAUDE_CONFIG_DIR`, if Claude Code's directory isn't `~/.claude`.
  pub config_dir: Option<String>,
  /// The Remote Control id from the CLI's registry ([`registry_bridge`]),
  /// for desktop sessions, where `CLAUDE_CODE_BRIDGE_SESSION_ID` isn't set.
  pub registry_bridge: Option<String>,
}

impl LinkEnv {
  pub fn from_env(env: &dyn Env) -> Self {
    let [remote, remote_session, bridge_session, entrypoint, host_session, claude_pid, config_dir] = LINK_ENV_VARS.map(|k| env.var(k));
    Self {
      remote: remote.is_some_and(|v| v.eq_ignore_ascii_case("true") || v == "1"),
      remote_session,
      bridge_session,
      entrypoint,
      host_session,
      claude_pid,
      config_dir,
      registry_bridge: None,
    }
  }

  /// Claude Code's session registry folder.
  pub fn sessions_dir(&self) -> Option<PathBuf> {
    let base = match &self.config_dir {
      Some(d) => PathBuf::from(d),
      None => dirs::home_dir()?.join(".claude"),
    };
    Some(base.join("sessions"))
  }

  /// Fill in [`Self::registry_bridge`] for `session_id` (about 0.1 ms).
  pub fn with_registry(mut self, session_id: &str) -> Self {
    self.registry_bridge = self.sessions_dir().and_then(|d| registry_bridge(&d, self.claude_pid.as_deref(), session_id));
    self
  }

  /// `claude://code/continue?session=local_…`: opens the session in the
  /// desktop app (the app accepts `local_` followed by letters, digits and `-`).
  pub fn app_url(&self) -> Option<String> {
    let id = self.host_session.as_deref()?;
    let rest = id.strip_prefix("local_")?;
    let safe = !rest.is_empty() && rest.chars().all(|c| c.is_ascii_alphanumeric() || c == '-');
    safe.then(|| format!("claude://code/continue?session={id}"))
  }

  /// `https://claude.ai/code/session_…`, if the session can be opened there.
  pub fn url(&self) -> Option<String> {
    let id = match (&self.remote_session, &self.bridge_session, &self.registry_bridge) {
      (Some(r), _, _) => match r.strip_prefix("cse_") {
        Some(rest) => format!("session_{rest}"),
        None => r.clone(),
      },
      (None, Some(b), _) => b.clone(),
      // Already checked and in `session_…` form.
      (None, None, Some(g)) => g.clone(),
      (None, None, None) => return None,
    };
    let safe = id.chars().all(|c| c.is_ascii_alphanumeric() || c == '_' || c == '-');
    safe.then(|| format!("https://claude.ai/code/{id}"))
  }

  /// Where it runs, as the label the UI shows (`attrs.surface`): `cloud`,
  /// `remote control`, else from the (undocumented) `CLAUDE_CODE_ENTRYPOINT`
  /// (`claude-desktop`, `cli`, …): `desktop` or `cli`.
  pub fn surface(&self) -> Option<&'static str> {
    if self.remote || self.remote_session.is_some() {
      Some("cloud")
    } else if self.bridge_session.is_some() || self.registry_bridge.is_some() {
      Some("remote control")
    } else {
      self.entrypoint.as_deref().map(|e| if e.contains("desktop") { "desktop" } else { "cli" })
    }
  }
}

/// How a local session gets a link (`attrs.link_hint`).
pub const LINK_HINT: &str = "Turn on Remote Control for this session to get a link.";

/// `run` meta for the session when its link attrs (`session_url`,
/// `app_url`, `surface`, `link_hint`, `session_title`, `resume`) changed
/// since the last hook. `session_url` goes `null` when Remote Control
/// disconnects.
pub fn link_update(p: &Value, st: &mut SessionState, link: &LinkEnv, env_owner: Option<RunRef>) -> Option<Message> {
  let session_id = s(p, "session_id")?;
  let session = ident::run_ref(SOURCE, session_id);
  let owner = owner_for(env_owner, &session);
  let mut want = Attrs::new();
  let url = link.url();
  want.insert(keys::LINK_HINT.into(), if url.is_some() { Value::Null } else { LINK_HINT.into() });
  want.insert(keys::SESSION_URL.into(), url.map_or(Value::Null, Value::from));
  want.insert(keys::APP_URL.into(), link.app_url().map_or(Value::Null, Value::from));
  // Which machine the session is on: the app link only opens there.
  want.insert("host".into(), ident::display_host().into());
  if let Some(sfc) = link.surface() {
    want.insert(keys::SURFACE.into(), sfc.into());
  }
  if let Some(t) = s(p, "session_title") {
    want.insert(keys::SESSION_TITLE.into(), t.into());
  }
  want.insert(keys::RESUME.into(), format!("claude --resume {session_id}").into());
  let mut changed = Attrs::new();
  for (k, v) in want {
    // Never sent counts as null, so a missing url isn't sent as null first.
    let last = st.links.get(&k).cloned().unwrap_or(Value::Null);
    if last != v {
      st.links.insert(k.clone(), v.clone());
      changed.insert(k, v);
    }
  }
  if changed.is_empty() {
    return None;
  }
  Some(ident::message(session, owner, Level::Info, Body::Run(RunMeta { title: None, attrs: changed, expect: None, silent_after: None })))
}

#[cfg(test)]
mod tests {
  use super::*;
  use crate::hook::map_hook;
  use serde_json::json;
  use std::time::Duration;

  fn links(out: Option<Message>) -> Option<Attrs> {
    out.map(|m| match m.body {
      Body::Run(r) => r.attrs,
      _ => panic!(),
    })
  }

  fn link_env(pairs: &[(&str, &str)]) -> LinkEnv {
    LinkEnv::from_env(&claudash_relay::testkit::TestEnv::new(pairs))
  }

  #[test]
  fn session_links_cloud() {
    let mut st = SessionState::default();
    let env =
      link_env(&[("CLAUDE_CODE_REMOTE", "true"), ("CLAUDE_CODE_REMOTE_SESSION_ID", "cse_01AbC"), ("CLAUDE_CODE_ENTRYPOINT", "remote")]);
    let p = json!({"session_id":"s1","session_title":"Fix the bug"});
    let a = links(link_update(&p, &mut st, &env, None)).unwrap();
    assert_eq!(a[keys::SESSION_URL], "https://claude.ai/code/session_01AbC");
    assert_eq!(a[keys::SURFACE], "cloud");
    assert_eq!(a[keys::SESSION_TITLE], "Fix the bug");
    assert_eq!(a[keys::RESUME], "claude --resume s1");
    // nothing changed: nothing sent
    assert!(link_update(&json!({"session_id":"s1"}), &mut st, &env, None).is_none());
    // a new title
    let a = links(link_update(&json!({"session_id":"s1","session_title":"Renamed"}), &mut st, &env, None)).unwrap();
    assert_eq!(a.len(), 1);
    assert_eq!(a[keys::SESSION_TITLE], "Renamed");
  }

  #[test]
  fn session_links_remote_control_connect_and_disconnect() {
    let mut st = SessionState::default();
    let p = json!({"session_id":"s2"});
    let local = link_env(&[("CLAUDE_CODE_ENTRYPOINT", "cli")]);
    let a = links(link_update(&p, &mut st, &local, None)).unwrap();
    assert!(!a.contains_key(keys::SESSION_URL), "no url and none before: not sent");
    assert_eq!(a[keys::SURFACE], "cli");
    let rc = link_env(&[("CLAUDE_CODE_ENTRYPOINT", "cli"), ("CLAUDE_CODE_BRIDGE_SESSION_ID", "session_xyz")]);
    let a = links(link_update(&p, &mut st, &rc, None)).unwrap();
    assert_eq!(a[keys::SESSION_URL], "https://claude.ai/code/session_xyz");
    assert_eq!(a[keys::SURFACE], "remote control");
    assert!(link_update(&p, &mut st, &rc, None).is_none());
    let a = links(link_update(&p, &mut st, &local, None)).unwrap();
    assert!(a[keys::SESSION_URL].is_null(), "disconnected: url removed");
    assert_eq!(a[keys::SURFACE], "cli");
  }

  #[test]
  fn session_links_desktop_and_plain_cli() {
    let mut st = SessionState::default();
    let a =
      links(link_update(&json!({"session_id":"d"}), &mut st, &link_env(&[("CLAUDE_CODE_ENTRYPOINT", "claude-desktop")]), None)).unwrap();
    assert_eq!(a[keys::SURFACE], "desktop");
    assert!(!a.contains_key(keys::SESSION_URL));
    let mut st = SessionState::default();
    let a = links(link_update(&json!({"session_id":"c"}), &mut st, &LinkEnv::default(), None)).unwrap();
    assert_eq!(a.len(), 3, "only the resume command, the host and the hint: {a:?}");
    assert_eq!(a[keys::LINK_HINT], LINK_HINT, "no link: how to get one");
    assert_eq!(a[keys::RESUME], "claude --resume c");
    assert_eq!(a["host"], ident::display_host(), "the app link only opens on this machine");
    // a malformed id never makes a URL
    assert_eq!(link_env(&[("CLAUDE_CODE_BRIDGE_SESSION_ID", "x/../evil")]).url(), None);
  }
  #[test]
  fn the_app_title_wins_and_follows_renames_in_the_app() {
    let d = tempfile::tempdir().unwrap();
    let f = d.path().join("local_x.json");
    fs::write(&f, r#"{"title":"Coding agent dashboard","titleSource":"auto"}"#).unwrap();
    let p = json!({"session_id":"s","prompt":"wyd rn"});
    let mut st = SessionState::default();
    let mut find = || Some(f.clone());
    let title = |m: Option<Message>| match m.map(|m| m.body) {
      Some(Body::Run(r)) => r.title,
      _ => None,
    };
    assert_eq!(title(app_title_update(&p, &mut st, None, &mut find)).as_deref(), Some("Coding agent dashboard"));
    // unchanged file: nothing, and the first prompt doesn't take over
    assert!(app_title_update(&p, &mut st, None, &mut find).is_none());
    let out = map_hook("UserPromptSubmit", &p, &mut st, None, &mut |_| None);
    assert!(!out.messages.iter().any(|m| matches!(&m.body, Body::Run(r) if r.title.is_some())));
    // renamed in the app: sent again
    fs::write(&f, r#"{"title":"Build claudash","titleSource":"user"}"#).unwrap();
    let later = std::time::SystemTime::now() + Duration::from_secs(5);
    fs::File::options().write(true).open(&f).unwrap().set_modified(later).unwrap();
    assert_eq!(title(app_title_update(&p, &mut st, None, &mut find)).as_deref(), Some("Build claudash"));
    // no app file (CLI sessions): nothing
    let mut none = || None;
    assert!(app_title_update(&p, &mut SessionState::default(), None, &mut none).is_none());
  }

  #[test]
  fn bridge_ids_are_checked_and_normalized() {
    assert_eq!(bridge_url_id("session_01BjCt").as_deref(), Some("session_01BjCt"));
    assert_eq!(bridge_url_id("cse_01BjCt").as_deref(), Some("session_01BjCt"));
    for bad in ["", "session_", "01BjCt", "session_a-b", "session_../x", "cse_a b", &format!("session_{}", "x".repeat(65))] {
      assert_eq!(bridge_url_id(bad), None, "{bad}");
    }
  }

  #[test]
  fn remote_control_link_from_the_session_registry() {
    let d = tempfile::tempdir().unwrap();
    let sessions = d.path().join("sessions");
    fs::create_dir_all(&sessions).unwrap();
    let entry = |sid: &str, bridge: Value| json!({"pid": 1, "sessionId": sid, "cwd": "c:/x", "bridgeSessionId": bridge}).to_string();
    fs::write(sessions.join("111.json"), entry("mine", json!("session_01Ab"))).unwrap();
    fs::write(sessions.join("222.json"), entry("other", json!("session_99Zz"))).unwrap();
    fs::write(sessions.join("111.deadbeef.key"), "{\"sessionId\":\"mine\",\"bridgeSessionId\":\"session_KEY\"}").unwrap();
    // by $CLAUDE_PID
    assert_eq!(registry_bridge(&sessions, Some("111"), "mine").as_deref(), Some("session_01Ab"));
    // a pid whose entry is another session's: found by scanning instead
    assert_eq!(registry_bridge(&sessions, Some("222"), "mine").as_deref(), Some("session_01Ab"));
    assert_eq!(registry_bridge(&sessions, None, "mine").as_deref(), Some("session_01Ab"));
    assert_eq!(registry_bridge(&sessions, Some("../111"), "other").as_deref(), Some("session_99Zz"), "pid must be digits");
    assert_eq!(registry_bridge(&sessions, None, "nobody"), None);
    // disconnected (null), raw cse_, malformed
    fs::write(sessions.join("111.json"), entry("mine", Value::Null)).unwrap();
    assert_eq!(registry_bridge(&sessions, Some("111"), "mine"), None, ".key files are never read");
    fs::write(sessions.join("111.json"), entry("mine", json!("cse_01Ab"))).unwrap();
    assert_eq!(registry_bridge(&sessions, Some("111"), "mine").as_deref(), Some("session_01Ab"));
    fs::write(sessions.join("111.json"), entry("mine", json!("session_x\"><script>"))).unwrap();
    assert_eq!(registry_bridge(&sessions, Some("111"), "mine"), None);

    // into the session's links
    fs::write(sessions.join("111.json"), entry("mine", json!("session_01Ab"))).unwrap();
    let env =
      link_env(&[("CLAUDE_CODE_ENTRYPOINT", "claude-desktop"), ("CLAUDE_PID", "111"), ("CLAUDE_CONFIG_DIR", d.path().to_str().unwrap())])
        .with_registry("mine");
    let mut st = SessionState::default();
    let a = links(link_update(&json!({"session_id":"mine"}), &mut st, &env, None)).unwrap();
    assert_eq!(a[keys::SESSION_URL], "https://claude.ai/code/session_01Ab");
    assert_eq!(a[keys::SURFACE], "remote control");
    // Remote Control turned off: the link goes away
    fs::write(sessions.join("111.json"), entry("mine", Value::Null)).unwrap();
    let env = env.with_registry("mine");
    let a = links(link_update(&json!({"session_id":"mine"}), &mut st, &env, None)).unwrap();
    assert!(a[keys::SESSION_URL].is_null());
  }

  #[test]
  fn desktop_app_link() {
    let mut st = SessionState::default();
    let env = link_env(&[("CLAUDE_CODE_ENTRYPOINT", "claude-desktop"), ("CLAUDE_CODE_HOST_SESSION_ID", "local_3da0-95fe")]);
    let a = links(link_update(&json!({"session_id":"d"}), &mut st, &env, None)).unwrap();
    assert_eq!(a[keys::APP_URL], "claude://code/continue?session=local_3da0-95fe");
    for bad in ["3da0", "local_", "local_x&y=1", "local_../x"] {
      assert_eq!(link_env(&[("CLAUDE_CODE_HOST_SESSION_ID", bad)]).app_url(), None, "{bad}");
    }
  }
}
