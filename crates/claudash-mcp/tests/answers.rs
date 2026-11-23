//! Tool answers against the fake API: scoping, ordering, formatting and the
//! commands the action tools send.

mod common;

use common::{ADF, DASH, Fake, ctx};
use claudash_mcp::answers;
use claudash_proto::api::{Command, MuteTarget};

const WIN_CWD: &str = r"C:\Users\me\prog\adfucker\src";
const WSL_CWD: &str = "/mnt/c/Users/me/prog/adfucker";

#[tokio::test]
async fn dump_all_answers() {
    // Not an assertion: `cargo test -p claudash-mcp dump -- --nocapture` shows every answer.
    let f = Fake::default();
    let c = ctx(&f);
    let all = [
        answers::needs_attention(&c, None, None).await,
        answers::needs_attention(&c, Some(WIN_CWD), None).await,
        answers::project_status(&c, Some(WSL_CWD), None).await,
        answers::project_status(&c, None, None).await,
        answers::progress(&c, Some(WIN_CWD), None, None).await,
        answers::run_status(&c, Some(WIN_CWD), None, Some("segmenter")).await,
        answers::recent_logs(&c, None, Some("claudash"), None, None, None, None).await,
        answers::metric_history(&c, None, None, "train-seg/seg-23a", &["loss".into(), "epoch*".into()], Some("30m"), Some(5)).await,
        answers::locks(&c).await,
        answers::alerts(&c, None, None, None).await,
        answers::dashboard_url(&c, Some(WIN_CWD), None, None, None).await,
        answers::dashboard_url(&c, None, None, Some("77aa"), None).await,
    ];
    for a in all {
        let a = a.unwrap();
        println!("{}\n---\n{}\n=========", a.text, serde_json::to_string(&a.data).unwrap());
    }
}

#[tokio::test]
async fn needs_attention_everywhere_in_priority_order() {
    let f = Fake::default();
    let a = answers::needs_attention(&ctx(&f), None, None).await.unwrap();
    let t = &a.text;
    // pinned adfucker first; hidden project and the 2-day-old lost run left out
    assert!(t.starts_with("**4 things need you** (adfucker 📌 first):\n"), "{t}");
    assert!(
        t.contains("1. needs input 4m: claude-code/8c1e “fix the tests” (adfucker): Permission: Bash(git push) → http://pc:7700/run?r=claude-code/8c1e\n   open the chat: https://claude.ai/code/session_abc"),
        "{t}"
    );
    // then claudash, oldest wait first: build/ci (10m), script/silent (6m), claude-code/77aa (2m)
    let order: Vec<usize> = ["build/ci", "script/silent", "claude-code/77aa"].iter().map(|r| t.find(r).unwrap()).collect();
    assert!(order.windows(2).all(|w| w[0] < w[1]), "{t}");
    assert!(!t.contains("claude-code/hid") && !t.contains("old-lost"), "{t}");
    // non-claude.ai URL ignored, resume command with the desktop title instead
    assert!(t.contains("resume: `claude --resume 77aa` (desktop session “refactor relay”)"), "{t}");
    assert!(!t.contains("evil"), "{t}");
    assert_eq!(a.data["count"], 4);
    assert_eq!(a.data["items"][0]["chat"]["url"], "https://claude.ai/code/session_abc");
    assert_eq!(a.data["items"][0]["status_since"], "2026-11-23T14:22:00Z");
}

#[tokio::test]
async fn needs_attention_for_this_project() {
    let f = Fake::default();
    for cwd in [WIN_CWD, WSL_CWD] {
        let a = answers::needs_attention(&ctx(&f), Some(cwd), None).await.unwrap();
        assert!(a.text.starts_with("**1 thing needs you** in adfucker:\n1. needs input 4m: claude-code/8c1e"), "{}", a.text);
        assert_eq!(a.data["scope"]["id"], ADF);
    }
    // an explicitly scoped hidden project still shows its runs
    let a = answers::needs_attention(&ctx(&f), None, Some("old")).await.unwrap();
    assert!(a.text.contains("claude-code/hid"), "{}", a.text);
}

#[tokio::test]
async fn unknown_project_lists_known_ones() {
    let f = Fake::default();
    let a = answers::project_status(&ctx(&f), None, Some("nope")).await.unwrap();
    assert!(a.text.starts_with("No claudash project matches project `nope`. Known projects:\n1. **adfucker 📌** (`github.com/me/adfucker`)"), "{}", a.text);
    assert_eq!(a.data["matched"], false);
    // an unknown cwd falls back to everything, with a note
    let a = answers::needs_attention(&ctx(&f), Some("/tmp/elsewhere"), None).await.unwrap();
    assert!(a.text.starts_with("_No claudash project has a checkout root containing cwd `/tmp/elsewhere`; showing all projects._\n**4 things"), "{}", a.text);
}

#[tokio::test]
async fn progress_with_eta() {
    let f = Fake::default();
    let a = answers::progress(&ctx(&f), Some(WIN_CWD), None, None).await.unwrap();
    let t = &a.text;
    assert!(t.starts_with("**Progress in adfucker**:\n"), "{t}");
    assert!(t.contains("- train-seg/seg-23a “Segmenter training”: epoch 18/30 (56%) · ETA ~"), "{t}");
    assert!(t.contains("- claude-code/8c1e “fix the tests”: todo 3/7 (42%) · now: Write the golden tests"), "{t}");
    let train = a.data["runs"].as_array().unwrap().iter().find(|r| r["run"] == "train-seg/seg-23a").unwrap();
    let eta = &train["progress"][0]["eta"];
    assert!(eta["remaining_s"].as_f64().unwrap() > 0.0, "{eta}");
    assert!(eta["eta"].as_str().unwrap().starts_with("2026-11-23T"), "{eta}");
    // the series query asked only for the bar's series over the recent window
    let asked = f.requests.lock().unwrap().iter().any(|r| {
        let j = serde_json::to_value(r).unwrap();
        j["query"]["q"] == "series" && j["query"]["run"] == "train-seg/seg-23a" && j["query"]["from"] == "2026-11-23T13:56:00Z"
    });
    assert!(asked);
}

#[tokio::test]
async fn project_status_lines() {
    let f = Fake::default();
    let a = answers::project_status(&ctx(&f), Some(WIN_CWD), None).await.unwrap();
    let t = &a.text;
    assert!(t.starts_with("**adfucker 📌** (`github.com/me/adfucker`): 3 active · 1 need you · 4 runs"), "{t}");
    assert!(
        t.contains("- train-seg/seg-23a “Segmenter training”: running 23m · epoch 18/30 (56%) · ETA ~"),
        "{t}"
    );
    assert!(t.contains("loss 0.314 ↓ · RSS 6.90 GiB, 1.8 cores, GPU 87%"), "{t}");
    // needs-you first
    assert!(t.find("claude-code/8c1e").unwrap() < t.find("train-seg/seg-23a").unwrap(), "{t}");
    assert!(!t.contains("bench/detector"), "done runs aren't active: {t}");
}

#[tokio::test]
async fn run_status_fuzzy() {
    let f = Fake::default();
    let a = answers::run_status(&ctx(&f), Some(WIN_CWD), None, Some("segmenter")).await.unwrap();
    let t = &a.text;
    assert!(t.starts_with("**train-seg/seg-23a “Segmenter training”** (adfucker): running 23m (since 14:03)"), "{t}");
    assert!(t.contains("Under: claude-code/8c1e"), "{t}");
    assert!(t.contains("Progress: epoch 18/30 (56%)"), "{t}");
    assert!(t.contains("Metrics: loss 0.314 ↓, lr 3e-4"), "{t}");
    assert!(t.contains("Leases: gpu0 (exclusive, held 20m)"), "{t}");
    assert!(t.contains("Recent warnings:\n  14:14 WARN loss spike at step 4200"), "{t}");
    assert!(t.ends_with("→ http://pc:7700/run?r=train-seg/seg-23a"), "{t}");
    // a session id prefix finds the Claude run, with its chat link
    let a = answers::run_status(&ctx(&f), None, None, Some("8c")).await.unwrap();
    assert!(a.text.contains("open the chat: https://claude.ai/code/session_abc"), "{}", a.text);
    assert!(a.text.contains("Children: 1 (1 active: train-seg/seg-23a running)"), "{}", a.text);
    // no match: recent runs listed
    let a = answers::run_status(&ctx(&f), None, None, Some("zzzz")).await.unwrap();
    assert!(a.text.starts_with("No run matches `zzzz`. Recent runs:"), "{}", a.text);
}

#[tokio::test]
async fn logs_and_history() {
    let f = Fake::default();
    let a = answers::recent_logs(&ctx(&f), None, None, Some("train-seg/seg-23a"), None, None, Some(500)).await.unwrap();
    let t = &a.text;
    assert!(t.starts_with("**Last 2 log lines** (train-seg/seg-23a and its children) → http://pc:7700/logs?run=train-seg/seg-23a&children=1"), "{t}");
    assert!(t.contains("14:14:00 WARN: loss spike"), "oldest first: {t}");
    assert!(t.contains("…"), "long messages are cut: {t}");
    let asked_limit = f.requests.lock().unwrap().iter().rev().find_map(|r| {
        let j = serde_json::to_value(r).unwrap();
        (j["query"]["q"] == "events").then(|| j["query"]["limit"].as_u64().unwrap())
    });
    assert_eq!(asked_limit, Some(200));

    let a = answers::metric_history(&ctx(&f), None, None, "seg-23a", &["loss".into()], Some("30m"), Some(5)).await.unwrap();
    assert!(a.text.contains("- loss: 0.32 now ↓ (first 0.9, min 0.32, max 0.9; 30 points)"), "{}", a.text);
    assert_eq!(a.data["series"][0]["points"].as_array().unwrap().len(), 5);
    assert_eq!(a.data["series"][0]["trend"], "down");
}

#[tokio::test]
async fn locks_and_alerts() {
    let f = Fake::default();
    let a = answers::locks(&ctx(&f)).await.unwrap();
    assert!(a.text.contains("- **gpu0** (capacity 1): held by train-seg/seg-23a (exclusive, held 20m, “python train.py”)"), "{}", a.text);
    assert!(a.text.contains("  queued: bench/next (exclusive, #1 in queue, waiting 5m, “cargo bench”)"), "{}", a.text);

    let a = answers::alerts(&ctx(&f), None, None, None).await.unwrap();
    assert!(a.text.starts_with("**2 alerts** (1 firing)"), "{}", a.text);
    assert!(a.text.contains("- firing 3m: agent needs me — claude-code/8c1e: Permission: Bash(git push) (id 42)"), "{}", a.text);
    let a = answers::alerts(&ctx(&f), Some(WIN_CWD), None, None).await.unwrap();
    assert_eq!(a.data["count"], 1, "{}", a.text);
}

#[tokio::test]
async fn dashboard_links() {
    let f = Fake::default();
    let a = answers::dashboard_url(&ctx(&f), Some(WSL_CWD), None, None, None).await.unwrap();
    assert_eq!(a.data["url"], "http://pc:7700/?project=github.com/me/adfucker");
    let a = answers::dashboard_url(&ctx(&f), Some(WSL_CWD), None, None, Some("logs")).await.unwrap();
    assert_eq!(a.data["url"], "http://pc:7700/logs?project=github.com/me/adfucker");
    let a = answers::dashboard_url(&ctx(&f), None, Some("claudash"), Some("77aa"), None).await.unwrap();
    assert_eq!(a.data["url"], "http://pc:7700/run?r=claude-code/77aa");
    assert_eq!(a.data["chat"]["resume"], "claude --resume 77aa");
    assert_eq!(a.data["chat"]["url"], serde_json::Value::Null);
    let _ = DASH;
}

#[tokio::test]
async fn actions_send_the_right_commands() {
    let f = Fake::default();
    answers::ack_alert(&ctx(&f), 42).await.unwrap();
    answers::archive_run(&ctx(&f), Some(WIN_CWD), None, "segmenter", true).await.unwrap();
    answers::mute(&ctx(&f), None, None, "agent needs me", None, Some("30m"), false).await.unwrap();
    answers::mute(&ctx(&f), None, None, "train-seg", None, None, false).await.unwrap();
    answers::mute(&ctx(&f), Some(WIN_CWD), None, "run:8c1e", None, None, true).await.unwrap();
    let cmds = f.commands();
    assert_eq!(cmds[0], Command::AckAlert { alert: 42 });
    assert_eq!(cmds[1], Command::ArchiveRun { run: "train-seg/seg-23a".parse().unwrap(), archived: true });
    assert_eq!(cmds[2], Command::Mute { target: MuteTarget::Rule { rule: "agent needs me".into() }, for_: "30m".parse().unwrap() });
    assert_eq!(cmds[3], Command::Mute { target: MuteTarget::Source { source: "train-seg".parse().unwrap() }, for_: "1h".parse().unwrap() });
    assert_eq!(cmds[4], Command::Unmute { target: MuteTarget::Run { run: "claude-code/8c1e".parse().unwrap() } });
    assert!(cmds.iter().all(claudash_mcp::allowed));
}

#[tokio::test]
async fn actions_never_guess_between_equal_matches() {
    let f = Fake::default();
    // "bench" matches bench/next (active) and bench/detector (done): active wins, no tie
    let a = answers::archive_run(&ctx(&f), None, None, "bench", true).await.unwrap();
    assert!(a.text.contains("bench/next"), "{}", a.text);
    // "claude-code" (a source) matches three sessions equally: nothing archived
    let f = Fake::default();
    let a = answers::archive_run(&ctx(&f), None, None, "claude-code", true).await.unwrap();
    assert!(a.text.contains("matches") && a.text.contains("nothing was changed"), "{}", a.text);
    assert!(f.commands().is_empty());
}
