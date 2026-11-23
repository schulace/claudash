//! What every command needs: config, state dir, server, token; plus the
//! daemon-is-running check and the hook/send queue directory.

use crate::GlobalOpts;
use crate::client::Client;
use crate::config::{self, Env, RelayConfig};
use crate::ident;
use crate::input::ErrorReporter;
use crate::ship::Pipeline;
use crate::spool::Spool;
use anyhow::Context as _;
use claudash_proto::ingest::{Body, Level, Message};
use claudash_proto::RunRef;
use std::fs::{self, File, TryLockError};
use std::path::{Path, PathBuf};
use std::sync::Arc;
use std::time::{Duration, SystemTime, UNIX_EPOCH};
use tokio::sync::watch;
use tokio::task::JoinHandle;

pub struct Ctx {
    pub cfg: RelayConfig,
    pub config_path: PathBuf,
    pub state_dir: PathBuf,
    pub server: String,
    pub token: Option<String>,
}

impl Ctx {
    pub fn load(g: &GlobalOpts, env: &dyn Env) -> anyhow::Result<Self> {
        let config_path = config::config_path(g.config.as_deref(), env);
        let cfg = RelayConfig::load(&config_path)?;
        let state_dir = config::state_dir(g.state_dir.as_deref(), env, &cfg);
        let server = config::server_url(g.server.as_deref(), env, &cfg);
        let token = config::token(env, &cfg)?;
        Ok(Self { cfg, config_path, state_dir, server, token })
    }

    pub fn client(&self) -> anyhow::Result<Client> {
        Client::new(&self.server, self.token.clone())
    }

    pub fn spool_max(&self) -> u64 {
        self.cfg.spool_max_mb.unwrap_or(config::DEFAULT_SPOOL_MAX_MB) * 1024 * 1024
    }

    pub fn relay_id(&self) -> anyhow::Result<String> {
        ident::relay_id(&self.state_dir)
    }

    pub fn lock_path(&self) -> PathBuf {
        self.state_dir.join("relay.lock")
    }

    pub fn queue_dir(&self) -> PathBuf {
        self.state_dir.join("queue")
    }

    pub fn spools_dir(&self) -> PathBuf {
        self.state_dir.join("spools")
    }

    /// Whether a daemon holds `relay.lock` in this state dir.
    pub fn daemon_running(&self) -> bool {
        daemon_running(&self.lock_path())
    }
}

pub fn daemon_running(lock_path: &Path) -> bool {
    let Ok(f) = File::open(lock_path) else { return false };
    matches!(f.try_lock_shared(), Err(TryLockError::WouldBlock))
}

/// Puts messages in the daemon's queue directory: one file, written to a
/// temp name and renamed, so the daemon never sees half a file.
pub fn enqueue(queue_dir: &Path, msgs: &[Message]) -> anyhow::Result<PathBuf> {
    fs::create_dir_all(queue_dir).with_context(|| format!("creating {}", queue_dir.display()))?;
    let mut buf = Vec::new();
    for m in msgs {
        serde_json::to_writer(&mut buf, m)?;
        buf.push(b'\n');
    }
    let nanos = SystemTime::now().duration_since(UNIX_EPOCH).unwrap_or_default().as_nanos();
    let name = format!("{nanos:020}-{}-{}", std::process::id(), ident::random_hex(6));
    let tmp = queue_dir.join(format!("{name}.tmp"));
    let path = queue_dir.join(format!("{name}.ndjson"));
    fs::write(&tmp, &buf)?;
    fs::rename(&tmp, &path)?;
    Ok(path)
}

/// Tries to take the queue directory's lock (held while a process moves
/// queued files out, so two never send the same file). `None` if busy.
pub fn try_lock_queue(queue_dir: &Path) -> Option<File> {
    fs::create_dir_all(queue_dir).ok()?;
    let f = fs::OpenOptions::new().create(true).truncate(false).write(true).open(queue_dir.join("queue.lock")).ok()?;
    f.try_lock().ok()?;
    Some(f)
}

/// Queued files, oldest first.
pub fn queued_files(queue_dir: &Path) -> Vec<PathBuf> {
    let Ok(rd) = fs::read_dir(queue_dir) else { return Vec::new() };
    let mut files: Vec<PathBuf> =
        rd.filter_map(|e| e.ok().map(|e| e.path())).filter(|p| p.extension().is_some_and(|e| e == "ndjson")).collect();
    files.sort();
    files
}

/// A short-lived relay (`run`, `lock`): its own spool under
/// `<state>/spools/<id>` and shipper. Leftovers after it exits are
/// delivered by the daemon.
pub struct Session {
    pub pipeline: Pipeline,
    pub run: RunRef,
    pub owner: Option<RunRef>,
    pub errors: Arc<ErrorReporter>,
    stop: watch::Sender<bool>,
    task: JoinHandle<()>,
}

impl Session {
    pub fn start(ctx: &Ctx, run: RunRef, owner: Option<RunRef>) -> anyhow::Result<Self> {
        let id = format!("{}.{}", ctx.relay_id()?, ident::random_hex(8));
        let spool = Spool::open(&ctx.spools_dir().join(&id), &id, ctx.spool_max())?;
        let pipeline = Pipeline::new(spool);
        let (stop, rx) = watch::channel(false);
        let task = pipeline.start(ctx.client()?, rx);
        Ok(Self { pipeline, run, owner, errors: Arc::new(ErrorReporter::new()), stop, task })
    }

    pub fn push(&self, level: Level, body: Body) {
        self.pipeline.push(ident::message(self.run.clone(), self.owner.clone(), level, body));
    }

    /// Delivers what's left (up to `timeout`), then stops. Undelivered
    /// messages stay in the spool for the daemon.
    pub async fn finish(self, timeout: Duration) -> bool {
        self.pipeline.push_all(self.errors.report());
        let delivered = self.pipeline.drain(timeout).await;
        let _ = self.stop.send(true);
        let _ = self.task.await;
        let dir = self.pipeline.spool_dir();
        let empty = self.pipeline.is_empty();
        drop(self.pipeline);
        if empty {
            let _ = fs::remove_dir_all(&dir);
        } else {
            eprintln!("claudash relay: couldn't reach the claudash server; undelivered messages are kept in {} for the relay daemon", dir.display());
        }
        delivered
    }
}
