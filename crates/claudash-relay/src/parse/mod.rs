//! Loose parsing (design §6.5). The relay only parses structure and sets the
//! level; what a field means is decided by ingest rules on the server.
//!
//! [`Format::Auto`] decides per line, first match wins:
//!
//! 1. starts with `{`: JSON ([`json`]); if that fails, a Python dict repr
//!    ([`pydict`], `{'loss': 0.42, 'epoch': 1.0}`); if that fails too, text
//!    with the JSON error noted;
//! 2. a tqdm bar ([`tqdm`]);
//! 3. only `key=value` pairs, apart from a leading level or timestamp
//!    ([`logfmt`]);
//! 4. `key: <number>` metrics and `Epoch 3/30` counters with progress noise
//!    ([`colon`], Keras and hand-written trainer prints);
//! 5. otherwise text.
//!
//! Python dict and colon lines keep the whole line as the message, and the
//! input's `extract` regexes run on them as on text lines.

pub mod colon;
pub mod json;
pub mod lines;
pub mod logfmt;
pub mod pydict;
pub mod tqdm;

use crate::level::{LevelRules, prefix_level};
use claudash_proto::FieldName;
use claudash_proto::ingest::{Level, NonFinite, Scalar, StreamKind};
use regex::Regex;
use serde::Deserialize;
use std::borrow::Cow;
use std::collections::BTreeMap;
use std::sync::LazyLock;

pub type Fields = BTreeMap<FieldName, Scalar>;

#[derive(Debug, Clone, Copy, PartialEq, Eq, Default, Deserialize, clap::ValueEnum)]
#[serde(rename_all = "lowercase")]
pub enum Format {
    /// Per line: `{` → json, else Python dict; tqdm shape → tqdm; all
    /// `key=value` → logfmt; `key: <number>` / `Epoch 3/30` → colon; otherwise text.
    #[default]
    Auto,
    Logfmt,
    Json,
    Text,
    Tqdm,
    /// Python dict reprs: `{'loss': 0.42, 'epoch': 1.0}`.
    Pydict,
    /// `key: <number>` metrics and `Epoch 3/30` counters (Keras and similar).
    Colon,
}

/// How one input is parsed.
#[derive(Debug, Clone, Default)]
pub struct ParseOpts {
    pub format: Format,
    pub levels: LevelRules,
    /// For text lines: named groups become fields.
    pub extract: Vec<Regex>,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum LineKind {
    Text,
    Logfmt,
    Json,
    Tqdm,
    PyDict,
    Colon,
}

/// One parsed line, ready to become a `record`.
#[derive(Debug, Clone, PartialEq)]
pub struct Parsed {
    pub level: Level,
    pub msg: Option<String>,
    pub fields: Fields,
    /// Problems that didn't stop the line (bad field names, invalid JSON
    /// sent on as text). Counted and reported per input.
    pub errors: Vec<String>,
    pub kind: LineKind,
}

static NUMBER: LazyLock<Regex> =
    LazyLock::new(|| Regex::new(r"^[+-]?(?:\d+\.?\d*|\.\d+)(?:[eE][+-]?\d+)?$").unwrap());

/// A bare value: numbers, `true`/`false` (also `True`, `TRUE`), `nan`,
/// `inf`, `-inf` become typed; everything else stays a string.
pub fn typed_value(s: &str) -> Scalar {
    match s {
        "true" | "True" | "TRUE" => return Scalar::Bool(true),
        "false" | "False" | "FALSE" => return Scalar::Bool(false),
        "nan" | "NaN" | "NAN" | "-nan" => return Scalar::NonFinite(NonFinite::NaN),
        "inf" | "Inf" | "INF" | "+inf" | "infinity" | "Infinity" => return Scalar::NonFinite(NonFinite::Inf),
        "-inf" | "-Inf" | "-INF" | "-infinity" | "-Infinity" => return Scalar::NonFinite(NonFinite::NegInf),
        _ => {}
    }
    if NUMBER.is_match(s)
        && let Ok(x) = s.parse::<f64>()
    {
        return match NonFinite::from_f64(x) {
            Some(nf) => Scalar::NonFinite(nf),
            None => Scalar::Num(x),
        };
    }
    Scalar::Str(s.to_owned())
}

/// Adds a field, or notes an error if the name isn't a valid field name.
pub fn insert_field(fields: &mut Fields, errors: &mut Vec<String>, name: &str, v: Scalar) {
    match FieldName::new(name) {
        Ok(n) => {
            fields.insert(n, v);
        }
        Err(e) => errors.push(format!("field {name:?}: {e}")),
    }
}

/// Removes ANSI escape sequences (colors, cursor movement).
pub fn strip_ansi(s: &str) -> Cow<'_, str> {
    if !s.contains('\u{1b}') {
        return Cow::Borrowed(s);
    }
    let mut out = String::with_capacity(s.len());
    let mut chars = s.chars().peekable();
    while let Some(c) = chars.next() {
        if c != '\u{1b}' {
            out.push(c);
            continue;
        }
        match chars.peek() {
            Some('[') => {
                chars.next();
                // CSI: parameters until a final byte in @..~
                for c in chars.by_ref() {
                    if ('@'..='~').contains(&c) {
                        break;
                    }
                }
            }
            Some(']') => {
                chars.next();
                // OSC: until BEL or ESC \
                while let Some(c) = chars.next() {
                    if c == '\u{7}' {
                        break;
                    }
                    if c == '\u{1b}' {
                        chars.next();
                        break;
                    }
                }
            }
            Some(_) => {
                chars.next();
            }
            None => {}
        }
    }
    Cow::Owned(out)
}

/// Adds the fields of the input's `extract` regexes (named groups).
fn extract_fields(line: &str, extract: &[Regex], fields: &mut Fields, errors: &mut Vec<String>) {
    for re in extract {
        if let Some(c) = re.captures(line) {
            for name in re.capture_names().flatten() {
                if let Some(m) = c.name(name) {
                    insert_field(fields, errors, name, typed_value(m.as_str()));
                }
            }
        }
    }
}

/// A line parsed by a text-like parser (Python dict, colon), with the
/// `extract` regexes applied as for text.
fn with_extract(mut p: Parsed, line: &str, opts: &ParseOpts) -> Parsed {
    extract_fields(line, &opts.extract, &mut p.fields, &mut p.errors);
    p
}

fn text(line: &str, stream: Option<StreamKind>, opts: &ParseOpts) -> Parsed {
    let mut fields = Fields::new();
    let mut errors = Vec::new();
    extract_fields(line, &opts.extract, &mut fields, &mut errors);
    Parsed {
        level: prefix_level(line).unwrap_or_else(|| opts.levels.plain_for(stream)),
        msg: Some(line.to_owned()),
        fields,
        errors,
        kind: LineKind::Text,
    }
}

fn json_or_text(line: &str, stream: Option<StreamKind>, opts: &ParseOpts) -> Parsed {
    match json::parse(line, &opts.levels) {
        Ok(p) => p,
        Err(e) => {
            let mut p = text(line, stream, opts);
            p.errors.push(e);
            p
        }
    }
}

/// `{` lines in `auto`: JSON, else a Python dict, else text with the JSON error.
fn json_or_pydict(line: &str, stream: Option<StreamKind>, opts: &ParseOpts) -> Parsed {
    let json_err = match json::parse(line, &opts.levels) {
        Ok(p) => return p,
        Err(e) => e,
    };
    match pydict::parse(line, &opts.levels) {
        Ok(p) => with_extract(p, line, opts),
        Err(_) => {
            let mut p = text(line, stream, opts);
            p.errors.push(json_err);
            p
        }
    }
}

fn pydict_or_text(line: &str, stream: Option<StreamKind>, opts: &ParseOpts) -> Parsed {
    match pydict::parse(line, &opts.levels) {
        Ok(p) => with_extract(p, line, opts),
        Err(e) => {
            let mut p = text(line, stream, opts);
            p.errors.push(format!("invalid Python dict: {e}"));
            p
        }
    }
}

fn colon_or_text(line: &str, stream: Option<StreamKind>, opts: &ParseOpts) -> Parsed {
    match colon::parse(line, &opts.levels) {
        Some(p) => with_extract(p, line, opts),
        None => text(line, stream, opts),
    }
}

/// Parses one line (without its line ending). `None` for blank lines.
pub fn parse_line(raw: &str, stream: Option<StreamKind>, opts: &ParseOpts) -> Option<Parsed> {
    let clean = strip_ansi(raw);
    let line = clean.trim_end_matches(['\r', '\n']).trim_end();
    if line.trim().is_empty() {
        return None;
    }
    let mut p = match opts.format {
        Format::Auto => {
            if line.trim_start().starts_with('{') {
                json_or_pydict(line, stream, opts)
            } else if let Some(p) = tqdm::parse(line) {
                p
            } else {
                let tokens = logfmt::tokenize(line);
                if logfmt::looks_like_logfmt(&tokens) {
                    logfmt::parse_tokens(tokens, &opts.levels).unwrap_or_else(|| text(line, stream, opts))
                } else {
                    colon_or_text(line, stream, opts)
                }
            }
        }
        Format::Logfmt => {
            logfmt::parse_tokens(logfmt::tokenize(line), &opts.levels).unwrap_or_else(|| text(line, stream, opts))
        }
        Format::Json => json_or_text(line, stream, opts),
        Format::Text => text(line, stream, opts),
        Format::Tqdm => tqdm::parse(line).unwrap_or_else(|| text(line, stream, opts)),
        Format::Pydict => pydict_or_text(line, stream, opts),
        Format::Colon => colon_or_text(line, stream, opts),
    };
    if let Some(force) = opts.levels.force {
        p.level = force;
    }
    Some(p)
}

#[cfg(test)]
mod tests {
    use super::*;

    fn f(p: &Parsed, k: &str) -> Option<Scalar> {
        p.fields.get(&FieldName::new(k).unwrap()).cloned()
    }

    fn auto(line: &str, stream: StreamKind) -> Parsed {
        parse_line(line, Some(stream), &ParseOpts::default()).unwrap()
    }

    #[test]
    fn typed_values() {
        assert_eq!(typed_value("3"), Scalar::Num(3.0));
        assert_eq!(typed_value("-0.5"), Scalar::Num(-0.5));
        assert_eq!(typed_value(".5"), Scalar::Num(0.5));
        assert_eq!(typed_value("1e-4"), Scalar::Num(1e-4));
        assert_eq!(typed_value("+2"), Scalar::Num(2.0));
        assert_eq!(typed_value("1e999"), Scalar::NonFinite(NonFinite::Inf));
        assert_eq!(typed_value("0x10"), Scalar::Str("0x10".into()));
        assert_eq!(typed_value("1_000"), Scalar::Str("1_000".into()));
        assert_eq!(typed_value("infinityx"), Scalar::Str("infinityx".into()));
        assert_eq!(typed_value("True"), Scalar::Bool(true));
        assert_eq!(typed_value("yes"), Scalar::Str("yes".into()));
        assert_eq!(typed_value(""), Scalar::Str("".into()));
        assert_eq!(typed_value("12:00"), Scalar::Str("12:00".into()));
    }

    /// The level table of design §3.3, row by row.
    #[test]
    fn level_rules_table() {
        assert_eq!(auto("hello", StreamKind::Stdout).level, Level::Trace);
        assert_eq!(auto("hello", StreamKind::Stderr).level, Level::Info, "stderr is not an error channel");
        assert_eq!(auto("hello", StreamKind::File).level, Level::Trace);
        assert_eq!(auto("ERROR cuda out of memory", StreamKind::Stdout).level, Level::Error);
        assert_eq!(auto("[warn] slow", StreamKind::Stdout).level, Level::Warn);
        assert_eq!(auto("info: started", StreamKind::Stderr).level, Level::Info);
        assert_eq!(auto("step=1 level=warning", StreamKind::Stdout).level, Level::Warn);
        assert_eq!(auto(r#"{"level":"err","x":1}"#, StreamKind::Stdout).level, Level::Error);
        assert_eq!(auto("step=1 loss=0.2", StreamKind::Stdout).level, Level::Info);
        assert_eq!(auto("step=1 loss=0.2", StreamKind::Stderr).level, Level::Info);
        assert_eq!(auto(r#"{"x":1}"#, StreamKind::Stderr).level, Level::Info);
        assert_eq!(auto(" 45%|████▌     | 450/1000 [00:10<00:12, 42.1it/s]", StreamKind::Stderr).level, Level::Trace);
    }

    #[test]
    fn configured_levels() {
        let opts = ParseOpts {
            levels: LevelRules { plain: Level::Info, plain_stderr: Level::Error, structured: Level::Debug, force: None },
            ..Default::default()
        };
        assert_eq!(parse_line("x", Some(StreamKind::Stdout), &opts).unwrap().level, Level::Info);
        assert_eq!(parse_line("x", Some(StreamKind::Stderr), &opts).unwrap().level, Level::Error);
        assert_eq!(parse_line("a=1", Some(StreamKind::Stderr), &opts).unwrap().level, Level::Debug);
        assert_eq!(parse_line("WARN x", Some(StreamKind::Stderr), &opts).unwrap().level, Level::Warn);
        let forced = ParseOpts { levels: LevelRules { force: Some(Level::Error), ..Default::default() }, ..Default::default() };
        assert_eq!(parse_line("a=1 level=debug", None, &forced).unwrap().level, Level::Error);
    }

    #[test]
    fn auto_picks_format() {
        assert_eq!(auto(r#"{"a":1}"#, StreamKind::Stdout).kind, LineKind::Json);
        assert_eq!(auto("a=1 b=x", StreamKind::Stdout).kind, LineKind::Logfmt);
        assert_eq!(auto("train: 10%|█ | 1/10 [00:01<00:09, 1.0it/s]", StreamKind::Stdout).kind, LineKind::Tqdm);
        assert_eq!(auto("hello a=1", StreamKind::Stdout).kind, LineKind::Text);
        let bad = auto("{broken", StreamKind::Stdout);
        assert_eq!(bad.kind, LineKind::Text);
        assert_eq!(bad.errors.len(), 1);
        assert_eq!(bad.msg.as_deref(), Some("{broken"));
        assert!(parse_line("   \r\n", None, &ParseOpts::default()).is_none());
    }

    #[test]
    fn text_keeps_line_and_extracts() {
        let opts = ParseOpts {
            format: Format::Text,
            extract: vec![Regex::new(r"Epoch (?P<epoch>\d+)/(?P<epoch_total>\d+)").unwrap(), Regex::new(r"lr (?P<lr>\S+)").unwrap()],
            ..Default::default()
        };
        let p = parse_line("Epoch 3/30 lr 1e-4 step=4", Some(StreamKind::Stdout), &opts).unwrap();
        assert_eq!(p.msg.as_deref(), Some("Epoch 3/30 lr 1e-4 step=4"));
        assert_eq!(f(&p, "epoch"), Some(Scalar::Num(3.0)));
        assert_eq!(f(&p, "epoch_total"), Some(Scalar::Num(30.0)));
        assert_eq!(f(&p, "lr"), Some(Scalar::Num(1e-4)));
        assert_eq!(f(&p, "step"), None);
        // explicit formats
        let lf = ParseOpts { format: Format::Logfmt, ..Default::default() };
        let p = parse_line("hello there step=4", None, &lf).unwrap();
        assert_eq!((p.kind, p.msg.as_deref()), (LineKind::Logfmt, Some("hello there")));
        let p = parse_line("no pairs here", None, &lf).unwrap();
        assert_eq!(p.kind, LineKind::Text);
        let tq = ParseOpts { format: Format::Tqdm, ..Default::default() };
        assert_eq!(parse_line("not a bar", None, &tq).unwrap().kind, LineKind::Text);
        let js = ParseOpts { format: Format::Json, ..Default::default() };
        assert_eq!(parse_line("a=1", None, &js).unwrap().errors.len(), 1);
    }

    #[test]
    fn auto_python_trainer_lines() {
        let line = "{'loss': 0.4213, 'grad_norm': 1.2, 'learning_rate': 5e-05, 'epoch': 1.0}";
        let p = auto(line, StreamKind::Stdout);
        assert_eq!((p.kind, p.msg.as_deref(), p.level), (LineKind::PyDict, Some(line), Level::Info));
        assert_eq!(f(&p, "learning_rate"), Some(Scalar::Num(5e-05)));
        assert!(p.errors.is_empty());
        // valid JSON stays JSON, also with single-quoted text inside
        assert_eq!(auto(r#"{"a":"it's"}"#, StreamKind::Stdout).kind, LineKind::Json);
        let p = auto("Epoch 3/30 - loss: 0.21", StreamKind::Stderr);
        assert_eq!((p.kind, p.level), (LineKind::Colon, Level::Info));
        assert_eq!(f(&p, "epoch"), Some(Scalar::Num(3.0)));
        assert_eq!(f(&p, "epoch_total"), Some(Scalar::Num(30.0)));
        assert_eq!(f(&p, "loss"), Some(Scalar::Num(0.21)));
        assert_eq!(p.msg.as_deref(), Some("Epoch 3/30 - loss: 0.21"));
        // logfmt and tqdm keep precedence
        assert_eq!(auto("INFO step=1 loss=0.2", StreamKind::Stdout).kind, LineKind::Logfmt);
        assert_eq!(auto("Epoch 3:  12%|█▏ | 12/100 [00:30<03:40, 2.50s/it, loss=0.31]", StreamKind::Stdout).kind, LineKind::Tqdm);
        for prose in ["Error: file not found", "Note: using 4 GPUs", "Saving to: /tmp/x", "2026-11-23 10:00:00 INFO: started", "https://x.y/z", "12:34:56"] {
            assert_eq!(auto(prose, StreamKind::Stdout).kind, LineKind::Text, "{prose}");
        }
        // explicit formats, and extract regexes on the new kinds
        let opts = ParseOpts { format: Format::Colon, extract: vec![Regex::new(r"(?P<lr>\d+e-\d+)").unwrap()], ..Default::default() };
        let p = parse_line("loss: 0.2 | 1e-4", None, &opts).unwrap();
        assert_eq!(p.kind, LineKind::Text);
        let p = parse_line("loss: 0.2 lr=1e-4", None, &opts).unwrap();
        assert_eq!((p.kind, f(&p, "lr")), (LineKind::Colon, Some(Scalar::Num(1e-4))));
        let py = ParseOpts { format: Format::Pydict, ..Default::default() };
        assert_eq!(parse_line("{'a': 1}", None, &py).unwrap().kind, LineKind::PyDict);
        assert_eq!(parse_line("a: 1", None, &py).unwrap().errors.len(), 1);
    }

    #[test]
    fn ansi_is_stripped() {
        assert_eq!(strip_ansi("\u{1b}[31mERROR\u{1b}[0m boom"), "ERROR boom");
        assert_eq!(strip_ansi("\u{1b}]0;title\u{7}x"), "x");
        assert_eq!(auto("\u{1b}[1;33mWARN\u{1b}[0m disk", StreamKind::Stdout).level, Level::Warn);
        assert_eq!(auto("\u{1b}[32mstep=1\u{1b}[0m", StreamKind::Stdout).kind, LineKind::Logfmt);
    }
}
