//! "This project" and "that run": matching the agent's `cwd` / `project` /
//! `run` arguments against what the server knows. Pure.

use claudash_proto::api::{ProjectInfo, RunStatus, RunSummary, attrs};
use claudash_proto::project::id_from_path;
use claudash_proto::RunRef;

/// How many projects / runs a "did you mean" list shows.
pub const LIST_MAX: usize = 10;

#[derive(Debug, Clone, PartialEq)]
pub enum ProjectMatch {
    One(ProjectInfo),
    Ambiguous(Vec<ProjectInfo>),
    NoMatch,
}

/// Does normalized `path` lie at or under normalized `root`?
fn under(path: &str, root: &str) -> bool {
    path == root || (root.ends_with('/') && path.starts_with(root)) || path.strip_prefix(root).is_some_and(|rest| rest.starts_with('/'))
}

/// A project id that is a path (no git remote): `/home/me/x`, `c:/x`.
fn id_is_path(id: &str) -> bool {
    let b = id.as_bytes();
    id.starts_with('/') || (b.len() >= 3 && b[0].is_ascii_alphabetic() && b[1] == b':' && b[2] == b'/')
}

/// Longest-prefix match of a directory against every project's roots
/// (and path ids), all normalized with [`id_from_path`], so `/mnt/c/...`
/// matches `C:\...`.
pub fn match_cwd(projects: &[ProjectInfo], cwd: &str) -> ProjectMatch {
    let p = id_from_path(cwd);
    let mut best_len = 0;
    let mut best: Vec<&ProjectInfo> = Vec::new();
    for proj in projects {
        let roots = proj.roots.iter().map(|r| id_from_path(r)).chain(id_is_path(&proj.id).then(|| id_from_path(&proj.id)));
        let Some(len) = roots.filter(|r| under(&p, r)).map(|r| r.len()).max() else { continue };
        if len > best_len {
            best_len = len;
            best = vec![proj];
        } else if len == best_len && !best.iter().any(|b| b.id == proj.id) {
            best.push(proj);
        }
    }
    match best.len() {
        0 => ProjectMatch::NoMatch,
        1 => ProjectMatch::One(best[0].clone()),
        _ => ProjectMatch::Ambiguous(best.into_iter().cloned().collect()),
    }
}

fn many(found: Vec<&ProjectInfo>) -> Option<ProjectMatch> {
    match found.len() {
        0 => None,
        1 => Some(ProjectMatch::One(found[0].clone())),
        _ => Some(ProjectMatch::Ambiguous(found.into_iter().cloned().collect())),
    }
}

/// An explicit `project`: an id, a name or a label (case-insensitive), a
/// path, or failing those a unique substring of one of them.
pub fn match_project(projects: &[ProjectInfo], q: &str) -> ProjectMatch {
    let q = q.trim();
    let lq = q.to_lowercase();
    if lq.is_empty() {
        return ProjectMatch::NoMatch;
    }
    let id_norm = id_from_path(q);
    if let Some(m) = many(projects.iter().filter(|p| p.id.to_lowercase() == lq || p.id == id_norm).collect()) {
        return m;
    }
    let names = |p: &&ProjectInfo| p.name.to_lowercase() == lq || p.label.as_deref().is_some_and(|l| l.to_lowercase() == lq);
    if let Some(m) = many(projects.iter().filter(names).collect()) {
        return m;
    }
    if q.contains(['/', '\\']) {
        let m = match_cwd(projects, q);
        if m != ProjectMatch::NoMatch {
            return m;
        }
    }
    let sub = |p: &&ProjectInfo| {
        p.name.to_lowercase().contains(&lq) || p.id.to_lowercase().contains(&lq) || p.label.as_deref().is_some_and(|l| l.to_lowercase().contains(&lq))
    };
    many(projects.iter().filter(sub).collect()).unwrap_or(ProjectMatch::NoMatch)
}

// ------------------------------------------------------------ runs

pub fn is_active(r: &RunSummary) -> bool {
    !matches!(r.status, RunStatus::Done | RunStatus::Error)
}

/// The run's display title: its own, else the Claude session's title.
pub fn title_of(r: &RunSummary) -> Option<&str> {
    r.title.as_deref().or_else(|| r.attrs.get(attrs::CLAUDE_TITLE).and_then(|v| v.as_str())).filter(|t| !t.trim().is_empty())
}

/// How well a run matches a search (0 = not at all).
pub fn score(r: &RunSummary, q: &str) -> u32 {
    let q = q.trim().to_lowercase();
    if q.is_empty() {
        return 0;
    }
    let rf = r.run.to_string().to_lowercase();
    let name = r.run.run.as_str().to_lowercase();
    let source = r.run.source.as_str().to_lowercase();
    let title = title_of(r).unwrap_or("").to_lowercase();
    if rf == q {
        1000
    } else if !title.is_empty() && title == q {
        900
    } else if name == q {
        850
    } else if name.starts_with(&q) {
        700
    } else if !title.is_empty() && title.contains(&q) {
        600
    } else if rf.contains(&q) {
        500
    } else if source == q {
        400
    } else {
        let hay = format!("{rf} {title}");
        let toks: Vec<&str> = q.split_whitespace().collect();
        if toks.len() > 1 && toks.iter().all(|t| hay.contains(t)) { 300 } else { 0 }
    }
}

#[derive(Debug)]
pub enum RunPick<'a> {
    /// The best match, plus others that matched equally well (same score,
    /// both active or both not), most recent first.
    One { run: &'a RunSummary, ties: Vec<&'a RunSummary> },
    NoMatch,
}

/// Best run for a search: highest score, then active, then most recently seen.
pub fn pick_run<'a>(runs: &'a [RunSummary], q: &str) -> RunPick<'a> {
    let mut scored: Vec<(u32, &RunSummary)> = runs.iter().map(|r| (score(r, q), r)).filter(|(s, _)| *s > 0).collect();
    scored.sort_by(|(sa, a), (sb, b)| sb.cmp(sa).then(is_active(b).cmp(&is_active(a))).then(b.last_seen.cmp(&a.last_seen)));
    let Some(&(best_score, best)) = scored.first() else { return RunPick::NoMatch };
    if best_score >= 1000 {
        return RunPick::One { run: best, ties: Vec::new() };
    }
    let ties = scored[1..].iter().filter(|(s, r)| *s == best_score && is_active(r) == is_active(best)).map(|(_, r)| *r).take(LIST_MAX).collect();
    RunPick::One { run: best, ties }
}

pub fn parse_ref(s: &str) -> Option<RunRef> {
    s.trim().parse().ok()
}

#[cfg(test)]
mod tests {
    use super::*;
    use claudash_proto::api::ProjectPriority;

    fn proj(id: &str, name: &str, roots: &[&str]) -> ProjectInfo {
        ProjectInfo {
            id: id.into(),
            name: name.into(),
            priority: ProjectPriority::Normal,
            label: None,
            roots: roots.iter().map(|s| s.to_string()).collect(),
            runs: 1,
            active: 1,
            needs_you: 0,
            last_seen: None,
            archived: false,
        }
    }

    fn one(m: ProjectMatch) -> String {
        match m {
            ProjectMatch::One(p) => p.id,
            other => panic!("{other:?}"),
        }
    }

    #[test]
    fn cwd_longest_prefix_and_normalization() {
        let ps = vec![
            proj("github.com/me/prog", "prog", &[r"C:\Users\Me\prog"]),
            proj("github.com/me/claudash", "claudash", &[r"C:\Users\Me\prog\claudash", "/home/me/claudash"]),
            proj("/home/me/scratch", "scratch", &[]),
        ];
        assert_eq!(one(match_cwd(&ps, "/mnt/c/Users/me/prog/claudash/crates/x")), "github.com/me/claudash");
        assert_eq!(one(match_cwd(&ps, r"c:\users\me\prog\claudash")), "github.com/me/claudash");
        assert_eq!(one(match_cwd(&ps, r"C:\Users\Me\prog\other")), "github.com/me/prog");
        assert_eq!(one(match_cwd(&ps, "/home/me/claudash/web")), "github.com/me/claudash");
        assert_eq!(one(match_cwd(&ps, "/home/me/scratch/a")), "/home/me/scratch");
        // a sibling with a common prefix is not "under"
        assert_eq!(match_cwd(&ps, r"C:\Users\Me\prog-old"), ProjectMatch::NoMatch);
        // unix paths keep case
        assert_eq!(match_cwd(&ps, "/home/Me/claudash"), ProjectMatch::NoMatch);
    }

    #[test]
    fn cwd_ambiguity() {
        let ps = vec![proj("a", "a", &["/w/x"]), proj("b", "b", &["/w/x/"])];
        assert!(matches!(match_cwd(&ps, "/w/x/y"), ProjectMatch::Ambiguous(v) if v.len() == 2));
    }

    #[test]
    fn explicit_project() {
        let mut ps = vec![proj("github.com/me/claudash", "claudash", &["/home/me/claudash"]), proj("github.com/me/adfucker", "adfucker", &[])];
        ps[1].label = Some("Ads".into());
        assert_eq!(one(match_project(&ps, "GitHub.com/me/claudash")), "github.com/me/claudash");
        assert_eq!(one(match_project(&ps, "ADFUCKER")), "github.com/me/adfucker");
        assert_eq!(one(match_project(&ps, "ads")), "github.com/me/adfucker");
        assert_eq!(one(match_project(&ps, "/home/me/claudash/src")), "github.com/me/claudash");
        assert_eq!(one(match_project(&ps, "adf")), "github.com/me/adfucker");
        assert!(matches!(match_project(&ps, "me"), ProjectMatch::Ambiguous(_)));
        assert_eq!(match_project(&ps, "zzz"), ProjectMatch::NoMatch);
    }
}
