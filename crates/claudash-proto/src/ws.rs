//! WebSocket framing at `GET /api/v1/ws`. One JSON object per text frame.
//! This only wraps [`crate::api`] types: no data shapes live here.
//!
//! ```text
//! → {"op":"watch","id":1,"query":{"q":"runs","active":true}}
//! ← {"type":"reply","id":1,"response":{"ok":{"reply":"runs","runs":[...]}}}
//! ← {"type":"update","id":1,"update":{"update":"run", ...}}
//! → {"op":"cancel","id":1}
//! ← {"type":"ended","id":1}
//! ```

use crate::api::{Query, Request, Response, Update};
use serde::{Deserialize, Serialize};

/// Client-chosen, unique per connection.
pub type CallId = u32;

#[cfg_attr(feature = "ts", derive(ts_rs::TS), ts(export))]
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(tag = "op", rename_all = "snake_case", deny_unknown_fields)]
pub enum ClientFrame {
    /// One request, one `reply`.
    Call { id: CallId, request: Request },
    /// A `reply` (the same as the HTTP answer), then `update`s.
    Watch { id: CallId, query: Query },
    /// Stop a watch; answered with `ended`.
    Cancel { id: CallId },
    Ping,
}

#[cfg_attr(feature = "ts", derive(ts_rs::TS), ts(export))]
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(tag = "type", rename_all = "snake_case")]
pub enum ServerFrame {
    /// Sent first on every connection.
    Hello { protocol: u16, version: String, instance_id: String },
    Reply { id: CallId, response: Response },
    Update { id: CallId, update: Update },
    /// A watch stopped: cancelled, or ended by the server (`reason`).
    Ended {
        id: CallId,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        reason: Option<String>,
    },
    Pong,
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::api::Reply;

    #[test]
    fn frames() {
        let f: ClientFrame =
            serde_json::from_str(r#"{"op":"watch","id":1,"query":{"q":"runs","active":true}}"#).unwrap();
        assert!(matches!(f, ClientFrame::Watch { id: 1, .. }));
        let f: ClientFrame = serde_json::from_str(
            r#"{"op":"call","id":2,"request":{"command":{"cmd":"release","lease":7}}}"#,
        )
        .unwrap();
        assert!(matches!(f, ClientFrame::Call { id: 2, .. }));
        let s = serde_json::to_string(&ServerFrame::Reply { id: 2, response: Response::Ok(Reply::Ok) }).unwrap();
        assert_eq!(s, r#"{"type":"reply","id":2,"response":{"ok":{"reply":"ok"}}}"#);
    }
}
