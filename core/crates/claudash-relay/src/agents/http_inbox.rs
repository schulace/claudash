//! `http-inbox`: a nudge adapter for any agent harness that can listen on
//! loopback HTTP, so a harness plugin (written in its own language, with no
//! crate in this repo) can take nudges.
//!
//! The plugin listens on `127.0.0.1` with a random port and bearer token,
//! and registers its session's inbox with the relay daemon:
//!
//! ```json
//! POST http://127.0.0.1:7702/inbox
//! {"run": "<source>/<session>", "adapter": "http-inbox",
//!  "address": {"url": "http://127.0.0.1:<port>/<path>", "token": "<token>"}}
//! ```
//!
//! ([`crate::nudge`]; `"address": null` forgets it). A nudge is then
//! `POST <url>` with `Authorization: Bearer <token>` and `{"text": "…"}`;
//! any 2xx is taken as delivered. Only loopback `http://` urls are taken:
//! the inbox and its token stay on this machine.
//!
//! [`deliver`] is shared: the pi adapter uses it for its own `"pi"` inboxes.

use super::Adapter;
use crate::config::Env;
use crate::rawhttp;
use anyhow::{Context as _, bail};
use claudash_proto::RunRef;
use serde_json::{Value, json};
use std::net::{IpAddr, ToSocketAddrs};
use std::time::Duration;

/// The adapter name inboxes register with.
pub const NAME: &str = "http-inbox";

/// Time for the inbox to take a nudge.
const DELIVER_BUDGET: Duration = Duration::from_secs(5);

/// Sends `text` to the inbox at `address` (`{url, token}`, `token`
/// optional): `POST <url>` with `{"text": …}` and the token as a bearer.
/// Refuses anything but a loopback `http://` url.
pub fn deliver(address: &Value, text: &str) -> anyhow::Result<()> {
  let url = address.get("url").and_then(Value::as_str).context("the inbox has no url")?;
  let token = address.get("token").and_then(Value::as_str);
  if token.is_some_and(|t| t.chars().any(|c| c.is_control())) {
    bail!("the inbox token has control characters");
  }
  let (base, path) = loopback_url(url)?;
  let body = serde_json::to_vec(&json!({ "text": text }))?;
  let (status, reply) = rawhttp::post_json(base, path, token, &body, DELIVER_BUDGET).with_context(|| format!("posting to {url}"))?;
  if !(200..300).contains(&status) {
    bail!("{url} answered {status}: {}", String::from_utf8_lossy(&reply).chars().take(200).collect::<String>());
  }
  Ok(())
}

/// A loopback `http://host:port/path` → (`http://host:port`, `/path`), the
/// path as given (percent-escapes kept). The host must be a loopback IP
/// (`127.x.x.x`, `[::1]`) or `localhost`.
pub fn loopback_url(url: &str) -> anyhow::Result<(&str, &str)> {
  if url.chars().any(|c| c.is_whitespace() || c.is_control()) {
    bail!("the inbox url {url:?} has spaces or control characters");
  }
  let Some(rest) = url.strip_prefix("http://") else { bail!("the inbox url {url:?} isn't http://") };
  let parsed = rawhttp::parse_http_url(url).with_context(|| format!("the inbox url {url:?} isn't http://host:port/path"))?;
  // `localhost` counts only if every address it resolves to is loopback
  // (the POST tries each in turn: `::1` first, then 127.0.0.1, on Windows).
  let loopback = match parsed.host.parse::<IpAddr>() {
    Ok(ip) => ip.is_loopback(),
    Err(_) if parsed.host.eq_ignore_ascii_case("localhost") => {
      let addrs: Vec<_> = (parsed.host.as_str(), parsed.port).to_socket_addrs().map(Iterator::collect).unwrap_or_default();
      !addrs.is_empty() && addrs.iter().all(|a: &std::net::SocketAddr| a.ip().is_loopback())
    }
    Err(_) => false,
  };
  if !loopback {
    bail!("the inbox url {url:?} isn't on loopback (127.0.0.1, [::1] or localhost)");
  }
  let slash = rest.find('/').map_or(url.len(), |i| i + "http://".len());
  Ok((&url[..slash], if slash < url.len() { &url[slash..] } else { "/" }))
}

/// The `http-inbox` adapter: delivery only. It finds no session from the
/// environment (a harness without a crate here nests its jobs through
/// `CLAUDASH_OWNER`).
pub struct HttpInbox;

impl Adapter for HttpInbox {
  fn session_from_env(&self, _env: &dyn Env) -> Option<RunRef> {
    None
  }
  fn name(&self) -> &'static str {
    NAME
  }
  fn deliver(&self, address: &Value, text: &str) -> anyhow::Result<()> {
    deliver(address, text)
  }
}

/// A one-request inbox on loopback for tests: answers `status` and returns
/// the raw request (head and body) it got.
#[cfg(test)]
pub(crate) fn one_shot_inbox(status: &'static str) -> (String, std::thread::JoinHandle<String>) {
  use std::io::{Read, Write};
  let l = std::net::TcpListener::bind("127.0.0.1:0").unwrap();
  let addr = format!("http://{}", l.local_addr().unwrap());
  let server = std::thread::spawn(move || {
    let (mut c, _) = l.accept().unwrap();
    c.set_read_timeout(Some(Duration::from_secs(5))).unwrap();
    let mut got = Vec::new();
    let mut buf = [0u8; 4096];
    loop {
      let n = c.read(&mut buf).unwrap();
      got.extend_from_slice(&buf[..n]);
      let s = String::from_utf8_lossy(&got);
      let done = s.find("\r\n\r\n").is_some_and(|end| {
        let len = s[..end]
          .lines()
          .find_map(|l| l.to_ascii_lowercase().strip_prefix("content-length:").map(|v| v.trim().parse::<usize>().unwrap()))
          .unwrap_or(0);
        got.len() >= end + 4 + len
      });
      if n == 0 || done {
        break;
      }
    }
    c.write_all(format!("HTTP/1.1 {status}\r\nContent-Length: 0\r\nConnection: close\r\n\r\n").as_bytes()).unwrap();
    String::from_utf8(got).unwrap()
  });
  (addr, server)
}

#[cfg(test)]
mod tests {
  use super::*;
  use crate::testkit::TestEnv;

  #[test]
  fn loopback_urls_only() {
    assert_eq!(loopback_url("http://127.0.0.1:53211/nudge").unwrap(), ("http://127.0.0.1:53211", "/nudge"));
    assert_eq!(loopback_url("http://127.0.0.1:53211").unwrap(), ("http://127.0.0.1:53211", "/"));
    assert_eq!(loopback_url("http://127.0.0.2:1/x/").unwrap(), ("http://127.0.0.2:1", "/x/"));
    assert_eq!(loopback_url("http://[::1]:8080/n").unwrap(), ("http://[::1]:8080", "/n"));
    assert_eq!(loopback_url("http://LocalHost:9/n").unwrap(), ("http://LocalHost:9", "/n"));
    // The session key's escapes go out as they are.
    assert_eq!(loopback_url("http://127.0.0.1:9/nudge/agent%3Amain%3Amain").unwrap(), ("http://127.0.0.1:9", "/nudge/agent%3Amain%3Amain"));
    for bad in [
      "https://127.0.0.1:9/n",             // not http
      "http://192.168.1.14:9/n",           // LAN
      "http://100.74.117.109:9/n",         // tailnet
      "http://example.com/n",              // a name
      "http://0.0.0.0:9/n",                // any, not loopback
      "http://user@127.0.0.1:9/n",         // userinfo
      "http://127.0.0.1:9@evil.com/n",     // userinfo the other way
      "http://localhost.evil.com:9/n",     // looks like localhost
      "http://127.0.0.1:9/n\r\nX-Evil: 1", // header injection
      "http://127.0.0.1:9/a b",            // a space
      "127.0.0.1:9/n",                     // no scheme
      "http://",
    ] {
      assert!(loopback_url(bad).is_err(), "{bad} should be refused");
    }
  }

  #[test]
  fn refuses_before_connecting() {
    let e = deliver(&json!({"url": "http://192.168.1.14:9/nudge", "token": "t"}), "hi").unwrap_err();
    assert!(e.to_string().contains("loopback"), "{e}");
    assert!(deliver(&json!({"token": "t"}), "hi").is_err(), "no url");
    assert!(deliver(&json!({"url": "http://127.0.0.1:9/n", "token": "t\r\nX: y"}), "hi").is_err(), "token with CRLF");
  }

  /// The request a harness plugin gets: the path as registered, the bearer
  /// token, a JSON body with `text`.
  #[test]
  fn request_shape() {
    let (base, server) = one_shot_inbox("204 No Content");
    let url = format!("{base}/nudge/agent%3Amain%3Amain");
    HttpInbox.deliver(&json!({"url": url, "token": "tok-123"}), "[claudash, automated] \"quoted\"\nline 2").unwrap();
    let req = server.join().unwrap();
    let (head, body) = req.split_once("\r\n\r\n").unwrap();
    let head = format!("{head}\r\n"); // every header line ends in CRLF
    assert!(head.starts_with("POST /nudge/agent%3Amain%3Amain HTTP/1.1\r\n"), "{head}");
    let lower = head.to_lowercase();
    assert!(lower.contains("\r\nauthorization: bearer tok-123\r\n"), "{head}");
    assert!(lower.contains("\r\ncontent-type: application/json\r\n"), "{head}");
    let v: Value = serde_json::from_str(body).unwrap();
    assert_eq!(v, json!({"text": "[claudash, automated] \"quoted\"\nline 2"}));
  }

  /// The plugin listens on 127.0.0.1; `localhost` reaches it even where it
  /// resolves to `::1` first.
  #[test]
  fn localhost_reaches_an_ipv4_inbox() {
    let (base, server) = one_shot_inbox("204 No Content");
    let port = base.rsplit(':').next().unwrap();
    deliver(&json!({"url": format!("http://localhost:{port}/n"), "token": "t"}), "hi").unwrap();
    assert!(server.join().unwrap().starts_with("POST /n "));
  }

  #[test]
  fn no_token_no_header() {
    let (base, server) = one_shot_inbox("200 OK");
    deliver(&json!({"url": format!("{base}/n")}), "hi").unwrap();
    assert!(!server.join().unwrap().to_lowercase().contains("authorization:"));
  }

  #[test]
  fn a_refusal_is_an_error() {
    let (base, server) = one_shot_inbox("401 Unauthorized");
    let e = deliver(&json!({"url": format!("{base}/n"), "token": "wrong"}), "hi").unwrap_err();
    server.join().unwrap();
    assert!(e.to_string().contains("401"), "{e}");
  }

  #[test]
  fn names_itself_and_no_session() {
    assert_eq!(HttpInbox.name(), "http-inbox");
    let env = TestEnv::new(&[("CLAUDASH_OWNER", "openclaw/s"), ("PI_SESSION_ID", "p"), ("CLAUDE_CODE_SESSION_ID", "c")]);
    assert!(HttpInbox.session_from_env(&env).is_none());
  }
}
