//! Alert rules (`[[rules]]` TOML, §10) and their conditions.

use crate::glob::Glob;
use claudash_proto::Duration;
use claudash_proto::api::RunStatus;
use serde::Deserialize;
use std::collections::BTreeMap;

/// The rules shipped by default (used when no rules file exists).
pub const DEFAULT_RULES: &str = r#"
[[rules]]
name = "agent needs me"
match = { source = "claude-code" }
when  = { state = ["needs_input"] }
for   = "30s"
notify = ["phone", "browser"]
priority = "high"

[[rules]]
name = "agent finished its turn"
# Only after a turn: a session just opened or resumed, not yet given anything, waits quietly.
match = { source = "claude-code", attrs.claude_turn_ended = true }
when  = { state = ["idle"] }
for   = "30s"
notify = ["phone", "browser"]

[[rules]]
name = "run went quiet"
when = { state = ["silent", "lost"] }
notify = ["phone"]

[[rules]]
name = "loss blew up"
match = { source = "train-*" }
when  = { metric = "loss*", nan = true }
notify = ["phone"]

[[rules]]
name = "stuck waiting for a lock"
when  = { waiting_for = "20m" }
notify = ["browser"]
"#;

#[derive(Debug, Clone, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct RulesFile {
    #[serde(default)]
    pub rules: Vec<RuleDef>,
}

#[derive(Debug, Clone, Default, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct RuleMatch {
    pub source: Option<Glob>,
    pub run: Option<Glob>,
    /// `attrs.key = value`: the run attr must equal the value.
    #[serde(default)]
    pub attrs: BTreeMap<String, serde_json::Value>,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum CmpOp {
    #[serde(alias = ">")]
    Gt,
    #[serde(alias = ">=")]
    Ge,
    #[serde(alias = "<")]
    Lt,
    #[serde(alias = "<=")]
    Le,
    #[serde(alias = "==")]
    Eq,
    #[serde(alias = "!=")]
    Ne,
}

impl CmpOp {
    pub fn test(self, a: f64, b: f64) -> bool {
        match self {
            CmpOp::Gt => a > b,
            CmpOp::Ge => a >= b,
            CmpOp::Lt => a < b,
            CmpOp::Le => a <= b,
            CmpOp::Eq => a == b,
            CmpOp::Ne => a != b,
        }
    }
}

#[derive(Debug, Clone, Default, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct WhenDef {
    #[serde(default)]
    pub state: Vec<RunStatus>,
    pub metric: Option<Glob>,
    #[serde(default)]
    pub nan: bool,
    pub op: Option<CmpOp>,
    pub value: Option<f64>,
    pub flat_for: Option<Duration>,
    pub absent: Option<Duration>,
    pub waiting_for: Option<Duration>,
    /// Debounce; same as the rule's `for`.
    #[serde(rename = "for")]
    pub for_: Option<Duration>,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Default, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum Priority {
    Min,
    Low,
    #[default]
    Default,
    High,
    Urgent,
}

impl Priority {
    pub fn as_str(self) -> &'static str {
        match self {
            Priority::Min => "min",
            Priority::Low => "low",
            Priority::Default => "default",
            Priority::High => "high",
            Priority::Urgent => "urgent",
        }
    }
}

#[derive(Debug, Clone, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct RuleDef {
    pub name: String,
    #[serde(default, rename = "match")]
    pub match_: RuleMatch,
    pub when: WhenDef,
    #[serde(rename = "for")]
    pub for_: Option<Duration>,
    #[serde(default)]
    pub notify: Vec<String>,
    #[serde(default)]
    pub priority: Priority,
    /// Notify again this often while firing and not acked.
    pub repeat: Option<Duration>,
}

#[derive(Debug, Clone, PartialEq)]
pub enum Condition {
    State(Vec<RunStatus>),
    Nan { metric: Glob },
    Threshold { metric: Glob, op: CmpOp, value: f64 },
    FlatFor { metric: Glob, d: Duration },
    Absent { metric: Option<Glob>, d: Duration },
    WaitingFor(Duration),
}

#[derive(Debug, Clone)]
pub struct Rule {
    pub name: String,
    pub match_: RuleMatch,
    pub cond: Condition,
    pub for_: Duration,
    pub notify: Vec<String>,
    pub priority: Priority,
    pub repeat: Option<Duration>,
    /// The rule as written, for display.
    pub raw: serde_json::Value,
}

fn compile(def: RuleDef, raw: serde_json::Value) -> Result<Rule, String> {
    let w = def.when;
    let mut conds = Vec::new();
    if !w.state.is_empty() {
        conds.push(Condition::State(w.state.clone()));
    }
    if let Some(d) = w.waiting_for {
        conds.push(Condition::WaitingFor(d));
    }
    if let Some(d) = w.absent {
        conds.push(Condition::Absent { metric: w.metric.clone(), d });
    }
    if let Some(m) = &w.metric {
        if w.nan {
            conds.push(Condition::Nan { metric: m.clone() });
        }
        if let Some(d) = w.flat_for {
            conds.push(Condition::FlatFor { metric: m.clone(), d });
        }
        match (w.op, w.value) {
            (Some(op), Some(value)) => conds.push(Condition::Threshold { metric: m.clone(), op, value }),
            (None, None) => {}
            _ => return Err("threshold needs both `op` and `value`".into()),
        }
    } else if w.nan || w.flat_for.is_some() || w.op.is_some() {
        return Err("`nan`, `flat_for` and thresholds need `metric`".into());
    }
    if conds.len() != 1 {
        return Err(format!("`when` must have exactly one condition, found {}", conds.len()));
    }
    Ok(Rule {
        name: def.name,
        match_: def.match_,
        cond: conds.remove(0),
        for_: def.for_.or(w.for_).unwrap_or_default(),
        notify: def.notify,
        priority: def.priority,
        repeat: def.repeat,
        raw,
    })
}

/// Parse and check a rules file. Names must be unique.
pub fn parse_rules(toml_text: &str) -> Result<Vec<Rule>, String> {
    // Parse twice: typed (for good errors), and as plain values so each
    // rule can be shown exactly as written.
    let file: RulesFile = toml::from_str(toml_text).map_err(|e| e.to_string())?;
    let table: toml::Table = toml::from_str(toml_text).map_err(|e| e.to_string())?;
    let raws: Vec<serde_json::Value> = match table.get("rules") {
        Some(toml::Value::Array(a)) => a.iter().map(|v| serde_json::to_value(v).unwrap_or_default()).collect(),
        _ => vec![],
    };
    let mut out: Vec<Rule> = Vec::new();
    for (def, raw) in file.rules.into_iter().zip(raws) {
        let name = def.name.clone();
        if out.iter().any(|r| r.name == name) {
            return Err(format!("duplicate rule name {name:?}"));
        }
        out.push(compile(def, raw).map_err(|e| format!("rule {name:?}: {e}"))?);
    }
    Ok(out)
}

pub fn default_rules() -> Vec<Rule> {
    parse_rules(DEFAULT_RULES).expect("default rules parse")
}

/// A rule for `Query::AlertRules`. `browser_channels` are the channel names
/// that mean "notify the browser" (`browser`, plus channels of type browser).
pub fn rule_view(r: &Rule, browser_channels: &[String]) -> claudash_proto::api::AlertRuleView {
    claudash_proto::api::AlertRuleView {
        name: r.name.clone(),
        notify: r.notify.clone(),
        browser: r.notify.iter().any(|c| browser_channels.contains(c)),
        priority: Some(r.priority.as_str().to_owned()),
        rule: r.raw.clone(),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn defaults_parse() {
        let r = default_rules();
        assert_eq!(r.len(), 5);
        assert_eq!(r[0].cond, Condition::State(vec![RunStatus::NeedsInput]));
        assert_eq!(r[0].for_, Duration::from_secs(30));
        assert_eq!(r[0].priority, Priority::High);
        assert!(matches!(r[3].cond, Condition::Nan { .. }));
        assert_eq!(r[4].cond, Condition::WaitingFor(Duration::from_secs(1200)));
        let v = rule_view(&r[0], &["browser".to_owned()]);
        assert!(v.browser);
        assert_eq!(v.rule["match"]["source"], "claude-code");
        assert_eq!(v.rule["for"], "30s");
        assert!(!rule_view(&r[2], &["browser".to_owned()]).browser);
    }

    #[test]
    fn bad_rules() {
        assert!(parse_rules("[[rules]]\nname='x'\nwhen={}\n").is_err());
        assert!(parse_rules("[[rules]]\nname='x'\nwhen={nan=true}\n").is_err());
        assert!(parse_rules("[[rules]]\nname='x'\nwhen={metric='a', op='>'}\n").is_err());
        assert!(parse_rules("[[rules]]\nname='x'\nwhen={state=['bogus']}\n").is_err());
        let ok = parse_rules(
            "[[rules]]\nname='x'\nmatch={attrs.gpu='0'}\nwhen={metric='loss', op='>', value=3.0, for='1m'}\n[[rules]]\nname='y'\nwhen={absent='10m'}\n",
        )
        .unwrap();
        assert_eq!(ok[0].for_, Duration::from_secs(60));
        assert_eq!(ok[0].match_.attrs["gpu"], serde_json::json!("0"));
        assert!(parse_rules("[[rules]]\nname='x'\nwhen={absent='1m'}\n[[rules]]\nname='x'\nwhen={absent='1m'}\n").is_err());
    }
}
