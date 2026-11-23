//! The pipeline from inputs to the server: producers [`Pipeline::push`]
//! messages, a writer flushes them into the [`Spool`] every 250 ms (one
//! fsync per flush), and the shipper sends batches of up to 1000 messages
//! or 256 KB, retrying with exponential backoff and jitter up to 30 s.

use crate::client::{CallError, Client};
use crate::ident;
use crate::spool::Spool;
use claudash_proto::api::{Command, Reply, Request, events};
use claudash_proto::ingest::{Batch, Body, Event, Level, Message, Origin};
use claudash_proto::PROTOCOL_VERSION;
use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::{Arc, Mutex, MutexGuard};
use std::time::{Duration, Instant};
use tokio::sync::{Notify, watch};
use tokio::task::JoinHandle;

pub const BATCH_MAX_MSGS: usize = 1000;
pub const BATCH_MAX_BYTES: usize = 256 * 1024;
pub const FLUSH_EVERY: Duration = Duration::from_millis(250);
pub const BACKOFF_MIN: Duration = Duration::from_millis(250);
pub const BACKOFF_MAX: Duration = Duration::from_secs(30);
const SEND_TIMEOUT: Duration = Duration::from_secs(30);

/// Counters for the relay's own stats.
#[derive(Debug, Default)]
pub struct Stats {
    pub pushed: AtomicU64,
    pub sent: AtomicU64,
    pub duplicates: AtomicU64,
    pub rejected: AtomicU64,
    pub failures: AtomicU64,
    pub dropped: AtomicU64,
}

struct Inner {
    buf: Mutex<Vec<Message>>,
    spool: Mutex<Spool>,
    origin: Origin,
    wake_writer: Notify,
    wake_shipper: Notify,
    /// Fires whenever the spool becomes empty.
    drained: Notify,
    stats: Stats,
}

/// Cheap to clone; all clones feed the same spool.
#[derive(Clone)]
pub struct Pipeline {
    inner: Arc<Inner>,
}

/// Exponential backoff with jitter: the n-th retry waits a random time in
/// [d/2, d], where d = min(250 ms · 2^n, 30 s).
pub fn backoff(attempt: u32) -> Duration {
    let d = BACKOFF_MIN.saturating_mul(1u32 << attempt.min(16)).min(BACKOFF_MAX);
    d.mul_f64(0.5 + fastrand::f64() * 0.5)
}

/// Resolves once `stop` is true or its sender is gone.
pub async fn wait_stop(rx: &mut watch::Receiver<bool>) {
    loop {
        if *rx.borrow() {
            return;
        }
        if rx.changed().await.is_err() {
            return;
        }
    }
}

pub fn is_stopped(rx: &watch::Receiver<bool>) -> bool {
    *rx.borrow() || rx.has_changed().is_err()
}

fn lock<T>(m: &Mutex<T>) -> MutexGuard<'_, T> {
    m.lock().unwrap_or_else(|e| e.into_inner())
}

impl Pipeline {
    pub fn new(spool: Spool) -> Self {
        let origin = ident::origin(spool.relay_id());
        Self {
            inner: Arc::new(Inner {
                buf: Mutex::new(Vec::new()),
                spool: Mutex::new(spool),
                origin,
                wake_writer: Notify::new(),
                wake_shipper: Notify::new(),
                drained: Notify::new(),
                stats: Stats::default(),
            }),
        }
    }

    pub fn relay_id(&self) -> &str {
        &self.inner.origin.relay
    }

    pub fn stats(&self) -> &Stats {
        &self.inner.stats
    }

    pub fn push(&self, m: Message) {
        let n = {
            let mut b = lock(&self.inner.buf);
            b.push(m);
            b.len()
        };
        self.inner.stats.pushed.fetch_add(1, Ordering::Relaxed);
        if n >= BATCH_MAX_MSGS {
            self.inner.wake_writer.notify_one();
        }
    }

    pub fn push_all(&self, msgs: impl IntoIterator<Item = Message>) {
        for m in msgs {
            self.push(m);
        }
    }

    /// Writes buffered messages to the spool now (durable when this returns).
    pub fn flush(&self) -> anyhow::Result<()> {
        let msgs = std::mem::take(&mut *lock(&self.inner.buf));
        if msgs.is_empty() {
            return Ok(());
        }
        let drops = {
            let mut s = lock(&self.inner.spool);
            s.append(msgs)?;
            s.take_drops()
        };
        if let Some(d) = drops {
            self.inner.stats.dropped.fetch_add(d.total, Ordering::Relaxed);
            tracing::warn!(dropped = d.total, "relay queue is full; dropped the oldest records and metrics");
            let mut attrs = claudash_proto::Attrs::new();
            attrs.insert("dropped".into(), d.total.into());
            attrs.insert("by_run".into(), serde_json::to_value(&d.by_run).unwrap_or_default());
            let ev = Event { name: Some(events::RELAY_DROPPED.into()), msg: Some(format!("relay queue full: dropped {} messages", d.total)), attrs };
            let m = ident::message(ident::relay_run(), None, Level::Warn, Body::Event(ev));
            lock(&self.inner.spool).append(vec![m])?;
        }
        self.inner.wake_shipper.notify_one();
        Ok(())
    }

    pub fn is_empty(&self) -> bool {
        lock(&self.inner.buf).is_empty() && lock(&self.inner.spool).is_empty()
    }

    pub fn spool_bytes(&self) -> u64 {
        lock(&self.inner.spool).bytes()
    }

    /// Flushes and waits until the server has accepted everything, or the
    /// timeout passes. Returns whether everything was delivered.
    pub async fn drain(&self, timeout: Duration) -> bool {
        let deadline = Instant::now() + timeout;
        if let Err(e) = self.flush() {
            tracing::error!("relay queue: {e:#}");
        }
        loop {
            let notified = self.inner.drained.notified();
            if self.is_empty() {
                return true;
            }
            self.inner.wake_shipper.notify_one();
            let left = deadline.saturating_duration_since(Instant::now());
            if left.is_zero() {
                return false;
            }
            let _ = tokio::time::timeout(left.min(Duration::from_millis(100)), notified).await;
        }
    }

    /// Starts the writer and shipper tasks. They stop when `stop` turns true
    /// (after a last flush).
    pub fn start(&self, client: Client, stop: watch::Receiver<bool>) -> JoinHandle<()> {
        let writer = {
            let p = self.clone();
            let mut stop = stop.clone();
            tokio::spawn(async move {
                loop {
                    tokio::select! {
                        _ = tokio::time::sleep(FLUSH_EVERY) => {}
                        _ = p.inner.wake_writer.notified() => {}
                        _ = wait_stop(&mut stop) => {}
                    }
                    if let Err(e) = p.flush() {
                        tracing::error!("relay queue: {e:#}");
                    }
                    if is_stopped(&stop) {
                        break;
                    }
                }
            })
        };
        let p = self.clone();
        tokio::spawn(async move {
            p.ship_loop(client, stop).await;
            let _ = writer.await;
        })
    }

    async fn ship_loop(&self, client: Client, mut stop: watch::Receiver<bool>) {
        let mut attempt = 0u32;
        loop {
            if is_stopped(&stop) {
                return;
            }
            let batch = {
                let mut s = lock(&self.inner.spool);
                match s.peek(BATCH_MAX_MSGS, BATCH_MAX_BYTES) {
                    Ok(b) => b,
                    Err(e) => {
                        tracing::error!("reading relay queue: {e:#}");
                        Vec::new()
                    }
                }
            };
            if batch.is_empty() {
                self.inner.drained.notify_waiters();
                tokio::select! {
                    _ = self.inner.wake_shipper.notified() => {}
                    _ = tokio::time::sleep(FLUSH_EVERY) => {}
                    _ = wait_stop(&mut stop) => {}
                }
                continue;
            }
            let last = batch.last().and_then(|m| m.seq).unwrap_or(0);
            let n = batch.len() as u64;
            let req = Request::Command(Command::Ingest(Batch {
                v: PROTOCOL_VERSION,
                origin: Some(self.inner.origin.clone()),
                messages: batch,
            }));
            // Stopping abandons an in-flight request: safe, the batch is resent
            // next time and the server drops what it already has by seq.
            let result = tokio::select! {
                r = client.call(&req, SEND_TIMEOUT) => r,
                _ = wait_stop(&mut stop) => return,
            };
            match result {
                Ok(reply) => {
                    attempt = 0;
                    if let Reply::Ingested { accepted, duplicates, rejected } = &reply {
                        let st = &self.inner.stats;
                        st.sent.fetch_add(*accepted as u64, Ordering::Relaxed);
                        st.duplicates.fetch_add(*duplicates as u64, Ordering::Relaxed);
                        st.rejected.fetch_add(rejected.len() as u64, Ordering::Relaxed);
                        for r in rejected.iter().take(5) {
                            tracing::warn!(index = r.index, "server rejected a message: {}", r.message);
                        }
                    } else {
                        self.inner.stats.sent.fetch_add(n, Ordering::Relaxed);
                    }
                    self.ack(last);
                }
                Err(e) if !e.is_retryable() => {
                    tracing::error!("server refused a batch of {n} messages, dropping it: {e}");
                    self.inner.stats.rejected.fetch_add(n, Ordering::Relaxed);
                    self.ack(last);
                }
                Err(e) => {
                    self.inner.stats.failures.fetch_add(1, Ordering::Relaxed);
                    let wait = backoff(attempt);
                    attempt = attempt.saturating_add(1);
                    if attempt <= 1 || attempt.is_multiple_of(10) {
                        tracing::warn!("{e}; retrying in {wait:.1?}");
                    }
                    if let CallError::Api(api) = &e {
                        tracing::debug!(?api, "server error");
                    }
                    tokio::select! {
                        _ = tokio::time::sleep(wait) => {}
                        _ = wait_stop(&mut stop) => {}
                    }
                }
            }
        }
    }

    fn ack(&self, last: u64) {
        let empty = {
            let mut s = lock(&self.inner.spool);
            if let Err(e) = s.ack(last) {
                tracing::error!("relay queue: {e:#}");
            }
            s.is_empty()
        };
        if empty {
            self.inner.drained.notify_waiters();
        }
    }

    pub fn spool_dir(&self) -> std::path::PathBuf {
        lock(&self.inner.spool).dir().to_owned()
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn backoff_grows_and_caps() {
        for a in 0..40 {
            let d = backoff(a);
            assert!(d <= BACKOFF_MAX, "{a}: {d:?}");
            assert!(d >= BACKOFF_MIN / 2);
        }
        assert!(backoff(20) >= BACKOFF_MAX / 2);
        assert!(backoff(0) <= BACKOFF_MIN);
    }
}
