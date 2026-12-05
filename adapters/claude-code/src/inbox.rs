//! A Claude Code session's inbox (cross-session messaging): a named pipe
//! on Windows, a Unix socket elsewhere, at `$CLAUDE_CODE_MESSAGING_SOCKET`,
//! with a per-session token in `$CLAUDE_CODE_MESSAGING_TOKEN` (required on
//! Windows). Both are in every hook's environment, so a hook registers them
//! with the relay ([`address`]), and the daemon delivers nudges through
//! [`deliver`].
//!
//! The wire format: JSON lines, first `{"type":"auth","token":…}`, then
//! `{"type":"user","message":{"role":"user","content":…}}`. The auth line is
//! documented; the message line is from a Claude Code issue (#93720) and
//! was checked against v2.1.336 on Windows, from a process that isn't the
//! session's child too. The message reaches the agent between tool calls,
//! or starts a turn if the session is idle, shown as a message from another
//! Claude session. It can't approve anything.

use anyhow::Context as _;
use claudash_relay::config::Env;
use serde_json::{Value, json};
use std::io::Write;
use std::time::Duration;

/// The session's inbox, as the relay stores it: `{socket, token}`.
pub fn address(env: &dyn Env) -> Option<Value> {
  let socket = env.var("CLAUDE_CODE_MESSAGING_SOCKET").filter(|s| !s.is_empty())?;
  let token = env.var("CLAUDE_CODE_MESSAGING_TOKEN").filter(|s| !s.is_empty());
  Some(json!({"socket": socket, "token": token}))
}

/// The bytes sent for `text`.
pub fn wire(token: Option<&str>, text: &str) -> Vec<u8> {
  let mut out = String::new();
  if let Some(t) = token {
    out.push_str(&json!({"type": "auth", "token": t}).to_string());
    out.push('\n');
  }
  out.push_str(&json!({"type": "user", "message": {"role": "user", "content": text}}).to_string());
  out.push('\n');
  out.into_bytes()
}

/// Sends `text` to the session at `address`.
pub fn deliver(address: &Value, text: &str) -> anyhow::Result<()> {
  let socket = address.get("socket").and_then(Value::as_str).context("the inbox has no socket")?;
  let token = address.get("token").and_then(Value::as_str);
  send(socket, &wire(token, text)).with_context(|| format!("sending to {socket}"))
}

/// Time for the session to read the lines before the connection closes.
const LINGER: Duration = Duration::from_millis(300);

#[cfg(windows)]
fn send(path: &str, bytes: &[u8]) -> std::io::Result<()> {
  const ERROR_PIPE_BUSY: i32 = 231;
  let mut tries = 0;
  let mut pipe = loop {
    match std::fs::OpenOptions::new().read(true).write(true).open(path) {
      Ok(p) => break p,
      Err(e) if e.raw_os_error() == Some(ERROR_PIPE_BUSY) && tries < 5 => {
        tries += 1;
        std::thread::sleep(Duration::from_millis(200));
      }
      Err(e) => return Err(e),
    }
  };
  pipe.write_all(bytes)?;
  pipe.flush()?;
  std::thread::sleep(LINGER);
  Ok(())
}

#[cfg(unix)]
fn send(path: &str, bytes: &[u8]) -> std::io::Result<()> {
  let path = path.strip_prefix("uds:").unwrap_or(path);
  let mut s = std::os::unix::net::UnixStream::connect(path)?;
  s.set_write_timeout(Some(Duration::from_secs(5)))?;
  s.write_all(bytes)?;
  s.flush()?;
  std::thread::sleep(LINGER);
  let _ = s.shutdown(std::net::Shutdown::Write);
  Ok(())
}

#[cfg(test)]
mod tests {
  use super::*;
  use claudash_relay::testkit::TestEnv;
  use tokio::io::AsyncReadExt;

  #[test]
  fn address_from_the_hook_environment() {
    let env = TestEnv::new(&[("CLAUDE_CODE_MESSAGING_SOCKET", r"\\.\pipe\LOCAL\cc-msg-1"), ("CLAUDE_CODE_MESSAGING_TOKEN", "tok")]);
    assert_eq!(address(&env), Some(json!({"socket": r"\\.\pipe\LOCAL\cc-msg-1", "token": "tok"})));
    assert_eq!(address(&TestEnv::new(&[])), None);
  }

  #[test]
  fn auth_then_the_message() {
    let w = String::from_utf8(wire(Some("tok"), "hi\nthere")).unwrap();
    let lines: Vec<Value> = w.lines().map(|l| serde_json::from_str(l).unwrap()).collect();
    assert_eq!(
      lines,
      vec![json!({"type": "auth", "token": "tok"}), json!({"type": "user", "message": {"role": "user", "content": "hi\nthere"}})]
    );
    assert_eq!(String::from_utf8(wire(None, "x")).unwrap().lines().count(), 1);
  }

  /// A fake inbox gets exactly the wire bytes.
  #[tokio::test]
  async fn delivers_to_a_listening_inbox() {
    #[cfg(windows)]
    let (path, server) = {
      use tokio::net::windows::named_pipe::ServerOptions;
      let path = format!(r"\\.\pipe\claudash-test-{}", std::process::id());
      let server = ServerOptions::new().first_pipe_instance(true).create(&path).unwrap();
      (path, server)
    };
    #[cfg(unix)]
    let (path, server, _dir) = {
      let dir = tempfile::tempdir().unwrap();
      let path = dir.path().join("inbox.sock").display().to_string();
      let l = tokio::net::UnixListener::bind(&path).unwrap();
      (path, l, dir)
    };
    let reader = tokio::spawn(async move {
      #[cfg(windows)]
      let mut conn = {
        server.connect().await.unwrap();
        server
      };
      #[cfg(unix)]
      let mut conn = server.accept().await.unwrap().0;
      let mut got = Vec::new();
      conn.read_to_end(&mut got).await.unwrap();
      got
    });
    let addr = json!({"socket": path, "token": "tok"});
    tokio::task::spawn_blocking(move || deliver(&addr, "your job failed")).await.unwrap().unwrap();
    assert_eq!(reader.await.unwrap(), wire(Some("tok"), "your job failed"));
  }
}
