//! The pi adapter (pi.dev). pi sessions report themselves through the pi
//! extension in `adapters/pi/extension` (a TypeScript file pi loads), which
//! posts to the relay daemon's HTTP ingest. What the relay itself needs is
//! the session a shell runs in: pi's bash tool sets `PI_SESSION_ID` on every
//! command, per session, even when one process (pi-web) hosts many sessions.
//! With it, `claudash relay run` and `relay describe` find the session
//! without `CLAUDASH_OWNER`.
//!
//! Nudges: the extension listens on `127.0.0.1` (a port and token of its
//! own) and registers that inbox with the relay daemon (`POST /inbox`,
//! adapter `"pi"`); [`deliver`] posts the nudge there, and the extension puts
//! it in front of the agent with `pi.sendMessage` (steering a running turn,
//! or starting one when idle). The wire is the generic `http-inbox` one
//! ([`claudash_relay::agents::http_inbox`]), which this delegates to.

use claudash_proto::RunRef;
use claudash_relay::agents::{Adapter, http_inbox};
use claudash_relay::config::Env;
use claudash_relay::ident;
use serde_json::Value;

pub const SOURCE: &str = "pi";

/// The pi session whose shell this runs in (`PI_SESSION_ID`).
pub fn session_from_env(env: &dyn Env) -> Option<RunRef> {
  env.var("PI_SESSION_ID").map(|id| ident::run_ref(SOURCE, &id))
}

/// Sends `text` to the extension's inbox at `address` (`{url, token}`, as
/// the extension registered it): `POST <url>` with `{"text": …}`.
pub fn deliver(address: &Value, text: &str) -> anyhow::Result<()> {
  http_inbox::deliver(address, text)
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
  use serde_json::json;
  use std::time::Duration;

  #[test]
  fn finds_the_pi_session() {
    let env = TestEnv::new(&[("PI_SESSION_ID", "01a249a7-af9a-7762-b555-f0dc5d84cfbd")]);
    assert_eq!(session_from_env(&env).unwrap().to_string(), "pi/01a249a7-af9a-7762-b555-f0dc5d84cfbd");
    assert!(session_from_env(&TestEnv::new(&[])).is_none());
  }

  /// The inbox is the extension's, on loopback; anything else is refused.
  #[test]
  fn loopback_inboxes_only() {
    assert!(Pi.deliver(&json!({"url": "https://127.0.0.1:1/nudge", "token": "t"}), "x").is_err());
    assert!(Pi.deliver(&json!({"url": "http://192.168.1.14:1/nudge", "token": "t"}), "x").is_err());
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
    Pi.deliver(&json!({"url": url, "token": "tok"}), "your job failed").unwrap();
    let req = server.join().unwrap();
    assert!(req.starts_with("POST /nudge "), "{req}");
    assert!(req.to_lowercase().contains("authorization: bearer tok"), "{req}");
    assert!(req.contains(r#"{"text":"your job failed"}"#), "{req}");
  }
}
