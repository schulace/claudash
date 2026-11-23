//! Loose parsing (design §6.5). The relay only parses structure and sets the
//! level; what a field means is decided by ingest rules on the server.

pub mod json;
pub mod lines;
pub mod logfmt;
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
    /// Per line: `{` → json; tqdm shape → tqdm; all `key=value` → logfmt; otherwise text.
    #[default]
    Auto,
    Logfmt,
    Json,
    Text,
    Tqdm,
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

fn text(line: &str, stream: Option<StreamKind>, opts: &ParseOpts) -> Parsed {
    let mut fields = Fields::new();
    let mut errors = Vec::new();
    for re in &opts.extract {
        if let Some(c) = re.captures(line) {
            for name in re.capture_names().flatten() {
                if let Some(m) = c.name(name) {
                    insert_field(&mut fields, &mut errors, name, typed_value(m.as_str()));
                }
            }
        }
    }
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
                json_or_text(line, stream, opts)
            } else if let Some(p) = tqdm::parse(line) {
                p
            } else {
                let tokens = logfmt::tokenize(line);
                if logfmt::looks_like_logfmt(&tokens) {
                    logfmt::parse_tokens(tokens, &opts.levels).unwrap_or_else(|| text(line, stream, opts))
                } else {
                    text(line, stream, opts)
                }
            }
        }
        Format::Logfmt => {
            logfmt::parse_tokens(logfmt::tokenize(line), &opts.levels).unwrap_or_else(|| text(line, stream, opts))
        }
        Format::Json => json_or_text(line, stream, opts),
        Format::Text => text(line, stream, opts),
        Format::Tqdm => tqdm::parse(line).unwrap_or_else(|| text(line, stream, opts)),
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
        assert_eq!(auto("hello", StreamKind::Stderr).level, Level::Warn);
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
    fn ansi_is_stripped() {
        assert_eq!(strip_ansi("\u{1b}[31mERROR\u{1b}[0m boom"), "ERROR boom");
        assert_eq!(strip_ansi("\u{1b}]0;title\u{7}x"), "x");
        assert_eq!(auto("\u{1b}[1;33mWARN\u{1b}[0m disk", StreamKind::Stdout).level, Level::Warn);
        assert_eq!(auto("\u{1b}[32mstep=1\u{1b}[0m", StreamKind::Stdout).kind, LineKind::Logfmt);
    }
}
