//! `GET /api/v1/ws` (§4): frames per `claudash_proto::ws`. Hello first; `call`,
//! `watch`, `cancel`, `ping`. One bounded outgoing queue per connection: a
//! watch whose update doesn't fit gets `update: resync` and ends, and the
//! client watches again. The server pings every 20 s.

use crate::api::{self, Caller, Transport};
use crate::engine::{Engine, api_error};
use axum::extract::ws::{Message, WebSocket};
use claudash_proto::PROTOCOL_VERSION;
use claudash_proto::api::{ErrorCode, Response, Update};
use claudash_proto::ws::{CallId, ClientFrame, ServerFrame};
use futures_util::{SinkExt, StreamExt};
use std::collections::HashMap;
use std::sync::Arc;
use std::time::Duration;
use tokio::sync::mpsc;
use tokio::sync::mpsc::error::TrySendError;
use tokio::task::JoinHandle;

/// Frames waiting to be written, per connection.
pub const QUEUE: usize = 256;
pub const PING_EVERY: Duration = Duration::from_secs(20);

async fn run_watch(engine: Arc<Engine>, id: CallId, query: claudash_proto::api::Query, out: mpsc::Sender<ServerFrame>) {
    let (reply, mut w) = match api::watch(&engine, query).await {
        Ok(x) => x,
        Err(e) => {
            let _ = out.send(ServerFrame::Reply { id, response: Response::Error(e) }).await;
            return;
        }
    };
    if out.send(ServerFrame::Reply { id, response: Response::Ok(reply) }).await.is_err() {
        return;
    }
    loop {
        let Some(updates) = w.next().await else {
            let _ = out.send(ServerFrame::Ended { id, reason: Some("server shutting down".into()) }).await;
            return;
        };
        for update in updates {
            if update == Update::Resync {
                let _ = out.send(ServerFrame::Update { id, update }).await;
                return;
            }
            match out.try_send(ServerFrame::Update { id, update }) {
                Ok(()) => {}
                Err(TrySendError::Full(_)) => {
                    let _ = out.send(ServerFrame::Update { id, update: Update::Resync }).await;
                    return;
                }
                Err(TrySendError::Closed(_)) => return,
            }
        }
    }
}

pub async fn serve(socket: WebSocket, engine: Arc<Engine>, caller: Caller) {
    let access = caller.access.clone();
    let (mut sink, mut stream) = socket.split();
    let (out, mut out_rx) = mpsc::channel::<ServerFrame>(QUEUE);
    let writer = tokio::spawn(async move {
        let mut ping = tokio::time::interval_at(tokio::time::Instant::now() + PING_EVERY, PING_EVERY);
        loop {
            let msg = tokio::select! {
                f = out_rx.recv() => match f {
                    Some(f) => Message::Text(serde_json::to_string(&f).expect("frames serialize").into()),
                    None => break,
                },
                _ = ping.tick() => Message::Ping(Vec::new().into()),
            };
            if sink.send(msg).await.is_err() {
                break;
            }
        }
        let _ = sink.close().await;
    });
    let info = engine.info().clone();
    let _ = out.send(ServerFrame::Hello { protocol: PROTOCOL_VERSION, version: info.version, instance_id: info.instance_id }).await;
    let mut watches: HashMap<CallId, JoinHandle<()>> = HashMap::new();
    while let Some(Ok(msg)) = stream.next().await {
        let text = match msg {
            Message::Text(t) => t,
            Message::Close(_) => break,
            _ => continue,
        };
        let frame: ClientFrame = match serde_json::from_str(&text) {
            Ok(f) => f,
            Err(e) => {
                let response = Response::Error(api_error(ErrorCode::BadRequest, format!("bad frame: {e}")));
                // The id is unknown, so the error goes to id 0.
                let _ = out.send(ServerFrame::Reply { id: 0, response }).await;
                continue;
            }
        };
        match frame {
            ClientFrame::Ping => {
                let _ = out.send(ServerFrame::Pong).await;
            }
            ClientFrame::Call { id, request } => {
                let (engine, out, caller) = (engine.clone(), out.clone(), caller.clone());
                tokio::spawn(async move {
                    let response = api::request(&engine, request, &caller, Transport::Ws).await;
                    let _ = out.send(ServerFrame::Reply { id, response }).await;
                });
            }
            ClientFrame::Watch { id, query } => {
                if watches.get(&id).is_some_and(|h| !h.is_finished()) {
                    let e = api_error(ErrorCode::Conflict, format!("watch {id} is already running"));
                    let _ = out.send(ServerFrame::Reply { id, response: Response::Error(e) }).await;
                    continue;
                }
                if let Err(e) = api::check_watch(&access, &query) {
                    let _ = out.send(ServerFrame::Reply { id, response: Response::Error(e) }).await;
                    continue;
                }
                watches.insert(id, tokio::spawn(run_watch(engine.clone(), id, query, out.clone())));
            }
            ClientFrame::Cancel { id } => {
                if let Some(h) = watches.remove(&id) {
                    h.abort();
                }
                let _ = out.send(ServerFrame::Ended { id, reason: None }).await;
            }
        }
    }
    for (_, h) in watches {
        h.abort();
    }
    drop(out);
    let _ = writer.await;
}
