//! Configuration (§12): `claudash.toml` plus `CLAUDASH_<SECTION>__<KEY>` environment
//! variables, through figment. Secrets may be written as `env:NAME` or
//! `file:/path`.

use anyhow::Context;
use claudash_proto::{Duration, api::LockScope};
use figment::Figment;
use figment::providers::{Env, Format, Toml};
use serde::{Deserialize, Deserializer};
use std::collections::BTreeMap;
use std::fmt;
use std::net::SocketAddr;
use std::path::{Path, PathBuf};

/// A secret value, resolved when the config is loaded: `env:NAME` reads an
/// environment variable, `file:/path` reads a file (trimmed), anything else
/// is the value itself.
#[derive(Clone, PartialEq, Eq)]
pub struct Secret(pub String);

impl Secret {
  pub fn resolve(raw: &str) -> Result<Secret, String> {
    if let Some(name) = raw.strip_prefix("env:") {
      std::env::var(name).map(Secret).map_err(|_| format!("environment variable {name} is not set"))
    } else if let Some(path) = raw.strip_prefix("file:") {
      std::fs::read_to_string(path).map(|s| Secret(s.trim().to_owned())).map_err(|e| format!("reading {path}: {e}"))
    } else {
      Ok(Secret(raw.to_owned()))
    }
  }
  pub fn expose(&self) -> &str {
    &self.0
  }
}

impl fmt::Debug for Secret {
  fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
    f.write_str("Secret(***)")
  }
}

impl<'de> Deserialize<'de> for Secret {
  fn deserialize<D: Deserializer<'de>>(d: D) -> Result<Self, D::Error> {
    let raw = String::deserialize(d)?;
    Secret::resolve(&raw).map_err(serde::de::Error::custom)
  }
}

#[derive(Debug, Clone, Default, Deserialize)]
#[serde(default)]
pub struct AuthConfig {
  /// No auth at all. Only allowed when binding to a loopback address.
  pub disabled: bool,
  /// Overrides the UI token in `tokens.toml`.
  pub ui_token: Option<Secret>,
  /// Extra ingest tokens, in addition to those in `tokens.toml`.
  pub ingest_tokens: Vec<IngestTokenConfig>,
  /// Extra agent tokens (`/mcp`), in addition to those in `tokens.toml`.
  pub agent_tokens: Vec<AgentTokenConfig>,
}

#[derive(Debug, Clone, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct AgentTokenConfig {
  pub token: Secret,
}

#[derive(Debug, Clone, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct IngestTokenConfig {
  pub token: Secret,
  /// Source globs this token may write. Default: all.
  #[serde(default = "all_sources")]
  pub sources: Vec<String>,
}

pub fn all_sources() -> Vec<String> {
  vec!["*".to_owned()]
}

#[derive(Debug, Clone, Deserialize)]
#[serde(default)]
pub struct RunsConfig {
  pub silent_after: Duration,
  pub expect: Duration,
  /// How often the state machine, lease expiry are re-checked.
  pub tick: Duration,
  /// How often a waiting `acquire` renews its queued request, which keeps
  /// the waiting holder from going `lost`.
  pub queued_keepalive: Duration,
}

impl Default for RunsConfig {
  fn default() -> Self {
    Self {
      silent_after: Duration::from_secs(300),
      expect: Duration::from_secs(120),
      tick: Duration::from_secs(1),
      queued_keepalive: Duration::from_secs(30),
    }
  }
}

#[derive(Debug, Clone, Deserialize)]
#[serde(default)]
pub struct RetentionConfig {
  pub points: Duration,
  pub buckets_10s: Duration,
  pub buckets_1m: Duration,
  /// How often the retention task runs.
  pub interval: Duration,
  /// Rows deleted per statement.
  pub batch: u32,
}

const DAY: u64 = 86_400;

impl Default for RetentionConfig {
  fn default() -> Self {
    Self {
      points: Duration::from_secs(30 * DAY),
      buckets_10s: Duration::from_secs(30 * DAY),
      buckets_1m: Duration::from_secs(180 * DAY),
      interval: Duration::from_secs(600),
      batch: 2000,
    }
  }
}

#[derive(Debug, Clone, Default, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct ResourceConfig {
  #[serde(default = "one")]
  pub capacity: u32,
  /// The nature of the resource: `scope = "global"` (the default, what a
  /// config entry meant before scopes existed) declares a global
  /// resource, so machine-scope acquires of that name are promoted to
  /// global; a machine scope with a `host` declares that host's instance.
  #[serde(default, deserialize_with = "scope_toml")]
  pub scope: LockScope,
}

/// `LockScope` in TOML. Internally tagged enums reject the bare-string
/// form, but `scope = "global"` is the one spelling worth having.
fn scope_toml<'de, D: Deserializer<'de>>(d: D) -> Result<LockScope, D::Error> {
  #[derive(Deserialize)]
  #[serde(untagged)]
  enum Repr {
    Tagged(LockScope),
    Bare(String),
  }
  match Repr::deserialize(d)? {
    Repr::Tagged(s) => Ok(s),
    Repr::Bare(name) if name == "global" => Ok(LockScope::Global),
    Repr::Bare(name) => Err(serde::de::Error::custom(format!(
      "scope {name:?} names no machine; a machine scope needs a host: \"machine\" is only valid as [resources.X.scope] scope = \"machine\" with host = \"...\""
    ))),
  }
}

fn one() -> u32 {
  1
}

#[derive(Debug, Clone, Deserialize)]
#[serde(default)]
pub struct Config {
  pub bind: SocketAddr,
  pub data_dir: PathBuf,
  /// Base URL of the dashboard, for links in MCP answers and to tell HTTPS.
  pub public_url: Option<String>,
  /// A Vite dev server (`bun run dev` in web/, e.g. `http://127.0.0.1:5173`)
  /// to serve instead of the embedded UI to logged-in browsers while it runs.
  pub ui_dev: Option<String>,
  pub auth: AuthConfig,
  pub runs: RunsConfig,
  pub retention: RetentionConfig,
  pub resources: BTreeMap<String, ResourceConfig>,
  pub links: LinksConfig,
}

/// `[links]`: where agent session links (`attrs.session_url`) may point.
#[derive(Debug, Clone, Default, Deserialize)]
#[serde(default)]
pub struct LinksConfig {
  /// Hosts (and their subdomains) the UI opens without asking. Unset: the
  /// major AI providers ([`claudash_proto::api::DEFAULT_LINK_HOSTS`]).
  /// Hosts added from the UI come on top.
  pub allowed_hosts: Option<Vec<String>>,
  /// URL schemes a desktop-app link (`attrs.app_url`) may use. Unset:
  /// [`claudash_proto::api::DEFAULT_APP_SCHEMES`].
  pub app_schemes: Option<Vec<String>>,
}

impl LinksConfig {
  /// The configured app link schemes, lowercase, without `:` or `://`.
  pub fn app_schemes(&self) -> Vec<String> {
    let given = self.app_schemes.clone().unwrap_or_else(|| claudash_proto::api::DEFAULT_APP_SCHEMES.map(str::to_owned).to_vec());
    let clean = given.iter().map(|s| s.trim().trim_end_matches("://").trim_end_matches(':').to_ascii_lowercase());
    // `javascript:`, `file:` and web schemes are never app links.
    let ok = |s: &String| {
      !s.is_empty()
        && s.chars().all(|c| c.is_ascii_alphanumeric() || "+-.".contains(c))
        && !["javascript", "data", "vbscript", "file", "http", "https"].contains(&s.as_str())
    };
    clean.filter(ok).collect()
  }

  /// The configured hosts, normalized (invalid entries dropped).
  pub fn hosts(&self) -> Vec<String> {
    let given = self.allowed_hosts.clone().unwrap_or_else(|| claudash_proto::api::DEFAULT_LINK_HOSTS.map(str::to_owned).to_vec());
    let mut hosts: Vec<String> = given.iter().filter_map(|h| claudash_proto::api::normalize_link_host(h)).collect();
    hosts.dedup();
    hosts
  }
}

impl Default for Config {
  fn default() -> Self {
    Self {
      bind: SocketAddr::from(([127, 0, 0, 1], 7700)),
      data_dir: PathBuf::from("./data"),
      public_url: None,
      ui_dev: None,
      auth: AuthConfig::default(),
      runs: RunsConfig::default(),
      retention: RetentionConfig::default(),
      resources: BTreeMap::new(),
      links: LinksConfig::default(),
    }
  }
}

/// Environment variables starting with `CLAUDASH_` that aren't config.
/// Figment matches whole keys after the prefix (lowercased), so each one is
/// listed: `relay` doesn't cover `relay_state`.
const NOT_CONFIG_ENV: [&str; 10] =
  ["config", "log", "owner", "relay", "run", "url", "token", "relay_state", "relay_config", "ingest_token"];

impl Config {
  /// Load from `path` (or `./claudash.toml` if it exists) and the environment.
  pub fn load(path: Option<&Path>) -> anyhow::Result<Config> {
    let cfg: Config = Self::figment(path)?.extract().context("invalid configuration")?;
    Ok(cfg)
  }

  fn figment(path: Option<&Path>) -> anyhow::Result<Figment> {
    let mut fig = Figment::new();
    match path {
      Some(p) => {
        anyhow::ensure!(p.exists(), "config file {} not found", p.display());
        fig = fig.merge(Toml::file(p));
      }
      None if Path::new("claudash.toml").exists() => fig = fig.merge(Toml::file("claudash.toml")),
      None => {}
    }
    fig = fig.merge(Env::prefixed("CLAUDASH_").split("__").ignore(&NOT_CONFIG_ENV));
    Ok(fig)
  }

  pub fn db_path(&self) -> PathBuf {
    self.data_dir.join("claudash.db")
  }

  pub fn check(&self) -> anyhow::Result<()> {
    if self.auth.disabled && !self.bind.ip().is_loopback() {
      anyhow::bail!(
        "auth.disabled = true is only allowed when bind is a loopback address, but bind = \"{bind}\" is reachable \
                 from other machines.\n\
                 Fix one of:\n  \
                 - keep remote access and turn auth back on: remove `disabled = true` from [auth] in claudash.toml \
                 (or set CLAUDASH_AUTH__DISABLED=false), then log in with the UI token from {tokens}\n  \
                 - keep auth off and serve only this machine: set bind = \"127.0.0.1:{port}\" (or CLAUDASH_BIND=127.0.0.1:{port})",
        bind = self.bind,
        port = self.bind.port(),
        tokens = self.data_dir.join("tokens.toml").display(),
      );
    }
    let min = crate::auth::MIN_TOKEN_LEN;
    let tokens = (self.auth.ui_token.iter().map(|t| ("auth.ui_token", t)))
      .chain(self.auth.ingest_tokens.iter().map(|t| ("auth.ingest_tokens", &t.token)))
      .chain(self.auth.agent_tokens.iter().map(|t| ("auth.agent_tokens", &t.token)));
    for (key, t) in tokens {
      anyhow::ensure!(
        t.expose().len() >= min,
        "{key}: a token set in config must be at least {min} characters, so it can't be guessed; \
                 remove it to use the generated one in tokens.toml"
      );
    }
    Ok(())
  }
}

#[cfg(test)]
mod tests {
  use super::*;

  #[test]
  fn defaults_and_toml() {
    let c = Config::default();
    assert_eq!(c.bind.port(), 7700);
    let c: Config = Figment::new()
      .merge(Toml::string(
        r#"
                bind = "0.0.0.0:8800"
                data_dir = "/data"
                [runs]
                silent_after = "10m"
                [resources.gpu0]
                capacity = 2
                [resources.nas]
                scope = "global"
                [resources.gpu1.scope]
                scope = "machine"
                host = "chef"
                "#,
      ))
      .extract()
      .unwrap();
    assert_eq!(c.bind.port(), 8800);
    assert_eq!(c.runs.silent_after, Duration::from_secs(600));
    assert_eq!(c.runs.expect, Duration::from_secs(120));
    assert_eq!(c.resources["gpu0"].capacity, 2);
    assert_eq!(c.resources["gpu0"].scope, LockScope::Global, "the default");
    assert_eq!(c.resources["nas"].scope, LockScope::Global);
    assert_eq!(c.resources["gpu1"].scope, LockScope::Machine { host: "chef".into() });
    let e: Result<Config, _> = Figment::new()
      .merge(Toml::string(
        r#"
                data_dir = "/data"
                [resources.gpu0]
                scope = "machine"
                "#,
      ))
      .extract();
    assert!(e.unwrap_err().to_string().contains("names no machine"), "bare machine scope names no host");
    assert!(c.check().is_ok());
    let mut c = c;
    c.auth.disabled = true;
    let e = c.check().unwrap_err().to_string();
    assert!(e.contains("CLAUDASH_BIND=127.0.0.1:8800") && e.contains("CLAUDASH_AUTH__DISABLED=false") && e.contains("tokens.toml"), "{e}");
  }

  #[test]
  #[allow(clippy::result_large_err)] // figment::Jail's own error type
  fn env_maps_to_config_and_relay_variables_are_ignored() {
    figment::Jail::expect_with(|jail| {
      jail.set_env("CLAUDASH_BIND", "0.0.0.0:7700");
      jail.set_env("CLAUDASH_DATA_DIR", "/data");
      jail.set_env("CLAUDASH_RUNS__SILENT_AFTER", "10m");
      jail.set_env("CLAUDASH_AUTH__UI_TOKEN", "from-env");
      // The relay's variables, set in the same shell or container.
      let relay_vars = [
        "CLAUDASH_TOKEN",
        "CLAUDASH_RELAY",
        "CLAUDASH_RELAY_STATE",
        "CLAUDASH_RELAY_CONFIG",
        "CLAUDASH_INGEST_TOKEN",
        "CLAUDASH_OWNER",
        "CLAUDASH_RUN",
        "CLAUDASH_URL",
        "CLAUDASH_LOG",
        "CLAUDASH_CONFIG",
      ];
      for k in relay_vars {
        jail.set_env(k, "x/y");
      }
      let fig = Config::figment(None).map_err(|e| e.to_string())?;
      for k in ["token", "relay_state", "relay_config", "ingest_token", "relay", "owner"] {
        assert!(fig.find_value(k).is_err(), "{k} should be ignored");
      }
      let c: Config = fig.extract()?;
      assert_eq!(c.bind, "0.0.0.0:7700".parse::<SocketAddr>().unwrap());
      assert_eq!(c.data_dir, PathBuf::from("/data"));
      assert_eq!(c.runs.silent_after, Duration::from_secs(600));
      assert_eq!(c.auth.ui_token.as_ref().unwrap().expose(), "from-env");
      Ok(())
    });
  }

  #[test]
  fn secrets() {
    let mut c = Config::default();
    c.auth.ui_token = Some(Secret("short".into()));
    assert!(c.check().unwrap_err().to_string().contains("auth.ui_token"));
    c.auth.ui_token = Some(Secret("x".repeat(crate::auth::MIN_TOKEN_LEN)));
    c.check().unwrap();
    assert_eq!(Secret::resolve("plain").unwrap().expose(), "plain");
    // PATH exists everywhere.
    assert!(Secret::resolve("env:PATH").is_ok());
    assert!(Secret::resolve("env:CLAUDASH_TEST_DOES_NOT_EXIST_12345").is_err());
    let dir = tempfile::tempdir().unwrap();
    let p = dir.path().join("s");
    std::fs::write(&p, "hunter2\n").unwrap();
    assert_eq!(Secret::resolve(&format!("file:{}", p.display())).unwrap().expose(), "hunter2");
    assert_eq!(format!("{:?}", Secret("x".into())), "Secret(***)");
  }
}
