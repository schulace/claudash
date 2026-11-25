//! claudash server. Entry point: [`run`]. See `docs/design.md` §4 and §9–§12.

pub mod alerts;
pub mod api;
pub mod auth;
pub mod catalog;
pub mod clock;
pub mod config;
pub mod docs;
pub mod engine;
pub mod glob;
pub mod http;
pub mod instance;
pub mod interpret;
pub mod locks;
pub mod project_map;
pub mod projects;
pub mod runstate;
pub mod store;
pub mod ui;
pub mod ws;

use anyhow::Context;
use clap::{Args, Subcommand};
use clock::{Clock, SystemClock, dur_us, us};
use config::Config;
use claudash_proto::ResourceName;
use engine::{Engine, EngineConfig};
use instance::{Health, InstanceLock, LockInfo};
use std::net::SocketAddr;
use std::path::PathBuf;
use std::sync::Arc;
use std::time::{Duration, SystemTime};
use store::sqlite::SqliteStore;
use store::{Cutoffs, Store};
use tokio::sync::oneshot;
use tokio::task::JoinHandle;

#[derive(Subcommand)]
pub enum ServerCmd {
    /// Run the dashboard server.
    Serve(ServeArgs),
    /// Check that a server answers on /api/health (Docker healthcheck).
    Health(HealthArgs),
    /// Write a consistent snapshot of the database (SQLite `VACUUM INTO`).
    Backup(BackupArgs),
}

#[derive(Args)]
pub struct ServeArgs {
    /// Path to claudash.toml (default: ./claudash.toml if it exists).
    #[arg(long, env = "CLAUDASH_CONFIG")]
    pub config: Option<PathBuf>,
    /// Write the log to this file instead of stderr; the previous run's log
    /// is kept as `<file>.1`. For a server started by a scheduled task with
    /// no console (scripts/windows-service.sh).
    #[arg(long)]
    pub log_file: Option<PathBuf>,
}

#[derive(Args)]
pub struct HealthArgs {
    #[arg(long, default_value = "http://127.0.0.1:7700")]
    pub url: String,
}

#[derive(Args)]
pub struct BackupArgs {
    /// Destination file; must not exist.
    pub dest: PathBuf,
    #[arg(long, env = "CLAUDASH_CONFIG")]
    pub config: Option<PathBuf>,
}

pub async fn run(cmd: ServerCmd) -> anyhow::Result<()> {
    match cmd {
        ServerCmd::Serve(a) => serve(Config::load(a.config.as_deref())?).await,
        ServerCmd::Health(a) => health(&a.url).await,
        ServerCmd::Backup(a) => {
            let cfg = Config::load(a.config.as_deref())?;
            store::sqlite::backup_file(&cfg.db_path(), &a.dest).await?;
            eprintln!("claudash: wrote {}", a.dest.display());
            Ok(())
        }
    }
}

async fn health(url: &str) -> anyhow::Result<()> {
    let url = format!("{}/api/health", url.trim_end_matches('/'));
    let client = reqwest::Client::builder().timeout(Duration::from_secs(5)).build()?;
    let resp = client.get(&url).send().await.with_context(|| format!("no answer from {url}"))?;
    anyhow::ensure!(resp.status().is_success(), "{url}: HTTP {}", resp.status());
    let h: Health = resp.json().await.with_context(|| format!("{url} is not a claudash"))?;
    anyhow::ensure!(h.app == "claudash", "{url} is not a claudash");
    println!("ok: claudash {} (instance {}) at {}", h.version, h.instance_id, h.data_dir);
    Ok(())
}

/// `claudash serve`: run until Ctrl-C (or SIGTERM on Unix).
pub async fn serve(cfg: Config) -> anyhow::Result<()> {
    let tokens_path = cfg.data_dir.join("tokens.toml");
    let auth_disabled = cfg.auth.disabled;
    let server = Server::start(cfg, Arc::new(SystemClock)).await?;
    eprintln!("claudash: listening on {} (data in {})", server.addr, server.health.data_dir);
    let urls = reachable_urls(server.addr);
    eprintln!("claudash: open the dashboard at:");
    for (url, note) in &urls {
        eprintln!("  {url}{note}");
    }
    if server.addr.ip().is_loopback() {
        eprintln!("claudash: only this computer can reach it; for other computers set bind = \"0.0.0.0:{}\" (or CLAUDASH_BIND)", server.addr.port());
    }
    if auth_disabled {
        eprintln!("claudash: auth is disabled (allowed on loopback only)");
    } else {
        eprintln!("claudash: log in with the UI token: the `ui = ...` line in {}", tokens_path.display());
    }
    let base = server.public_url.clone().unwrap_or_else(|| urls[0].0.clone());
    let token = server.new_agent_token.clone().unwrap_or_else(|| "<agent token>".to_owned());
    eprintln!("claudash: for agents (MCP): {}", mcp_add_command(&base, &token));
    if server.new_agent_token.is_none() {
        eprintln!("  (the agent token is the `[[agent]] token = ...` line in {})", tokens_path.display());
    }
    shutdown_signal().await;
    eprintln!("claudash: shutting down");
    server.stop().await;
    Ok(())
}

/// The command that adds claudash to Claude Code as an MCP server.
pub fn mcp_add_command(base_url: &str, token: &str) -> String {
    format!(
        "claude mcp add --transport http claudash {}{} --header \"Authorization: Bearer {token}\"",
        base_url.trim_end_matches('/'),
        claudash_mcp::PATH
    )
}

/// The machine's main LAN address: the local end of a UDP socket "connected"
/// to a public address (connecting a UDP socket sends nothing).
fn primary_ip(v6: bool) -> Option<std::net::IpAddr> {
    let (bind, target) = if v6 { ("[::]:0", "[2001:db8::1]:80") } else { ("0.0.0.0:0", "192.0.2.1:80") };
    let s = std::net::UdpSocket::bind(bind).ok()?;
    s.connect(target).ok()?;
    let ip = s.local_addr().ok()?.ip();
    (!ip.is_unspecified() && !ip.is_loopback()).then_some(ip)
}

/// This machine's host name, from the environment or `/etc/hostname`.
pub fn hostname() -> Option<String> {
    ["HOSTNAME", "COMPUTERNAME"]
        .iter()
        .find_map(|k| std::env::var(k).ok())
        .or_else(|| std::fs::read_to_string("/etc/hostname").ok())
        .map(|h| h.trim().to_owned())
        .filter(|h| !h.is_empty())
}

fn url_for(ip: std::net::IpAddr, port: u16) -> String {
    match ip {
        std::net::IpAddr::V6(v6) => format!("http://[{v6}]:{port}"),
        v4 => format!("http://{v4}:{port}"),
    }
}

/// Where the dashboard can be opened, with a note per address.
pub fn reachable_urls(addr: SocketAddr) -> Vec<(String, &'static str)> {
    let port = addr.port();
    if !addr.ip().is_unspecified() {
        let note = if addr.ip().is_loopback() { "  (this computer)" } else { "" };
        return vec![(url_for(addr.ip(), port), note)];
    }
    let mut out = vec![(url_for(if addr.is_ipv4() { [127, 0, 0, 1].into() } else { std::net::Ipv6Addr::LOCALHOST.into() }, port), "  (this computer)")];
    if let Some(ip) = primary_ip(addr.is_ipv6()) {
        out.push((url_for(ip, port), "  (other computers on the network)"));
    }
    if let Some(h) = hostname() {
        out.push((format!("http://{h}:{port}"), "  (by name, if your network resolves it)"));
    }
    out
}

async fn shutdown_signal() {
    #[cfg(unix)]
    {
        let mut term = tokio::signal::unix::signal(tokio::signal::unix::SignalKind::terminate()).expect("SIGTERM handler");
        tokio::select! {
            _ = tokio::signal::ctrl_c() => {}
            _ = term.recv() => {}
        }
    }
    #[cfg(not(unix))]
    {
        let _ = tokio::signal::ctrl_c().await;
    }
}

/// A running server.
pub struct Server {
    pub addr: SocketAddr,
    pub engine: Arc<Engine>,
    pub health: Health,
    /// The tokens in effect (from `tokens.toml` and the config).
    pub tokens: auth::TokensFile,
    /// The agent token, if it was created by this start.
    pub new_agent_token: Option<String>,
    pub public_url: Option<String>,
    store: Arc<SqliteStore>,
    stop: oneshot::Sender<()>,
    http: JoinHandle<()>,
    background: Vec<JoinHandle<()>>,
    _lock: InstanceLock,
}

fn engine_config(cfg: &Config, rules: Vec<alerts::rules::Rule>) -> anyhow::Result<EngineConfig> {
    let mut resources = std::collections::BTreeMap::new();
    for (name, r) in &cfg.resources {
        let n = ResourceName::new(name.clone()).with_context(|| format!("[resources.{name}]"))?;
        resources.insert(n, r.capacity);
    }
    Ok(EngineConfig {
        defaults: runstate::Defaults { silent_after: cfg.runs.silent_after, expect: cfg.runs.expect },
        resources,
        rules,
        channels: cfg.channels.clone(),
        public_url: cfg.public_url.clone(),
        retry_delay: cfg.alerts.retry_delay,
        tick: cfg.runs.tick,
        queued_keepalive: cfg.runs.queued_keepalive,
    })
}

fn mtime(p: &std::path::Path) -> Option<SystemTime> {
    std::fs::metadata(p).and_then(|m| m.modified()).ok()
}

/// Reload `[[rules]]` when the file changes (polling works on every OS and
/// in Docker bind mounts).
fn watch_rules(engine: Arc<Engine>, path: PathBuf) -> JoinHandle<()> {
    tokio::spawn(async move {
        let mut last = mtime(&path);
        loop {
            tokio::time::sleep(Duration::from_secs(2)).await;
            let now = mtime(&path);
            if now == last {
                continue;
            }
            last = now;
            match alerts::load_rules_file(&path) {
                Ok(rules) => {
                    tracing::info!("alert rules reloaded from {} ({} rules)", path.display(), rules.len());
                    engine.set_alert_rules(rules).await;
                }
                Err(e) => tracing::error!("alert rules not reloaded, keeping the old ones: {e}"),
            }
        }
    })
}

fn retention(store: Arc<SqliteStore>, clock: Arc<dyn Clock>, cfg: config::RetentionConfig) -> JoinHandle<()> {
    tokio::spawn(async move {
        loop {
            tokio::time::sleep(cfg.interval.0.max(Duration::from_secs(1))).await;
            let now = us(clock.now());
            let cut = Cutoffs {
                points_us: now - dur_us(cfg.points),
                buckets_10s_us: now - dur_us(cfg.buckets_10s),
                buckets_1m_us: now - dur_us(cfg.buckets_1m),
            };
            loop {
                match store.retention_pass(cut, cfg.batch.max(1)).await {
                    Ok(0) => break,
                    Ok(n) => tracing::debug!("retention deleted {n} rows"),
                    Err(e) => {
                        tracing::warn!("retention: {e:#}");
                        break;
                    }
                }
                // Gentle on the disk between batches.
                tokio::time::sleep(Duration::from_millis(200)).await;
            }
        }
    })
}

impl Server {
    /// Lock the data dir, open the store, bind, and serve in the background.
    pub async fn start(cfg: Config, clock: Arc<dyn Clock>) -> anyhow::Result<Server> {
        cfg.check()?;
        let mut lock = InstanceLock::acquire(&cfg.data_dir)?;
        if cfg.bind.port() != 0
            && let Some(h) = instance::probe(instance::probe_addr(cfg.bind)).await
        {
            anyhow::bail!(
                "another claudash (instance {}, data dir {}) is already serving {}; stop it or choose another bind",
                h.instance_id,
                h.data_dir,
                cfg.bind
            );
        }
        let rules = alerts::load_rules_file(&cfg.rules_file()).map_err(anyhow::Error::msg)?;
        let store = Arc::new(SqliteStore::open(&cfg.db_path()).await?);
        let loaded = auth::Auth::load_or_create(&cfg)?;
        if let Some(path) = &loaded.created {
            eprintln!("claudash: created tokens in {}", path.display());
            eprintln!("  UI token (log in with it):  {}", loaded.tokens.ui);
            for t in &loaded.tokens.ingest {
                eprintln!("  ingest token (relays):      {}  sources {:?}", t.token, t.sources);
            }
        }
        let engine = Engine::start(store.clone() as Arc<dyn Store>, clock.clone(), engine_config(&cfg, rules)?).await?;
        let listener = tokio::net::TcpListener::bind(cfg.bind).await.with_context(|| format!("binding {}", cfg.bind))?;
        let addr = listener.local_addr()?;
        lock.write_info(&LockInfo {
            pid: std::process::id(),
            port: addr.port(),
            started: engine.info().started,
            version: engine.info().version.clone(),
            instance_id: engine.info().instance_id.clone(),
        })?;
        let data_dir = std::fs::canonicalize(&cfg.data_dir).unwrap_or(cfg.data_dir.clone());
        let health = Health {
            app: "claudash".into(),
            version: engine.info().version.clone(),
            instance_id: engine.info().instance_id.clone(),
            // Windows' canonical paths start with `\\?\`, which nobody wants to read.
            data_dir: data_dir.display().to_string().trim_start_matches(r"\\?\").to_owned(),
        };
        if let Some(t) = &loaded.new_agent
            && loaded.created.is_none()
        {
            eprintln!("claudash: added an agent token (for MCP) to {}", loaded.path.display());
            eprintln!("  agent token:                {t}");
        } else if let Some(t) = &loaded.new_agent {
            eprintln!("  agent token (MCP):          {t}");
        }
        let state = Arc::new(http::AppState {
            engine: engine.clone(),
            auth: Arc::new(loaded.auth),
            health: health.clone(),
            public_url: cfg.public_url.clone(),
        });
        let (stop, stopped) = oneshot::channel::<()>();
        let app = http::router(state);
        let http = tokio::spawn(async move {
            let r = axum::serve(listener, app.into_make_service_with_connect_info::<SocketAddr>())
                .with_graceful_shutdown(async move {
                    let _ = stopped.await;
                })
                .await;
            if let Err(e) = r {
                tracing::error!("http server: {e}");
            }
        });
        let background =
            vec![watch_rules(engine.clone(), cfg.rules_file()), retention(store.clone(), clock, cfg.retention.clone())];
        let new_agent_token = loaded.new_agent.clone();
        Ok(Server {
            addr,
            engine,
            health,
            tokens: loaded.tokens,
            new_agent_token,
            public_url: cfg.public_url.clone(),
            store,
            stop,
            http,
            background,
            _lock: lock,
        })
    }

    /// Stop serving and release the data dir.
    pub async fn stop(self) {
        let _ = self.stop.send(());
        for b in &self.background {
            b.abort();
        }
        // Open WebSockets don't end a graceful shutdown on their own.
        if tokio::time::timeout(Duration::from_secs(5), self.http).await.is_err() {
            tracing::warn!("http server did not stop in time");
        }
        drop(self.engine);
        self.store.close().await;
    }
}
