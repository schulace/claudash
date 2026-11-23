//! Project detection (design §7a): walk up from a directory to the git root
//! by reading files (no `git` process: hooks have 50 ms), read `origin`
//! from the repo's `config`, and turn it into a project id with
//! [`claudash_proto::project`]. Every project also carries its location
//! (this host and its root), which the server uses to keep a project when
//! its id changes. Results are cached per directory, in memory and (for
//! hooks) in `<state>/projects-v2.json`, keyed by the config's mtime.

use crate::spool::write_atomic;
use claudash_proto::api::attrs;
use claudash_proto::project::{id_from_path, id_from_remote, location, name_from};
use claudash_proto::Attrs;
use serde::{Deserialize, Serialize};
use std::collections::{BTreeMap, HashMap};
use std::fs;
use std::path::{Path, PathBuf};
use std::sync::{LazyLock, Mutex};
use std::time::{Duration, SystemTime, UNIX_EPOCH};

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct Project {
    pub id: String,
    pub name: String,
    /// The checkout's root directory, as the OS gave it.
    pub root: String,
    /// `<host>:<normalized root>`; empty for a project named explicitly.
    #[serde(default)]
    pub loc: String,
}

impl Project {
    /// `project`, `project_name`, `project_root`, `project_loc` as run attrs.
    pub fn attrs(&self) -> Attrs {
        let mut a = Attrs::new();
        a.insert(attrs::PROJECT.into(), self.id.clone().into());
        a.insert(attrs::PROJECT_NAME.into(), self.name.clone().into());
        if !self.root.is_empty() {
            a.insert(attrs::PROJECT_ROOT.into(), self.root.clone().into());
        }
        if !self.loc.is_empty() {
            a.insert(attrs::PROJECT_LOC.into(), self.loc.clone().into());
        }
        a
    }

    /// A project named explicitly (watch config `project = "…"`).
    pub fn fixed(id: &str) -> Self {
        Self { id: id.to_owned(), name: name_from(id), root: String::new(), loc: String::new() }
    }
}

/// Merge-patch attrs that remove the project keys (the server then
/// inherits the owner's project).
pub fn cleared_attrs() -> Attrs {
    let mut a = Attrs::new();
    for k in [attrs::PROJECT, attrs::PROJECT_NAME, attrs::PROJECT_ROOT, attrs::PROJECT_LOC] {
        a.insert(k.into(), serde_json::Value::Null);
    }
    a
}

/// A checkout: its root, and the git dir holding `config` (the common dir
/// for worktrees).
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Checkout {
    pub root: PathBuf,
    pub config: PathBuf,
}

/// `gitdir: <path>` in a `.git` file (worktrees, submodules).
fn read_gitdir_file(dot_git: &Path, base: &Path) -> Option<PathBuf> {
    let text = fs::read_to_string(dot_git).ok()?;
    let line = text.lines().find_map(|l| l.trim().strip_prefix("gitdir:"))?.trim();
    if line.is_empty() {
        return None;
    }
    let p = PathBuf::from(line);
    Some(if p.is_absolute() { p } else { base.join(p) })
}

/// The directory whose `config` applies: `commondir` if the git dir has one.
fn common_dir(git_dir: &Path) -> PathBuf {
    match fs::read_to_string(git_dir.join("commondir")) {
        Ok(s) if !s.trim().is_empty() => {
            let p = PathBuf::from(s.trim());
            if p.is_absolute() { p } else { git_dir.join(p) }
        }
        _ => git_dir.to_owned(),
    }
}

/// The nearest enclosing checkout, by reading files only.
pub fn find_checkout(dir: &Path) -> Option<Checkout> {
    for d in dir.ancestors() {
        let dot_git = d.join(".git");
        let Ok(meta) = fs::metadata(&dot_git) else { continue };
        let git_dir = if meta.is_dir() {
            dot_git
        } else {
            match read_gitdir_file(&dot_git, d) {
                Some(g) => g,
                None => continue,
            }
        };
        return Some(Checkout { root: d.to_owned(), config: common_dir(&git_dir).join("config") });
    }
    None
}

/// A git config value: quotes removed, escapes resolved, comments cut.
fn config_value(raw: &str) -> String {
    let mut out = String::new();
    let mut quoted = false;
    let mut chars = raw.trim().chars();
    while let Some(c) = chars.next() {
        match c {
            '"' => quoted = !quoted,
            '\\' => match chars.next() {
                Some('n') => out.push('\n'),
                Some('t') => out.push('\t'),
                Some('b') => {
                    out.pop();
                }
                Some(o) => out.push(o),
                None => {}
            },
            '#' | ';' if !quoted => break,
            c => out.push(c),
        }
    }
    out.trim().to_owned()
}

/// `[remote "origin"] url = …` from a git config file's text.
pub fn origin_url(config: &str) -> Option<String> {
    let mut in_origin = false;
    for line in config.lines() {
        let t = line.trim();
        if t.is_empty() || t.starts_with('#') || t.starts_with(';') {
            continue;
        }
        if let Some(rest) = t.strip_prefix('[') {
            let header = rest.split(']').next().unwrap_or("").trim();
            in_origin = match header.split_once(char::is_whitespace) {
                // [remote "origin"]: section name case-insensitive, subsection exact
                Some((sec, sub)) => sec.eq_ignore_ascii_case("remote") && sub.trim() == "\"origin\"",
                // old syntax [remote.origin]
                None => header.eq_ignore_ascii_case("remote.origin"),
            };
            // A key may follow the header on the same line.
            let after = rest.split_once(']').map(|(_, a)| a.trim()).unwrap_or("");
            if in_origin && let Some(v) = key_value(after, "url") {
                return Some(v);
            }
            continue;
        }
        if in_origin && let Some(v) = key_value(t, "url") {
            return Some(v);
        }
    }
    None
}

fn key_value(line: &str, key: &str) -> Option<String> {
    let (k, v) = line.split_once('=')?;
    if !k.trim().eq_ignore_ascii_case(key) {
        return None;
    }
    let v = config_value(v);
    (!v.is_empty()).then_some(v)
}

/// The project of a directory, uncached. `None` outside any checkout.
pub fn detect(dir: &Path) -> Option<Project> {
    let c = find_checkout(dir)?;
    let root = c.root.display().to_string();
    let loc = location(&crate::ident::host(), &root);
    let remote = fs::read_to_string(&c.config).ok().as_deref().and_then(origin_url);
    let project = match remote.as_deref().and_then(id_from_remote) {
        Some(id) => Project { name: name_from(&id), id, root, loc },
        None => Project { id: loc.clone(), name: name_from(&root), root, loc },
    };
    Some(project)
}

/// A directory that isn't a git checkout, as a project of its own: where a
/// Claude Code session was started, before it's a repo. Not the home
/// directory or a filesystem root (sessions started there aren't one project).
pub fn plain(dir: &Path) -> Option<Project> {
    let root = dir.display().to_string();
    let id = id_from_path(&root);
    let home = dirs::home_dir().map(|h| id_from_path(&h.display().to_string()));
    if dir.parent().is_none() || id == "/" || id.ends_with(":/") || home.as_deref() == Some(id.as_str()) {
        return None;
    }
    let loc = location(&crate::ident::host(), &root);
    Some(Project { id: loc.clone(), name: name_from(&root), root, loc })
}

/// A Claude Code session's project: the checkout of its `cwd`, else the
/// checkout of the folder it was started in (`CLAUDE_PROJECT_DIR`), else
/// that folder itself ([`plain`]). So a session in a folder that later
/// becomes a repo reports the same location before and after.
pub fn for_session(
    cwd: &Path,
    project_dir: Option<&Path>,
    detect: &mut dyn FnMut(&Path) -> Option<Project>,
) -> Option<Project> {
    detect(cwd).or_else(|| project_dir.and_then(&mut *detect)).or_else(|| plain(project_dir.unwrap_or(cwd)))
}

static MEMO: LazyLock<Mutex<HashMap<PathBuf, Option<Project>>>> = LazyLock::new(Default::default);

/// [`detect`], remembered per directory for the life of the process.
pub fn detect_cached(dir: &Path) -> Option<Project> {
    if let Some(p) = MEMO.lock().unwrap_or_else(|e| e.into_inner()).get(dir) {
        return p.clone();
    }
    let p = detect(dir);
    MEMO.lock().unwrap_or_else(|e| e.into_inner()).insert(dir.to_owned(), p.clone());
    p
}

/// Directories outside a checkout are looked at again after this long.
const NONE_TTL: Duration = Duration::from_secs(60);
const MAX_ENTRIES: usize = 256;

#[derive(Debug, Clone, Serialize, Deserialize)]
struct Entry {
    /// The config file the answer came from, and its mtime (ms).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    config: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    mtime_ms: Option<u64>,
    checked_ms: u64,
    project: Option<Project>,
}

fn now_ms() -> u64 {
    SystemTime::now().duration_since(UNIX_EPOCH).unwrap_or_default().as_millis() as u64
}

fn mtime_ms(p: &Path) -> Option<u64> {
    let t = fs::metadata(p).ok()?.modified().ok()?;
    Some(t.duration_since(UNIX_EPOCH).ok()?.as_millis() as u64)
}

fn still_valid(e: &Entry) -> bool {
    match (&e.config, e.mtime_ms) {
        (Some(c), Some(m)) => mtime_ms(Path::new(c)) == Some(m),
        _ => now_ms().saturating_sub(e.checked_ms) < NONE_TTL.as_millis() as u64,
    }
}

/// [`detect`] with a cache file shared by short-lived processes (hooks).
/// An entry holds while its repo config's mtime is unchanged; a directory
/// outside any repo is checked again after a minute.
pub fn detect_persisted(cache_file: &Path, dir: &Path) -> Option<Project> {
    let key = dir.display().to_string();
    let mut map: BTreeMap<String, Entry> =
        fs::read(cache_file).ok().and_then(|b| serde_json::from_slice(&b).ok()).unwrap_or_default();
    if let Some(e) = map.get(&key)
        && still_valid(e)
    {
        return e.project.clone();
    }
    let project = detect(dir);
    let config = find_checkout(dir).map(|c| c.config).filter(|c| c.exists());
    let entry = Entry {
        mtime_ms: config.as_deref().and_then(mtime_ms),
        config: config.map(|c| c.display().to_string()),
        checked_ms: now_ms(),
        project: project.clone(),
    };
    map.insert(key, entry);
    while map.len() > MAX_ENTRIES {
        let oldest = map.iter().min_by_key(|(_, e)| e.checked_ms).map(|(k, _)| k.clone());
        match oldest {
            Some(k) => map.remove(&k),
            None => break,
        };
    }
    if let Some(d) = cache_file.parent() {
        let _ = fs::create_dir_all(d);
    }
    if let Ok(b) = serde_json::to_vec(&map) {
        let _ = write_atomic(cache_file, &b);
    }
    project
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::fs::File;

    fn repo(dir: &Path, config: &str) {
        fs::create_dir_all(dir.join(".git")).unwrap();
        fs::write(dir.join(".git").join("config"), config).unwrap();
    }

    #[test]
    fn config_parsing() {
        let c = "[core]\n\tbare = false\n# [remote \"origin\"]\n[remote \"upstream\"]\n\turl = git@x:a/b.git\n[Remote \"origin\"]\n\tfetch = +refs/heads/*:refs/remotes/origin/*\n\turl = \"git@github.com:You/Claudash.git\" ; a comment\n\turl = second\n";
        assert_eq!(origin_url(c).as_deref(), Some("git@github.com:You/Claudash.git"));
        assert_eq!(origin_url("[remote \"Origin\"]\nurl = x").as_deref(), None, "subsection is case-sensitive");
        assert_eq!(origin_url("[remote.origin]\nURL = https://h/x # c").as_deref(), Some("https://h/x"));
        assert_eq!(origin_url("[remote \"origin\"] url = inline").as_deref(), Some("inline"));
        assert_eq!(origin_url(r#"[remote "origin"]"#.to_owned().as_str()), None);
        assert_eq!(config_value(r#""a \"q\" \\ b#not""#), r#"a "q" \ b#not"#);
        assert_eq!(origin_url("[core]\nurl = nope"), None);
    }

    #[test]
    fn remotes_paths_and_subdirs() {
        let d = tempfile::tempdir().unwrap();
        let scp = d.path().join("scp");
        repo(&scp, "[remote \"origin\"]\n\turl = git@github.com:You/Claudash.git\n");
        let sub = scp.join("src").join("deep");
        fs::create_dir_all(&sub).unwrap();
        let p = detect(&sub).unwrap();
        assert_eq!(p.id, "github.com/you/claudash");
        assert_eq!(p.name, "claudash");
        assert_eq!(p.root, scp.display().to_string());

        let https = d.path().join("https");
        repo(&https, "[remote \"origin\"]\n\turl = https://user@gitlab.com/grp/Thing.git/\n");
        assert_eq!(detect(&https).unwrap().id, "gitlab.com/grp/thing");

        let local = d.path().join("Local-Only");
        repo(&local, "[core]\n\tbare = false\n");
        let p = detect(&local).unwrap();
        assert_eq!(p.id, location(&crate::ident::host(), &local.display().to_string()));
        assert_eq!(p.loc, p.id, "no remote: the location is the id");
        assert_eq!(p.name, "Local-Only");
        assert_eq!(detect(&https).unwrap().loc, location(&crate::ident::host(), &https.display().to_string()));

        let outside = tempfile::tempdir().unwrap();
        assert_eq!(detect(outside.path()), None);
    }

    #[test]
    fn worktrees_and_submodules() {
        let d = tempfile::tempdir().unwrap();
        let main = d.path().join("main");
        repo(&main, "[remote \"origin\"]\n\turl = git@github.com:me/proj\n");
        // git worktree add ../wt: .git file → .git/worktrees/wt, commondir → ../..
        let wt_git = main.join(".git").join("worktrees").join("wt");
        fs::create_dir_all(&wt_git).unwrap();
        fs::write(wt_git.join("commondir"), "../..\n").unwrap();
        let wt = d.path().join("wt");
        fs::create_dir_all(wt.join("x")).unwrap();
        fs::write(wt.join(".git"), format!("gitdir: {}\n", wt_git.display())).unwrap();
        let p = detect(&wt.join("x")).unwrap();
        assert_eq!(p.id, "github.com/me/proj");
        assert_eq!(p.root, wt.display().to_string());
        // submodule: relative gitdir, its own config
        let sm_git = main.join(".git").join("modules").join("lib");
        fs::create_dir_all(&sm_git).unwrap();
        fs::write(sm_git.join("config"), "[remote \"origin\"]\n\turl = https://github.com/other/lib.git\n").unwrap();
        let sm = main.join("lib");
        fs::create_dir_all(&sm).unwrap();
        fs::write(sm.join(".git"), "gitdir: ../.git/modules/lib\n").unwrap();
        assert_eq!(detect(&sm).unwrap().id, "github.com/other/lib");
    }

    #[test]
    fn persisted_cache_follows_config_mtime() {
        let d = tempfile::tempdir().unwrap();
        let r = d.path().join("r");
        repo(&r, "[remote \"origin\"]\n\turl = git@h:a/one\n");
        let cache = d.path().join("state").join("projects.json");
        assert_eq!(detect_persisted(&cache, &r).unwrap().id, "h/a/one");
        assert!(cache.exists());
        // same mtime: the cached answer, even if the content changed
        let cfg = r.join(".git").join("config");
        let t = fs::metadata(&cfg).unwrap().modified().unwrap();
        fs::write(&cfg, "[remote \"origin\"]\n\turl = git@h:a/two\n").unwrap();
        File::options().write(true).open(&cfg).unwrap().set_modified(t).unwrap();
        assert_eq!(detect_persisted(&cache, &r).unwrap().id, "h/a/one");
        // new mtime: looked at again
        File::options().write(true).open(&cfg).unwrap().set_modified(t + Duration::from_secs(5)).unwrap();
        assert_eq!(detect_persisted(&cache, &r).unwrap().id, "h/a/two");
        let outside = tempfile::tempdir().unwrap();
        assert_eq!(detect_persisted(&cache, outside.path()), None);
        assert_eq!(detect_persisted(&cache, outside.path()), None);
    }

    #[test]
    fn sessions_outside_git_use_their_folder() {
        let d = tempfile::tempdir().unwrap();
        let folder = d.path().join("new-idea");
        fs::create_dir_all(folder.join("sub")).unwrap();
        let mut det = |p: &Path| detect(p);
        let before = for_session(&folder.join("sub"), Some(&folder), &mut det).unwrap();
        assert_eq!(before.root, folder.display().to_string(), "the folder the session started in");
        assert_eq!(before.id, before.loc);
        // git init + a remote: a new id at the same location (the server merges them)
        repo(&folder, "[remote \"origin\"]\n\turl = git@github.com:me/new-idea.git\n");
        let after = for_session(&folder.join("sub"), Some(&folder), &mut det).unwrap();
        assert_eq!(after.id, "github.com/me/new-idea");
        assert_eq!(after.loc, before.loc);
        assert_eq!(for_session(&folder.join("sub"), None, &mut det).unwrap().id, "github.com/me/new-idea");
        // without git and without a project dir: the cwd
        let other = d.path().join("other");
        fs::create_dir_all(&other).unwrap();
        assert_eq!(for_session(&other, None, &mut det).unwrap().root, other.display().to_string());
        // never the home directory or a root
        if let Some(home) = dirs::home_dir()
            && find_checkout(&home).is_none()
        {
            assert_eq!(plain(&home), None);
        }
        assert_eq!(plain(Path::new("/")), None);
    }

    #[test]
    fn attrs_and_fixed() {
        let p = Project::fixed("github.com/x/y");
        assert_eq!(p.name, "y");
        assert_eq!(p.attrs()[attrs::PROJECT], "github.com/x/y");
        assert!(cleared_attrs()[attrs::PROJECT].is_null());
    }
}
