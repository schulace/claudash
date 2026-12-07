//! The shared project-identity cases (`shared/project-rules`, a git submodule)
//! against `project::for_session`. The cases compare partitions of cwds, not id
//! strings: claudash's ids are remote URLs or `<host>:<path>`.
//!
//! Needs `git` on PATH to build the trees. A case listed as pending for claudash
//! still runs and must fail, so the list shrinks as claudash adopts the rules.

use claudash_relay::project::{self, Project};
use serde_json::Value;
use std::collections::HashMap;
use std::path::{Path, PathBuf};
use std::process::Command;

const IMPLEMENTATION: &str = "claudash";

fn cases_file() -> PathBuf {
  Path::new(env!("CARGO_MANIFEST_DIR")).join("../../../shared/project-rules/cases.json")
}

fn at(root: &Path, relative: &str) -> PathBuf {
  relative.split('/').fold(root.to_owned(), |p, part| p.join(part))
}

fn git(dir: &Path, args: &[&str]) {
  let out = Command::new("git")
    .arg("-C")
    .arg(dir)
    .args(["-c", "user.name=Project Rules", "-c", "user.email=project-rules@example.invalid"])
    .args(["-c", "commit.gpgsign=false", "-c", "protocol.file.allow=always"])
    .args(args)
    .output()
    .expect("run git");
  assert!(out.status.success(), "git {args:?} in {}: {}", dir.display(), String::from_utf8_lossy(&out.stderr));
}

fn text<'a>(step: &'a Value, key: &str) -> &'a str {
  step[key].as_str().unwrap_or_else(|| panic!("setup step {step} has no \"{key}\""))
}

fn build(root: &Path, setup: &[Value]) {
  for step in setup {
    match text(step, "op") {
      "mkdir" => std::fs::create_dir_all(at(root, text(step, "path"))).unwrap(),
      "init" => {
        let dir = at(root, text(step, "path"));
        std::fs::create_dir_all(&dir).unwrap();
        git(&dir, &["init", "-q"]);
        git(&dir, &["commit", "-q", "--allow-empty", "-m", "initial"]);
      }
      "remote" => git(&at(root, text(step, "repo")), &["remote", "add", "origin", text(step, "url")]),
      "worktree" => {
        let path = at(root, text(step, "path"));
        git(&at(root, text(step, "repo")), &["worktree", "add", "-q", "-b", text(step, "branch"), path.to_str().unwrap()]);
      }
      "submodule" => {
        let repo = at(root, text(step, "repo"));
        let path = text(step, "path");
        std::fs::create_dir_all(at(&repo, path).parent().unwrap()).unwrap();
        let from = at(root, text(step, "from"));
        git(&repo, &["submodule", "add", "-q", from.to_str().unwrap(), path]);
      }
      op => panic!("unknown setup op: {op}"),
    }
  }
}

/// One problem per line; empty when claudash follows the scenario.
fn mismatches(scenario: &Value, root: &Path) -> Vec<String> {
  let home = scenario["home"].as_str().map(|h| at(root, h));
  let mut problems = Vec::new();
  let mut id_of_label: HashMap<&str, String> = HashMap::new();
  let mut label_of_id: HashMap<String, &str> = HashMap::new();
  for (relative, label) in scenario["expect"].as_object().expect("expect is a map") {
    let mut detect = |dir: &Path| project::detect(dir);
    let found: Option<Project> = project::for_session_with_home(&at(root, relative), None, &mut detect, home.as_deref());
    let Some(label) = label.as_str() else {
      if let Some(p) = found {
        problems.push(format!("{relative}: expected no project, got {}", p.id));
      }
      continue;
    };
    let Some(p) = found else {
      problems.push(format!("{relative}: expected project \"{label}\", got no project"));
      continue;
    };
    match id_of_label.get(label) {
      Some(id) if *id != p.id => {
        problems.push(format!("{relative}: \"{label}\" is one project, but this cwd's id {} differs from {id}", p.id))
      }
      Some(_) => {}
      None => {
        id_of_label.insert(label, p.id.clone());
      }
    }
    match label_of_id.get(&p.id) {
      Some(other) if *other != label => {
        problems.push(format!("{relative}: \"{label}\" and \"{other}\" are different projects, but both have id {}", p.id))
      }
      Some(_) => {}
      None => {
        label_of_id.insert(p.id, label);
      }
    }
  }
  problems
}

#[test]
fn shared_project_rules() {
  let file = cases_file();
  let Ok(json) = std::fs::read_to_string(&file) else {
    eprintln!("skipped: {} is not checked out (git submodule update --init)", file.display());
    return;
  };
  let scenarios: Vec<Value> = serde_json::from_str(&json).expect("cases.json is a list");
  let mut failures = Vec::new();
  for scenario in &scenarios {
    let name = scenario["name"].as_str().unwrap();
    let pending = scenario["pending"].as_array().is_some_and(|p| p.iter().any(|i| i == IMPLEMENTATION));
    let tmp = tempfile::tempdir().unwrap();
    build(tmp.path(), scenario["setup"].as_array().expect("setup is a list"));
    let problems = mismatches(scenario, tmp.path());
    match (pending, problems.is_empty()) {
      (false, false) => failures.push(format!("{name}:\n  {}", problems.join("\n  "))),
      (true, true) => failures.push(format!("{name}: now passes: remove from pending")),
      _ => {}
    }
  }
  assert!(failures.is_empty(), "project rules not followed:\n{}", failures.join("\n"));
}
