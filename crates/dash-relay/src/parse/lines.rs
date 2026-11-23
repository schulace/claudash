//! Splitting byte streams into lines. `\n` and `\r\n` end a line; a lone
//! `\r` ends an *update* (a progress bar redrawn in place), which
//! [`CrThrottle`] thins to the last one per 250 ms window.

use serde::{Deserialize, Serialize};
use std::time::{Duration, Instant};

/// Lines longer than this are dropped and counted as errors.
pub const MAX_LINE: usize = 1 << 20;

/// How often `\r` updates are sent at most.
pub const CR_WINDOW: Duration = Duration::from_millis(250);

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum LineEnd {
    /// `\n`, `\r\n`, or the end of the input.
    Lf,
    /// A lone `\r`.
    Cr,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Piece {
    Line { text: String, end: LineEnd },
    /// A line over [`MAX_LINE`] bytes was dropped.
    TooLong { len: usize },
}

/// The part of a stream after the last line end, saved in file cursors.
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct Partial {
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub buf: Vec<u8>,
    /// The stream ended right after a `\r`; the next byte decides whether
    /// it was `\r\n`.
    #[serde(default, skip_serializing_if = "std::ops::Not::not")]
    pub pending_cr: bool,
    /// Bytes skipped from a line that grew past [`MAX_LINE`]; 0 if none.
    #[serde(default, skip_serializing_if = "is_zero")]
    pub overflow: usize,
}

fn is_zero(n: &usize) -> bool {
    *n == 0
}

#[derive(Debug, Default)]
pub struct LineSplitter {
    p: Partial,
}

impl LineSplitter {
    pub fn new() -> Self {
        Self::default()
    }

    pub fn from_partial(p: Partial) -> Self {
        Self { p }
    }

    pub fn partial(&self) -> &Partial {
        &self.p
    }

    fn emit(&mut self, end: LineEnd, out: &mut Vec<Piece>) {
        if self.p.overflow > 0 {
            out.push(Piece::TooLong { len: self.p.overflow + self.p.buf.len() });
            self.p.overflow = 0;
            self.p.buf.clear();
            return;
        }
        let text = String::from_utf8_lossy(&self.p.buf).into_owned();
        self.p.buf.clear();
        out.push(Piece::Line { text, end });
    }

    fn push_byte(&mut self, b: u8) {
        if self.p.overflow > 0 {
            self.p.overflow += 1;
            return;
        }
        self.p.buf.push(b);
        if self.p.buf.len() > MAX_LINE {
            self.p.overflow = self.p.buf.len();
            self.p.buf = Vec::new();
        }
    }

    pub fn push(&mut self, bytes: &[u8], out: &mut Vec<Piece>) {
        for &b in bytes {
            if self.p.pending_cr {
                self.p.pending_cr = false;
                if b == b'\n' {
                    self.emit(LineEnd::Lf, out);
                    continue;
                }
                self.emit(LineEnd::Cr, out);
            }
            match b {
                b'\n' => self.emit(LineEnd::Lf, out),
                b'\r' => self.p.pending_cr = true,
                _ => self.push_byte(b),
            }
        }
    }

    /// End of the stream: whatever is left becomes a last line.
    pub fn finish(&mut self, out: &mut Vec<Piece>) {
        if self.p.pending_cr {
            self.p.pending_cr = false;
            self.emit(LineEnd::Cr, out);
        }
        if !self.p.buf.is_empty() || self.p.overflow > 0 {
            self.emit(LineEnd::Lf, out);
        }
    }
}

/// Sends `\r` updates at most once per window: the first update right
/// away, then the newest one when the window has passed. A `\n` line sends
/// any held update first, so order is kept.
#[derive(Debug)]
pub struct CrThrottle<T> {
    window: Duration,
    last_sent: Option<Instant>,
    held: Option<T>,
}

impl<T> CrThrottle<T> {
    pub fn new(window: Duration) -> Self {
        Self { window, last_sent: None, held: None }
    }

    pub fn offer(&mut self, item: T, end: LineEnd, now: Instant, out: &mut Vec<T>) {
        match end {
            LineEnd::Lf => {
                if let Some(h) = self.held.take() {
                    out.push(h);
                }
                out.push(item);
            }
            LineEnd::Cr => {
                let due = self.last_sent.is_none_or(|t| now.duration_since(t) >= self.window);
                if due {
                    self.held = None;
                    self.last_sent = Some(now);
                    out.push(item);
                } else {
                    self.held = Some(item);
                }
            }
        }
    }

    /// When the held update should go out, if one is held.
    pub fn deadline(&self) -> Option<Instant> {
        self.held.as_ref().map(|_| self.last_sent.map_or_else(Instant::now, |t| t + self.window))
    }

    /// The held update, if its window has passed.
    pub fn due(&mut self, now: Instant) -> Option<T> {
        let d = self.deadline()?;
        if now >= d {
            self.last_sent = Some(now);
            self.held.take()
        } else {
            None
        }
    }

    /// Whatever is held, regardless of time (end of stream).
    pub fn take(&mut self) -> Option<T> {
        self.held.take()
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn lines(chunks: &[&[u8]]) -> Vec<Piece> {
        let mut s = LineSplitter::new();
        let mut out = Vec::new();
        for c in chunks {
            s.push(c, &mut out);
        }
        s.finish(&mut out);
        out
    }

    fn l(t: &str, end: LineEnd) -> Piece {
        Piece::Line { text: t.into(), end }
    }

    #[test]
    fn splits_lf_crlf_cr() {
        assert_eq!(
            lines(&[b"a\nb\r\nc\rd\r", b"\ne"]),
            vec![l("a", LineEnd::Lf), l("b", LineEnd::Lf), l("c", LineEnd::Cr), l("d", LineEnd::Lf), l("e", LineEnd::Lf)]
        );
        // \r at the end of a chunk followed by another \r
        assert_eq!(lines(&[b"x\r", b"\ry\r"]), vec![l("x", LineEnd::Cr), l("", LineEnd::Cr), l("y", LineEnd::Cr)]);
        assert_eq!(lines(&[b"ab", b"c\n"]), vec![l("abc", LineEnd::Lf)]);
        assert_eq!(lines(&[b"\xff\xfeok\n"]), vec![l("\u{fffd}\u{fffd}ok", LineEnd::Lf)]);
        assert!(lines(&[]).is_empty());
    }

    #[test]
    fn partial_round_trip() {
        let mut s = LineSplitter::new();
        let mut out = Vec::new();
        s.push(b"one\ntw", &mut out);
        let saved = serde_json::to_string(s.partial()).unwrap();
        let mut s2 = LineSplitter::from_partial(serde_json::from_str(&saved).unwrap());
        s2.push(b"o\n", &mut out);
        assert_eq!(out, vec![l("one", LineEnd::Lf), l("two", LineEnd::Lf)]);
        let mut s3 = LineSplitter::new();
        s3.push(b"x\r", &mut out);
        assert!(s3.partial().pending_cr);
    }

    #[test]
    fn long_lines_are_dropped() {
        let big = vec![b'x'; MAX_LINE + 10];
        let mut s = LineSplitter::new();
        let mut out = Vec::new();
        s.push(&big, &mut out);
        s.push(b"yy\nok\n", &mut out);
        assert_eq!(out, vec![Piece::TooLong { len: MAX_LINE + 12 }, l("ok", LineEnd::Lf)]);
        assert!(s.partial().buf.capacity() < MAX_LINE);
    }

    #[test]
    fn throttle_keeps_last_update_per_window() {
        let t0 = Instant::now();
        let ms = |n| t0 + Duration::from_millis(n);
        let mut th = CrThrottle::new(CR_WINDOW);
        let mut out = Vec::new();
        th.offer(1, LineEnd::Cr, ms(0), &mut out); // first: sent
        th.offer(2, LineEnd::Cr, ms(50), &mut out); // held
        th.offer(3, LineEnd::Cr, ms(100), &mut out); // replaces 2
        assert_eq!(out, vec![1]);
        assert_eq!(th.deadline(), Some(ms(250)));
        assert_eq!(th.due(ms(200)), None);
        assert_eq!(th.due(ms(260)), Some(3));
        th.offer(4, LineEnd::Cr, ms(300), &mut out); // within window of 260: held
        th.offer(5, LineEnd::Lf, ms(310), &mut out); // flushes 4 first
        assert_eq!(out, vec![1, 4, 5]);
        th.offer(6, LineEnd::Cr, ms(600), &mut out);
        assert_eq!(out, vec![1, 4, 5, 6]);
        th.offer(7, LineEnd::Cr, ms(610), &mut out);
        assert_eq!(th.take(), Some(7));
        assert_eq!(th.deadline(), None);
    }
}
