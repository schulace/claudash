//! Wire types for claudash. **This crate is the source of truth for the protocol**;
//! `docs/design.md` describes it in prose and must follow this code.
//!
//! - [`ingest`]: messages producers (usually the relay) send.
//! - [`api`]: the one request/reply API. Every [`api::Query`] and
//!   [`api::Command`] is served by the same code over both transports.
//! - [`ws`]: WebSocket framing (call, watch, cancel) around [`api`].
//! - [`rules`]: ingest rules (server-side, forward-only) and views
//!   (client-side, retroactive display rules), both edited on the dashboard.
//! - [`names`], [`time`]: validated identifiers and unambiguous time types.
//! - [`project`]: project ids (normalized git remote, else root path).
//! - [`tailnet`]: the machine's Tailscale name, the host name shown for runs.
//!
//! Encoding is JSON. On the ingest path a timestamp is always an RFC 3339
//! string with an offset and a duration is always a string with units. Bulk
//! chart data uses integer microseconds, in fields named `*_us`.

pub mod api;
pub mod ingest;
pub mod names;
pub mod project;
pub mod rules;
pub mod tailnet;
pub mod time;
pub mod ws;

/// Protocol version, carried in [`ingest::Batch::v`] and [`ws::ServerFrame::Hello`].
/// 2: `AcquireReq.scope` and `LockScope` (machine vs global locks).
pub const PROTOCOL_VERSION: u16 = 2;

pub use names::{FieldName, MetricName, NameError, ResourceName, RunName, RunRef, Source};
pub use time::{Duration, Timestamp};

/// Schemaless JSON object, used for run attrs and event attrs.
pub type Attrs = serde_json::Map<String, serde_json::Value>;
