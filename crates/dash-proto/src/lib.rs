//! Wire types for dash. **This crate is the source of truth for the protocol**;
//! `docs/design.md` describes it in prose and must follow this code.
//!
//! - [`ingest`]: what producers (usually the relay) send to `POST /api/v1/ingest`.
//! - [`live`]: the WebSocket API at `GET /api/v1/ws` (subscriptions and pushed updates).
//! - [`names`]: validated identifiers (`Source`, `RunName`, `RunRef`, `MetricName`).
//! - [`time`]: `Timestamp` (RFC 3339 strings only) and `Duration` (`"30s"`, `"1h 30m"`).
//!
//! Encoding is JSON. Times are never bare numbers: a timestamp is always an
//! RFC 3339 string with an offset, a duration is always a string with units.

pub mod ingest;
pub mod live;
pub mod names;
pub mod time;

/// Protocol version carried in [`ingest::Batch::v`] and [`live::ServerMsg::Hello`].
pub const PROTOCOL_VERSION: u16 = 1;

pub use names::{MetricName, NameError, RunName, RunRef, Source};
pub use time::{Duration, Timestamp};

/// Schemaless JSON object, used for run attrs and event attrs.
pub type Attrs = serde_json::Map<String, serde_json::Value>;
