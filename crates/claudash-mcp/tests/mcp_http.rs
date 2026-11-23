//! The MCP endpoint end to end: `router(fake)` served on 127.0.0.1, driven
//! with raw JSON-RPC over Streamable HTTP (as Claude Code does).

mod common;

use common::Fake;
use claudash_proto::api::Command;
use serde_json::{Value, json};
use std::sync::Arc;

struct Server {
    url: String,
    http: reqwest::Client,
}

async fn serve(fake: Arc<Fake>) -> Server {
    let app = claudash_mcp::router(fake);
    let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
    let addr = listener.local_addr().unwrap();
    tokio::spawn(async move { axum::serve(listener, app).await.unwrap() });
    Server { url: format!("http://{addr}{}", claudash_mcp::PATH), http: reqwest::Client::new() }
}

impl Server {
    async fn post(&self, body: Value) -> reqwest::Response {
        self.http
            .post(&self.url)
            .header("Content-Type", "application/json")
            .header("Accept", "application/json, text/event-stream")
            .header("MCP-Protocol-Version", "2025-06-18")
            .json(&body)
            .send()
            .await
            .unwrap()
    }

    /// A request's JSON-RPC response (JSON, or the last `data:` of an SSE stream).
    async fn rpc(&self, id: u64, method: &str, params: Value) -> Value {
        let resp = self.post(json!({ "jsonrpc": "2.0", "id": id, "method": method, "params": params })).await;
        assert_eq!(resp.status(), 200, "{method}");
        let sse = resp.headers().get("content-type").and_then(|v| v.to_str().ok()).unwrap_or("").contains("event-stream");
        let body = resp.text().await.unwrap();
        let msg = if sse {
            body.lines().filter_map(|l| l.strip_prefix("data:")).map(str::trim).rfind(|d| !d.is_empty()).unwrap().to_owned()
        } else {
            body
        };
        let v: Value = serde_json::from_str(&msg).unwrap();
        assert_eq!(v["id"], id, "{v}");
        assert!(v.get("error").is_none(), "{method}: {v}");
        v["result"].clone()
    }

    async fn call(&self, id: u64, tool: &str, args: Value) -> Value {
        self.rpc(id, "tools/call", json!({ "name": tool, "arguments": args })).await
    }
}

async fn initialized(fake: Arc<Fake>) -> Server {
    let s = serve(fake).await;
    let init = s
        .rpc(1, "initialize", json!({ "protocolVersion": "2025-06-18", "capabilities": {}, "clientInfo": { "name": "test", "version": "1" } }))
        .await;
    assert_eq!(init["serverInfo"]["name"], "claudash");
    assert!(init["instructions"].as_str().unwrap().contains("cwd"));
    assert!(init["capabilities"]["tools"].is_object());
    let n = s.post(json!({ "jsonrpc": "2.0", "method": "notifications/initialized" })).await;
    assert!(n.status().is_success(), "{}", n.status());
    s
}

const TOOLS: [&str; 12] = [
    "dashboard_url",
    "needs_attention",
    "project_status",
    "progress",
    "run_status",
    "recent_logs",
    "metric_history",
    "locks",
    "alerts",
    "ack_alert",
    "mute",
    "archive_run",
];

#[tokio::test]
async fn lists_tools_with_cwd_guidance() {
    let s = initialized(Arc::new(Fake::default())).await;
    let list = s.rpc(2, "tools/list", json!({})).await;
    let tools = list["tools"].as_array().unwrap();
    let names: Vec<&str> = tools.iter().map(|t| t["name"].as_str().unwrap()).collect();
    for t in TOOLS {
        assert!(names.contains(&t), "missing {t} in {names:?}");
    }
    assert_eq!(names.len(), TOOLS.len());
    for t in tools {
        let name = t["name"].as_str().unwrap();
        let desc = t["description"].as_str().unwrap();
        let props = &t["inputSchema"]["properties"];
        if props.get("cwd").is_some() {
            assert!(desc.contains("cwd"), "{name}: {desc}");
            assert!(props["cwd"]["description"].as_str().unwrap().contains("working directory"), "{name}");
        }
        let changes = ["ack_alert", "mute", "archive_run"].contains(&name);
        assert_eq!(desc.starts_with("CHANGES STATE"), changes, "{name}: {desc}");
        assert_eq!(t["annotations"]["readOnlyHint"], !changes, "{name}");
    }
    let mute = tools.iter().find(|t| t["name"] == "mute").unwrap();
    assert!(mute["inputSchema"]["properties"]["for"].is_object(), "{mute}");
}

#[tokio::test]
async fn answers_with_text_structured_content_and_host_links() {
    let s = initialized(Arc::new(Fake::default())).await;
    let host = s.url.trim_end_matches(claudash_mcp::PATH).to_owned();
    let r = s.call(3, "needs_attention", json!({ "cwd": "/mnt/c/Users/me/prog/adfucker" })).await;
    assert_ne!(r["isError"], true, "{r}");
    let text = r["content"][0]["text"].as_str().unwrap();
    assert!(text.starts_with("**1 thing needs you** in adfucker:"), "{text}");
    assert!(text.contains(&format!("{host}/run?r=claude-code/8c1e")), "links use the request's Host: {text}");
    assert_eq!(r["structuredContent"]["items"][0]["run"], "claude-code/8c1e");

    let r = s.call(4, "progress", json!({ "cwd": r"C:\Users\me\prog\adfucker" })).await;
    let text = r["content"][0]["text"].as_str().unwrap();
    // A live clock here (not the fixture's): the ETA may or may not exist, the bar does.
    assert!(text.contains("train-seg/seg-23a “Segmenter training”: epoch 18/30 (56%)"), "{text}");
    assert!(r["structuredContent"]["runs"].is_array());
}

#[tokio::test]
async fn public_url_wins_and_actions_forward_commands() {
    let fake = Arc::new(Fake { public: Some("https://claudash.example/".into()), ..Default::default() });
    let s = initialized(fake.clone()).await;
    let r = s.call(5, "dashboard_url", json!({ "project": "adfucker" })).await;
    assert_eq!(r["structuredContent"]["url"], "https://claudash.example/?project=github.com/me/adfucker");

    let r = s.call(6, "archive_run", json!({ "run": "train-seg/seg-23a", "cwd": "/mnt/c/Users/me/prog/adfucker" })).await;
    assert!(r["content"][0]["text"].as_str().unwrap().starts_with("Archived train-seg/seg-23a"), "{r}");
    let r = s.call(7, "mute", json!({ "target": "rule:agent needs me", "for": "2h" })).await;
    assert_eq!(r["structuredContent"]["ok"], true, "{r}");
    assert_eq!(
        fake.commands(),
        vec![
            Command::ArchiveRun { run: "train-seg/seg-23a".parse().unwrap(), archived: true },
            Command::Mute { target: claudash_proto::api::MuteTarget::Rule { rule: "agent needs me".into() }, for_: "2h".parse().unwrap() },
        ]
    );
    // bad input is a tool error the agent can read, not a protocol error
    let r = s.call(8, "recent_logs", json!({ "min_level": "loud" })).await;
    assert_eq!(r["isError"], true);
    assert!(r["content"][0]["text"].as_str().unwrap().contains("unknown level"));
}
