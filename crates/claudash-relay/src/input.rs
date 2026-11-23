//! One input (a pipe, a file): bytes → lines → parsed records → messages,
//! with `\r` updates throttled and parse errors counted for reports.

use crate::ident;
use crate::parse::lines::{CR_WINDOW, CrThrottle, LineEnd, LineSplitter, Partial, Piece};
use crate::parse::{Parsed, ParseOpts, parse_line, tqdm};
use claudash_proto::api::events;
use claudash_proto::ingest::{Body, Event, Level, Message, Record, Scalar, StreamKind};
use claudash_proto::{FieldName, RunRef};
use std::collections::{BTreeMap, VecDeque};
use std::sync::Mutex;
use std::time::{Duration, Instant};

/// Up to this many sample lines per input per report window.
pub const MAX_SAMPLES: usize = 3;
pub const REPORT_EVERY: Duration = Duration::from_secs(60);

#[derive(Debug, Default)]
struct InputErrors {
    total: u64,
    new: u64,
    samples: Vec<String>,
}

/// Counts lines that couldn't be parsed, per input, and turns them into
/// `warn` events on `claudash-relay/<host>` with up to 3 samples per minute.
#[derive(Debug, Default)]
pub struct ErrorReporter {
    inputs: Mutex<BTreeMap<String, InputErrors>>,
}

impl ErrorReporter {
    pub fn new() -> Self {
        Self::default()
    }

    pub fn record(&self, input: &str, line: &str, why: &str) {
        let mut m = self.inputs.lock().unwrap_or_else(|e| e.into_inner());
        let e = m.entry(input.to_owned()).or_default();
        e.total += 1;
        e.new += 1;
        if e.samples.len() < MAX_SAMPLES {
            let mut l: String = line.chars().take(300).collect();
            if l.len() < line.len() {
                l.push('…');
            }
            e.samples.push(format!("{why}: {l}"));
        }
    }

    pub fn total(&self) -> u64 {
        self.inputs.lock().unwrap_or_else(|e| e.into_inner()).values().map(|e| e.total).sum()
    }

    /// Events for inputs with new errors since the last call.
    pub fn report(&self) -> Vec<Message> {
        let mut m = self.inputs.lock().unwrap_or_else(|e| e.into_inner());
        let mut out = Vec::new();
        for (input, e) in m.iter_mut().filter(|(_, e)| e.new > 0) {
            let mut attrs = claudash_proto::Attrs::new();
            attrs.insert("input".into(), input.clone().into());
            attrs.insert("count".into(), e.new.into());
            attrs.insert("total".into(), e.total.into());
            attrs.insert("samples".into(), std::mem::take(&mut e.samples).into());
            let ev = Event {
                name: Some(events::PARSE_ERRORS.into()),
                msg: Some(format!("{} lines from {input} could not be parsed", e.new)),
                attrs,
            };
            out.push(ident::message(ident::relay_run(), None, Level::Warn, Body::Event(ev)));
            e.new = 0;
        }
        out
    }
}

/// Where an input's lines go and how they are read.
#[derive(Debug, Clone)]
pub struct InputSpec {
    /// Shown in error reports: `stdout of train`, a file path.
    pub name: String,
    pub run: RunRef,
    pub owner: Option<RunRef>,
    pub stream: Option<StreamKind>,
    pub opts: ParseOpts,
    /// Lines may set `source` / `run` themselves.
    pub allow_override: bool,
}

pub struct Input {
    pub spec: InputSpec,
    splitter: LineSplitter,
    throttle: CrThrottle<Message>,
    /// The last lines (`\n`-terminated), if kept.
    tail: Option<(usize, VecDeque<String>)>,
    last_feed: Option<Instant>,
    /// The unterminated progress bar last sent by `tick`.
    peeked: Option<String>,
}

fn take_str(fields: &mut BTreeMap<FieldName, Scalar>, key: &str) -> Option<String> {
    let k = FieldName::new(key).ok()?;
    match fields.get(&k) {
        Some(Scalar::Str(_)) => match fields.remove(&k) {
            Some(Scalar::Str(s)) => Some(s),
            _ => None,
        },
        _ => None,
    }
}

/// The run a line names itself: `run=source/name`, or `source=…` plus `run=…`.
fn override_run(default: &RunRef, fields: &mut BTreeMap<FieldName, Scalar>) -> Result<Option<RunRef>, String> {
    let source = take_str(fields, "source");
    let run = take_str(fields, "run");
    let r = match (source, run) {
        (None, None) => return Ok(None),
        (None, Some(r)) if r.contains('/') => r.parse().map_err(|e| format!("run {r:?}: {e}"))?,
        (None, Some(r)) => format!("{}/{r}", default.source).parse().map_err(|e| format!("run {r:?}: {e}"))?,
        (Some(s), Some(r)) => format!("{s}/{r}").parse().map_err(|e| format!("run {s}/{r}: {e}"))?,
        (Some(s), None) => format!("{s}/{}", default.run).parse().map_err(|e| format!("source {s:?}: {e}"))?,
    };
    Ok(Some(r))
}

impl Input {
    pub fn new(spec: InputSpec) -> Self {
        Self { spec, splitter: LineSplitter::new(), throttle: CrThrottle::new(CR_WINDOW), tail: None, last_feed: None, peeked: None }
    }

    pub fn with_partial(spec: InputSpec, partial: Partial) -> Self {
        Self { splitter: LineSplitter::from_partial(partial), ..Self::new(spec) }
    }

    /// Keep the last `n` lines (for `claudash relay run`'s stderr tail).
    pub fn keep_tail(mut self, n: usize) -> Self {
        self.tail = Some((n, VecDeque::with_capacity(n)));
        self
    }

    pub fn tail(&self) -> Vec<String> {
        self.tail.as_ref().map(|(_, t)| t.iter().cloned().collect()).unwrap_or_default()
    }

    pub fn partial(&self) -> &Partial {
        self.splitter.partial()
    }

    /// Turns a parsed line into a record message.
    pub fn to_message(&self, mut p: Parsed, raw: &str, errors: &ErrorReporter) -> Message {
        let mut run = self.spec.run.clone();
        if self.spec.allow_override {
            match override_run(&run, &mut p.fields) {
                Ok(Some(r)) => run = r,
                Ok(None) => {}
                Err(e) => p.errors.push(e),
            }
        }
        if let Some(e) = p.errors.first() {
            errors.record(&self.spec.name, raw, e);
        }
        let rec = Record { stream: self.spec.stream, msg: p.msg, fields: p.fields };
        ident::message(run, self.spec.owner.clone(), p.level, Body::Record(rec))
    }

    fn piece(&mut self, piece: Piece, now: Instant, errors: &ErrorReporter, out: &mut Vec<Message>) {
        match piece {
            Piece::TooLong { len } => {
                errors.record(&self.spec.name, &format!("<{len} bytes>"), "line longer than 1 MiB");
            }
            Piece::Line { text, end } => {
                if end == LineEnd::Lf
                    && let Some((n, tail)) = &mut self.tail
                {
                    let clean = crate::parse::strip_ansi(&text).trim_end().to_owned();
                    if !clean.is_empty() {
                        if tail.len() == *n {
                            tail.pop_front();
                        }
                        tail.push_back(clean);
                    }
                }
                let Some(p) = parse_line(&text, self.spec.stream, &self.spec.opts) else { return };
                let m = self.to_message(p, &text, errors);
                self.throttle.offer(m, end, now, out);
            }
        }
    }

    pub fn feed(&mut self, bytes: &[u8], now: Instant, errors: &ErrorReporter, out: &mut Vec<Message>) {
        let mut pieces = Vec::new();
        self.splitter.push(bytes, &mut pieces);
        for p in pieces {
            self.piece(p, now, errors, out);
        }
        self.last_feed = Some(now);
    }

    /// The unterminated rest of the stream, if it is a progress bar not yet
    /// sent. tqdm writes `\r` *before* each redraw, so the newest state sits
    /// there until the next redraw.
    fn unsent_bar(&self) -> Option<String> {
        let buf = &self.splitter.partial().buf;
        if buf.is_empty() {
            return None;
        }
        let text = String::from_utf8_lossy(buf).into_owned();
        if self.peeked.as_deref() == Some(text.as_str()) {
            return None;
        }
        let clean = crate::parse::strip_ansi(&text);
        tqdm::is_tqdm(clean.trim_end()).then_some(text)
    }

    /// Sends a held `\r` update whose window has passed, and a progress bar
    /// that has been waiting unterminated for a window (sent as an update
    /// without consuming it).
    pub fn tick(&mut self, now: Instant, out: &mut Vec<Message>) {
        if let Some(m) = self.throttle.due(now) {
            out.push(m);
        }
        let idle = self.last_feed.is_some_and(|t| now.duration_since(t) >= CR_WINDOW);
        if idle && let Some(text) = self.unsent_bar() {
            if let Some(p) = parse_line(&text, self.spec.stream, &self.spec.opts) {
                let m = self.to_message(p, &text, &ErrorReporter::new());
                self.throttle.offer(m, LineEnd::Cr, now, out);
            }
            self.peeked = Some(text);
        }
    }

    pub fn deadline(&self) -> Option<Instant> {
        let bar = self.last_feed.filter(|_| self.unsent_bar().is_some()).map(|t| t + CR_WINDOW);
        match (self.throttle.deadline(), bar) {
            (Some(a), Some(b)) => Some(a.min(b)),
            (a, b) => a.or(b),
        }
    }

    /// End of the stream: the partial line and any held update go out.
    pub fn finish(&mut self, now: Instant, errors: &ErrorReporter, out: &mut Vec<Message>) {
        let mut pieces = Vec::new();
        self.splitter.finish(&mut pieces);
        for p in pieces {
            self.piece(p, now, errors, out);
        }
        if let Some(m) = self.throttle.take() {
            out.push(m);
        }
    }

    /// Sends held updates without ending the stream (a file going idle).
    pub fn flush_held(&mut self, out: &mut Vec<Message>) {
        if let Some(m) = self.throttle.take() {
            out.push(m);
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::parse::Format;

    fn spec(allow_override: bool) -> InputSpec {
        InputSpec {
            name: "test".into(),
            run: "train/a".parse().unwrap(),
            owner: Some("claude-code/s".parse().unwrap()),
            stream: Some(StreamKind::Stderr),
            opts: ParseOpts { format: Format::Auto, ..Default::default() },
            allow_override,
        }
    }

    fn rec(m: &Message) -> &Record {
        match &m.body {
            Body::Record(r) => r,
            b => panic!("not a record: {b:?}"),
        }
    }

    #[test]
    fn lines_become_records_and_progress_is_throttled() {
        let errors = ErrorReporter::new();
        let mut i = Input::new(spec(false)).keep_tail(2);
        let mut out = Vec::new();
        let t0 = Instant::now();
        i.feed(b"step=1 loss=0.5\nplain\n", t0, &errors, &mut out);
        for n in 0..10 {
            // tqdm writes "\r" before each redraw
            let line = format!("\rtrain: {n}0%|# | {n}/10 [00:01<00:01, 1.0it/s]");
            i.feed(line.as_bytes(), t0 + Duration::from_millis(n * 10), &errors, &mut out);
        }
        let n_of = |m: &Message| rec(m).fields[&FieldName::new("train.n").unwrap()].clone();
        assert_eq!(out.len(), 3, "two lines plus the first update");
        assert!(i.deadline().is_some());
        let ms = |n| t0 + Duration::from_millis(n);
        i.tick(ms(300), &mut out);
        assert_eq!(out.len(), 4);
        assert_eq!(n_of(&out[3]), Scalar::Num(8.0));
        // the newest redraw is still unterminated: sent once it has waited a window
        i.tick(ms(400), &mut out);
        assert_eq!(out.len(), 4);
        assert!(i.deadline().is_some());
        i.tick(ms(700), &mut out);
        assert_eq!(out.len(), 5);
        assert_eq!(n_of(&out[4]), Scalar::Num(9.0));
        i.tick(ms(2000), &mut out);
        assert_eq!(out.len(), 5, "not sent twice");
        assert_eq!(i.deadline(), None);
        i.feed(b"\noops {bad\nlast", ms(2100), &errors, &mut out);
        i.finish(ms(2100), &errors, &mut out);
        assert_eq!(out.len(), 8);
        assert_eq!(out[0].level, Level::Info);
        assert_eq!(out[1].level, Level::Warn, "plain stderr");
        assert_eq!(out[0].owner.as_ref().unwrap().to_string(), "claude-code/s");
        assert_eq!(rec(&out[0]).stream, Some(StreamKind::Stderr));
        assert_eq!(i.tail(), vec!["oops {bad".to_string(), "last".to_string()]);
        assert_eq!(errors.total(), 0, "text fallback is not an error in auto mode for non-JSON");
    }

    #[test]
    fn errors_are_reported_with_samples() {
        let errors = ErrorReporter::new();
        let mut i = Input::new(spec(false));
        let mut out = Vec::new();
        for _ in 0..5 {
            i.feed(b"{broken json\n", Instant::now(), &errors, &mut out);
        }
        assert_eq!(out.len(), 5, "bad lines still go on as text");
        let r = errors.report();
        assert_eq!(r.len(), 1);
        let Body::Event(ev) = &r[0].body else { panic!() };
        assert_eq!(ev.attrs["count"], 5);
        assert_eq!(ev.attrs["samples"].as_array().unwrap().len(), MAX_SAMPLES);
        assert_eq!(r[0].level, Level::Warn);
        assert!(errors.report().is_empty());
    }

    #[test]
    fn lines_may_name_their_run() {
        let errors = ErrorReporter::new();
        let mut out = Vec::new();
        let mut i = Input::new(spec(true));
        i.feed(b"run=other/x step=1\nrun=y step=2\nsource=s2 run=z a=1\nstep=3\nrun=\"bad\\nname\" b=1\n", Instant::now(), &errors, &mut out);
        let runs: Vec<String> = out.iter().map(|m| m.run.to_string()).collect();
        assert_eq!(runs, vec!["other/x", "train/y", "s2/z", "train/a", "train/a"]);
        assert!(!rec(&out[0]).fields.contains_key(&FieldName::new("run").unwrap()));
        let mut i = Input::new(spec(false));
        out.clear();
        i.feed(b"run=other/x step=1\n", Instant::now(), &errors, &mut out);
        assert_eq!(out[0].run.to_string(), "train/a");
        assert!(rec(&out[0]).fields.contains_key(&FieldName::new("run").unwrap()));
    }
}
