//! Talking to the server: `POST <server>/api/v1/rpc` with a `Request`.

use claudash_proto::api::{ApiError, ErrorCode, Reply, Request, Response};
use std::fmt;
use std::time::Duration;

#[derive(Debug)]
pub enum CallError {
    /// Couldn't connect, or the connection broke.
    Transport(String),
    /// An HTTP status without a `Response` body.
    Status(u16, String),
    /// The server answered `{"error": …}`.
    Api(ApiError),
}

impl fmt::Display for CallError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            CallError::Transport(e) => write!(f, "can't reach the claudash server: {e}"),
            CallError::Status(s, body) => write!(f, "server answered HTTP {s}: {body}"),
            CallError::Api(e) => write!(f, "server error ({:?}): {}", e.code, e.message),
        }
    }
}

impl std::error::Error for CallError {}

impl CallError {
    /// Worth trying again later (the server may come back, a token may be
    /// fixed). Otherwise the request itself is bad.
    pub fn is_retryable(&self) -> bool {
        match self {
            CallError::Transport(_) => true,
            CallError::Status(s, _) => *s >= 500 || matches!(*s, 401 | 403 | 404 | 408 | 429),
            CallError::Api(e) => matches!(e.code, ErrorCode::Unauthorized | ErrorCode::Internal | ErrorCode::Timeout),
        }
    }
}

#[derive(Clone, Debug)]
pub struct Client {
    http: reqwest::Client,
    rpc: String,
    token: Option<String>,
}

impl Client {
    pub fn new(server: &str, token: Option<String>) -> anyhow::Result<Self> {
        let http = reqwest::Client::builder()
            .connect_timeout(Duration::from_secs(5))
            .user_agent(concat!("claudash-relay/", env!("CARGO_PKG_VERSION")))
            .build()?;
        Ok(Self { http, rpc: format!("{}/api/v1/rpc", server.trim_end_matches('/')), token })
    }

    pub fn rpc_url(&self) -> &str {
        &self.rpc
    }

    pub fn token(&self) -> Option<&str> {
        self.token.as_deref()
    }

    pub async fn call(&self, req: &Request, timeout: Duration) -> Result<Reply, CallError> {
        let mut rb = self.http.post(&self.rpc).timeout(timeout).json(req);
        if let Some(t) = &self.token {
            rb = rb.bearer_auth(t);
        }
        let resp = rb.send().await.map_err(|e| CallError::Transport(error_chain(&e)))?;
        let status = resp.status().as_u16();
        let body = resp.text().await.map_err(|e| CallError::Transport(error_chain(&e)))?;
        match serde_json::from_str::<Response>(&body) {
            Ok(Response::Ok(reply)) => Ok(reply),
            Ok(Response::Error(e)) => Err(CallError::Api(e)),
            Err(_) => {
                let mut b = body;
                b.truncate(300);
                Err(CallError::Status(status, b))
            }
        }
    }
}

/// An error and its sources on one line.
pub fn error_chain(e: &dyn std::error::Error) -> String {
    let mut s = e.to_string();
    let mut src = e.source();
    while let Some(c) = src {
        let cs = c.to_string();
        if !s.contains(&cs) {
            s.push_str(": ");
            s.push_str(&cs);
        }
        src = c.source();
    }
    s
}
