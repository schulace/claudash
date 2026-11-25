//! Auth (§12, §14a): an ingest token (limited to source globs), an agent
//! token (for `/mcp` only), and a UI token that the login endpoint swaps
//! for an HttpOnly session cookie. Tokens are generated into
//! `<data_dir>/tokens.toml` on first start and printed.

use crate::api::Access;
use crate::config::Config;
use crate::glob::Glob;
use anyhow::Context;
use serde::{Deserialize, Serialize};
use std::collections::{HashMap, HashSet};
use std::path::{Path, PathBuf};
use std::sync::Mutex;

pub const COOKIE: &str = "claudash_session";
/// Session cookie lifetime.
pub const SESSION_MAX_AGE_S: u64 = 30 * 86_400;
/// Tokens set in config must be at least this long (generated ones are 48
/// hex digits plus a prefix), so a guessable one can't be exposed.
pub const MIN_TOKEN_LEN: usize = 24;

fn now_s() -> u64 {
  std::time::SystemTime::now().duration_since(std::time::UNIX_EPOCH).map_or(0, |d| d.as_secs())
}

/// Session id → when it was created (Unix seconds). The cookie's `Max-Age`
/// only asks the browser to forget it; this makes the server forget it too,
/// so a copied cookie stops working.
type Sessions = HashMap<String, u64>;

fn live(created: u64, now: u64) -> bool {
  now.saturating_sub(created) < SESSION_MAX_AGE_S
}

/// `sessions.json`: `{id: created}`, or the older list of ids (counted as
/// created now).
fn parse_sessions(text: &str, now: u64) -> Sessions {
  serde_json::from_str::<Sessions>(text)
    .or_else(|_| serde_json::from_str::<HashSet<String>>(text).map(|ids| ids.into_iter().map(|id| (id, now)).collect()))
    .unwrap_or_default()
    .into_iter()
    .filter(|(_, created)| live(*created, now))
    .collect()
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct IngestToken {
  pub token: String,
  #[serde(default = "crate::config::all_sources")]
  pub sources: Vec<String>,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct AgentToken {
  pub token: String,
}

/// `tokens.toml`.
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct TokensFile {
  pub ui: String,
  #[serde(default)]
  pub ingest: Vec<IngestToken>,
  /// For agents over MCP (`/mcp`); added to older files on start.
  #[serde(default)]
  pub agent: Vec<AgentToken>,
}

/// How a caller authenticated, for the audit log.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Via {
  UiCookie,
  UiToken,
  AgentToken,
  IngestToken,
  AuthDisabled,
}

impl Via {
  pub fn as_str(self) -> &'static str {
    match self {
      Via::UiCookie => "ui-cookie",
      Via::UiToken => "ui-token",
      Via::AgentToken => "agent-token",
      Via::IngestToken => "ingest-token",
      Via::AuthDisabled => "auth-disabled",
    }
  }
}

fn random_token(prefix: &str) -> String {
  let mut buf = [0u8; 24];
  getrandom::fill(&mut buf).expect("OS random numbers");
  let hex: String = buf.iter().map(|b| format!("{b:02x}")).collect();
  format!("{prefix}{hex}")
}

/// Compare without leaking where the strings differ.
fn ct_eq(a: &str, b: &str) -> bool {
  let (a, b) = (a.as_bytes(), b.as_bytes());
  if a.len() != b.len() {
    return false;
  }
  a.iter().zip(b).fold(0u8, |acc, (x, y)| acc | (x ^ y)) == 0
}

fn write_private(path: &Path, text: &str) -> anyhow::Result<()> {
  let tmp = path.with_extension("tmp");
  std::fs::write(&tmp, text)?;
  #[cfg(unix)]
  {
    use std::os::unix::fs::PermissionsExt;
    std::fs::set_permissions(&tmp, std::fs::Permissions::from_mode(0o600))?;
  }
  std::fs::rename(&tmp, path)?;
  Ok(())
}

fn bearer(authorization: Option<&str>) -> Option<&str> {
  authorization.and_then(|h| h.strip_prefix("Bearer ")).map(str::trim)
}

pub struct Auth {
  disabled: bool,
  ui: String,
  ingest: Vec<(String, Vec<Glob>)>,
  agent: Vec<String>,
  sessions: Mutex<Sessions>,
  sessions_path: PathBuf,
}

/// What `load_or_create` found or made.
pub struct LoadedAuth {
  pub auth: Auth,
  pub tokens: TokensFile,
  pub path: PathBuf,
  /// Set when the tokens file was just created.
  pub created: Option<PathBuf>,
  /// Set when an agent token was just added (new file or older file).
  pub new_agent: Option<String>,
}

impl Auth {
  pub fn load_or_create(cfg: &Config) -> anyhow::Result<LoadedAuth> {
    let path = cfg.data_dir.join("tokens.toml");
    let (mut file, created) = if path.exists() {
      let text = std::fs::read_to_string(&path).with_context(|| format!("reading {}", path.display()))?;
      (toml::from_str::<TokensFile>(&text).with_context(|| format!("parsing {}", path.display()))?, None)
    } else {
      let t = TokensFile {
        ui: random_token("claudash_ui_"),
        ingest: vec![IngestToken { token: random_token("claudash_in_"), sources: crate::config::all_sources() }],
        agent: vec![],
      };
      (t, Some(path.clone()))
    };
    let mut new_agent = None;
    if file.agent.is_empty() {
      let t = random_token("claudash_ag_");
      file.agent.push(AgentToken { token: t.clone() });
      new_agent = Some(t);
    }
    if created.is_some() || new_agent.is_some() {
      write_private(&path, &toml::to_string(&file)?)?;
    }
    let mut tokens = file;
    if let Some(ui) = &cfg.auth.ui_token {
      tokens.ui = ui.expose().to_owned();
    }
    for t in &cfg.auth.ingest_tokens {
      tokens.ingest.push(IngestToken { token: t.token.expose().to_owned(), sources: t.sources.clone() });
    }
    for t in &cfg.auth.agent_tokens {
      tokens.agent.push(AgentToken { token: t.token.expose().to_owned() });
    }
    let sessions_path = cfg.data_dir.join("sessions.json");
    let sessions = std::fs::read_to_string(&sessions_path).map(|s| parse_sessions(&s, now_s())).unwrap_or_default();
    let auth = Auth {
      disabled: cfg.auth.disabled,
      ui: tokens.ui.clone(),
      ingest: tokens.ingest.iter().map(|t| (t.token.clone(), t.sources.iter().map(|s| Glob::new(s.clone())).collect())).collect(),
      agent: tokens.agent.iter().map(|t| t.token.clone()).collect(),
      sessions: Mutex::new(sessions),
      sessions_path,
    };
    Ok(LoadedAuth { auth, tokens, path, created, new_agent })
  }

  pub fn disabled(&self) -> bool {
    self.disabled
  }

  /// The caller's access on `/rpc`, `/ws` and `/ingest`: the UI token,
  /// an ingest token, or the session cookie. Agent tokens are refused here.
  pub fn check(&self, authorization: Option<&str>, cookie: Option<&str>) -> Option<(Access, Via)> {
    if self.disabled {
      return Some((Access::Full, Via::AuthDisabled));
    }
    if let Some(t) = bearer(authorization) {
      if ct_eq(t, &self.ui) {
        return Some((Access::Full, Via::UiToken));
      }
      for (tok, sources) in &self.ingest {
        if ct_eq(t, tok) {
          return Some((Access::Ingest { sources: sources.clone() }, Via::IngestToken));
        }
      }
      return None;
    }
    let session = cookie.and_then(session_from_cookie_header)?;
    let mut s = self.sessions.lock().unwrap();
    match s.get(session) {
      Some(&created) if live(created, now_s()) => Some((Access::Full, Via::UiCookie)),
      Some(_) => {
        s.remove(session);
        self.save(&s);
        None
      }
      None => None,
    }
  }

  /// `/mcp`: the agent token or the UI token, as a bearer token only.
  pub fn check_mcp(&self, authorization: Option<&str>) -> Option<Via> {
    if self.disabled {
      return Some(Via::AuthDisabled);
    }
    let t = bearer(authorization)?;
    if self.agent.iter().any(|a| ct_eq(t, a)) {
      return Some(Via::AgentToken);
    }
    ct_eq(t, &self.ui).then_some(Via::UiToken)
  }

  /// Swap the UI token for a new session id.
  pub fn login(&self, token: &str) -> Option<String> {
    if !self.disabled && !ct_eq(token, &self.ui) {
      return None;
    }
    let id = random_token("");
    let now = now_s();
    let mut s = self.sessions.lock().unwrap();
    s.retain(|_, created| live(*created, now));
    s.insert(id.clone(), now);
    self.save(&s);
    Some(id)
  }

  pub fn logout(&self, cookie: Option<&str>) {
    if let Some(id) = cookie.and_then(session_from_cookie_header) {
      let mut s = self.sessions.lock().unwrap();
      if s.remove(id).is_some() {
        self.save(&s);
      }
    }
  }

  fn save(&self, s: &Sessions) {
    let text = serde_json::to_string(s).expect("sessions serialize");
    if let Err(e) = write_private(&self.sessions_path, &text) {
      tracing::warn!("saving sessions: {e}");
    }
  }
}

/// The session id in a `Cookie:` header.
pub fn session_from_cookie_header(header: &str) -> Option<&str> {
  header.split(';').map(str::trim).find_map(|kv| kv.strip_prefix(COOKIE)?.strip_prefix('='))
}

/// `secure`: the browser reached us over HTTPS (through a TLS proxy), so the
/// cookie must never be sent over plain HTTP.
pub fn set_cookie(id: &str, secure: bool) -> String {
  let secure = if secure { "; Secure" } else { "" };
  format!("{COOKIE}={id}; HttpOnly; SameSite=Strict; Path=/; Max-Age={SESSION_MAX_AGE_S}{secure}")
}

pub fn clear_cookie(secure: bool) -> String {
  let secure = if secure { "; Secure" } else { "" };
  format!("{COOKIE}=; HttpOnly; SameSite=Strict; Path=/; Max-Age=0{secure}")
}

#[cfg(test)]
mod tests {
  use super::*;

  fn cfg(dir: &Path) -> Config {
    Config { data_dir: dir.to_path_buf(), ..Default::default() }
  }

  #[test]
  fn tokens_created_once_and_checked() {
    let dir = tempfile::tempdir().unwrap();
    let l = Auth::load_or_create(&cfg(dir.path())).unwrap();
    assert!(l.created.is_some() && l.new_agent.is_some());
    let ui = l.tokens.ui.clone();
    let ing = l.tokens.ingest[0].token.clone();
    let agent = l.tokens.agent[0].token.clone();
    let again = Auth::load_or_create(&cfg(dir.path())).unwrap();
    assert!(again.created.is_none() && again.new_agent.is_none());
    assert_eq!(again.tokens.ui, ui);
    assert_eq!(again.tokens.agent[0].token, agent);
    let a = again.auth;
    assert_eq!(a.check(Some(&format!("Bearer {ui}")), None), Some((Access::Full, Via::UiToken)));
    assert!(matches!(a.check(Some(&format!("Bearer {ing}")), None), Some((Access::Ingest { .. }, Via::IngestToken))));
    assert_eq!(a.check(Some(&format!("Bearer {agent}")), None), None, "agent tokens only work on /mcp");
    assert_eq!(a.check_mcp(Some(&format!("Bearer {agent}"))), Some(Via::AgentToken));
    assert_eq!(a.check_mcp(Some(&format!("Bearer {ui}"))), Some(Via::UiToken));
    assert_eq!(a.check_mcp(Some(&format!("Bearer {ing}"))), None, "ingest tokens don't work on /mcp");
    assert_eq!(a.check_mcp(None), None);
    assert_eq!(a.check(Some("Bearer nope"), None), None);
    assert_eq!(a.check(None, None), None);
    assert!(a.login("nope").is_none());
    let s = a.login(&ui).unwrap();
    let header = format!("theme=dark; {COOKIE}={s}");
    assert_eq!(a.check(None, Some(&header)), Some((Access::Full, Via::UiCookie)));
    // Sessions survive a restart.
    let b = Auth::load_or_create(&cfg(dir.path())).unwrap().auth;
    assert_eq!(b.check(None, Some(&header)), Some((Access::Full, Via::UiCookie)));
    b.logout(Some(&header));
    assert_eq!(b.check(None, Some(&header)), None);
  }

  #[test]
  fn sessions_expire_on_the_server() {
    let now = 10 * SESSION_MAX_AGE_S;
    let fresh = now - 60;
    let old = now - SESSION_MAX_AGE_S;
    let s = parse_sessions(&format!("{{\"a\": {fresh}, \"b\": {old}}}"), now);
    assert_eq!(s.keys().collect::<Vec<_>>(), ["a"]);
    let legacy = parse_sessions("[\"x\", \"y\"]", now);
    assert_eq!(legacy.len(), 2);
    assert!(legacy.values().all(|&c| c == now));

    let dir = tempfile::tempdir().unwrap();
    std::fs::write(dir.path().join("sessions.json"), "{\"stale\": 1}").unwrap();
    let a = Auth::load_or_create(&cfg(dir.path())).unwrap().auth;
    assert_eq!(a.check(None, Some(&format!("{COOKIE}=stale"))), None, "a 30-day-old cookie is refused");
    assert!(set_cookie("i", true).ends_with("; Secure") && !set_cookie("i", false).contains("Secure"));
  }

  #[test]
  fn older_files_get_an_agent_token() {
    let dir = tempfile::tempdir().unwrap();
    let path = dir.path().join("tokens.toml");
    std::fs::write(&path, "ui = \"u1\"\n\n[[ingest]]\ntoken = \"i1\"\nsources = [\"*\"]\n").unwrap();
    let l = Auth::load_or_create(&cfg(dir.path())).unwrap();
    let agent = l.new_agent.expect("added");
    assert_eq!(l.tokens.ui, "u1");
    let text = std::fs::read_to_string(&path).unwrap();
    assert!(text.contains("[[agent]]") && text.contains(&agent) && text.contains("i1"), "{text}");
    assert!(Auth::load_or_create(&cfg(dir.path())).unwrap().new_agent.is_none());
  }

  #[test]
  fn config_overrides_and_disabled() {
    let dir = tempfile::tempdir().unwrap();
    let mut c = cfg(dir.path());
    c.auth.ui_token = Some(crate::config::Secret("my-ui".into()));
    c.auth.ingest_tokens =
      vec![crate::config::IngestTokenConfig { token: crate::config::Secret("my-in".into()), sources: vec!["train-*".into()] }];
    c.auth.agent_tokens = vec![crate::config::AgentTokenConfig { token: crate::config::Secret("my-ag".into()) }];
    let a = Auth::load_or_create(&c).unwrap().auth;
    assert_eq!(a.check(Some("Bearer my-ui"), None), Some((Access::Full, Via::UiToken)));
    assert_eq!(a.check(Some("Bearer my-in"), None), Some((Access::Ingest { sources: vec![Glob::new("train-*")] }, Via::IngestToken)));
    assert_eq!(a.check_mcp(Some("Bearer my-ag")), Some(Via::AgentToken));
    c.auth.disabled = true;
    let a = Auth::load_or_create(&c).unwrap().auth;
    assert_eq!(a.check(None, None), Some((Access::Full, Via::AuthDisabled)));
    assert_eq!(a.check_mcp(None), Some(Via::AuthDisabled));
    assert!(ct_eq("abc", "abc") && !ct_eq("abc", "abd") && !ct_eq("abc", "ab"));
  }
}
