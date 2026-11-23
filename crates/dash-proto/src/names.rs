//! Validated identifiers. All of them serialize as plain JSON strings.

use serde::{Deserialize, Serialize};
use std::fmt;
use std::str::FromStr;

#[derive(Debug, Clone, PartialEq, Eq, thiserror::Error)]
pub enum NameError {
    #[error("empty name")]
    Empty,
    #[error("name too long ({len} bytes, max {max})")]
    TooLong { len: usize, max: usize },
    #[error("invalid character {0:?}")]
    BadChar(char),
    #[error("empty segment in dotted name")]
    EmptySegment,
    #[error("expected \"source/run\"")]
    MissingSlash,
}

fn check_len(s: &str, max: usize) -> Result<(), NameError> {
    if s.is_empty() {
        return Err(NameError::Empty);
    }
    if s.len() > max {
        return Err(NameError::TooLong { len: s.len(), max });
    }
    Ok(())
}

macro_rules! string_newtype {
    ($ty:ident, $validate:expr) => {
        impl $ty {
            pub fn new(s: impl Into<String>) -> Result<Self, NameError> {
                let s = s.into();
                ($validate)(s.as_str())?;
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

/// A kind of producer: `claude-code`, `train-seg`. `[A-Za-z0-9._-]{1,64}`.
#[derive(Debug, Clone, PartialEq, Eq, PartialOrd, Ord, Hash, Serialize, Deserialize)]
#[serde(try_from = "String", into = "String")]
pub struct Source(String);
string_newtype!(Source, |s: &str| {
    check_len(s, 64)?;
    match s.chars().find(|c| !(c.is_ascii_alphanumeric() || matches!(c, '.' | '_' | '-'))) {
        Some(c) => Err(NameError::BadChar(c)),
        None => Ok(()),
    }
});

/// One instance of a source: a session ID, a run name. Any printable text,
/// 1..=128 bytes, no control characters. May contain `/`.
#[derive(Debug, Clone, PartialEq, Eq, PartialOrd, Ord, Hash, Serialize, Deserialize)]
#[serde(try_from = "String", into = "String")]
pub struct RunName(String);
string_newtype!(RunName, |s: &str| {
    check_len(s, 128)?;
    match s.chars().find(|c| c.is_control()) {
        Some(c) => Err(NameError::BadChar(c)),
        None => Ok(()),
    }
});

/// A metric (series) name inside a run. Dotted hierarchy, e.g. `loss.train`.
/// Segments are `[A-Za-z0-9_-]+`, at most 128 bytes in total.
#[derive(Debug, Clone, PartialEq, Eq, PartialOrd, Ord, Hash, Serialize, Deserialize)]
#[serde(try_from = "String", into = "String")]
pub struct MetricName(String);
string_newtype!(MetricName, |s: &str| {
    check_len(s, 128)?;
    for seg in s.split('.') {
        if seg.is_empty() {
            return Err(NameError::EmptySegment);
        }
        if let Some(c) = seg.chars().find(|c| !(c.is_ascii_alphanumeric() || matches!(c, '_' | '-'))) {
            return Err(NameError::BadChar(c));
        }
    }
    Ok(())
});

/// A raw field name in a [`crate::ingest::Record`], exactly as the producer
/// wrote it (after the relay flattens nesting with `.`). Any text, 1..=128
/// bytes, no control characters. Ingest rules and views refer to fields by
/// this name; the default rule turns it into a [`MetricName`] by cleaning it up.
#[derive(Debug, Clone, PartialEq, Eq, PartialOrd, Ord, Hash, Serialize, Deserialize)]
#[serde(try_from = "String", into = "String")]
pub struct FieldName(String);
string_newtype!(FieldName, |s: &str| {
    check_len(s, 128)?;
    match s.chars().find(|c| c.is_control()) {
        Some(c) => Err(NameError::BadChar(c)),
        None => Ok(()),
    }
});

/// A lockable resource: `gpu0`, `bench`, `disk-heavy`. Same rules as [`Source`].
#[derive(Debug, Clone, PartialEq, Eq, PartialOrd, Ord, Hash, Serialize, Deserialize)]
#[serde(try_from = "String", into = "String")]
pub struct ResourceName(String);
string_newtype!(ResourceName, |s: &str| Source::new(s).map(|_| ()));

/// Globally identifies a run. On the wire: `"source/run"`, split at the first
/// `/` (sources can't contain `/`, run names can).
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
        assert!("bad source/x".parse::<RunRef>().is_err());
    }

    #[test]
    fn metric_names() {
        assert!(MetricName::new("loss.train").is_ok());
        assert!(MetricName::new("gpu_mem-gb").is_ok());
        assert_eq!(MetricName::new("loss..x"), Err(NameError::EmptySegment));
        assert_eq!(MetricName::new("loss x"), Err(NameError::BadChar(' ')));
    }
}
