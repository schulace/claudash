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

/// POSTs JSON to `base + path` within `budget`. Returns (status, body).
pub fn post_json(base: &str, path: &str, token: Option<&str>, body: &[u8], budget: Duration) -> std::io::Result<(u16, Vec<u8>)> {
    let invalid = |m: &str| std::io::Error::new(std::io::ErrorKind::InvalidInput, m.to_owned());
    let url = parse_http_url(base).ok_or_else(|| invalid("only http:// URLs are supported here"))?;
    let start = Instant::now();
    let left = || budget.saturating_sub(start.elapsed()).max(Duration::from_millis(1));
    let addrs: Vec<SocketAddr> = (url.host.as_str(), url.port).to_socket_addrs()?.collect();
    let addr = addrs.first().ok_or_else(|| invalid("host has no address"))?;
    let mut s = TcpStream::connect_timeout(addr, left())?;
    s.set_nodelay(true)?;
    s.set_write_timeout(Some(left()))?;
    let mut req = format!(
        "POST {}{} HTTP/1.1\r\nHost: {}:{}\r\nContent-Type: application/json\r\nContent-Length: {}\r\nConnection: close\r\nUser-Agent: claudash-relay/{}\r\n",
        url.path_prefix,
        path,
        url.host,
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
    let mut resp = Vec::new();
    let mut buf = [0u8; 8192];
    loop {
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
        assert_eq!(
            parse_http_url("http://127.0.0.1:7700"),
            Some(Url { host: "127.0.0.1".into(), port: 7700, path_prefix: "".into() })
        );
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
}
