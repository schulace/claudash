//! Alerting (§10): rules, lifecycle, channels.

pub mod channels;
pub mod engine;
pub mod rules;

use rules::{Rule, default_rules, parse_rules};
use std::path::Path;

/// The rules in `path`, or the default rules if it doesn't exist.
pub fn load_rules_file(path: &Path) -> Result<Vec<Rule>, String> {
    match std::fs::read_to_string(path) {
        Ok(text) => parse_rules(&text).map_err(|e| format!("{}: {e}", path.display())),
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => Ok(default_rules()),
        Err(e) => Err(format!("{}: {e}", path.display())),
    }
}
