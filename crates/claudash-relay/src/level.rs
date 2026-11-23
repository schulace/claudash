//! Level rules (design §3.3): words that name a level, prefix detection for
//! text lines, and the per-input defaults.

use claudash_proto::ingest::{Level, StreamKind};
use serde::Deserialize;

/// A level word, any case, with aliases normalized: `warning` → warn,
/// `err` → error, `critical` / `fatal` / `panic` → error, `notice` → info.
pub fn parse_level(word: &str) -> Option<Level> {
    let w = word.trim();
    if w.is_empty() || w.len() > 11 {
        return None;
    }
    let level = match w.to_ascii_lowercase().as_str() {
        "trace" | "trc" => Level::Trace,
        "debug" | "dbg" | "verbose" => Level::Debug,
        "info" | "inf" | "information" | "notice" => Level::Info,
        "warn" | "warning" | "wrn" => Level::Warn,
        "error" | "err" | "critical" | "crit" | "fatal" | "panic" | "severe" | "alert" | "emerg" => Level::Error,
        _ => return None,
    };
    Some(level)
}

/// Characters stripped around a prefix token: `[warn]`, `<error>`, `INFO:`, `|DEBUG|`.
fn is_wrapper(c: char) -> bool {
    matches!(c, '[' | ']' | '(' | ')' | '<' | '>' | '{' | '}' | ':' | '|' | ',' | ';' | '-' | '*' | '#' | '=')
}

/// The level a text line announces at its start, if any: `ERROR cuda oom`,
/// `[warn] slow`, `INFO:root:msg`, `2026-11-23 10:00:00,123 - WARNING - x`,
/// `2026-11-23T10:00:00Z  INFO crate: msg`. Up to three leading tokens that
/// start with a digit (dates, times, counters) are skipped.
pub fn prefix_level(line: &str) -> Option<Level> {
    let mut skipped = 0;
    let pieces = line.split(|c: char| c.is_whitespace() || matches!(c, '[' | ']' | '<' | '>' | '|'));
    for tok in pieces.filter(|p| !p.is_empty()).take(8) {
        let t = tok.trim_matches(is_wrapper);
        if t.is_empty() {
            continue; // a lone "-" or "|" separator
        }
        let head = t.split([':', '|', ']']).next().unwrap_or(t);
        if let Some(level) = parse_level(head) {
            return Some(level);
        }
        if t.starts_with(|c: char| c.is_ascii_digit()) && skipped < 3 {
            skipped += 1;
            continue;
        }
        return None;
    }
    None
}

/// Per-input level defaults, as written in `relay.toml`:
/// `level = { plain = "trace", plain_stderr = "info", structured = "info" }`.
#[derive(Debug, Clone, Default, Deserialize, PartialEq)]
#[serde(deny_unknown_fields)]
pub struct LevelConfig {
    /// Plain text without a prefix (stdout and files). Default `trace`.
    #[serde(default)]
    pub plain: Option<String>,
    /// Plain text without a prefix on stderr. Default `info`, or `plain` if
    /// only that is given. Not `warn`: Python logging, warnings and progress
    /// bars all go to stderr, and a line that says `WARNING` or `ERROR` gets
    /// that level from its prefix anyway.
    #[serde(default)]
    pub plain_stderr: Option<String>,
    /// Structured lines without a `level` field. Default `info`.
    #[serde(default)]
    pub structured: Option<String>,
    /// Ignore every other rule and use this level.
    #[serde(default)]
    pub force: Option<String>,
}

/// Resolved level defaults for one input.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct LevelRules {
    pub plain: Level,
    pub plain_stderr: Level,
    pub structured: Level,
    pub force: Option<Level>,
}

impl Default for LevelRules {
    fn default() -> Self {
        Self { plain: Level::Trace, plain_stderr: Level::Info, structured: Level::Info, force: None }
    }
}

fn level_from_config(what: &str, v: &Option<String>) -> anyhow::Result<Option<Level>> {
    match v {
        None => Ok(None),
        Some(s) => parse_level(s).map(Some).ok_or_else(|| anyhow::anyhow!("unknown level {s:?} for `{what}`")),
    }
}

impl LevelRules {
    pub fn from_config(c: &LevelConfig) -> anyhow::Result<Self> {
        let d = Self::default();
        let plain = level_from_config("plain", &c.plain)?;
        Ok(Self {
            plain: plain.unwrap_or(d.plain),
            plain_stderr: level_from_config("plain_stderr", &c.plain_stderr)?.or(plain).unwrap_or(d.plain_stderr),
            structured: level_from_config("structured", &c.structured)?.unwrap_or(d.structured),
            force: level_from_config("force", &c.force)?,
        })
    }

    /// Level for a plain line without a prefix.
    pub fn plain_for(&self, stream: Option<StreamKind>) -> Level {
        match stream {
            Some(StreamKind::Stderr) => self.plain_stderr,
            _ => self.plain,
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn words_and_aliases() {
        assert_eq!(parse_level("WARNING"), Some(Level::Warn));
        assert_eq!(parse_level("warn"), Some(Level::Warn));
        assert_eq!(parse_level("Err"), Some(Level::Error));
        assert_eq!(parse_level("critical"), Some(Level::Error));
        assert_eq!(parse_level("FATAL"), Some(Level::Error));
        assert_eq!(parse_level("notice"), Some(Level::Info));
        assert_eq!(parse_level("debug"), Some(Level::Debug));
        assert_eq!(parse_level("trace"), Some(Level::Trace));
        assert_eq!(parse_level("errors"), None);
        assert_eq!(parse_level(""), None);
    }

    #[test]
    fn prefixes() {
        assert_eq!(prefix_level("ERROR cuda out of memory"), Some(Level::Error));
        assert_eq!(prefix_level("[warn] slow step"), Some(Level::Warn));
        assert_eq!(prefix_level("[WARNING] slow step"), Some(Level::Warn));
        assert_eq!(prefix_level("<error> x"), Some(Level::Error));
        assert_eq!(prefix_level("info: started"), Some(Level::Info));
        assert_eq!(prefix_level("INFO:root:hello"), Some(Level::Info));
        assert_eq!(prefix_level("2026-11-23 10:00:00,123 - WARNING - disk"), Some(Level::Warn));
        assert_eq!(prefix_level("2026-11-23T10:00:00.1Z  INFO claudash::relay: up"), Some(Level::Info));
        assert_eq!(prefix_level("[2026-11-23 10:00:00][DEBUG] x"), Some(Level::Debug));
        assert_eq!(prefix_level("hello world"), None);
        assert_eq!(prefix_level("an error happened"), None);
        assert_eq!(prefix_level("Errors: 3"), None);
        assert_eq!(prefix_level(""), None);
        assert_eq!(prefix_level("1 2 3 4 error"), None);
    }

    #[test]
    fn config_rules() {
        let r = LevelRules::from_config(&LevelConfig::default()).unwrap();
        assert_eq!(r, LevelRules::default());
        assert_eq!(r.plain_for(Some(StreamKind::Stdout)), Level::Trace);
        assert_eq!(r.plain_for(Some(StreamKind::Stderr)), Level::Info, "stderr is not an error channel");
        assert_eq!(r.plain_for(Some(StreamKind::File)), Level::Trace);
        let r = LevelRules::from_config(&LevelConfig { plain: Some("info".into()), ..Default::default() }).unwrap();
        assert_eq!(r.plain_for(Some(StreamKind::Stderr)), Level::Info);
        let r = LevelRules::from_config(&LevelConfig {
            plain: Some("debug".into()),
            plain_stderr: Some("error".into()),
            structured: Some("warning".into()),
            force: None,
        })
        .unwrap();
        assert_eq!((r.plain, r.plain_stderr, r.structured), (Level::Debug, Level::Error, Level::Warn));
        assert!(LevelRules::from_config(&LevelConfig { plain: Some("loud".into()), ..Default::default() }).is_err());
    }
}
