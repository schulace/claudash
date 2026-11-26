//! `ui_dev`: serve a running Vite dev server (`bun run dev` in `web/`) in
//! place of the embedded UI, HMR WebSocket included, so a live build with
//! React component names opens at the server's own address from any device.
//!
//! Only for a logged-in browser (a valid session): a dev server serves the
//! source and isn't meant to face a network. Everyone else, and everyone
//! while the dev server is down, gets the embedded UI.

use axum::body::{Body, Bytes};
use axum::extract::ws::{Message as AxMsg, WebSocket, WebSocketUpgrade};
use axum::extract::{FromRequestParts, Request};
use axum::http::{HeaderMap, HeaderValue, StatusCode, header};
use axum::response::{IntoResponse, Response};
use futures_util::{SinkExt, StreamExt};
use std::time::Duration;
use tokio_tungstenite::tungstenite::Message as TMsg;
use tokio_tungstenite::tungstenite::client::IntoClientRequest;

/// Vite's HMR WebSocket subprotocol.
const HMR_PROTOCOL: &str = "vite-hmr";

pub struct UiDev {
  /// e.g. `http://127.0.0.1:5173`, no trailing slash.
  base: String,
  /// `127.0.0.1:5173`: sent as `Host` / `Origin`, so Vite's host check passes.
  authority: String,
  http: reqwest::Client,
}

/// Headers not passed on in either direction (hop-by-hop, or ours alone).
const DROP: [&str; 8] = ["host", "connection", "keep-alive", "transfer-encoding", "upgrade", "cookie", "authorization", "content-length"];

impl UiDev {
  pub fn new(url: &str) -> anyhow::Result<Self> {
    let base = url.trim().trim_end_matches('/').to_owned();
    let authority = base.strip_prefix("http://").filter(|a| !a.is_empty() && !a.contains('/'));
    let Some(authority) = authority.map(str::to_owned) else {
      anyhow::bail!("ui_dev must be http://host:port (the Vite dev server), got {url:?}");
    };
    // Loopback refuses at once when Vite is down; the timeout is for a hung one.
    let http =
      reqwest::Client::builder().connect_timeout(Duration::from_millis(500)).redirect(reqwest::redirect::Policy::none()).build()?;
    Ok(Self { base, authority, http })
  }

  /// The dev server's answer, or `None` (serve the embedded UI) if it isn't
  /// running.
  pub async fn forward(&self, req: Request) -> Option<Response> {
    if is_websocket(req.headers()) {
      return Some(self.websocket(req).await);
    }
    let path = req.uri().path_and_query().map_or("/", |p| p.as_str()).to_owned();
    let mut out = self.http.request(req.method().clone(), format!("{}{path}", self.base)).headers(self.pass(req.headers()));
    let Ok(bytes) = axum::body::to_bytes(req.into_body(), crate::http::BODY_LIMIT).await else {
      return Some((StatusCode::PAYLOAD_TOO_LARGE, "too large").into_response());
    };
    out = out.body(bytes);
    let resp = match out.send().await {
      Ok(r) => r,
      Err(e) if e.is_connect() => return None,
      Err(e) => return Some((StatusCode::BAD_GATEWAY, format!("ui_dev: {e}")).into_response()),
    };
    let status = resp.status();
    let headers = strip(resp.headers());
    let body = resp.bytes().await.unwrap_or_else(|_| Bytes::new());
    let mut r = Response::new(Body::from(body));
    *r.status_mut() = status;
    *r.headers_mut() = headers;
    Some(r)
  }

  fn pass(&self, h: &HeaderMap) -> HeaderMap {
    let mut out = strip(h);
    if out.contains_key(header::ORIGIN) {
      out.insert(header::ORIGIN, HeaderValue::from_str(&self.base).expect("checked in new"));
    }
    out
  }

  /// The HMR socket: accept the browser's, open one to Vite, pump both ways.
  async fn websocket(&self, req: Request) -> Response {
    let (mut parts, _) = req.into_parts();
    let path = parts.uri.path_and_query().map_or("/", |p| p.as_str()).to_owned();
    let Ok(upgrade) = WebSocketUpgrade::from_request_parts(&mut parts, &()).await else {
      return (StatusCode::BAD_REQUEST, "bad WebSocket upgrade").into_response();
    };
    let mut to_vite = match format!("ws://{}{path}", self.authority).into_client_request() {
      Ok(r) => r,
      Err(e) => return (StatusCode::BAD_REQUEST, e.to_string()).into_response(),
    };
    let protocols = parts.headers.get(header::SEC_WEBSOCKET_PROTOCOL).cloned();
    if let Some(p) = protocols {
      to_vite.headers_mut().insert(header::SEC_WEBSOCKET_PROTOCOL, p);
    }
    to_vite.headers_mut().insert(header::ORIGIN, HeaderValue::from_str(&self.base).expect("checked in new"));
    let vite = match tokio_tungstenite::connect_async(to_vite).await {
      Ok((ws, _)) => ws,
      Err(e) => return (StatusCode::BAD_GATEWAY, format!("ui_dev WebSocket: {e}")).into_response(),
    };
    upgrade.protocols([HMR_PROTOCOL]).on_upgrade(move |browser| pump(browser, vite)).into_response()
  }
}

fn is_websocket(h: &HeaderMap) -> bool {
  h.get(header::UPGRADE).and_then(|v| v.to_str().ok()).is_some_and(|v| v.eq_ignore_ascii_case("websocket"))
}

fn strip(h: &HeaderMap) -> HeaderMap {
  let mut out = h.clone();
  DROP.iter().for_each(|n| {
    out.remove(*n);
  });
  out
}

type Vite = tokio_tungstenite::WebSocketStream<tokio_tungstenite::MaybeTlsStream<tokio::net::TcpStream>>;

async fn pump(browser: WebSocket, vite: Vite) {
  let (mut b_tx, mut b_rx) = browser.split();
  let (mut v_tx, mut v_rx) = vite.split();
  let up = async {
    while let Some(Ok(m)) = b_rx.next().await {
      let m = match m {
        AxMsg::Text(t) => TMsg::text(t.as_str()),
        AxMsg::Binary(b) => TMsg::binary(b),
        AxMsg::Ping(b) => TMsg::Ping(b),
        AxMsg::Pong(b) => TMsg::Pong(b),
        AxMsg::Close(_) => break,
      };
      if v_tx.send(m).await.is_err() {
        break;
      }
    }
  };
  let down = async {
    while let Some(Ok(m)) = v_rx.next().await {
      let m = match m {
        TMsg::Text(t) => AxMsg::text(t.as_str()),
        TMsg::Binary(b) => AxMsg::binary(b),
        TMsg::Ping(b) => AxMsg::Ping(b),
        TMsg::Pong(b) => AxMsg::Pong(b),
        TMsg::Close(_) | TMsg::Frame(_) => break,
      };
      if b_tx.send(m).await.is_err() {
        break;
      }
    }
  };
  // Either side closing ends both.
  tokio::select! { _ = up => {}, _ = down => {} }
}
