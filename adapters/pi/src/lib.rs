//! The pi adapter (pi.dev). pi sessions report themselves through the pi
//! extension in `adapters/pi/extension` (a TypeScript file pi loads), which
//! posts to the relay daemon's HTTP ingest. What the relay itself needs is
//! the session a shell runs in: pi's bash tool sets `PI_SESSION_ID` on every
//! command, per session, even when one process (pi-web) hosts many sessions.
//! With it, `claudash relay run` and `relay describe` find the session
//! without `CLAUDASH_OWNER`.
//!
//! Nudges: the extension listens on `127.0.0.1` (a port and token of its
//! own) and registers that inbox with the relay daemon (`POST /inbox`);
//! [`deliver`] posts the nudge there, and the extension puts it in front of
//! the agent with `pi.sendMessage` (steering a running turn, or starting
//! one when idle).

use anyhow::{Context as _, bail};
use claudash_proto::RunRef;
use claudash_relay::agents::Adapter;
use claudash_relay::config::Env;
use claudash_relay::{ident, rawhttp};
use serde_json::{Value, json};
use std::time::Duration;

pub const SOURCE: &str = "pi";

/// The pi session whose shell this runs in (`PI_SESSION_ID`).
pub fn session_from_env(env: &dyn Env) -> Option<RunRef> {
  env.var("PI_SESSION_ID").map(|id| ident::run_ref(SOURCE, &id))
}

/// Time for the extension to take a nudge.
const DELIVER_BUDGET: Duration = Duration::from_secs(5);

/// Sends `text` to the extension's inbox at `address` (`{url, token}`, as
/// the extension registered it): `POST <url>` with `{"text": …}`.
pub fn deliver(address: &Value, text: &str) -> anyhow::Result<()> {
  let url = address.get("url").and_then(Value::as_str).context("the inbox has no url")?;
  let token = address.get("token").and_then(Value::as_str);
  let (base, path) = split_url(url).context("the inbox url isn't http://host:port/path")?;
  let body = serde_json::to_vec(&json!({ "text": text }))?;
  let (status, reply) = rawhttp::post_json(base, path, token, &body, DELIVER_BUDGET).with_context(|| format!("posting to {url}"))?;
  if !(200..300).contains(&status) {
    bail!("{url} answered {status}: {}", String::from_utf8_lossy(&reply).chars().take(200).collect::<String>());
  }
  Ok(())
}

/// `http://host:port/path` → (`http://host:port`, `/path`).
fn split_url(url: &str) -> Option<(&str, &str)> {
  let rest = url.strip_prefix("http://")?;
  let slash = rest.find('/').map_or(url.len(), |i| i + "http://".len());
  Some((&url[..slash], if slash < url.len() { &url[slash..] } else { "/" }))
}

pub struct Pi;

impl Adapter for Pi {
  fn session_from_env(&self, env: &dyn Env) -> Option<RunRef> {
    session_from_env(env)
  }
  fn name(&self) -> &'static str {
    SOURCE
  }
  fn deliver(&self, address: &Value, text: &str) -> anyhow::Result<()> {
    deliver(address, text)
  }
}

#[cfg(test)]
mod tests {
  use super::*;
  use claudash_relay::testkit::TestEnv;

  #[test]
  fn finds_the_pi_session() {
    let env = TestEnv::new(&[("PI_SESSION_ID", "01a249a7-af9a-7762-b555-f0dc5d84cfbd")]);
    assert_eq!(session_from_env(&env).unwrap().to_string(), "pi/01a249a7-af9a-7762-b555-f0dc5d84cfbd");
    assert!(session_from_env(&TestEnv::new(&[])).is_none());
  }

  #[test]
  fn inbox_urls() {
    assert_eq!(split_url("http://127.0.0.1:53211/nudge"), Some(("http://127.0.0.1:53211", "/nudge")));
    assert_eq!(split_url("http://127.0.0.1:53211"), Some(("http://127.0.0.1:53211", "/")));
    assert_eq!(split_url("https://x/nudge"), None);
  }

  /// The nudge reaches a listening inbox with the token and the text.
  #[test]
  fn delivers_to_the_extensions_inbox() {
    use std::io::{Read, Write};
    let l = std::net::TcpListener::bind("127.0.0.1:0").unwrap();
    let url = format!("http://{}/nudge", l.local_addr().unwrap());
    let server = std::thread::spawn(move || {
      let (mut c, _) = l.accept().unwrap();
      c.set_read_timeout(Some(Duration::from_secs(5))).unwrap();
      let mut got = Vec::new();
      let mut buf = [0u8; 4096];
      while !String::from_utf8_lossy(&got).contains("job failed") {
        let n = c.read(&mut buf).unwrap();
        if n == 0 {
          break;
        }
        got.extend_from_slice(&buf[..n]);
      }
      c.write_all(b"HTTP/1.1 204 No Content\r\nContent-Length: 0\r\nConnection: close\r\n\r\n").unwrap();
      String::from_utf8(got).unwrap()
    });
    deliver(&json!({"url": url, "token": "tok"}), "your job failed").unwrap();
    let req = server.join().unwrap();
    assert!(req.starts_with("POST /nudge "), "{req}");
    assert!(req.to_lowercase().contains("authorization: bearer tok"), "{req}");
    assert!(req.contains(r#"{"text":"your job failed"}"#), "{req}");
  }
}
