//! Validated identifiers. All of them serialize as plain JSON strings.
//!
//! Each name type has a maximum length in bytes (checked first, so errors
//! say "too long" rather than "doesn't match") and a regex for its allowed
//! characters and structure.

use regex::Regex;
use serde::{Deserialize, Serialize};
use std::fmt;
use std::str::FromStr;
use std::sync::LazyLock;

/// Max bytes in a [`Source`] or [`ResourceName`].
pub const MAX_SOURCE_LEN: usize = 64;
/// Max bytes in a [`RunName`].
pub const MAX_RUN_NAME_LEN: usize = 128;
/// Max bytes in a [`MetricName`].
pub const MAX_METRIC_NAME_LEN: usize = 128;
/// Max bytes in a [`FieldName`].
pub const MAX_FIELD_NAME_LEN: usize = 128;

/// Letters, digits, `.`, `_`, `-`. No `/`, so `source/run` splits unambiguously.
pub const SOURCE_PATTERN: &str = r"^[A-Za-z0-9._-]+$";
/// Dot-separated segments of letters, digits, `_`, `-`; no empty segments.
pub const METRIC_NAME_PATTERN: &str = r"^[A-Za-z0-9_-]+(\.[A-Za-z0-9_-]+)*$";
/// Any text without control characters.
pub const PRINTABLE_PATTERN: &str = r"^\P{Cc}+$";

static SOURCE_RE: LazyLock<Regex> = LazyLock::new(|| Regex::new(SOURCE_PATTERN).unwrap());
static METRIC_NAME_RE: LazyLock<Regex> = LazyLock::new(|| Regex::new(METRIC_NAME_PATTERN).unwrap());
static PRINTABLE_RE: LazyLock<Regex> = LazyLock::new(|| Regex::new(PRINTABLE_PATTERN).unwrap());

#[derive(Debug, Clone, PartialEq, Eq, thiserror::Error)]
pub enum NameError {
    #[error("empty {what}")]
    Empty { what: &'static str },
    #[error("{what} too long ({len} bytes, max {max})")]
    TooLong { what: &'static str, len: usize, max: usize },
    #[error("invalid {what} {value:?}: must match {pattern}")]
    Invalid { what: &'static str, value: String, pattern: &'static str },
    #[error("expected \"source/run\"")]
    MissingSlash,
}

fn validate(
    s: &str,
    what: &'static str,
    max: usize,
    pattern: &'static str,
    re: &Regex,
) -> Result<(), NameError> {
    if s.is_empty() {
        return Err(NameError::Empty { what });
    }
    if s.len() > max {
        return Err(NameError::TooLong { what, len: s.len(), max });
    }
    if !re.is_match(s) {
        return Err(NameError::Invalid { what, value: s.to_owned(), pattern });
    }
    Ok(())
}

macro_rules! string_newtype {
    ($ty:ident, $what:literal, $max:expr, $pattern:expr, $re:expr) => {
        impl $ty {
            pub fn new(s: impl Into<String>) -> Result<Self, NameError> {
                let s = s.into();
                validate(&s, $what, $max, $pattern, &$re)?;
                Ok(Self(s))
            }
            pub fn as_str(&self) -> &str {
                &self.0
            }
        }
        impl FromStr for $ty {
            type Err = NameError;
            fn from_str(s: &str) -> Result<Self, NameError> {
                Self::new(s)
            }
        }
        impl TryFrom<String> for $ty {
            type Error = NameError;
            fn try_from(s: String) -> Result<Self, NameError> {
                Self::new(s)
            }
        }
        impl From<$ty> for String {
            fn from(v: $ty) -> String {
                v.0
            }
        }
        impl fmt::Display for $ty {
            fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
                f.write_str(&self.0)
            }
        }
        impl AsRef<str> for $ty {
            fn as_ref(&self) -> &str {
                &self.0
            }
        }
    };
}

/// A kind of producer: `claude-code`, `train-seg`.
#[cfg_attr(feature = "ts", derive(ts_rs::TS), ts(export))]
#[derive(Debug, Clone, PartialEq, Eq, PartialOrd, Ord, Hash, Serialize, Deserialize)]
#[serde(try_from = "String", into = "String")]
pub struct Source(String);
string_newtype!(Source, "source", MAX_SOURCE_LEN, SOURCE_PATTERN, SOURCE_RE);

/// A lockable resource: `gpu0`, `bench`, `disk-heavy`. Same rules as [`Source`].
#[cfg_attr(feature = "ts", derive(ts_rs::TS), ts(export))]
#[derive(Debug, Clone, PartialEq, Eq, PartialOrd, Ord, Hash, Serialize, Deserialize)]
#[serde(try_from = "String", into = "String")]
pub struct ResourceName(String);
string_newtype!(ResourceName, "resource name", MAX_SOURCE_LEN, SOURCE_PATTERN, SOURCE_RE);

/// One instance of a source: a session ID, a run name. Any printable text,
/// no control characters. May contain `/`.
#[cfg_attr(feature = "ts", derive(ts_rs::TS), ts(export))]
#[derive(Debug, Clone, PartialEq, Eq, PartialOrd, Ord, Hash, Serialize, Deserialize)]
#[serde(try_from = "String", into = "String")]
pub struct RunName(String);
string_newtype!(RunName, "run name", MAX_RUN_NAME_LEN, PRINTABLE_PATTERN, PRINTABLE_RE);

/// A metric (series) name inside a run. Dotted hierarchy, e.g. `loss.train`.
#[cfg_attr(feature = "ts", derive(ts_rs::TS), ts(export))]
#[derive(Debug, Clone, PartialEq, Eq, PartialOrd, Ord, Hash, Serialize, Deserialize)]
#[serde(try_from = "String", into = "String")]
pub struct MetricName(String);
string_newtype!(MetricName, "metric name", MAX_METRIC_NAME_LEN, METRIC_NAME_PATTERN, METRIC_NAME_RE);

/// A raw field name in a [`crate::ingest::Record`], exactly as the producer
/// wrote it (after the relay flattens nesting with `.`). Any printable text.
/// Ingest rules and views refer to fields by this name; the default rule
/// turns it into a [`MetricName`] by cleaning it up.
#[cfg_attr(feature = "ts", derive(ts_rs::TS), ts(export))]
#[derive(Debug, Clone, PartialEq, Eq, PartialOrd, Ord, Hash, Serialize, Deserialize)]
#[serde(try_from = "String", into = "String")]
pub struct FieldName(String);
string_newtype!(FieldName, "field name", MAX_FIELD_NAME_LEN, PRINTABLE_PATTERN, PRINTABLE_RE);

/// Globally identifies a run. On the wire: `"source/run"`, split at the first
/// `/` (sources can't contain `/`, run names can).
#[cfg_attr(feature = "ts", derive(ts_rs::TS), ts(export, type = "string"))]
#[derive(Debug, Clone, PartialEq, Eq, PartialOrd, Ord, Hash, Serialize, Deserialize)]
#[serde(try_from = "String", into = "String")]
pub struct RunRef {
    pub source: Source,
    pub run: RunName,
}

impl RunRef {
    pub fn new(source: Source, run: RunName) -> Self {
        Self { source, run }
    }
}

impl FromStr for RunRef {
    type Err = NameError;
    fn from_str(s: &str) -> Result<Self, NameError> {
        let (src, run) = s.split_once('/').ok_or(NameError::MissingSlash)?;
        Ok(Self { source: src.parse()?, run: run.parse()? })
    }
}

impl TryFrom<String> for RunRef {
    type Error = NameError;
    fn try_from(s: String) -> Result<Self, NameError> {
        s.parse()
    }
}

impl From<RunRef> for String {
    fn from(r: RunRef) -> String {
        r.to_string()
    }
}

impl fmt::Display for RunRef {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        write!(f, "{}/{}", self.source, self.run)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn run_ref_splits_at_first_slash() {
        let r: RunRef = "train-seg/2026/11/23-a".parse().unwrap();
        assert_eq!(r.source.as_str(), "train-seg");
        assert_eq!(r.run.as_str(), "2026/11/23-a");
        assert_eq!(r.to_string(), "train-seg/2026/11/23-a");
        assert_eq!("noslash".parse::<RunRef>(), Err(NameError::MissingSlash));
        assert!(matches!("bad source/x".parse::<RunRef>(), Err(NameError::Invalid { what: "source", .. })));
    }

    #[test]
    fn metric_names() {
        assert!(MetricName::new("loss.train").is_ok());
        assert!(MetricName::new("gpu_mem-gb").is_ok());
        assert!(matches!(MetricName::new("loss..x"), Err(NameError::Invalid { .. })));
        assert!(matches!(MetricName::new(".loss"), Err(NameError::Invalid { .. })));
        assert!(matches!(MetricName::new("loss x"), Err(NameError::Invalid { .. })));
    }

    #[test]
    fn lengths_use_constants() {
        assert!(Source::new("a".repeat(MAX_SOURCE_LEN)).is_ok());
        assert_eq!(
            Source::new("a".repeat(MAX_SOURCE_LEN + 1)),
            Err(NameError::TooLong { what: "source", len: MAX_SOURCE_LEN + 1, max: MAX_SOURCE_LEN })
        );
        assert!(matches!(RunName::new(""), Err(NameError::Empty { .. })));
    }

    #[test]
    fn printable_rejects_control_chars() {
        assert!(RunName::new("séance 1/ä").is_ok());
        assert!(matches!(RunName::new("a\nb"), Err(NameError::Invalid { .. })));
        assert!(matches!(FieldName::new("tab\there"), Err(NameError::Invalid { .. })));
    }
}
