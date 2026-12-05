//! Projects (§7a): counts per project, display order. Pure; used by both
//! the query (rows read from the store) and the engine (live updates from
//! memory), so both agree. Whether a run needs you is decided in
//! [`crate::needs`]; this only counts the flag.

use crate::docs::ProjectDoc;
use claudash_proto::Attrs;
use claudash_proto::api::{ProjectInfo, ProjectPriority, RunStatus, attrs};
use jiff::Timestamp;
use std::cmp::Reverse;
use std::collections::{BTreeMap, BTreeSet};

/// A run's own project: a non-empty string `attrs.project`.
pub fn own_project(a: &Attrs) -> Option<String> {
  a.get(attrs::PROJECT).and_then(|v| v.as_str()).map(str::trim).filter(|s| !s.is_empty()).map(str::to_owned)
}

pub fn attr_str(a: &Attrs, key: &str) -> Option<String> {
  a.get(key).and_then(|v| v.as_str()).filter(|s| !s.is_empty()).map(str::to_owned)
}

/// What a project's aggregate needs from one run.
#[derive(Debug, Clone, PartialEq)]
pub struct RunRow {
  pub status: RunStatus,
  pub last_seen_us: i64,
  pub root: Option<String>,
  pub name: Option<String>,
  /// Archived itself or by its project: not active.
  pub archived: bool,
  /// In "needs you" ([`crate::needs`]).
  pub needs_you: bool,
}

/// Aggregate one project's runs.
pub fn info<'a>(id: &str, settings: Option<&ProjectDoc>, runs: impl IntoIterator<Item = &'a RunRow>) -> ProjectInfo {
  let (mut n, mut active, mut needs) = (0u32, 0u32, 0u32);
  let mut last: Option<i64> = None;
  let mut roots = BTreeSet::new();
  let mut named: Option<(i64, String)> = None;
  for r in runs {
    n += 1;
    if !r.archived && !r.status.is_final() {
      active += 1;
    }
    if r.needs_you {
      needs += 1;
    }
    last = Some(last.map_or(r.last_seen_us, |l| l.max(r.last_seen_us)));
    if let Some(root) = &r.root {
      roots.insert(root.clone());
    }
    if let Some(name) = &r.name
      && named.as_ref().is_none_or(|(t, _)| r.last_seen_us >= *t)
    {
      named = Some((r.last_seen_us, name.clone()));
    }
  }
  let label = settings.and_then(|s| s.label.clone()).filter(|l| !l.is_empty());
  let name = label.clone().or_else(|| named.map(|(_, n)| n)).unwrap_or_else(|| claudash_proto::project::name_from(id));
  ProjectInfo {
    id: id.to_owned(),
    name,
    priority: settings.map(|s| s.priority).unwrap_or_default(),
    label,
    roots: roots.into_iter().collect(),
    runs: n,
    active,
    needs_you: needs,
    last_seen: last.map(crate::clock::from_us),
    archived: settings.is_some_and(|s| s.archived),
  }
}

/// Display order: priority (pinned first, hidden last), then most "needs
/// you", then most recent.
pub fn sort(projects: &mut [ProjectInfo]) {
  projects.sort_by_key(|p| (p.priority, Reverse(p.needs_you), Reverse(p.last_seen.unwrap_or(Timestamp::MIN)), p.id.clone()));
}

/// All projects that have runs, in display order; archived ones only with
/// `include_archived`.
pub fn list(rows: Vec<(String, RunRow)>, settings: &BTreeMap<String, ProjectDoc>, include_archived: bool) -> Vec<ProjectInfo> {
  let mut by: BTreeMap<String, Vec<RunRow>> = BTreeMap::new();
  for (p, r) in rows {
    by.entry(p).or_default().push(r);
  }
  let mut out: Vec<ProjectInfo> =
    by.iter().map(|(id, runs)| info(id, settings.get(id), runs)).filter(|p| include_archived || !p.archived).collect();
  sort(&mut out);
  out
}

pub fn is_hidden(settings: &BTreeMap<String, ProjectDoc>, project: Option<&str>) -> bool {
  project.and_then(|p| settings.get(p)).is_some_and(|s| s.priority == ProjectPriority::Hidden)
}

#[cfg(test)]
mod tests {
  use super::*;

  /// `_source` only labels the row; `needs_you` is set as the engine would
  /// for a job in that status.
  fn row(_source: &str, status: RunStatus, t: i64, name: Option<&str>, root: Option<&str>) -> RunRow {
    RunRow {
      status,
      last_seen_us: t,
      root: root.map(str::to_owned),
      name: name.map(str::to_owned),
      archived: false,
      needs_you: matches!(status, RunStatus::NeedsInput | RunStatus::Error | RunStatus::Silent | RunStatus::Lost),
    }
  }

  #[test]
  fn counts_and_names() {
    let ended = RunRow { needs_you: true, ..row("agent", RunStatus::Idle, 1, Some("old"), Some("c:/a")) };
    let rows = [
      ended,
      row("train-seg", RunStatus::Idle, 2, None, Some("/home/a")),
      row("train-seg", RunStatus::Error, 3, Some("claudash"), Some("c:/a")),
      row("train-seg", RunStatus::Running, 4, None, None),
    ];
    let p = info("github.com/me/claudash", None, &rows);
    assert_eq!((p.runs, p.active, p.needs_you), (4, 3, 2), "the runs flagged as needing you");
    assert_eq!(p.name, "claudash", "the most recent project_name");
    assert_eq!(p.roots, ["/home/a", "c:/a"]);
    assert_eq!(p.last_seen, Some(crate::clock::from_us(4)));
    let s = ProjectDoc { id: p.id.clone(), priority: ProjectPriority::High, label: Some("Dash!".into()), archived: false };
    let p = info("github.com/me/claudash", Some(&s), &rows);
    assert_eq!((p.name.as_str(), p.priority), ("Dash!", ProjectPriority::High));
    assert_eq!(info("c:/x/proj", None, &[row("t", RunStatus::Running, 1, None, None)]).name, "proj");
    // Archived runs count as runs, but not as active (nor flagged).
    let mut archived = row("agent", RunStatus::NeedsInput, 5, None, None);
    archived.archived = true;
    archived.needs_you = false;
    let p = info("x", None, &[archived]);
    assert_eq!((p.runs, p.active, p.needs_you), (1, 0, 0));
  }

  #[test]
  fn display_order() {
    let mut settings = BTreeMap::new();
    let set = |s: &mut BTreeMap<String, ProjectDoc>, id: &str, priority| {
      s.insert(id.to_owned(), ProjectDoc { id: id.to_owned(), priority, label: None, archived: false });
    };
    set(&mut settings, "pinned", ProjectPriority::Pinned);
    set(&mut settings, "hidden", ProjectPriority::Hidden);
    set(&mut settings, "low", ProjectPriority::Low);
    let r = |p: &str, status, t| (p.to_owned(), row("train-seg", status, t, None, None));
    let rows = vec![
      r("hidden", RunStatus::Error, 9),
      r("low", RunStatus::Error, 9),
      r("busy", RunStatus::Error, 1),
      r("busy", RunStatus::Lost, 1),
      r("recent", RunStatus::Running, 8),
      r("old", RunStatus::Running, 2),
      r("pinned", RunStatus::Done, 0),
    ];
    let ids: Vec<String> = list(rows.clone(), &settings, false).into_iter().map(|p| p.id).collect();
    assert_eq!(ids, ["pinned", "busy", "recent", "old", "low", "hidden"]);
    settings.get_mut("low").unwrap().archived = true;
    assert_eq!(list(rows.clone(), &settings, false).len(), 5, "archived projects are left out");
    assert_eq!(list(rows, &settings, true).len(), 6);
    assert!(is_hidden(&settings, Some("hidden")) && !is_hidden(&settings, Some("low")) && !is_hidden(&settings, None));
  }
}
