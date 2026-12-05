//! The engine: one writer task that owns the in-memory state (runs, series,
//! leases, alerts, field catalog), turns messages and commands into store
//! ops, commits them in batched transactions, and then broadcasts what
//! changed, tagged with the store version of that commit.
//!
//! Readers never go through the writer: queries read the store directly,
//! in a transaction that also reads the version. A watcher subscribes to
//! the broadcast *before* running its query and then forwards only commits
//! newer than the version its reply reflects, so nothing is missed or
//! repeated between the reply and the updates.

mod core;

use crate::alerts::rules::Rule;
use crate::clock::Clock;
use crate::config::ChannelConfig;
use crate::glob::Glob;
use crate::project_map::ProjectMap;
use crate::runstate::Defaults;
use crate::store::Store;
use claudash_proto::api::{
  AlertRuleView, ApiError, Command, ErrorCode, EventView, FieldInfo, LeaseView, LinkHost, MuteTarget, MuteView, Reply, ResourceView, RunId,
  RunSummary, SeriesData, SeriesInfo, ServerInfo, ServerSettings,
};
use claudash_proto::ingest::Batch;
use claudash_proto::rules::{View, ViewScope};
use claudash_proto::{Duration, PROTOCOL_VERSION, ResourceName, RunRef};
use jiff::Timestamp;
use std::collections::BTreeMap;
use std::sync::{Arc, RwLock};
use tokio::sync::{broadcast, mpsc, oneshot};

/// One thing that changed in a commit.
#[derive(Debug, Clone)]
pub enum Change {
  /// A run's new summary, with its owner chain (nearest first) so
  /// `descendants_of` watchers can match without a query.
  Run {
    summary: RunSummary,
    ancestors: Vec<RunRef>,
  },
  RunRemoved {
    id: RunId,
    run: RunRef,
  },
  SeriesAdded(SeriesInfo),
  /// New raw points of one series.
  Points(SeriesData),
  /// A new event, with what cross-run event watchers filter on.
  Event {
    view: EventView,
    project: Option<String>,
    archived: bool,
    ancestors: Vec<RunRef>,
  },
  Alert(claudash_proto::api::AlertView),
  Resource(ResourceView),
  Lease(LeaseView),
  Field(FieldInfo),
  View(View),
  ViewDeleted(ViewScope),
  Mute(MuteView),
  Unmuted(MuteTarget),
  Project(claudash_proto::api::ProjectInfo),
  LinkHosts(Vec<LinkHost>),
  Settings(ServerSettings),
}

/// Everything one transaction changed.
#[derive(Debug)]
pub struct Commit {
  pub version: u64,
  pub changes: Vec<Change>,
}

pub type Bus = broadcast::Sender<Arc<Commit>>;

pub fn api_error(code: ErrorCode, message: impl Into<String>) -> ApiError {
  ApiError { code, message: message.into() }
}

pub type ApiResult = Result<Reply, ApiError>;

enum Msg {
  Ingest {
    batch: Batch,
    scope: Option<Vec<Glob>>,
    reply: oneshot::Sender<ApiResult>,
  },
  Command {
    cmd: Command,
    reply: oneshot::Sender<ApiResult>,
  },
  Tick {
    done: Option<oneshot::Sender<()>>,
  },
  SetRules {
    rules: Vec<Rule>,
    done: oneshot::Sender<()>,
  },
  /// Recorded on a run: a notification failed, and so on.
  RecordEvent {
    run: RunId,
    level: claudash_proto::ingest::Level,
    name: String,
    msg: String,
  },
  Audit {
    target: crate::api::AuditTarget,
    msg: String,
    attrs: serde_json::Map<String, serde_json::Value>,
    done: oneshot::Sender<()>,
  },
}

/// What the engine needs from the config.
#[derive(Debug, Clone)]
pub struct EngineConfig {
  pub defaults: Defaults,
  pub resources: BTreeMap<ResourceName, u32>,
  pub rules: Vec<Rule>,
  pub channels: BTreeMap<String, ChannelConfig>,
  pub public_url: Option<String>,
  pub retry_delay: Duration,
  /// Interval of the state/lease/alert re-check. Zero: no automatic tick
  /// (tests call [`Engine::tick`]).
  pub tick: Duration,
  /// See `RunsConfig::queued_keepalive`.
  pub queued_keepalive: Duration,
  /// `[links] allowed_hosts` (normalized).
  pub link_hosts: Vec<String>,
  /// `[links] app_schemes` (cleaned).
  pub app_schemes: Vec<String>,
}

impl EngineConfig {
  /// Channel names that notify the browser: `browser` and channels of
  /// type browser.
  pub fn browser_channels(&self) -> Vec<String> {
    std::iter::once(crate::alerts::channels::BROWSER.to_owned())
      .chain(self.channels.iter().filter(|(_, c)| matches!(c, ChannelConfig::Browser)).map(|(n, _)| n.clone()))
      .collect()
  }

  fn rule_views(&self, rules: &[Rule]) -> Vec<AlertRuleView> {
    let browser = self.browser_channels();
    rules.iter().map(|r| crate::alerts::rules::rule_view(r, &browser)).collect()
  }
}

impl Default for EngineConfig {
  fn default() -> Self {
    Self {
      defaults: Defaults::default(),
      resources: BTreeMap::new(),
      rules: crate::alerts::rules::default_rules(),
      channels: BTreeMap::new(),
      public_url: None,
      retry_delay: Duration::from_secs(1),
      tick: Duration::from_secs(1),
      queued_keepalive: Duration::from_secs(30),
      link_hosts: crate::config::LinksConfig::default().hosts(),
      app_schemes: crate::config::LinksConfig::default().app_schemes(),
    }
  }
}

/// Rows of one purge statement.
pub const PURGE_BATCH: u32 = 2000;
/// Pause between purge statements, to go easy on the disk.
pub const PURGE_PAUSE: std::time::Duration = std::time::Duration::from_millis(100);

/// Deletes deleted runs' series, points, buckets and events in small batches.
async fn purge_task(store: Arc<dyn Store>, mut rx: mpsc::UnboundedReceiver<RunId>) {
  while let Some(id) = rx.recv().await {
    loop {
      match store.purge_run(id, PURGE_BATCH).await {
        Ok(0) => break,
        Ok(_) => tokio::time::sleep(PURGE_PAUSE).await,
        Err(e) => {
          tracing::warn!("purging deleted run {id}: {e:#}");
          break;
        }
      }
    }
  }
}

pub struct Engine {
  store: Arc<dyn Store>,
  tx: mpsc::Sender<Msg>,
  bus: Bus,
  clock: Arc<dyn Clock>,
  info: ServerInfo,
  cfg: EngineConfig,
  /// The alert rules in effect, for `Query::AlertRules`.
  rules: RwLock<Vec<AlertRuleView>>,
  /// Written by the writer task; read to resolve old project ids in queries.
  project_map: Arc<RwLock<ProjectMap>>,
  /// Link hosts added from the UI (`Command::SetLinkHost`); the writer
  /// task changes it, queries read it.
  added_link_hosts: Arc<RwLock<Vec<String>>>,
  /// Server-wide settings (`Command::PutSettings`); the writer task
  /// changes them, queries read them.
  settings: Arc<RwLock<ServerSettings>>,
}

/// The link allowlist: the config's hosts, then the ones added from the UI.
pub fn link_hosts(config: &[String], added: &[String]) -> Vec<LinkHost> {
  let builtin = config.iter().map(|h| LinkHost { host: h.clone(), builtin: true });
  builtin.chain(added.iter().filter(|h| !config.contains(h)).map(|h| LinkHost { host: h.clone(), builtin: false })).collect()
}

const QUEUE: usize = 1024;
const BUS: usize = 1024;

impl Engine {
  /// Load the stored state and start the writer task.
  pub async fn start(store: Arc<dyn Store>, clock: Arc<dyn Clock>, cfg: EngineConfig) -> anyhow::Result<Arc<Engine>> {
    let loaded = store.load().await?;
    let info = ServerInfo {
      version: env!("CARGO_PKG_VERSION").to_owned(),
      protocol: PROTOCOL_VERSION,
      instance_id: loaded.instance_id.clone(),
      started: clock.now(),
      host: crate::hostname(),
      app_schemes: cfg.app_schemes.clone(),
    };
    let (tx, rx) = mpsc::channel(QUEUE);
    let (bus, _) = broadcast::channel(BUS);
    let (purge, purge_rx) = mpsc::unbounded_channel();
    let project_map = Arc::new(RwLock::new(ProjectMap::default()));
    // Leftovers of runs deleted before a restart.
    for id in store.orphan_run_ids().await.unwrap_or_default() {
      let _ = purge.send(id);
    }
    tokio::spawn(purge_task(store.clone(), purge_rx));
    let core = core::Core::new(store.clone(), clock.clone(), cfg.clone(), loaded, tx.downgrade(), purge, project_map.clone());
    let added_link_hosts = core.added_link_hosts.clone();
    let settings = core.settings.clone();
    tokio::spawn(core::run(core, rx, bus.clone(), cfg.tick));
    let rules = RwLock::new(cfg.rule_views(&cfg.rules));
    let engine = Arc::new(Engine { store, tx, bus, clock, info, cfg, rules, project_map, added_link_hosts, settings });
    // Persist config-declared resources and settle states once.
    engine.tick().await;
    Ok(engine)
  }

  pub fn store(&self) -> &Arc<dyn Store> {
    &self.store
  }

  pub fn now(&self) -> Timestamp {
    self.clock.now()
  }

  pub fn info(&self) -> &ServerInfo {
    &self.info
  }

  /// The link allowlist in effect.
  pub fn link_hosts(&self) -> Vec<LinkHost> {
    link_hosts(&self.cfg.link_hosts, &self.added_link_hosts.read().unwrap_or_else(|e| e.into_inner()))
  }

  /// The server-wide settings in effect.
  pub fn settings(&self) -> ServerSettings {
    self.settings.read().unwrap_or_else(|e| e.into_inner()).clone()
  }

  /// How often a waiting `acquire` renews its queued request.
  pub fn queued_keepalive(&self) -> Duration {
    self.cfg.queued_keepalive
  }

  /// The current id of a project (an old id merged into another resolves to it).
  pub fn canonical_project(&self, id: &str) -> String {
    self.project_map.read().unwrap_or_else(|e| e.into_inner()).canonical(id)
  }

  pub fn subscribe(&self) -> broadcast::Receiver<Arc<Commit>> {
    self.bus.subscribe()
  }

  async fn call(&self, make: impl FnOnce(oneshot::Sender<ApiResult>) -> Msg) -> ApiResult {
    let (reply, rx) = oneshot::channel();
    self.tx.send(make(reply)).await.map_err(|_| api_error(ErrorCode::Internal, "server is shutting down"))?;
    rx.await.map_err(|_| api_error(ErrorCode::Internal, "server is shutting down"))?
  }

  /// `Command::Ingest`. `scope`: the source globs the caller may write
  /// (`None`: any).
  pub async fn ingest(&self, batch: Batch, scope: Option<Vec<Glob>>) -> ApiResult {
    self.call(|reply| Msg::Ingest { batch, scope, reply }).await
  }

  /// Any command but `Ingest` and the attr index commands.
  pub async fn command(&self, cmd: Command) -> ApiResult {
    self.call(|reply| Msg::Command { cmd, reply }).await
  }

  /// Re-check states, leases and alerts now, and wait until it's committed.
  pub async fn tick(&self) {
    let (done, rx) = oneshot::channel();
    if self.tx.send(Msg::Tick { done: Some(done) }).await.is_ok() {
      let _ = rx.await;
    }
  }

  /// Record an `audit` event and wait until it's stored.
  pub async fn audit(&self, target: crate::api::AuditTarget, msg: String, attrs: serde_json::Map<String, serde_json::Value>) {
    let (done, rx) = oneshot::channel();
    if self.tx.send(Msg::Audit { target, msg, attrs, done }).await.is_ok() {
      let _ = rx.await;
    }
  }

  pub fn alert_rules(&self) -> Vec<AlertRuleView> {
    self.rules.read().unwrap().clone()
  }

  pub async fn set_alert_rules(&self, rules: Vec<Rule>) {
    *self.rules.write().unwrap() = self.cfg.rule_views(&rules);
    let (done, rx) = oneshot::channel();
    if self.tx.send(Msg::SetRules { rules, done }).await.is_ok() {
      let _ = rx.await;
    }
  }
}
