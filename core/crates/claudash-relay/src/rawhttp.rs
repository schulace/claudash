//! A tiny blocking HTTP/1.1 POST over `std::net`, for `claudash relay hook`,
//! which must finish in under 50 ms: no runtime, no TLS setup. Only
//! `http://` URLs; anything else is left to the queue.

use std::io::{Read, Write};
use std::net::{SocketAddr, TcpStream, ToSocketAddrs};
use std::time::{Duration, Instant};

#[derive(Debug, PartialEq, Eq)]
pub struct Url {
  pub host: String,
  pub port: u16,
  pub path_prefix: String,
}

pub fn parse_http_url(url: &str) -> Option<Url> {
  let rest = url.strip_prefix("http://")?;
  let (authority, path) = match rest.find('/') {
    Some(i) => (&rest[..i], rest[i..].trim_end_matches('/')),
    None => (rest, ""),
  };
  let (host, port) = if let Some(v6) = authority.strip_prefix('[') {
    let (h, after) = v6.split_once(']')?;
    let port = match after.strip_prefix(':') {
      Some(p) => p.parse().ok()?,
      None => 80,
    };
    (h, port)
  } else {
    match authority.rsplit_once(':') {
      Some((h, p)) => (h, p.parse().ok()?),
      None => (authority, 80),
    }
  };
  if host.is_empty() {
    return None;
  }
  Some(Url { host: host.to_owned(), port, path_prefix: path.to_owned() })
}

fn decode_chunked(mut b: &[u8]) -> Option<Vec<u8>> {
  let mut out = Vec::new();
  loop {
    let line_end = b.windows(2).position(|w| w == b"\r\n")?;
    let size_str = std::str::from_utf8(&b[..line_end]).ok()?;
    let size = usize::from_str_radix(size_str.split(';').next()?.trim(), 16).ok()?;
    b = &b[line_end + 2..];
    if size == 0 {
      return Some(out);
    }
    out.extend_from_slice(b.get(..size)?);
    b = b.get(size + 2..)?;
  }
}

/// The head of the response at the start of `resp`, lowercased, with its
/// length (through the blank line) and status.
fn head_of(resp: &[u8]) -> Option<(String, usize, u16)> {
  let end = resp.windows(4).position(|w| w == b"\r\n\r\n")? + 4;
  let head = String::from_utf8_lossy(&resp[..end]).to_ascii_lowercase();
  let status = head.split_whitespace().nth(1)?.parse().ok()?;
  Some((head, end, status))
}

/// The length of an interim (1xx) response at the start of `resp`.
fn interim_end(resp: &[u8]) -> Option<usize> {
  head_of(resp).filter(|(_, _, status)| (100..200).contains(status)).map(|(_, end, _)| end)
}

/// The length of the complete response in `resp`, if its head says where it
/// ends and it is all there: no body (204, 304), `Content-Length`, or a
/// finished chunked body. `None` also when only the connection closing ends it.
fn response_end(resp: &[u8]) -> Option<usize> {
  let (head, end, status) = head_of(resp)?;
  if status == 204 || status == 304 {
    return Some(end);
  }
  let header = |name: &str| head.lines().find_map(|l| l.strip_prefix(name).map(|v| v.trim().to_owned()));
  if header("transfer-encoding:").is_some_and(|v| v.contains("chunked")) {
    return decode_chunked(&resp[end..]).map(|_| resp.len());
  }
  let len: usize = header("content-length:")?.parse().ok()?;
  (resp.len() >= end + len).then_some(end + len)
}

/// POSTs JSON to `base + path` within `budget`. Returns (status, body).
pub fn post_json(base: &str, path: &str, token: Option<&str>, body: &[u8], budget: Duration) -> std::io::Result<(u16, Vec<u8>)> {
  let invalid = |m: &str| std::io::Error::new(std::io::ErrorKind::InvalidInput, m.to_owned());
  let url = parse_http_url(base).ok_or_else(|| invalid("only http:// URLs are supported here"))?;
  let start = Instant::now();
  let left = || budget.saturating_sub(start.elapsed()).max(Duration::from_millis(1));
  let mut addrs: Vec<SocketAddr> = (url.host.as_str(), url.port).to_socket_addrs()?.collect();
  // Each address in turn, IPv4 first: `localhost` is often `::1` first on
  // Windows, local servers mostly listen on 127.0.0.1, and a refused
  // connect costs Windows about 2 s.
  addrs.sort_by_key(SocketAddr::is_ipv6);
  let mut s = Err(invalid("host has no address"));
  for addr in &addrs {
    s = TcpStream::connect_timeout(addr, left());
    if s.is_ok() {
      break;
    }
  }
  let mut s = s?;
  s.set_nodelay(true)?;
  s.set_write_timeout(Some(left()))?;
  let mut req = format!(
    "POST {}{} HTTP/1.1\r\nHost: {}:{}\r\nContent-Type: application/json\r\nContent-Length: {}\r\nConnection: close\r\nUser-Agent: claudash-relay/{}\r\n",
    url.path_prefix,
    path,
    if url.host.contains(':') { format!("[{}]", url.host) } else { url.host.clone() },
    url.port,
    body.len(),
    crate::ident::VERSION
  );
  if let Some(t) = token {
    req.push_str(&format!("Authorization: Bearer {t}\r\n"));
  }
  req.push_str("\r\n");
  s.write_all(req.as_bytes())?;
  s.write_all(body)?;
  // Read until the response is complete (a server may keep the connection
  // open despite `Connection: close`), else until it closes.
  let mut resp = Vec::new();
  let mut buf = [0u8; 8192];
  loop {
    while let Some(end) = interim_end(&resp) {
      resp.drain(..end);
    }
    if let Some(end) = response_end(&resp) {
      resp.truncate(end);
      break;
    }
    s.set_read_timeout(Some(left()))?;
    match s.read(&mut buf) {
      Ok(0) => break,
      Ok(n) => resp.extend_from_slice(&buf[..n]),
      Err(e) => return Err(e),
    }
    if start.elapsed() >= budget {
      return Err(std::io::Error::new(std::io::ErrorKind::TimedOut, "out of time"));
    }
  }
  let head_end = resp.windows(4).position(|w| w == b"\r\n\r\n").ok_or_else(|| invalid("bad HTTP response"))?;
  let head = String::from_utf8_lossy(&resp[..head_end]).to_string();
  let status: u16 = head.split_whitespace().nth(1).and_then(|s| s.parse().ok()).ok_or_else(|| invalid("bad status line"))?;
  let raw_body = &resp[head_end + 4..];
  let chunked = head.lines().any(|l| {
    let l = l.to_ascii_lowercase();
    l.starts_with("transfer-encoding:") && l.contains("chunked")
  });
  let body = if chunked { decode_chunked(raw_body).ok_or_else(|| invalid("bad chunked body"))? } else { raw_body.to_vec() };
  Ok((status, body))
}

#[cfg(test)]
mod tests {
  use super::*;

  #[test]
  fn urls() {
    assert_eq!(parse_http_url("http://127.0.0.1:7700"), Some(Url { host: "127.0.0.1".into(), port: 7700, path_prefix: "".into() }));
    assert_eq!(
      parse_http_url("http://claudash.local/sub/"),
      Some(Url { host: "claudash.local".into(), port: 80, path_prefix: "/sub".into() })
    );
    assert_eq!(parse_http_url("http://[::1]:7700").unwrap().host, "::1");
    assert_eq!(parse_http_url("https://x"), None);
    assert_eq!(parse_http_url("http://"), None);
  }

  #[test]
  fn chunked() {
    assert_eq!(decode_chunked(b"3\r\nabc\r\n2\r\nde\r\n0\r\n\r\n").unwrap(), b"abcde");
  }

  #[test]
  fn refused_port_fails_fast() {
    let l = std::net::TcpListener::bind("127.0.0.1:0").unwrap();
    let port = l.local_addr().unwrap().port();
    drop(l);
    let t = Instant::now();
    let r = post_json(&format!("http://127.0.0.1:{port}"), "/x", None, b"{}", Duration::from_millis(40));
    assert!(r.is_err());
    assert!(t.elapsed() < Duration::from_millis(500), "{:?}", t.elapsed());
  }

  /// A server that answers `reply` (all at once, or in two pieces) and then
  /// keeps the connection open for 10 s.
  fn keep_alive_server(reply: &'static [&'static [u8]]) -> String {
    let l = std::net::TcpListener::bind("127.0.0.1:0").unwrap();
    let base = format!("http://{}", l.local_addr().unwrap());
    std::thread::spawn(move || {
      let (mut c, _) = l.accept().unwrap();
      let mut buf = [0u8; 4096];
      let mut got = Vec::new();
      while !got.ends_with(b"{}") {
        let n = c.read(&mut buf).unwrap();
        got.extend_from_slice(&buf[..n]);
      }
      for part in reply {
        c.write_all(part).unwrap();
        std::thread::sleep(Duration::from_millis(30));
      }
      std::thread::sleep(Duration::from_secs(10));
    });
    base
  }

  /// A server that ignores `Connection: close` doesn't make the POST wait
  /// for the budget: the response ends where its head says.
  #[test]
  fn a_kept_open_connection_ends_with_the_response() {
    type Reply = &'static [&'static [u8]];
    let cases: [(Reply, u16, &[u8]); 5] = [
      (&[b"HTTP/1.1 204 No Content\r\n\r\n"], 204, b""),
      (&[b"HTTP/1.1 200 OK\r\nContent-Length: 5\r\n\r\nhe", b"llo"], 200, b"hello"),
      (&[b"HTTP/1.1 200 OK\r\nTransfer-Encoding: chunked\r\n\r\n3\r\nabc\r\n", b"0\r\n\r\n"], 200, b"abc"),
      (&[b"HTTP/1.1 100 Continue\r\n\r\n", b"HTTP/1.1 202 Accepted\r\ncontent-length: 2\r\n\r\nok"], 202, b"ok"),
      (&[b"HTTP/1.1 401 Unauthorized\r\nContent-Length: 0\r\n\r\n"], 401, b""),
    ];
    for (reply, status, body) in cases {
      let base = keep_alive_server(reply);
      let t = Instant::now();
      let (got_status, got_body) = post_json(&base, "/n", None, b"{}", Duration::from_secs(5)).unwrap();
      assert_eq!((got_status, got_body.as_slice()), (status, body));
      assert!(t.elapsed() < Duration::from_secs(2), "waited {:?} for {reply:?}", t.elapsed());
    }
  }

  #[test]
  fn response_ends() {
    assert_eq!(response_end(b"HTTP/1.1 204 No Content\r\n\r\n"), Some(27));
    assert_eq!(response_end(b"HTTP/1.1 200 OK\r\nContent-Length: 3\r\n\r\nab"), None);
    assert_eq!(response_end(b"HTTP/1.1 200 OK\r\n\r\nno length: read to close"), None);
    assert_eq!(response_end(b"HTTP/1.1 200 OK\r\nContent-"), None);
  }

  /// `localhost` with a server on 127.0.0.1 only connects whatever order
  /// the names resolve in (`::1` is often first on Windows).
  #[test]
  fn localhost_tries_each_address() {
    let base = keep_alive_server(&[b"HTTP/1.1 204 No Content\r\n\r\n"]);
    let port = base.rsplit(':').next().unwrap();
    let (status, _) = post_json(&format!("http://localhost:{port}"), "/n", None, b"{}", Duration::from_secs(5)).unwrap();
    assert_eq!(status, 204);
  }
}
