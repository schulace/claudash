//! Leases on named resources, from the client side (design §8): acquire
//! (with `wait`), renew every ttl/3, release on exit, and notice when the
//! lease is lost or its fence changes.

use crate::client::{CallError, Client};
use claudash_proto::api::{AcquireReq, Command, LeaseId, LeaseState, LeaseView, Reply, Request};
use std::time::{Duration, Instant};
use tokio::sync::watch;
use tokio::task::JoinHandle;

/// Extra time on top of `wait` for the HTTP call itself.
const CALL_SLACK: Duration = Duration::from_secs(30);

#[derive(Debug)]
pub enum AcquireError {
    /// Couldn't reach the server (or it kept failing).
    Unreachable(CallError),
    /// Not granted within `wait`. The server answered with the lease still
    /// queued; it has been released (cancelled) by id. `cancel_error` says
    /// why if that failed (the request then stays queued until it expires
    /// or its holder run ends).
    TimedOut { lease: LeaseId, position: u32, cancel_error: Option<String> },
    Refused(CallError),
}

impl std::fmt::Display for AcquireError {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self {
            AcquireError::Unreachable(e) => write!(f, "{e}"),
            AcquireError::TimedOut { position, .. } => write!(f, "timed out waiting for the lease (position {position})"),
            AcquireError::Refused(e) => write!(f, "{e}"),
        }
    }
}

fn expect_lease(r: Result<Reply, CallError>) -> Result<LeaseView, CallError> {
    match r? {
        Reply::Lease(l) => Ok(l),
        other => Err(CallError::Status(200, format!("unexpected reply: {other:?}"))),
    }
}

pub fn fence(l: &LeaseView) -> Option<u64> {
    match l.state {
        LeaseState::Granted { fence, .. } => Some(fence),
        _ => None,
    }
}

/// Acquires a lease, blocking up to `req.wait` for the grant.
pub async fn acquire(client: &Client, req: AcquireReq) -> Result<LeaseView, AcquireError> {
    let wait = req.wait.map(|w| w.as_std()).unwrap_or_default();
    let res = client.call(&Request::Command(Command::Acquire(req)), wait + CALL_SLACK).await;
    match expect_lease(res) {
        Ok(l) => match l.state {
            LeaseState::Granted { .. } => Ok(l),
            LeaseState::Queued { position } => {
                // The wait ran out: cancel our queued request.
                let cancel_error = release(client, l.id).await.err().map(|e| e.to_string());
                Err(AcquireError::TimedOut { lease: l.id, position, cancel_error })
            }
            _ => Err(AcquireError::Refused(CallError::Status(200, format!("lease came back {:?}", l.state)))),
        },
        Err(e @ (CallError::Transport(_) | CallError::Status(..))) if e.is_retryable() => Err(AcquireError::Unreachable(e)),
        Err(e) => Err(AcquireError::Refused(e)),
    }
}

pub async fn renew(client: &Client, lease: LeaseId, timeout: Duration) -> Result<LeaseView, CallError> {
    expect_lease(client.call(&Request::Command(Command::Renew { lease }), timeout).await)
}

pub async fn release(client: &Client, lease: LeaseId) -> Result<(), CallError> {
    client.call(&Request::Command(Command::Release { lease }), Duration::from_secs(10)).await.map(|_| ())
}

/// Keeps a granted lease alive: renews every `ttl / 3`. The receiver turns
/// `Some(reason)` if the lease is lost (expired, released elsewhere, fence
/// changed, or not renewable for a whole ttl).
pub fn keep_alive(client: Client, lease: LeaseView, ttl: Duration) -> (JoinHandle<()>, watch::Receiver<Option<String>>) {
    let (tx, rx) = watch::channel(None);
    let task = tokio::spawn(async move {
        let fence0 = fence(&lease);
        let every = ttl / 3;
        let mut last_ok = Instant::now();
        let mut next = every;
        loop {
            tokio::time::sleep(next).await;
            next = every;
            match renew(&client, lease.id, every.max(Duration::from_secs(1))).await {
                Ok(l) => match (&l.state, fence(&l)) {
                    (LeaseState::Granted { .. }, f) if f == fence0 => last_ok = Instant::now(),
                    (LeaseState::Granted { .. }, f) => {
                        let _ = tx.send(Some(format!("lease {} on {} changed fence ({fence0:?} → {f:?})", l.id, l.resource)));
                        return;
                    }
                    (state, _) => {
                        let _ = tx.send(Some(format!("lease {} on {} is {state:?}", l.id, l.resource)));
                        return;
                    }
                },
                Err(e) if e.is_retryable() => {
                    if last_ok.elapsed() >= ttl {
                        let _ = tx.send(Some(format!("couldn't renew lease {} for {ttl:?}: {e}", lease.id)));
                        return;
                    }
                    tracing::warn!("renewing lease {}: {e}", lease.id);
                    next = (every / 4).max(Duration::from_millis(200));
                }
                Err(e) => {
                    let _ = tx.send(Some(format!("lease {} lost: {e}", lease.id)));
                    return;
                }
            }
        }
    });
    (task, rx)
}
