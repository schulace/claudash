//! `relay.toml`, directories, server URL and token, owner resolution (§3.4).

use crate::level::LevelConfig;
use crate::parse::Format;
use anyhow::{Context, bail};
use claudash_proto::RunRef;
use serde::Deserialize;
use std::path::{Path, PathBuf};

pub const DEFAULT_SERVER: &str = "http://127.0.0.1:7700";
pub const DEFAULT_UDP: &str = "127.0.0.1:7701";
pub const DEFAULT_HTTP: &str = "127.0.0.1:7702";
pub const DEFAULT_SPOOL_MAX_MB: u64 = 512;

/// Environment lookups, injectable for tests.
pub trait Env: Send + Sync {
  fn var(&self, name: &str) -> Option<String>;
}

/// The process environment. Empty values count as unset.
pub struct ProcessEnv;

impl Env for ProcessEnv {
  fn var(&self, name: &str) -> Option<String> {
    std::env::var(name).ok().filter(|v| !v.trim().is_empty())
  }
}

/// `[[watch]]` in `relay.toml` (also accepted as `[[relay.watch]]`).
#[derive(Debug, Clone, Deserialize, PartialEq)]
#[serde(deny_unknown_fields)]
pub struct WatchConfig {
  /// File path or glob; `~` is the home directory. New files are picked up.
  pub path: String,
  pub source: String,
  /// Template: `{stem} {file} {parent_dir} {date} {host}`. Default `{stem}`.
  #[serde(default)]
  pub run: Option<String>,
  #[serde(default)]
  pub owner: Option<String>,
  #[serde(default)]
  pub format: Format,
  #[serde(default)]
  pub level: LevelConfig,
  /// Let lines set `source` / `run` themselves (one file, many runs).
  #[serde(default)]
  pub allow_override: bool,
  #[serde(default)]
  pub extract: Vec<ExtractConfig>,
  /// Where to start in a file seen for the first time: `beginning` (default) or `end`.
  #[serde(default)]
  pub start: StartAt,
  /// Project id for these files' runs. Unset: detected from each file's
  /// directory (its git checkout). `""`: none (inherit from the owner).
  #[serde(default)]
  pub project: Option<String>,
}

#[derive(Debug, Clone, Copy, Default, Deserialize, PartialEq, Eq)]
#[serde(rename_all = "lowercase")]
pub enum StartAt {
  #[default]
  Beginning,
  End,
}

#[derive(Debug, Clone, Deserialize, PartialEq)]
#[serde(deny_unknown_fields)]
pub struct ExtractConfig {
  pub regex: String,
}

#[derive(Debug, Clone, Default, Deserialize, PartialEq)]
#[serde(deny_unknown_fields)]
pub struct RelayConfig {
  /// Server URL, or a bare `host[:port]` (http, port 7700).
  /// Overridden by `CLAUDASH_URL` and `--server`.
  #[serde(default)]
  pub server: Option<String>,
  /// Bearer token: the token itself, `env:NAME`, or `file:PATH`.
  /// Overridden by `CLAUDASH_TOKEN`.
  #[serde(default)]
  pub token: Option<String>,
  /// Owner of everything this relay sends, if not set by flag or env.
  #[serde(default)]
  pub owner: Option<String>,
  /// State dir (spool, cursors, relay id). Overridden by `CLAUDASH_RELAY_STATE`.
  #[serde(default)]
  pub state_dir: Option<PathBuf>,
  /// Daemon UDP listener. `""` turns it off.
  #[serde(default)]
  pub udp: Option<String>,
  /// Daemon HTTP listener. `""` turns it off.
  #[serde(default)]
  pub http: Option<String>,
  #[serde(default)]
  pub spool_max_mb: Option<u64>,
  /// How often watched paths are polled (fallback for network filesystems
  /// and bind mounts), e.g. `"1s"`.
  #[serde(default)]
  pub poll_interval: Option<String>,
  #[serde(default)]
  pub watch: Vec<WatchConfig>,
}

impl RelayConfig {
  pub fn parse(text: &str) -> anyhow::Result<Self> {
    let value: toml::Table = toml::from_str(text)?;
    let table = match value.get("relay") {
      Some(toml::Value::Table(t)) if value.len() == 1 => t.clone(),
      Some(_) => bail!("put relay settings either at the top level or under [relay], not both"),
      None => value,
    };
    Ok(toml::Value::Table(table).try_into()?)
  }

  /// Reads the config, or the default config if the file doesn't exist.
  pub fn load(path: &Path) -> anyhow::Result<Self> {
    match std::fs::read_to_string(path) {
      Ok(text) => Self::parse(&text).with_context(|| format!("reading {}", path.display())),
      Err(e) if e.kind() == std::io::ErrorKind::NotFound => Ok(Self::default()),
      Err(e) => Err(e).with_context(|| format!("reading {}", path.display())),
    }
  }
}

/// `CLAUDASH_RELAY_CONFIG`, else `<config dir>/claudash/relay.toml`.
pub fn config_path(flag: Option<&Path>, env: &dyn Env) -> PathBuf {
  if let Some(p) = flag {
    return p.to_owned();
  }
  if let Some(p) = env.var("CLAUDASH_RELAY_CONFIG") {
    return PathBuf::from(p);
  }
  dirs::config_dir().unwrap_or_else(|| PathBuf::from(".")).join("claudash").join("relay.toml")
}

/// `--state-dir`, `CLAUDASH_RELAY_STATE`, config `state_dir`, else
/// `<local data dir>/claudash/relay`.
pub fn state_dir(flag: Option<&Path>, env: &dyn Env, cfg: &RelayConfig) -> PathBuf {
  if let Some(p) = flag {
    return p.to_owned();
  }
  if let Some(p) = env.var("CLAUDASH_RELAY_STATE") {
    return PathBuf::from(p);
  }
  if let Some(p) = &cfg.state_dir {
    return expand_home(&p.to_string_lossy());
  }
  dirs::data_local_dir().unwrap_or_else(|| PathBuf::from(".")).join("claudash").join("relay")
}

/// `--server` > `CLAUDASH_URL` > config > default. No trailing slash.
pub fn server_url(flag: Option<&str>, env: &dyn Env, cfg: &RelayConfig) -> String {
  let s = flag.map(str::to_owned).or_else(|| env.var("CLAUDASH_URL")).or_else(|| cfg.server.clone());
  normalize_server(&s.unwrap_or_else(|| DEFAULT_SERVER.to_owned()))
}

/// A URL is kept as given; a bare `host` or `host:port` (e.g. a tailnet
/// name) becomes `http://host:port`, port 7700 if none.
fn normalize_server(s: &str) -> String {
  let s = s.trim().trim_end_matches('/');
  if s.contains("://") {
    return s.to_owned();
  }
  let (authority, path) = s.find('/').map_or((s, ""), |i| s.split_at(i));
  let port = if authority.rsplit_once(':').is_some_and(|(_, p)| p.parse::<u16>().is_ok()) { "" } else { ":7700" };
  format!("http://{authority}{port}{path}")
}

/// Resolves `env:NAME` and `file:PATH` secrets.
pub fn resolve_secret(v: &str, env: &dyn Env) -> anyhow::Result<String> {
  if let Some(name) = v.strip_prefix("env:") {
    return env.var(name).with_context(|| format!("token: environment variable {name} is not set"));
  }
  if let Some(path) = v.strip_prefix("file:") {
    let p = expand_home(path);
    let s = std::fs::read_to_string(&p).with_context(|| format!("token: reading {}", p.display()))?;
    return Ok(s.trim().to_owned());
  }
  Ok(v.to_owned())
}

/// `CLAUDASH_TOKEN` > config `token`.
pub fn token(env: &dyn Env, cfg: &RelayConfig) -> anyhow::Result<Option<String>> {
  if let Some(t) = env.var("CLAUDASH_TOKEN") {
    return Ok(Some(t));
  }
  cfg.token.as_deref().map(|t| resolve_secret(t, env)).transpose()
}

fn parse_owner(what: &str, s: &str) -> anyhow::Result<RunRef> {
  s.trim().parse().with_context(|| format!("{what} {s:?} is not \"source/run\""))
}

/// The owner stamped on everything this relay sends (§3.4): `--owner` >
/// `CLAUDASH_OWNER` > the Claude Code session whose shell this runs in
/// (`CLAUDE_CODE_SESSION_ID`, for sessions whose SessionStart hook never set
/// `CLAUDASH_OWNER`, e.g. started before the hooks were installed) > the
/// path's config > the relay config > none.
pub fn resolve_owner(flag: Option<&str>, env: &dyn Env, path_cfg: Option<&str>, cfg: Option<&str>) -> anyhow::Result<Option<RunRef>> {
  if let Some(f) = flag {
    return parse_owner("--owner", f).map(Some);
  }
  if let Some(e) = env.var("CLAUDASH_OWNER") {
    return parse_owner("CLAUDASH_OWNER", &e).map(Some);
  }
  if let Some(id) = env.var("CLAUDE_CODE_SESSION_ID") {
    return Ok(Some(crate::ident::run_ref(crate::hook::SOURCE, &id)));
  }
  if let Some(p) = path_cfg {
    return parse_owner("watch owner", p).map(Some);
  }
  cfg.map(|c| parse_owner("config owner", c)).transpose()
}

/// `~/x` → `<home>/x`.
pub fn expand_home(p: &str) -> PathBuf {
  if let Some(rest) = p.strip_prefix("~/").or_else(|| p.strip_prefix("~\\"))
    && let Some(home) = dirs::home_dir()
  {
    return home.join(rest);
  }
  if p == "~"
    && let Some(home) = dirs::home_dir()
  {
    return home;
  }
  PathBuf::from(p)
}

#[cfg(test)]
pub mod tests {
  use super::*;
  use std::collections::HashMap;

  /// A fake environment.
  pub struct MapEnv(pub HashMap<String, String>);

  impl MapEnv {
    pub fn new(pairs: &[(&str, &str)]) -> Self {
      Self(pairs.iter().map(|(k, v)| (k.to_string(), v.to_string())).collect())
    }
  }

  impl Env for MapEnv {
    fn var(&self, name: &str) -> Option<String> {
      self.0.get(name).cloned().filter(|v| !v.is_empty())
    }
  }

  #[test]
  fn owner_priority() {
    let none = MapEnv::new(&[]);
    let env = MapEnv::new(&[("CLAUDASH_OWNER", "claude-code/s1")]);
    let r = |f, e: &MapEnv, p, c| resolve_owner(f, e, p, c).unwrap().map(|r| r.to_string());
    assert_eq!(r(Some("a/flag"), &env, Some("p/x"), Some("c/x")).as_deref(), Some("a/flag"));
    assert_eq!(r(None, &env, Some("p/x"), Some("c/x")).as_deref(), Some("claude-code/s1"));
    assert_eq!(r(None, &none, Some("p/x"), Some("c/x")).as_deref(), Some("p/x"));
    assert_eq!(r(None, &none, None, Some("c/x")).as_deref(), Some("c/x"));
    assert_eq!(r(None, &none, None, None), None);
    assert!(resolve_owner(Some("noslash"), &none, None, None).is_err());
    assert!(resolve_owner(None, &MapEnv::new(&[("CLAUDASH_OWNER", "bad source/x")]), None, None).is_err());
    // empty env var counts as unset
    assert_eq!(r(None, &MapEnv::new(&[("CLAUDASH_OWNER", "")]), None, Some("c/x")).as_deref(), Some("c/x"));
    // inside a Claude Code session without CLAUDASH_OWNER: the session
    let session = MapEnv::new(&[("CLAUDE_CODE_SESSION_ID", "1ff3e384")]);
    assert_eq!(r(None, &session, Some("p/x"), None).as_deref(), Some("claude-code/1ff3e384"));
    let both = MapEnv::new(&[("CLAUDE_CODE_SESSION_ID", "1ff3e384"), ("CLAUDASH_OWNER", "train/outer")]);
    assert_eq!(r(None, &both, None, None).as_deref(), Some("train/outer"), "a relay run above us is closer");
  }

  #[test]
  fn server_and_token() {
    let cfg = RelayConfig { server: Some("http://cfg:1/".into()), token: Some("env:MY_TOK".into()), ..Default::default() };
    let env = MapEnv::new(&[("CLAUDASH_URL", "http://env:2"), ("MY_TOK", "secret")]);
    assert_eq!(server_url(Some("http://flag:3/"), &env, &cfg), "http://flag:3");
    assert_eq!(server_url(None, &env, &cfg), "http://env:2");
    assert_eq!(server_url(None, &MapEnv::new(&[]), &cfg), "http://cfg:1");
    assert_eq!(server_url(None, &MapEnv::new(&[]), &RelayConfig::default()), DEFAULT_SERVER);
    assert_eq!(server_url(Some("enclave.mahi-morpho.ts.net"), &env, &cfg), "http://enclave.mahi-morpho.ts.net:7700");
    assert_eq!(server_url(Some("box:8000/"), &env, &cfg), "http://box:8000");
    assert_eq!(server_url(Some("[fd00::5]"), &env, &cfg), "http://[fd00::5]:7700");
    assert_eq!(server_url(Some("https://dash.example.ts.net"), &env, &cfg), "https://dash.example.ts.net");
    assert_eq!(token(&env, &cfg).unwrap().as_deref(), Some("secret"));
    assert_eq!(token(&MapEnv::new(&[("CLAUDASH_TOKEN", "t")]), &cfg).unwrap().as_deref(), Some("t"));
    assert!(token(&MapEnv::new(&[]), &cfg).is_err());
    assert_eq!(token(&MapEnv::new(&[]), &RelayConfig::default()).unwrap(), None);
  }

  #[test]
  fn config_file() {
    let text = r#"
            server = "http://claudash:7700"
            owner = "ops/me"
            spool_max_mb = 64
            [[watch]]
            path = "~/runs/*/metrics.log"
            source = "train-seg"
            run = "{parent_dir}"
            format = "logfmt"
            level = { plain = "info" }
            allow_override = true
            start = "end"
            [[watch.extract]]
            regex = 'Epoch (?P<epoch>\d+)'
        "#;
    let c = RelayConfig::parse(text).unwrap();
    assert_eq!(c.server.as_deref(), Some("http://claudash:7700"));
    assert_eq!(c.watch[0].format, Format::Logfmt);
    assert_eq!(c.watch[0].start, StartAt::End);
    assert_eq!(c.watch[0].extract[0].regex, r"Epoch (?P<epoch>\d+)");
    let nested = RelayConfig::parse("[relay]\nserver = \"http://x\"\n[[relay.watch]]\npath = \"a\"\nsource = \"s\"\n").unwrap();
    assert_eq!(nested.watch.len(), 1);
    assert!(RelayConfig::parse("bogus = 1").is_err());
    assert!(RelayConfig::parse("server = \"a\"\n[relay]\nserver = \"b\"").is_err());
  }
}
