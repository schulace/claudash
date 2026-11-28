//! HTTP routes. Transports only: decoding, auth, and status codes. All data
//! logic is in [`crate::api`].
//!
//! | Route | |
//! |---|---|
//! | `GET /api/health` | no auth; `data_dir` only for direct loopback callers |
//! | `POST /api/v1/rpc` | `Request` → `Response` |
//! | `POST /api/v1/ingest` | NDJSON messages → `Command::Ingest` |
//! | `GET /api/v1/ws` | WebSocket |
//! | `POST /api/v1/login` | `{"token": ui token}` → 204 + session cookie, or 401 |
//! | `POST /api/v1/logout` | clears the cookie |
//! | `GET /api/v1/session` | `{"authenticated", "auth_disabled"}`, no auth |
//! | `/mcp` | MCP for agents (claudash-mcp), agent or UI bearer token |
//! | anything else | the UI (the `ui_dev` Vite server for a logged-in browser, if set and running) |

use crate::api::{self, Access, Caller, Transport};
use crate::auth::{self, Auth, Via};
use crate::engine::{Engine, api_error};
use crate::instance::Health;
use axum::Extension;
use axum::Router;
use axum::body::Bytes;
use axum::extract::{ConnectInfo, DefaultBodyLimit, State, WebSocketUpgrade};
use axum::http::{HeaderMap, HeaderValue, StatusCode, header};
use axum::response::{IntoResponse, Response};
use axum::routing::{get, post};
use claudash_proto::api::{Command, ErrorCode, Rejected, Reply, Request, Response as ApiResponse};
use claudash_proto::ingest::{Batch, Message, Origin};
use serde::Deserialize;
use std::net::SocketAddr;
use std::sync::Arc;

pub const BODY_LIMIT: usize = 16 * 1024 * 1024;

pub struct AppState {
  pub engine: Arc<Engine>,
  pub auth: Arc<Auth>,
  /// `public_url` from config, for MCP links.
  pub public_url: Option<String>,
  pub health: Health,
  /// `ui_dev` from config: the Vite dev server to serve the UI from.
  pub ui_dev: Option<crate::uidev::UiDev>,
}

type St = State<Arc<AppState>>;

pub fn status_for(code: ErrorCode) -> StatusCode {
  match code {
    ErrorCode::BadRequest => StatusCode::BAD_REQUEST,
    ErrorCode::Unauthorized => StatusCode::UNAUTHORIZED,
    ErrorCode::NotFound => StatusCode::NOT_FOUND,
    ErrorCode::Conflict => StatusCode::CONFLICT,
    ErrorCode::Timeout => StatusCode::REQUEST_TIMEOUT,
    ErrorCode::Internal => StatusCode::INTERNAL_SERVER_ERROR,
  }
}

fn json_response(status: StatusCode, r: &ApiResponse) -> Response {
  (status, [(header::CONTENT_TYPE, "application/json")], serde_json::to_string(r).expect("responses serialize")).into_response()
}

fn respond(r: ApiResponse) -> Response {
  let status = match &r {
    ApiResponse::Ok(_) => StatusCode::OK,
    ApiResponse::Error(e) => status_for(e.code),
  };
  json_response(status, &r)
}

fn error(code: ErrorCode, msg: impl Into<String>) -> Response {
  respond(ApiResponse::Error(api_error(code, msg)))
}

fn header_str(h: &HeaderMap, name: header::HeaderName) -> Option<&str> {
  h.get(name).and_then(|v| v.to_str().ok())
}

type Remote = Option<Extension<ConnectInfo<SocketAddr>>>;

/// The caller of `/rpc`, `/ws` or `/ingest`, or a 401.
fn authenticate(st: &AppState, h: &HeaderMap, remote: &Remote) -> Result<Caller, Box<Response>> {
  st.auth
    .check(header_str(h, header::AUTHORIZATION), header_str(h, header::COOKIE))
    .map(|(access, via)| Caller {
      access,
      via,
      mcp: false,
      remote: remote.as_ref().map(|Extension(ConnectInfo(a))| a.to_string()),
      user_agent: header_str(h, header::USER_AGENT).map(str::to_owned),
    })
    .ok_or_else(|| Box::new(error(ErrorCode::Unauthorized, "missing or wrong token; send Authorization: Bearer <token>")))
}

/// Came through a reverse proxy (which may be serving the internet).
fn forwarded(h: &HeaderMap) -> bool {
  ["forwarded", "x-forwarded-for", "x-forwarded-proto", "x-real-ip"].iter().any(|n| h.contains_key(*n))
}

/// The server's folder is for this machine only (the CLI's health check and
/// the second-instance probe); anyone else just learns it's a claudash.
async fn health(State(st): St, remote: Remote, h: HeaderMap) -> Response {
  let local = remote.is_some_and(|Extension(ConnectInfo(a))| a.ip().is_loopback()) && !forwarded(&h);
  let mut health = st.health.clone();
  if !local {
    health.data_dir = None;
  }
  axum::Json(health).into_response()
}

/// The browser reached us over HTTPS: a TLS proxy says so, or `public_url`
/// is `https://`. claudash itself only speaks HTTP. A client faking the
/// header over plain HTTP only gets a cookie its browser won't send back.
fn https(st: &AppState, h: &HeaderMap) -> bool {
  let proto = header_str(h, header::HeaderName::from_static("x-forwarded-proto"))
    .and_then(|v| v.split(',').next())
    .is_some_and(|p| p.trim().eq_ignore_ascii_case("https"));
  let fwd = header_str(h, header::FORWARDED).is_some_and(|v| v.to_ascii_lowercase().contains("proto=https"));
  let public = st.public_url.as_deref().is_some_and(|u| u.get(..8).is_some_and(|p| p.eq_ignore_ascii_case("https://")));
  proto || fwd || public
}

async fn rpc(State(st): St, remote: Remote, h: HeaderMap, body: Bytes) -> Response {
  let caller = match authenticate(&st, &h, &remote) {
    Ok(a) => a,
    Err(r) => return *r,
  };
  let req: Request = match serde_json::from_slice(&body) {
    Ok(r) => r,
    Err(e) => return error(ErrorCode::BadRequest, format!("bad request: {e}")),
  };
  respond(api::request(&st.engine, req, &caller, Transport::Http).await)
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct Header {
  #[serde(default)]
  #[allow(dead_code)]
  v: Option<u16>,
  origin: Origin,
}

/// Decode NDJSON: one message per line, optionally a first line
/// `{"origin": {...}}` naming the sender (needed for duplicate removal).
/// Returns the batch, the line number of each message, and the lines that
/// didn't parse (by line number, 0-based).
pub fn decode_ndjson(body: &str) -> (Batch, Vec<u32>, Vec<Rejected>) {
  let mut batch = Batch { v: claudash_proto::PROTOCOL_VERSION, origin: None, messages: Vec::new() };
  let (mut lines, mut rejected) = (Vec::new(), Vec::new());
  for (i, line) in body.lines().enumerate() {
    let line = line.trim();
    if line.is_empty() {
      continue;
    }
    if batch.messages.is_empty()
      && batch.origin.is_none()
      && let Ok(h) = serde_json::from_str::<Header>(line)
    {
      batch.origin = Some(h.origin);
      continue;
    }
    match serde_json::from_str::<Message>(line) {
      Ok(m) => {
        batch.messages.push(m);
        lines.push(i as u32);
      }
      Err(e) => rejected.push(Rejected { index: i as u32, message: e.to_string() }),
    }
  }
  (batch, lines, rejected)
}

async fn ingest(State(st): St, remote: Remote, h: HeaderMap, body: Bytes) -> Response {
  let caller = match authenticate(&st, &h, &remote) {
    Ok(a) => a,
    Err(r) => return *r,
  };
  let Ok(text) = std::str::from_utf8(&body) else { return error(ErrorCode::BadRequest, "body is not UTF-8") };
  let (batch, lines, mut bad) = decode_ndjson(text);
  let r = api::request(&st.engine, Request::Command(Command::Ingest(batch)), &caller, Transport::Http).await;
  match r {
    ApiResponse::Ok(Reply::Ingested { accepted, duplicates, rejected }) => {
      for mut r in rejected {
        r.index = lines.get(r.index as usize).copied().unwrap_or(r.index);
        bad.push(r);
      }
      bad.sort_by_key(|r| r.index);
      respond(ApiResponse::Ok(Reply::Ingested { accepted, duplicates, rejected: bad }))
    }
    other => respond(other),
  }
}

fn is_loopback_host(host_port: &str) -> bool {
  let host = match host_port.strip_prefix('[') {
    Some(rest) => rest.split(']').next().unwrap_or(""),
    None => host_port.rsplit_once(':').map_or(host_port, |(h, _)| h),
  };
  host == "localhost" || host.parse::<std::net::IpAddr>().is_ok_and(|ip| ip.is_loopback())
}

/// With cookie auth, the WebSocket must come from the same origin (browsers
/// send cookies on cross-site WebSocket requests). Loopback to loopback is
/// allowed too, for a dev server proxying from another port.
/// `Origin` → (lowercased `host[:port]`, without the scheme's default port).
fn origin_authority(origin: &str) -> String {
  let (scheme, rest) = origin.split_once("://").unwrap_or(("http", origin));
  let auth = rest.split('/').next().unwrap_or(rest).to_ascii_lowercase();
  let default = if scheme.eq_ignore_ascii_case("https") { ":443" } else { ":80" };
  auth.strip_suffix(default).map(str::to_owned).unwrap_or(auth)
}

fn host_authority(host: &str) -> String {
  let h = host.trim().to_ascii_lowercase();
  h.strip_suffix(":80").or_else(|| h.strip_suffix(":443")).map(str::to_owned).unwrap_or(h)
}

/// The page's origin must name the host the browser connected to: by
/// loopback, LAN IP or hostname alike (`Origin: http://192.168.1.5:7700`
/// with `Host: 192.168.1.5:7700`). Behind a reverse proxy, forward `Host`.
pub fn same_origin(h: &HeaderMap) -> bool {
  let Some(origin) = header_str(h, header::ORIGIN) else { return true };
  let Some(host) = header_str(h, header::HOST) else { return false };
  let (o, host) = (origin_authority(origin), host_authority(host));
  o == host || (is_loopback_host(&o) && is_loopback_host(&host))
}

async fn ws(State(st): St, remote: Remote, h: HeaderMap, upgrade: WebSocketUpgrade) -> Response {
  let caller = match authenticate(&st, &h, &remote) {
    Ok(a) => a,
    Err(r) => return *r,
  };
  if caller.via == Via::UiCookie && !same_origin(&h) {
    return error(ErrorCode::Unauthorized, "cross-origin WebSocket with a session cookie");
  }
  let engine = st.engine.clone();
  upgrade.on_upgrade(move |socket| crate::ws::serve(socket, engine, caller)).into_response()
}

#[derive(Deserialize)]
struct Login {
  token: String,
}

async fn login(State(st): St, h: HeaderMap, body: Bytes) -> Response {
  let Ok(l) = serde_json::from_slice::<Login>(&body) else {
    return error(ErrorCode::BadRequest, "expected {\"token\": \"...\"}");
  };
  match st.auth.login(&l.token) {
    Some(id) => (StatusCode::NO_CONTENT, [(header::SET_COOKIE, auth::set_cookie(&id, https(&st, &h)))]).into_response(),
    None => error(ErrorCode::Unauthorized, "wrong token"),
  }
}

async fn logout(State(st): St, h: HeaderMap) -> Response {
  st.auth.logout(header_str(&h, header::COOKIE));
  (StatusCode::NO_CONTENT, [(header::SET_COOKIE, auth::clear_cookie(https(&st, &h)))]).into_response()
}

async fn session(State(st): St, h: HeaderMap) -> Response {
  let ok = st.auth.check(header_str(&h, header::AUTHORIZATION), header_str(&h, header::COOKIE)).is_some();
  axum::Json(serde_json::json!({"authenticated": ok, "auth_disabled": st.auth.disabled()})).into_response()
}

/// The dispatcher as the MCP tools see it: queries, and only the commands
/// `claudash_mcp::allowed` lets an agent run.
pub struct McpApi {
  pub engine: Arc<Engine>,
  pub public_url: Option<String>,
}

#[async_trait::async_trait]
impl claudash_mcp::ApiHandle for McpApi {
  async fn call(&self, req: Request) -> ApiResponse {
    if let Request::Command(c) = &req
      && !claudash_mcp::allowed(c)
    {
      return ApiResponse::Error(api_error(ErrorCode::Unauthorized, "agents may not run this command; ask the user"));
    }
    // rmcp runs each tool call in its own task and claudash-mcp passes no
    // request context, so the audit can't tell the agent token from the
    // UI token here, nor see the address.
    let caller = Caller { mcp: true, ..Caller::new(Access::Full, Via::AgentToken) };
    api::request(&self.engine, req, &caller, Transport::Http).await
  }

  fn public_url(&self) -> Option<String> {
    self.public_url.clone()
  }

  fn link_hosts(&self) -> Vec<String> {
    self.engine.link_hosts().into_iter().map(|h| h.host).collect()
  }
}

/// The UI: the `ui_dev` server for a logged-in browser while it runs, else
/// the embedded one.
async fn ui(State(st): St, req: axum::extract::Request) -> Response {
  let uri = req.uri().clone();
  let logged_in = st.auth.check(None, header_str(req.headers(), header::COOKIE)).is_some();
  if let Some(dev) = st.ui_dev.as_ref().filter(|_| logged_in)
    && let Some(r) = dev.forward(req).await
  {
    return r;
  }
  crate::ui::serve(uri).await
}

/// `/mcp`: the agent token or the UI token, else 401 with `WWW-Authenticate`.
async fn require_agent_token(State(st): St, req: axum::extract::Request, next: axum::middleware::Next) -> Response {
  if st.auth.check_mcp(header_str(req.headers(), header::AUTHORIZATION)).is_some() {
    return next.run(req).await;
  }
  let mut r = error(ErrorCode::Unauthorized, "send Authorization: Bearer <agent token> (from tokens.toml)");
  r.headers_mut().insert(header::WWW_AUTHENTICATE, HeaderValue::from_static("Bearer"));
  r
}

pub fn router(state: Arc<AppState>) -> Router {
  let mcp = claudash_mcp::router(Arc::new(McpApi { engine: state.engine.clone(), public_url: state.public_url.clone() }))
    .layer(axum::middleware::from_fn_with_state(state.clone(), require_agent_token));
  Router::new()
    .route("/api/health", get(health))
    .route("/api/v1/rpc", post(rpc))
    .route("/api/v1/ingest", post(ingest))
    .route("/api/v1/ws", get(ws))
    .route("/api/v1/login", post(login))
    .route("/api/v1/logout", post(logout))
    .route("/api/v1/session", get(session))
    .fallback(get(ui))
    .layer(DefaultBodyLimit::max(BODY_LIMIT))
    .with_state(state)
    .merge(mcp)
}

#[cfg(test)]
mod tests {
  use super::*;

  #[test]
  fn ndjson_decoding() {
    let body = "{\"origin\":{\"relay\":\"r1\",\"host\":\"pc\"}}\n\
                    {\"kind\":\"metric\",\"run\":\"t/a\",\"level\":\"info\",\"values\":{\"x\":1}}\n\
                    \n\
                    {\"kind\":\"bogus\",\"run\":\"t/a\",\"level\":\"info\"}\n\
                    {\"kind\":\"state\",\"run\":\"t/a\",\"level\":\"info\",\"state\":\"done\"}\n";
    let (b, lines, bad) = decode_ndjson(body);
    assert_eq!(b.origin.unwrap().relay, "r1");
    assert_eq!(b.messages.len(), 2);
    assert_eq!(lines, [1, 4]);
    assert_eq!(bad.len(), 1);
    assert_eq!(bad[0].index, 3);
    let (b, _, _) = decode_ndjson("{\"kind\":\"metric\",\"run\":\"t/a\",\"level\":\"info\",\"values\":{\"x\":1}}");
    assert!(b.origin.is_none());
  }

  #[test]
  fn origins() {
    let mut h = HeaderMap::new();
    assert!(same_origin(&h));
    h.insert(header::HOST, "127.0.0.1:7700".parse().unwrap());
    h.insert(header::ORIGIN, "http://127.0.0.1:7700".parse().unwrap());
    assert!(same_origin(&h));
    h.insert(header::ORIGIN, "http://localhost:5173".parse().unwrap());
    assert!(same_origin(&h), "a dev server on another loopback port");
    h.insert(header::ORIGIN, "http://evil.example".parse().unwrap());
    assert!(!same_origin(&h));
    // From another computer, by LAN IP or hostname.
    let check = |origin: &str, host: &str| {
      let mut h = HeaderMap::new();
      h.insert(header::ORIGIN, origin.parse().unwrap());
      h.insert(header::HOST, host.parse().unwrap());
      same_origin(&h)
    };
    assert!(check("http://192.168.1.5:7700", "192.168.1.5:7700"));
    assert!(check("http://Claudash-Box:7700", "claudash-box:7700"));
    assert!(check("https://claudash.example.com", "claudash.example.com"));
    assert!(check("http://[fd00::5]:7700", "[fd00::5]:7700"));
    assert!(!check("http://192.168.1.6:7700", "192.168.1.5:7700"));
    assert!(!check("http://192.168.1.5:8000", "192.168.1.5:7700"));
    assert!(!check("http://localhost:5173", "192.168.1.5:7700"), "a loopback page can't reach a LAN address with the cookie");
  }
}
