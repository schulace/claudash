//! Configuration (§12): `dash.toml` plus `DASH_<SECTION>__<KEY>` environment
//! variables, through figment. Secrets may be written as `env:NAME` or
//! `file:/path`.

use anyhow::Context;
use dash_proto::Duration;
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
    /// How often the state machine, lease expiry and alerts are re-checked.
    pub tick: Duration,
}

impl Default for RunsConfig {
    fn default() -> Self {
        Self { silent_after: Duration::from_secs(300), expect: Duration::from_secs(120), tick: Duration::from_secs(1) }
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

#[derive(Debug, Clone, Deserialize)]
#[serde(default)]
pub struct AlertsConfig {
    /// `[[rules]]` file, reloaded when it changes. Default:
    /// `<data_dir>/rules.toml`; if that doesn't exist, the default rules.
    pub rules_file: Option<PathBuf>,
    /// Delay before the first retry; doubles for each of the 3 retries.
    pub retry_delay: Duration,
}

impl Default for AlertsConfig {
    fn default() -> Self {
        Self { rules_file: None, retry_delay: Duration::from_secs(1) }
    }
}

#[derive(Debug, Clone, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct ResourceConfig {
    #[serde(default = "one")]
    pub capacity: u32,
}

fn one() -> u32 {
    1
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Default, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum WebhookTemplate {
    #[default]
    Json,
    Slack,
    Discord,
    /// `body` with `{rule}`, `{run}`, `{state}`, `{message}`, `{url}`,
    /// `{priority}` replaced (JSON-escaped).
    Custom,
}

#[derive(Debug, Clone, Deserialize)]
#[serde(tag = "type", rename_all = "snake_case", deny_unknown_fields)]
pub enum ChannelConfig {
    /// `url` is the topic URL, e.g. `https://ntfy.sh/my-topic`.
    Ntfy {
        url: String,
        token: Option<Secret>,
        #[serde(default)]
        tags: Vec<String>,
    },
    Webhook {
        url: Secret,
        #[serde(default)]
        template: WebhookTemplate,
        body: Option<String>,
        #[serde(default)]
        headers: BTreeMap<String, Secret>,
    },
}

#[derive(Debug, Clone, Deserialize)]
#[serde(default)]
pub struct Config {
    pub bind: SocketAddr,
    pub data_dir: PathBuf,
    /// Base URL of the dashboard, for links in notifications.
    pub public_url: Option<String>,
    pub auth: AuthConfig,
    pub runs: RunsConfig,
    pub retention: RetentionConfig,
    pub alerts: AlertsConfig,
    pub resources: BTreeMap<String, ResourceConfig>,
    pub channels: BTreeMap<String, ChannelConfig>,
}

impl Default for Config {
    fn default() -> Self {
        Self {
            bind: SocketAddr::from(([127, 0, 0, 1], 7700)),
            data_dir: PathBuf::from("./data"),
            public_url: None,
            auth: AuthConfig::default(),
            runs: RunsConfig::default(),
            retention: RetentionConfig::default(),
            alerts: AlertsConfig::default(),
            resources: BTreeMap::new(),
            channels: BTreeMap::new(),
        }
    }
}

/// Environment variables starting with `DASH_` that aren't config.
const NOT_CONFIG_ENV: [&str; 6] = ["config", "log", "owner", "relay", "run", "url"];

impl Config {
    /// Load from `path` (or `./dash.toml` if it exists) and the environment.
    pub fn load(path: Option<&Path>) -> anyhow::Result<Config> {
        let mut fig = Figment::new();
        match path {
            Some(p) => {
                anyhow::ensure!(p.exists(), "config file {} not found", p.display());
                fig = fig.merge(Toml::file(p));
            }
            None if Path::new("dash.toml").exists() => fig = fig.merge(Toml::file("dash.toml")),
            None => {}
        }
        fig = fig.merge(Env::prefixed("DASH_").split("__").ignore(&NOT_CONFIG_ENV));
        let cfg: Config = fig.extract().context("invalid configuration")?;
        Ok(cfg)
    }

    pub fn rules_file(&self) -> PathBuf {
        self.alerts.rules_file.clone().unwrap_or_else(|| self.data_dir.join("rules.toml"))
    }

    pub fn db_path(&self) -> PathBuf {
        self.data_dir.join("dash.db")
    }

    pub fn check(&self) -> anyhow::Result<()> {
        if self.auth.disabled && !self.bind.ip().is_loopback() {
            anyhow::bail!(
                "auth.disabled = true is only allowed on a loopback bind; {} is reachable from other machines",
                self.bind
            );
        }
        for name in self.channels.keys() {
            anyhow::ensure!(name != "browser", "channel name \"browser\" is built in");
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
                [channels.phone]
                type = "ntfy"
                url = "https://ntfy.sh/t"
                [channels.hook]
                type = "webhook"
                url = "https://example.com/x"
                template = "slack"
                "#,
            ))
            .extract()
            .unwrap();
        assert_eq!(c.bind.port(), 8800);
        assert_eq!(c.runs.silent_after, Duration::from_secs(600));
        assert_eq!(c.runs.expect, Duration::from_secs(120));
        assert_eq!(c.resources["gpu0"].capacity, 2);
        assert!(matches!(c.channels["hook"], ChannelConfig::Webhook { template: WebhookTemplate::Slack, .. }));
        assert!(c.check().is_ok());
        let mut c = c;
        c.auth.disabled = true;
        assert!(c.check().is_err(), "auth.disabled on 0.0.0.0");
    }

    #[test]
    fn secrets() {
        assert_eq!(Secret::resolve("plain").unwrap().expose(), "plain");
        // PATH exists everywhere.
        assert!(Secret::resolve("env:PATH").is_ok());
        assert!(Secret::resolve("env:DASH_TEST_DOES_NOT_EXIST_12345").is_err());
        let dir = tempfile::tempdir().unwrap();
        let p = dir.path().join("s");
        std::fs::write(&p, "hunter2\n").unwrap();
        assert_eq!(Secret::resolve(&format!("file:{}", p.display())).unwrap().expose(), "hunter2");
        assert_eq!(format!("{:?}", Secret("x".into())), "Secret(***)");
    }
}
