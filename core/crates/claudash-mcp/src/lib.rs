//! claudash MCP server (`docs/design.md` §14a): Streamable HTTP at `/mcp`,
//! one-call tools for agents ("what needs me?", "how far along is
//! training?"), each answering with short markdown plus structured JSON.
//!
//! claudash-server owns transport auth and the dispatcher; this crate only sees
//! [`ApiHandle`], so every tool goes through the same `Request` path as
//! `/rpc`.

pub mod answers;
pub mod format;
pub mod progress;
pub mod resolve;
pub mod server;

use axum::Router;
use claudash_proto::api::{Command, Request, Response};
use rmcp::transport::streamable_http_server::session::never::NeverSessionManager;
use rmcp::transport::streamable_http_server::{StreamableHttpServerConfig, StreamableHttpService};
use std::sync::Arc;

pub use server::ClaudashMcp;

/// Where claudash-server mounts the router.
pub const PATH: &str = "/mcp";

/// The server's request dispatcher, as the MCP tools see it.
#[async_trait::async_trait]
pub trait ApiHandle: Send + Sync {
  /// Run a request exactly as `POST /api/v1/rpc` would (already
  /// authorized: the agent token was checked before the router, and only
  /// commands for which [`allowed`] is true are ever sent).
  async fn call(&self, req: Request) -> Response;
  /// `public_url` from config (e.g. `http://pc.lan:7700`), used for links.
  /// `None`: links use the request's `Host` header.
  fn public_url(&self) -> Option<String>;
  /// The link allowlist in effect (`Query::LinkHosts`, hosts only).
  fn link_hosts(&self) -> Vec<String>;
}

/// The commands an agent token may run (§14a). Queries are always allowed.
pub fn allowed(cmd: &Command) -> bool {
  matches!(
    cmd,
    Command::AckAlert { .. } | Command::Mute { .. } | Command::Unmute { .. } | Command::ArchiveRun { .. } | Command::DismissRun { .. }
  )
}

/// Options for [`router_with`].
#[derive(Debug, Clone, Default)]
pub struct Options {
  /// Accepted `Host` values (`host` or `host:port`) against DNS rebinding.
  /// Empty (the default): any host. Auth by bearer token already stops a
  /// rebinding page (it can't add the `Authorization` header); set this if
  /// the server runs without auth.
  pub allowed_hosts: Vec<String>,
}

/// The MCP endpoint as an axum router with the route `/mcp` already in it:
/// `app.merge(claudash_mcp::router(api).layer(agent_auth))`.
pub fn router(api: Arc<dyn ApiHandle>) -> Router {
  router_with(api, Options::default())
}

pub fn router_with(api: Arc<dyn ApiHandle>, opts: Options) -> Router {
  Router::new().nest_service(PATH, service(api, opts))
}

/// The bare tower service (stateless Streamable HTTP, JSON responses), for
/// mounting elsewhere with `nest_service`.
pub fn service(api: Arc<dyn ApiHandle>, opts: Options) -> StreamableHttpService<ClaudashMcp, NeverSessionManager> {
  let config = StreamableHttpServerConfig::default().with_legacy_session_mode(false).with_json_response(true).with_sse_keep_alive(None);
  let config = if opts.allowed_hosts.is_empty() { config.disable_allowed_hosts() } else { config.with_allowed_hosts(opts.allowed_hosts) };
  StreamableHttpService::new(move || Ok(ClaudashMcp::new(api.clone())), Arc::new(NeverSessionManager::default()), config)
}

#[cfg(test)]
mod tests {
  use super::*;
  use claudash_proto::api::MuteTarget;

  #[test]
  fn agent_commands() {
    assert!(allowed(&Command::AckAlert { alert: 1 }));
    assert!(allowed(&Command::ArchiveRun { run: "a/b".parse().unwrap(), archived: true }));
    assert!(allowed(&Command::Unmute { target: MuteTarget::Rule { rule: "x".into() } }));
    assert!(!allowed(&Command::DeleteRun { run: "a/b".parse().unwrap() }));
    assert!(!allowed(&Command::DeleteProject { id: "x".into() }));
    assert!(!allowed(&Command::ArchiveProject { id: "x".into(), archived: true }));
    assert!(!allowed(&Command::Release { lease: 1 }));
  }
}
