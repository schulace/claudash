//! Project continuity (§7a): which project each location belongs to, and
//! which old project ids now mean another project.
//!
//! A run reports its project id (git origin, else its location) and its
//! location (`<host>:<root>`). The first id a location reports is its
//! project. When a location later reports another id (the folder became a
//! repo, got a remote, or the remote was renamed), the old project is
//! merged into the new one: its id becomes an alias of the new id, and its
//! runs and settings move over. Aliases are kept flat (every alias points
//! at a current id), so resolving is one lookup and merges never loop.

use serde::{Deserialize, Serialize};
use std::collections::BTreeMap;

/// Stored as the `project_map` meta doc.
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct ProjectMap {
    /// Location → current project id.
    #[serde(default)]
    pub locations: BTreeMap<String, String>,
    /// Old project id → current project id.
    #[serde(default)]
    pub aliases: BTreeMap<String, String>,
}

/// What [`ProjectMap::claim`] did.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Claim {
    /// The location already belonged to this project.
    Same,
    /// The location is new; it now belongs to the project.
    New,
    /// The location belonged to `from`, which is now an alias of `to`.
    Merged { from: String, to: String },
}

impl ProjectMap {
    /// The current id for `id` (itself unless it was merged away).
    pub fn canonical(&self, id: &str) -> String {
        self.aliases.get(id).cloned().unwrap_or_else(|| id.to_owned())
    }

    /// `loc` reports project `id`.
    pub fn claim(&mut self, loc: &str, id: &str) -> Claim {
        let to = self.canonical(id);
        let Some(had) = self.locations.get(loc).map(|p| self.canonical(p)) else {
            self.locations.insert(loc.to_owned(), to);
            return Claim::New;
        };
        if had == to {
            return Claim::Same;
        }
        self.merge(&had, &to);
        Claim::Merged { from: had, to }
    }

    /// Make `from` an alias of `to` (both current ids), and point
    /// everything that meant `from` at `to`.
    fn merge(&mut self, from: &str, to: &str) {
        // `to` is current, so it isn't an alias key; `from` stops being current.
        for v in self.aliases.values_mut().chain(self.locations.values_mut()) {
            if v == from {
                *v = to.to_owned();
            }
        }
        self.aliases.insert(from.to_owned(), to.to_owned());
    }

    /// A deleted project: its locations and aliases go too, so the next run
    /// there starts a project afresh.
    pub fn forget(&mut self, id: &str) {
        self.locations.retain(|_, p| p != id);
        self.aliases.retain(|_, p| p != id);
    }

    /// Old ids that now mean `id`, for display.
    pub fn aliases_of(&self, id: &str) -> Vec<String> {
        self.aliases.iter().filter(|(_, to)| *to == id).map(|(from, _)| from.clone()).collect()
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    const LOC: &str = "pc:c:/users/me/prog/idea";

    #[test]
    fn a_folder_becomes_a_repo_then_its_remote_is_renamed() {
        let mut m = ProjectMap::default();
        assert_eq!(m.claim(LOC, LOC), Claim::New, "no git yet: the location is the id");
        assert_eq!(m.claim(LOC, LOC), Claim::Same);
        assert_eq!(
            m.claim(LOC, "github.com/me/idea"),
            Claim::Merged { from: LOC.into(), to: "github.com/me/idea".into() }
        );
        assert_eq!(m.canonical(LOC), "github.com/me/idea");
        assert_eq!(
            m.claim(LOC, "github.com/me/better-name"),
            Claim::Merged { from: "github.com/me/idea".into(), to: "github.com/me/better-name".into() }
        );
        // flat: both old ids point at the newest
        assert_eq!(m.canonical(LOC), "github.com/me/better-name");
        assert_eq!(m.canonical("github.com/me/idea"), "github.com/me/better-name");
        assert_eq!(m.aliases_of("github.com/me/better-name").len(), 2);
    }

    #[test]
    fn going_back_to_an_old_remote_doesnt_split() {
        let mut m = ProjectMap::default();
        m.claim(LOC, "github.com/me/a");
        m.claim(LOC, "github.com/me/b");
        assert_eq!(m.claim(LOC, "github.com/me/a"), Claim::Same, "a means b now");
        assert_eq!(m.canonical("github.com/me/a"), "github.com/me/b");
        assert!(!m.aliases.contains_key("github.com/me/b"), "no cycle");
    }

    #[test]
    fn other_checkouts_of_the_old_remote_follow() {
        let mut m = ProjectMap::default();
        let laptop = "laptop:/home/me/idea";
        m.claim(LOC, "github.com/me/idea");
        m.claim(laptop, "github.com/me/idea");
        m.claim(LOC, "github.com/me/renamed");
        assert_eq!(m.locations[laptop], "github.com/me/renamed");
        // the laptop still has the old remote: same project, no new merge
        assert_eq!(m.claim(laptop, "github.com/me/idea"), Claim::Same);
    }

    #[test]
    fn merging_into_an_existing_project_aggregates() {
        let mut m = ProjectMap::default();
        m.claim("laptop:/home/me/idea", "github.com/me/idea");
        m.claim(LOC, LOC);
        assert_eq!(m.claim(LOC, "github.com/me/idea"), Claim::Merged { from: LOC.into(), to: "github.com/me/idea".into() });
        assert_eq!(m.locations.values().filter(|p| *p == "github.com/me/idea").count(), 2);
    }

    #[test]
    fn forgetting_a_project() {
        let mut m = ProjectMap::default();
        m.claim(LOC, LOC);
        m.claim(LOC, "github.com/me/idea");
        m.forget("github.com/me/idea");
        assert_eq!(m, ProjectMap::default());
        assert_eq!(m.claim(LOC, "github.com/me/idea"), Claim::New);
    }
}
