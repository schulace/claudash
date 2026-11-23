//! Notification channels: ntfy and webhooks (json, slack, discord, custom).
//! `browser` is built in: every alert transition already reaches watchers
//! of `Query::Alerts` as `Update::Alert`.

use super::engine::Notification;
use crate::config::{ChannelConfig, WebhookTemplate};
use claudash_proto::api::AlertState;
use std::collections::BTreeMap;
use std::time::Duration;

pub const BROWSER: &str = "browser";
pub const RETRIES: u32 = 3;

/// The link to a run's page in the UI.
pub fn run_url(public_url: Option<&str>, run: &claudash_proto::RunRef) -> Option<String> {
    public_url.map(|base| format!("{}/run?r={}", base.trim_end_matches('/'), urlencode(&run.to_string())))
}

fn urlencode(s: &str) -> String {
    let mut out = String::new();
    for b in s.bytes() {
        if b.is_ascii_alphanumeric() || b"-_.~".contains(&b) {
            out.push(b as char);
        } else {
            out.push_str(&format!("%{b:02X}"));
        }
    }
    out
}

fn title(n: &Notification) -> String {
    let prefix = if n.repeat { "still: " } else { "" };
    format!("{prefix}{}", n.alert.rule)
}

fn state_str(s: AlertState) -> &'static str {
    crate::docs::alert_state_str(s)
}

/// The request body for a webhook.
pub fn webhook_body(template: WebhookTemplate, custom: Option<&str>, n: &Notification, url: Option<&str>) -> String {
    let text = format!("{}: {}", title(n), n.alert.message);
    let text_with_link = match url {
        Some(u) => format!("{text} {u}"),
        None => text.clone(),
    };
    match template {
        WebhookTemplate::Json => serde_json::json!({
            "rule": n.alert.rule,
            "run": n.alert.run,
            "alert": n.alert.id,
            "state": state_str(n.alert.state),
            "message": n.alert.message,
            "priority": n.priority.as_str(),
            "repeat": n.repeat,
            "since": n.alert.since,
            "url": url,
        })
        .to_string(),
        WebhookTemplate::Slack => serde_json::json!({ "text": text_with_link }).to_string(),
        WebhookTemplate::Discord => serde_json::json!({ "content": text_with_link }).to_string(),
        WebhookTemplate::Custom => {
            let esc = |s: &str| {
                let j = serde_json::to_string(s).unwrap_or_default();
                j[1..j.len() - 1].to_owned()
            };
            custom
                .unwrap_or("{\"text\":\"{rule}: {message}\"}")
                .replace("{rule}", &esc(&n.alert.rule))
                .replace("{run}", &esc(&n.alert.run.to_string()))
                .replace("{state}", state_str(n.alert.state))
                .replace("{message}", &esc(&n.alert.message))
                .replace("{url}", &esc(url.unwrap_or("")))
                .replace("{priority}", n.priority.as_str())
        }
    }
}

async fn send_once(http: &reqwest::Client, ch: &ChannelConfig, n: &Notification, url: Option<&str>) -> Result<(), String> {
    let req = match ch {
        ChannelConfig::Browser => return Ok(()),
        ChannelConfig::Ntfy { url: topic, token, tags } => {
            let mut r = http
                .post(topic)
                .header("Title", title(n))
                .header("Priority", n.priority.as_str())
                .body(n.alert.message.clone());
            if !tags.is_empty() {
                r = r.header("Tags", tags.join(","));
            }
            if let Some(u) = url {
                r = r.header("Click", u);
            }
            if let Some(t) = token {
                r = r.bearer_auth(t.expose());
            }
            r
        }
        ChannelConfig::Webhook { url: hook, template, body, headers } => {
            let mut r = http
                .post(hook.expose())
                .header("Content-Type", "application/json")
                .body(webhook_body(*template, body.as_deref(), n, url));
            for (k, v) in headers {
                r = r.header(k, v.expose());
            }
            r
        }
    };
    let resp = req.timeout(Duration::from_secs(10)).send().await.map_err(|e| e.to_string())?;
    if resp.status().is_success() { Ok(()) } else { Err(format!("HTTP {}", resp.status())) }
}

/// Send to one channel, retrying 3 times with doubling delays.
pub async fn send(
    http: &reqwest::Client,
    ch: &ChannelConfig,
    n: &Notification,
    url: Option<&str>,
    first_delay: Duration,
) -> Result<(), String> {
    let mut delay = first_delay;
    let mut last = String::new();
    for attempt in 0..=RETRIES {
        if attempt > 0 {
            tokio::time::sleep(delay).await;
            delay *= 2;
        }
        match send_once(http, ch, n, url).await {
            Ok(()) => return Ok(()),
            Err(e) => last = e,
        }
    }
    Err(format!("failed after {} attempts: {last}", RETRIES + 1))
}

/// Channels named by a notification that aren't configured (besides `browser`).
pub fn unknown_channels<'a>(n: &'a Notification, channels: &BTreeMap<String, ChannelConfig>) -> Vec<&'a str> {
    n.channels.iter().map(String::as_str).filter(|c| *c != BROWSER && !channels.contains_key(*c)).collect()
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::alerts::rules::Priority;
    use crate::docs::AlertDoc;

    fn n() -> Notification {
        Notification {
            alert: AlertDoc {
                id: 3,
                rule: "agent needs me".into(),
                run: "claude-code/a b".parse().unwrap(),
                run_id: 1,
                state: AlertState::Firing,
                since: "2026-11-23T10:00:00Z".parse().unwrap(),
                started: "2026-11-23T10:00:00Z".parse().unwrap(),
                acked: false,
                message: "say \"yes\"".into(),
                last_notified: None,
                notify: vec!["phone".into()],
                browser: false,
                silenced: false,
            },
            channels: vec!["phone".into()],
            priority: Priority::High,
            repeat: false,
        }
    }

    #[test]
    fn bodies() {
        let url = run_url(Some("http://h:7700/"), &n().alert.run);
        assert_eq!(url.as_deref(), Some("http://h:7700/run?r=claude-code%2Fa%20b"));
        let j: serde_json::Value = serde_json::from_str(&webhook_body(WebhookTemplate::Json, None, &n(), url.as_deref())).unwrap();
        assert_eq!(j["state"], "firing");
        assert_eq!(j["run"], "claude-code/a b");
        let s: serde_json::Value = serde_json::from_str(&webhook_body(WebhookTemplate::Slack, None, &n(), None)).unwrap();
        assert_eq!(s["text"], "agent needs me: say \"yes\"");
        let d: serde_json::Value = serde_json::from_str(&webhook_body(WebhookTemplate::Discord, None, &n(), None)).unwrap();
        assert!(d["content"].as_str().unwrap().contains("agent needs me"));
        let c: serde_json::Value =
            serde_json::from_str(&webhook_body(WebhookTemplate::Custom, Some(r#"{"t":"{rule} {message} {priority}"}"#), &n(), None))
                .unwrap();
        assert_eq!(c["t"], "agent needs me say \"yes\" high");
    }
}
