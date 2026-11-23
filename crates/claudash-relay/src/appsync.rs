//! One-way archive sync from the Claude desktop app: a chat archived in the
//! app is archived on the dashboard.
//!
//! The app keeps its Code sessions in `<data>/claude-code-sessions/<account>/<org>/`
//! (undocumented): `archived-sessions.idx` (`{"v":1,"archived":["local_…"]}`)
//! and one `local_<id>.json` per session, whose `cliSessionId` names the
//! dashboard run `claude-code/<cliSessionId>`. Hooks check the index's mtime
//! (one stat), and only when it changed read it and the newly archived
//! sessions' `cliSessionId`. Serde reads only those fields; the folder
//! names (account and org ids) are used locally and never sent.

use crate::context::Ctx;
use crate::rawhttp;
use crate::spool::write_atomic;
use claudash_proto::api::{Command, ErrorCode, Reply, Request, Response};
use claudash_proto::RunRef;
use serde::{Deserialize, Serialize};
use std::collections::{BTreeMap, BTreeSet};
use std::fs;
use std::path::{Path, PathBuf};
use std::time::{Duration, UNIX_EPOCH};

const INDEX: &str = "archived-sessions.idx";
/// At most this many archive commands per hook (the rest wait for the next one).
const MAX_PER_HOOK: usize = 5;
/// Time allowed for each archive command.
const BUDGET: Duration = Duration::from_millis(100);

#[derive(Deserialize)]
struct ArchiveIndex {
    #[serde(default)]
    archived: Vec<String>,
}

/// The one field used from `local_<id>.json`.
#[derive(Deserialize)]
struct AppSession {
    #[serde(rename = "cliSessionId", default)]
    cli: Option<String>,
}

/// What the sync remembers (`<state>/app-archive.json`).
#[derive(Debug, Default, Serialize, Deserialize, PartialEq)]
pub struct SyncState {
    /// The index's mtime (ms) when it was last fully synced, per store dir.
    #[serde(default)]
    pub synced_mtime: BTreeMap<String, u64>,
    /// App sessions already archived on the dashboard (or with no run there).
    #[serde(default)]
    pub done: BTreeSet<String>,
}

/// Session ids from the app (`local_…`, CLI uuids): letters, digits, `-`, `_`.
fn safe_id(s: &str) -> bool {
    !s.is_empty() && s.len() <= 80 && s.chars().all(|c| c.is_ascii_alphanumeric() || c == '-' || c == '_')
}

/// Folders holding an app session store: `<base>/claude-code-sessions/*/*`
/// with an index, under the app's data folders (MSIX and regular installs).
pub fn store_dirs(local: Option<&Path>, roaming: Option<&Path>) -> Vec<PathBuf> {
    let mut bases = Vec::new();
    if let Some(l) = local {
        // MSIX install: %LOCALAPPDATA%\Claude-Data\claude_<package>\
        if let Ok(rd) = fs::read_dir(l.join("Claude-Data")) {
            bases.extend(rd.filter_map(Result::ok).map(|e| e.path()));
        }
        bases.push(l.join("Claude"));
    }
    if let Some(r) = roaming {
        bases.push(r.join("Claude"));
    }
    let mut out = Vec::new();
    for b in bases {
        let Ok(accounts) = fs::read_dir(b.join("claude-code-sessions")) else { continue };
        for a in accounts.filter_map(Result::ok) {
            let Ok(orgs) = fs::read_dir(a.path()) else { continue };
            out.extend(orgs.filter_map(Result::ok).map(|o| o.path()).filter(|p| p.join(INDEX).is_file()));
        }
    }
    out
}

fn mtime_ms(p: &Path) -> Option<u64> {
    let t = fs::metadata(p).ok()?.modified().ok()?;
    Some(t.duration_since(UNIX_EPOCH).ok()?.as_millis() as u64)
}

/// The dashboard runs to archive for `dir`: app sessions in its index that
/// aren't done yet, as `(app id, run)`. `None` if the index hasn't changed
/// since it was last fully synced.
pub fn pending(dir: &Path, st: &SyncState) -> Option<Vec<(String, Option<RunRef>)>> {
    let key = dir.display().to_string();
    let m = mtime_ms(&dir.join(INDEX))?;
    if st.synced_mtime.get(&key) == Some(&m) {
        return None;
    }
    let index: ArchiveIndex = serde_json::from_slice(&fs::read(dir.join(INDEX)).ok()?).ok()?;
    let out = index
        .archived
        .into_iter()
        .filter(|id| safe_id(id) && !st.done.contains(id))
        .map(|id| {
            let session: Option<AppSession> =
                fs::read(dir.join(format!("{id}.json"))).ok().and_then(|b| serde_json::from_slice(&b).ok());
            let run = session
                .and_then(|s| s.cli)
                .filter(|c| safe_id(c))
                .and_then(|c| format!("{}/{c}", crate::hook::SOURCE).parse().ok());
            (id, run)
        })
        .collect();
    Some(out)
}

/// The field used for titles from `local_<id>.json`: the chat's title as the
/// app shows it (generated, or renamed by the user in the app).
#[derive(Deserialize)]
struct AppTitle {
    #[serde(default)]
    title: Option<String>,
}

/// The app's session file for `host_session` (`local_…`, from
/// `CLAUDE_CODE_HOST_SESSION_ID`), in any store.
pub fn app_session_file(host_session: &str, local: Option<&Path>, roaming: Option<&Path>) -> Option<PathBuf> {
    let ok = host_session.strip_prefix("local_").is_some_and(|r| !r.is_empty() && safe_id(r));
    if !ok {
        return None;
    }
    store_dirs(local, roaming).into_iter().map(|d| d.join(format!("{host_session}.json"))).find(|p| p.is_file())
}

/// The chat's title in the app, if it has one.
pub fn read_app_title(file: &Path) -> Option<String> {
    let t: AppTitle = serde_json::from_slice(&fs::read(file).ok()?).ok()?;
    let title = t.title?.split_whitespace().collect::<Vec<_>>().join(" ");
    (!title.is_empty()).then_some(title)
}

/// The file's mtime (ms), to re-read a title only when it changed.
pub fn file_mtime_ms(p: &Path) -> Option<u64> {
    mtime_ms(p)
}

/// How an archive command went.
#[derive(Debug, PartialEq, Eq)]
pub enum Outcome {
    /// Archived, or there's no such run: nothing more to do.
    Done,
    /// Unreachable or refused: try again on a later hook.
    Retry,
}

pub fn outcome(resp: Option<Response>) -> Outcome {
    match resp {
        Some(Response::Ok(Reply::Ok)) => Outcome::Done,
        Some(Response::Error(e)) if e.code == ErrorCode::NotFound => Outcome::Done,
        _ => Outcome::Retry,
    }
}

fn archive(ctx: &Ctx, run: RunRef) -> Outcome {
    let req = Request::Command(Command::ArchiveRun { run, archived: true });
    let Ok(body) = serde_json::to_vec(&req) else { return Outcome::Retry };
    let resp = rawhttp::post_json(&ctx.server, "/api/v1/rpc", ctx.token.as_deref(), &body, BUDGET)
        .ok()
        .and_then(|(_, b)| serde_json::from_slice(&b).ok());
    outcome(resp)
}

/// Mirror archives from the app, a few per call (from hooks).
pub fn sync(ctx: &Ctx, local: Option<&Path>, roaming: Option<&Path>) -> anyhow::Result<()> {
    let state_file = ctx.state_dir.join("app-archive.json");
    let mut st: SyncState =
        fs::read(&state_file).ok().and_then(|b| serde_json::from_slice(&b).ok()).unwrap_or_default();
    let before = serde_json::to_vec(&st)?;
    let mut sent = 0;
    let mut stalled = false;
    for dir in store_dirs(local, roaming) {
        let Some(todo) = pending(&dir, &st) else { continue };
        let mut all_done = true;
        for (id, run) in todo {
            let result = match run {
                None => Outcome::Done,
                // Enough for one hook, or the server just failed: wait for the next.
                Some(_) if sent >= MAX_PER_HOOK || stalled => Outcome::Retry,
                Some(r) => {
                    sent += 1;
                    let o = archive(ctx, r);
                    stalled = o == Outcome::Retry;
                    o
                }
            };
            match result {
                Outcome::Done => {
                    st.done.insert(id);
                }
                Outcome::Retry => all_done = false,
            }
        }
        if all_done && let Some(m) = mtime_ms(&dir.join(INDEX)) {
            st.synced_mtime.insert(dir.display().to_string(), m);
        }
    }
    if serde_json::to_vec(&st)? != before {
        fs::create_dir_all(&ctx.state_dir)?;
        write_atomic(&state_file, &serde_json::to_vec(&st)?)?;
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;
    use claudash_proto::api::ApiError;

    fn store(root: &Path) -> PathBuf {
        let d = root.join("Claude-Data").join("claude_pkg").join("claude-code-sessions").join("acct").join("org");
        fs::create_dir_all(&d).unwrap();
        d
    }

    #[test]
    fn finds_stores_and_newly_archived_sessions() {
        let t = tempfile::tempdir().unwrap();
        let d = store(t.path());
        assert!(store_dirs(Some(t.path()), None).is_empty(), "no index yet");
        fs::write(d.join(INDEX), r#"{"v":1,"archived":["local_a","local_b","local_c","../evil"]}"#).unwrap();
        fs::write(d.join("local_a.json"), r#"{"sessionId":"local_a","cliSessionId":"1ff3e384-aa","title":"x","isArchived":true}"#).unwrap();
        fs::write(d.join("local_b.json"), r#"{"sessionId":"local_b","cliSessionId":"bad id/../x"}"#).unwrap();
        assert_eq!(store_dirs(Some(t.path()), None), vec![d.clone()]);
        let mut st = SyncState::default();
        st.done.insert("local_c".into());
        let todo = pending(&d, &st).unwrap();
        let shown: Vec<(String, Option<String>)> = todo.into_iter().map(|(i, r)| (i, r.map(|r| r.to_string()))).collect();
        assert_eq!(shown, vec![("local_a".into(), Some("claude-code/1ff3e384-aa".into())), ("local_b".into(), None)]);
        // unchanged since a full sync: nothing to read
        st.synced_mtime.insert(d.display().to_string(), mtime_ms(&d.join(INDEX)).unwrap());
        assert!(pending(&d, &st).is_none());
    }

    #[test]
    fn app_titles() {
        let t = tempfile::tempdir().unwrap();
        let d = store(t.path());
        fs::write(d.join(INDEX), r#"{"v":1,"archived":[]}"#).unwrap();
        // A JSON "\n" inside the title: whitespace is squeezed to one space.
        fs::write(d.join("local_ab-12.json"), r#"{"sessionId":"local_ab-12","title":"  Coding agent\n dashboard ","titleSource":"auto"}"#)
            .unwrap();
        let f = app_session_file("local_ab-12", Some(t.path()), None).unwrap();
        assert_eq!(read_app_title(&f).as_deref(), Some("Coding agent dashboard"));
        assert_eq!(app_session_file("local_../x", Some(t.path()), None), None, "ids never reach a path unchecked");
        assert_eq!(app_session_file("local_missing", Some(t.path()), None), None);
        fs::write(&f, r#"{"title":"   "}"#).unwrap();
        assert_eq!(read_app_title(&f), None, "blank: no title");
    }

    #[test]
    fn outcomes() {
        assert_eq!(outcome(Some(Response::Ok(Reply::Ok))), Outcome::Done);
        let err = |code| Some(Response::Error(ApiError { code, message: String::new() }));
        assert_eq!(outcome(err(ErrorCode::NotFound)), Outcome::Done, "no run for it: nothing to archive");
        assert_eq!(outcome(err(ErrorCode::Unauthorized)), Outcome::Retry);
        assert_eq!(outcome(None), Outcome::Retry, "server unreachable");
    }
}
