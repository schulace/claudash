//! Time types. No unit guessing anywhere: a reader of the wire can always tell
//! what a value means.

use serde::{Deserialize, Serialize};
use std::fmt;
use std::str::FromStr;

/// An instant, serialized as an RFC 3339 string with an explicit offset,
/// e.g. `"2026-11-23T10:00:00.123Z"` or `"2026-11-23T11:00:00+01:00"`.
/// Numbers are rejected.
pub use jiff::Timestamp;

/// A span of time, serialized as a string with units: `"250ms"`, `"30s"`,
/// `"5m"`, `"1h 30m"` (humantime syntax). Numbers are rejected.
#[cfg_attr(feature = "ts", derive(ts_rs::TS), ts(export, type = "string"))]
#[derive(Clone, Copy, Debug, PartialEq, Eq, PartialOrd, Ord, Hash, Default, Serialize, Deserialize)]
#[serde(try_from = "String", into = "String")]
pub struct Duration(pub std::time::Duration);

impl Duration {
    pub const fn from_secs(s: u64) -> Self {
        Self(std::time::Duration::from_secs(s))
    }
    pub const fn from_millis(ms: u64) -> Self {
        Self(std::time::Duration::from_millis(ms))
    }
    pub const fn as_std(self) -> std::time::Duration {
        self.0
    }
}

impl From<std::time::Duration> for Duration {
    fn from(d: std::time::Duration) -> Self {
        Self(d)
    }
}

impl FromStr for Duration {
    type Err = humantime::DurationError;
    fn from_str(s: &str) -> Result<Self, Self::Err> {
        humantime::parse_duration(s.trim()).map(Self)
    }
}

impl TryFrom<String> for Duration {
    type Error = humantime::DurationError;
    fn try_from(s: String) -> Result<Self, Self::Error> {
        s.parse()
    }
}

impl From<Duration> for String {
    fn from(d: Duration) -> String {
        d.to_string()
    }
}

impl fmt::Display for Duration {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        write!(f, "{}", humantime::format_duration(self.0))
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn duration_round_trip() {
        let d: Duration = serde_json::from_str(r#""1h 30m""#).unwrap();
        assert_eq!(d, Duration::from_secs(5400));
        assert_eq!(serde_json::to_string(&d).unwrap(), r#""1h 30m""#);
        let d: Duration = serde_json::from_str(r#""250ms""#).unwrap();
        assert_eq!(d, Duration::from_millis(250));
    }

    #[test]
    fn duration_rejects_numbers() {
        assert!(serde_json::from_str::<Duration>("30").is_err());
        assert!(serde_json::from_str::<Duration>(r#""30""#).is_err());
    }

    #[test]
    fn timestamp_requires_rfc3339_string() {
        let t: Timestamp = serde_json::from_str(r#""2026-11-23T10:00:00.123Z""#).unwrap();
        assert_eq!(t.as_millisecond(), 1_795_428_000_123);
        let t2: Timestamp = serde_json::from_str(r#""2026-11-23T11:00:00.123+01:00""#).unwrap();
        assert_eq!(t, t2);
        assert!(serde_json::from_str::<Timestamp>("1763892000").is_err());
        // no offset: ambiguous, rejected
        assert!(serde_json::from_str::<Timestamp>(r#""2026-11-23T10:00:00""#).is_err());
    }
}
