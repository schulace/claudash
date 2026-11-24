//! Alert lifecycle: pending (inside `for`) → firing (notify) → resolved.
//! At most one open alert per (rule, run). Pure: the core persists and
//! broadcasts what changes and sends the notifications.

use super::rules::{Condition, Priority, Rule, RuleMatch};
use crate::clock::{dur_us, from_us, us};
use crate::docs::{AlertDoc, MuteDoc, is_final, status_str};
use claudash_proto::api::{AlertId, AlertState, MuteTarget, RunId, RunStatus};
use claudash_proto::ingest::Value;
use claudash_proto::{Attrs, MetricName, RunRef};
use jiff::Timestamp;
use std::collections::{BTreeMap, HashMap, VecDeque};

/// Recently resolved alerts kept so they can still be acked.
const KEEP_RESOLVED: usize = 200;

/// The small in-memory window for one series (metric conditions never
/// query storage).
#[derive(Debug, Clone, PartialEq)]
pub struct MetricWindow {
    pub last: Value,
    /// Server time of the last point.
    pub last_us: i64,
    /// Server time the value last changed.
    pub changed_us: i64,
}

impl MetricWindow {
    pub fn observe(w: Option<&mut MetricWindow>, v: Value, now_us: i64) -> Option<MetricWindow> {
        match w {
            Some(w) => {
                let same = w.last == v || (w.last.as_f64().is_nan() && v.as_f64().is_nan());
                if !same {
                    w.changed_us = now_us;
                }
                w.last = v;
                w.last_us = now_us;
                None
            }
            None => Some(MetricWindow { last: v, last_us: now_us, changed_us: now_us }),
        }
    }
}

/// What the rules see of one run.
pub struct RunCtx<'a> {
    pub id: RunId,
    pub run: &'a RunRef,
    pub attrs: &'a Attrs,
    pub status: RunStatus,
    pub status_since_us: i64,
    pub reason: Option<&'a str>,
    pub first_seen_us: i64,
    pub last_any_us: i64,
    pub metrics: Option<&'a BTreeMap<MetricName, MetricWindow>>,
    /// The oldest queued lease this run is waiting on: (resource, since).
    pub waiting: Option<(&'a str, i64)>,
    /// The run's project is hidden: alerts are recorded, nothing is sent.
    pub quiet: bool,
    /// Archived (itself or by its project): put away, so no alert is open
    /// for it. Its open alerts resolve; unarchiving re-checks the rules.
    pub archived: bool,
}

#[derive(Debug, Clone, PartialEq)]
pub struct Notification {
    pub alert: AlertDoc,
    pub channels: Vec<String>,
    pub priority: Priority,
    pub repeat: bool,
}

#[derive(Debug, Default)]
pub struct AlertOutput {
    pub changed: Vec<AlertDoc>,
    pub notify: Vec<Notification>,
}

impl AlertOutput {
    pub fn merge(&mut self, o: AlertOutput) {
        self.changed.extend(o.changed);
        self.notify.extend(o.notify);
    }
}

pub fn matches(m: &RuleMatch, run: &RunRef, attrs: &Attrs) -> bool {
    m.source.as_ref().is_none_or(|g| g.matches(run.source.as_str()))
        && m.run.as_ref().is_none_or(|g| g.matches(run.run.as_str()))
        && m.attrs.iter().all(|(k, v)| attrs.get(k) == Some(v))
}

fn fmt_value(v: Value) -> String {
    match v {
        Value::Num(x) => format!("{x}"),
        Value::Bool(b) => b.to_string(),
        Value::NonFinite(nf) => serde_json::to_value(nf).ok().and_then(|v| v.as_str().map(str::to_owned)).unwrap_or_default(),
    }
}

fn human(us: i64) -> String {
    humantime::format_duration(std::time::Duration::from_secs((us.max(0) / 1_000_000) as u64)).to_string()
}

/// Is the condition true? Returns the alert message and, where known, when
/// it became true.
pub fn eval(cond: &Condition, ctx: &RunCtx, now_us: i64) -> Option<(String, Option<i64>)> {
    let series = || ctx.metrics.into_iter().flatten();
    let active = !is_final(ctx.status);
    match cond {
        Condition::State(set) => set.contains(&ctx.status).then(|| {
            let mut msg = format!("{} is {}", ctx.run, status_str(ctx.status));
            if let Some(r) = ctx.reason {
                msg.push_str(": ");
                msg.push_str(r);
            }
            (msg, Some(ctx.status_since_us))
        }),
        Condition::Nan { metric } if active => series()
            .find(|(n, w)| metric.matches(n.as_str()) && !w.last.as_f64().is_finite())
            .map(|(n, w)| (format!("{} {n} = {}", ctx.run, fmt_value(w.last)), None)),
        Condition::Threshold { metric, op, value } if active => series()
            .find(|(n, w)| metric.matches(n.as_str()) && w.last.as_f64().is_finite() && op.test(w.last.as_f64(), *value))
            .map(|(n, w)| (format!("{} {n} = {} ({op:?} {value})", ctx.run, fmt_value(w.last)), None)),
        Condition::FlatFor { metric, d } if active => series()
            .find(|(n, w)| metric.matches(n.as_str()) && now_us - w.changed_us >= dur_us(*d))
            .map(|(n, w)| {
                (format!("{} {n} stuck at {} for {}", ctx.run, fmt_value(w.last), human(now_us - w.changed_us)), Some(w.changed_us))
            }),
        Condition::Absent { metric, d } if active => {
            let last = match metric {
                None => Some(ctx.last_any_us),
                Some(g) => series().filter(|(n, _)| g.matches(n.as_str())).map(|(_, w)| w.last_us).max(),
            }
            .unwrap_or(ctx.first_seen_us);
            (now_us - last >= dur_us(*d)).then(|| {
                let what = metric.as_ref().map(|g| g.as_str().to_owned()).unwrap_or_else(|| "messages".into());
                (format!("{}: no {what} for {}", ctx.run, human(now_us - last)), Some(last))
            })
        }
        Condition::WaitingFor(d) => ctx.waiting.filter(|(_, since)| now_us - since >= dur_us(*d)).map(|(res, since)| {
            (format!("{} waiting for {res} for {}", ctx.run, human(now_us - since)), Some(since))
        }),
        _ => None,
    }
}

/// What one evaluation found for a (rule, run).
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Check {
    /// The condition doesn't hold (or the rule doesn't apply).
    Clear,
    /// It holds. `due`: for at least the rule's `for`. `repeat_due`: the
    /// rule repeats, the alert isn't acked or silenced, the project isn't
    /// hidden, and the last notification is a `repeat` ago.
    Holds { due: bool, repeat_due: bool },
}

/// What an evaluation does to the (rule, run)'s alert.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum AlertStep {
    Nothing,
    /// Open a `pending` alert.
    Open,
    /// Open one and fire it at once (no `for`, or it held long enough already).
    OpenAndFire,
    /// `pending` → `firing`, and notify.
    Fire,
    /// Still `firing`: notify again.
    Repeat,
    /// The condition ended: `resolved`.
    Resolve,
}

/// The alert transition table. `open` is the state of the (rule, run)'s
/// open alert, `None` if there is none. Acks, mutes and hidden projects
/// don't change the state: they only decide whether a step notifies
/// (and `repeat_due`).
pub fn alert_step(open: Option<AlertState>, check: Check) -> AlertStep {
    use AlertState as S;
    match (open, check) {
        (None, Check::Clear) => AlertStep::Nothing,
        (None, Check::Holds { due: false, .. }) => AlertStep::Open,
        (None, Check::Holds { due: true, .. }) => AlertStep::OpenAndFire,
        (Some(S::Pending), Check::Holds { due: false, .. }) => AlertStep::Nothing,
        (Some(S::Pending), Check::Holds { due: true, .. }) => AlertStep::Fire,
        (Some(S::Firing), Check::Holds { repeat_due: true, .. }) => AlertStep::Repeat,
        (Some(S::Firing), Check::Holds { repeat_due: false, .. }) => AlertStep::Nothing,
        // Resolved alerts aren't kept open; should one be, it stays as it is
        // while the condition holds.
        (Some(S::Resolved), Check::Holds { .. }) => AlertStep::Nothing,
        (Some(S::Pending | S::Firing | S::Resolved), Check::Clear) => AlertStep::Resolve,
    }
}

#[derive(Debug, Default)]
pub struct AlertEngine {
    rules: Vec<Rule>,
    open: HashMap<(String, RunId), AlertDoc>,
    resolved: VecDeque<AlertDoc>,
    mutes: Vec<MuteDoc>,
    next_id: AlertId,
    /// Channel names that mean the browser.
    browser_channels: Vec<String>,
}

impl AlertEngine {
    pub fn new(rules: Vec<Rule>, next_id: AlertId) -> Self {
        Self { rules, next_id: next_id.max(1), browser_channels: vec![super::channels::BROWSER.to_owned()], ..Default::default() }
    }

    /// Channels (besides `browser`) that notify the browser.
    pub fn set_browser_channels(&mut self, extra: impl IntoIterator<Item = String>) {
        self.browser_channels = std::iter::once(super::channels::BROWSER.to_owned()).chain(extra).collect();
    }

    pub fn browser_channels(&self) -> &[String] {
        &self.browser_channels
    }

    pub fn load(&mut self, open: Vec<AlertDoc>, mutes: Vec<MuteDoc>) {
        for a in open {
            self.next_id = self.next_id.max(a.id + 1);
            if a.state != AlertState::Resolved {
                self.open.insert((a.rule.clone(), a.run_id), a);
            }
        }
        self.mutes = mutes;
    }

    pub fn rules(&self) -> &[Rule] {
        &self.rules
    }

    pub fn mutes(&self) -> &[MuteDoc] {
        &self.mutes
    }

    pub fn has_open(&self, run: RunId) -> bool {
        self.open.keys().any(|(_, r)| *r == run)
    }

    /// Replace the rules; open alerts of removed rules resolve.
    pub fn set_rules(&mut self, rules: Vec<Rule>, now: Timestamp) -> AlertOutput {
        self.rules = rules;
        let gone: Vec<(String, RunId)> =
            self.open.keys().filter(|(name, _)| !self.rules.iter().any(|r| &r.name == name)).cloned().collect();
        let mut out = AlertOutput::default();
        for k in gone {
            out.changed.push(self.resolve(&k, now));
        }
        out
    }

    /// A run was deleted: drop its alerts.
    pub fn drop_run(&mut self, run: RunId, now: Timestamp) -> AlertOutput {
        let keys: Vec<_> = self.open.keys().filter(|(_, r)| *r == run).cloned().collect();
        let mut out = AlertOutput::default();
        for k in keys {
            out.changed.push(self.resolve(&k, now));
        }
        out
    }

    fn resolve(&mut self, key: &(String, RunId), now: Timestamp) -> AlertDoc {
        let mut a = self.open.remove(key).expect("open alert");
        a.state = AlertState::Resolved;
        a.since = now;
        self.resolved.push_back(a.clone());
        if self.resolved.len() > KEEP_RESOLVED {
            self.resolved.pop_front();
        }
        a
    }

    /// The run of an open or recently resolved alert.
    pub fn run_of(&self, id: AlertId) -> Option<RunId> {
        self.open.values().chain(self.resolved.iter()).find(|a| a.id == id).map(|a| a.run_id)
    }

    pub fn ack(&mut self, id: AlertId) -> Option<AlertDoc> {
        let a = self
            .open
            .values_mut()
            .find(|a| a.id == id)
            .or_else(|| self.resolved.iter_mut().find(|a| a.id == id))?;
        a.acked = true;
        Some(a.clone())
    }

    pub fn mute(&mut self, target: MuteTarget, until: Timestamp) {
        self.mutes.retain(|m| m.target != target);
        self.mutes.push(MuteDoc { target, until });
    }

    /// Returns false if there was no such mute.
    pub fn unmute(&mut self, target: &MuteTarget) -> bool {
        let before = self.mutes.len();
        self.mutes.retain(|m| &m.target != target);
        before != self.mutes.len()
    }

    pub fn is_muted(&self, rule: &str, run: &RunRef, now: Timestamp) -> bool {
        self.mutes.iter().any(|m| {
            m.until > now
                && match &m.target {
                    MuteTarget::Run { run: r } => r == run,
                    MuteTarget::Source { source } => source == &run.source,
                    MuteTarget::Rule { rule: r } => r == rule,
                }
        })
    }

    /// Drop expired mutes. Returns true if any were dropped.
    /// Drop expired mutes and return their targets.
    pub fn prune_mutes(&mut self, now: Timestamp) -> Vec<MuteTarget> {
        let (keep, gone): (Vec<MuteDoc>, Vec<MuteDoc>) = std::mem::take(&mut self.mutes).into_iter().partition(|m| m.until > now);
        self.mutes = keep;
        gone.into_iter().map(|m| m.target).collect()
    }

    /// Evaluate every rule for one run.
    pub fn evaluate(&mut self, ctx: &RunCtx, now: Timestamp) -> AlertOutput {
        let now_us = us(now);
        let mut out = AlertOutput::default();
        for i in 0..self.rules.len() {
            let rule = &self.rules[i];
            let key = (rule.name.clone(), ctx.id);
            let applies = !ctx.archived && matches(&rule.match_, ctx.run, ctx.attrs);
            let hit = if applies { eval(&rule.cond, ctx, now_us) } else { None };
            let quiet = ctx.quiet;
            let existing = self.open.get(&key);
            let started_new = |hint: Option<i64>| hint.map(from_us).filter(|t| *t <= now).unwrap_or(now);
            let check = match &hit {
                None => Check::Clear,
                Some((_, hint)) => {
                    let started = existing.map_or_else(|| started_new(*hint), |a| a.started);
                    let repeat_due = existing.is_some_and(|a| {
                        rule.repeat.is_some_and(|rep| {
                            !a.acked && !a.silenced && !quiet && a.last_notified.is_none_or(|t| now_us - us(t) >= dur_us(rep))
                        })
                    });
                    Check::Holds { due: now_us - us(started) >= dur_us(rule.for_), repeat_due }
                }
            };
            let step = alert_step(existing.map(|a| a.state), check);
            let Some((message, since_hint)) = hit else {
                if step == AlertStep::Resolve {
                    out.changed.push(self.resolve(&key, now));
                }
                continue;
            };
            let channels = rule.notify.clone();
            let browser = !quiet && channels.iter().any(|c| self.browser_channels.contains(c));
            let priority = rule.priority;
            let muted = self.is_muted(&rule.name, ctx.run, now);
            let fresh = || AlertDoc {
                id: 0,
                rule: rule.name.clone(),
                run: ctx.run.clone(),
                run_id: ctx.id,
                state: AlertState::Pending,
                since: now,
                started: started_new(since_hint),
                acked: false,
                message: message.clone(),
                last_notified: None,
                notify: channels.clone(),
                browser,
                silenced: false,
            };
            let fire = |a: &mut AlertDoc| {
                a.state = AlertState::Firing;
                a.since = now;
                a.message = message.clone();
                a.last_notified = Some(now);
                a.browser = browser;
                a.silenced = quiet;
            };
            let a = match step {
                AlertStep::Nothing | AlertStep::Resolve => continue,
                AlertStep::Open | AlertStep::OpenAndFire => {
                    let mut a = AlertDoc { id: self.next_id, ..fresh() };
                    self.next_id += 1;
                    if step == AlertStep::OpenAndFire {
                        fire(&mut a);
                        if !muted && !quiet {
                            out.notify.push(Notification { alert: a.clone(), channels, priority, repeat: false });
                        }
                    }
                    self.open.insert(key, a.clone());
                    a
                }
                AlertStep::Fire => {
                    let a = self.open.get_mut(&key).expect("open alert");
                    fire(a);
                    if !muted && !quiet {
                        out.notify.push(Notification { alert: a.clone(), channels, priority, repeat: false });
                    }
                    a.clone()
                }
                AlertStep::Repeat => {
                    let a = self.open.get_mut(&key).expect("open alert");
                    a.last_notified = Some(now);
                    a.message = message;
                    a.browser = browser;
                    if !muted {
                        out.notify.push(Notification { alert: a.clone(), channels, priority, repeat: true });
                    }
                    a.clone()
                }
            };
            out.changed.push(a);
        }
        out
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::alerts::rules::{default_rules, parse_rules};
    use crate::clock::{Clock, ManualClock};

    struct Run {
        run: RunRef,
        attrs: Attrs,
        status: RunStatus,
        since: i64,
        metrics: BTreeMap<MetricName, MetricWindow>,
        waiting: Option<i64>,
        quiet: bool,
        archived: bool,
    }

    impl Run {
        fn ctx(&self) -> RunCtx<'_> {
            RunCtx {
                id: 1,
                run: &self.run,
                attrs: &self.attrs,
                status: self.status,
                status_since_us: self.since,
                reason: None,
                first_seen_us: self.since,
                last_any_us: self.since,
                metrics: Some(&self.metrics),
                waiting: self.waiting.map(|s| ("gpu0", s)),
                quiet: self.quiet,
                archived: self.archived,
            }
        }
    }

    const S: std::time::Duration = std::time::Duration::from_secs(1);

    fn setup(run: &str, status: RunStatus) -> (ManualClock, Run) {
        let c = ManualClock::new("2026-11-23T10:00:00Z".parse().unwrap());
        let r = Run {
            run: run.parse().unwrap(),
            attrs: Attrs::new(),
            status,
            since: us(c.now()),
            metrics: BTreeMap::new(),
            waiting: None,
            quiet: false,
            archived: false,
        };
        (c, r)
    }

    #[test]
    fn alert_transition_table() {
        use AlertState as S;
        let holds = |due, repeat_due| Check::Holds { due, repeat_due };
        let table = [
            (None, Check::Clear, AlertStep::Nothing),
            (None, holds(false, false), AlertStep::Open),
            (None, holds(true, false), AlertStep::OpenAndFire),
            (Some(S::Pending), Check::Clear, AlertStep::Resolve),
            (Some(S::Pending), holds(false, true), AlertStep::Nothing),
            (Some(S::Pending), holds(true, false), AlertStep::Fire),
            (Some(S::Firing), Check::Clear, AlertStep::Resolve),
            (Some(S::Firing), holds(true, false), AlertStep::Nothing),
            (Some(S::Firing), holds(true, true), AlertStep::Repeat),
            (Some(S::Resolved), holds(true, true), AlertStep::Nothing),
            (Some(S::Resolved), Check::Clear, AlertStep::Resolve),
        ];
        for (open, check, want) in table {
            assert_eq!(alert_step(open, check), want, "{open:?} + {check:?}");
        }
    }

    #[test]
    fn needs_input_pending_firing_resolved() {
        let (c, mut r) = setup("claude-code/s1", RunStatus::NeedsInput);
        let mut e = AlertEngine::new(default_rules(), 1);
        let out = e.evaluate(&r.ctx(), c.now());
        assert_eq!(out.changed.len(), 1);
        assert_eq!(out.changed[0].state, AlertState::Pending);
        assert!(out.notify.is_empty());
        c.advance(29 * S);
        assert!(e.evaluate(&r.ctx(), c.now()).changed.is_empty());
        c.advance(S);
        let out = e.evaluate(&r.ctx(), c.now());
        assert_eq!(out.changed[0].state, AlertState::Firing);
        assert_eq!(out.notify.len(), 1);
        assert_eq!(out.notify[0].channels, ["phone", "browser"]);
        assert_eq!(out.notify[0].priority, Priority::High);
        // Still firing: no second notification without `repeat`.
        c.advance(600 * S);
        assert!(e.evaluate(&r.ctx(), c.now()).notify.is_empty());
        r.status = RunStatus::Running;
        let out = e.evaluate(&r.ctx(), c.now());
        assert_eq!(out.changed[0].state, AlertState::Resolved);
        assert!(!e.has_open(1));
    }

    #[test]
    fn answered_within_debounce_never_fires() {
        let (c, mut r) = setup("claude-code/s1", RunStatus::NeedsInput);
        let mut e = AlertEngine::new(default_rules(), 1);
        e.evaluate(&r.ctx(), c.now());
        c.advance(10 * S);
        r.status = RunStatus::Running;
        let out = e.evaluate(&r.ctx(), c.now());
        assert_eq!(out.changed[0].state, AlertState::Resolved);
        assert!(out.notify.is_empty());
        // Other sources don't match.
        let (c, r) = setup("train-seg/a", RunStatus::NeedsInput);
        assert!(e.evaluate(&r.ctx(), c.now()).changed.is_empty());
    }

    #[test]
    fn nan_repeat_ack_mute() {
        let rules = parse_rules(
            "[[rules]]\nname='nan'\nmatch={source='train-*'}\nwhen={metric='loss*', nan=true}\nnotify=['phone']\nrepeat='10m'\n",
        )
        .unwrap();
        let (c, mut r) = setup("train-seg/a", RunStatus::Running);
        let mut e = AlertEngine::new(rules, 1);
        let now = us(c.now());
        let w = MetricWindow::observe(None, Value::Num(0.5), now).unwrap();
        r.metrics.insert(MetricName::new("loss.train").unwrap(), w);
        assert!(e.evaluate(&r.ctx(), c.now()).changed.is_empty());
        let w = r.metrics.values_mut().next().unwrap();
        MetricWindow::observe(Some(w), Value::from_f64(f64::NAN), now);
        let out = e.evaluate(&r.ctx(), c.now());
        assert_eq!(out.changed.last().unwrap().state, AlertState::Firing, "no `for`: fires at once");
        assert_eq!(out.notify.len(), 1);
        let id = out.notify[0].alert.id;
        c.advance(600 * S);
        let out = e.evaluate(&r.ctx(), c.now());
        assert!(out.notify[0].repeat);
        e.ack(id).unwrap();
        c.advance(600 * S);
        assert!(e.evaluate(&r.ctx(), c.now()).notify.is_empty(), "acked: no repeats");
        // A new alert after resolution is muted.
        r.metrics.clear();
        e.evaluate(&r.ctx(), c.now());
        e.mute(MuteTarget::Source { source: "train-seg".parse().unwrap() }, c.now() + jiff::SignedDuration::from_secs(3600));
        r.metrics.insert(MetricName::new("loss").unwrap(), MetricWindow::observe(None, Value::from_f64(f64::NAN), now).unwrap());
        let out = e.evaluate(&r.ctx(), c.now());
        assert_eq!(out.changed[0].state, AlertState::Firing);
        assert_ne!(out.changed[0].id, id);
        assert!(out.notify.is_empty(), "muted");
        assert!(out.changed[0].notify == ["phone"] && !out.changed[0].browser);
        assert!(e.prune_mutes(c.now()).is_empty());
        let gone = e.prune_mutes(c.now() + jiff::SignedDuration::from_secs(3601));
        assert_eq!(gone, vec![MuteTarget::Source { source: "train-seg".parse().unwrap() }]);
        assert!(!e.unmute(&gone[0]));
    }

    #[test]
    fn flat_absent_threshold_waiting() {
        let rules = parse_rules(
            "[[rules]]\nname='flat'\nwhen={metric='epoch', flat_for='10m'}\n\
             [[rules]]\nname='absent'\nwhen={absent='5m'}\n\
             [[rules]]\nname='hot'\nwhen={metric='temp', op='>', value=80.0}\nfor='1m'\n\
             [[rules]]\nname='wait'\nwhen={waiting_for='20m'}\n",
        )
        .unwrap();
        let (c, mut r) = setup("train-seg/a", RunStatus::Running);
        let mut e = AlertEngine::new(rules, 1);
        let t0 = us(c.now());
        r.metrics.insert(MetricName::new("epoch").unwrap(), MetricWindow::observe(None, Value::Num(3.0), t0).unwrap());
        r.metrics.insert(MetricName::new("temp").unwrap(), MetricWindow::observe(None, Value::Num(85.0), t0).unwrap());
        r.waiting = Some(t0);
        let out = e.evaluate(&r.ctx(), c.now());
        let names: Vec<_> = out.changed.iter().map(|a| (a.rule.as_str(), a.state)).collect();
        assert_eq!(names, [("hot", AlertState::Pending)]);
        c.advance(60 * S);
        let out = e.evaluate(&r.ctx(), c.now());
        assert_eq!(out.changed[0].state, AlertState::Firing);
        c.advance(600 * S);
        let out = e.evaluate(&r.ctx(), c.now());
        let firing: Vec<_> = out.changed.iter().filter(|a| a.state == AlertState::Firing).map(|a| a.rule.as_str()).collect();
        assert_eq!(firing, ["flat", "absent"], "flat_for and absent; waiting started at t0 so fires at 20m");
        c.advance(600 * S);
        let out = e.evaluate(&r.ctx(), c.now());
        assert_eq!(out.changed[0].rule, "wait");
        // Final runs: metric conditions resolve.
        r.status = RunStatus::Done;
        let out = e.evaluate(&r.ctx(), c.now());
        assert!(out.changed.iter().all(|a| a.state == AlertState::Resolved));
        assert_eq!(out.changed.len(), 3, "flat, absent, hot resolve; waiting_for doesn't depend on status");
    }

    #[test]
    fn hidden_projects_are_quiet() {
        let rules = parse_rules("[[rules]]\nname='x'\nwhen={state=['needs_input']}\nnotify=['phone','browser']\nrepeat='1m'\n").unwrap();
        let (c, mut r) = setup("claude-code/s1", RunStatus::NeedsInput);
        r.quiet = true;
        let mut e = AlertEngine::new(rules, 1);
        let out = e.evaluate(&r.ctx(), c.now());
        let a = out.changed.last().unwrap();
        assert_eq!(a.state, AlertState::Firing, "still recorded");
        assert!(!a.browser && out.notify.is_empty(), "but nothing is sent");
        // Un-hidden: the old alert isn't sent, and doesn't repeat.
        r.quiet = false;
        c.advance(600 * S);
        assert!(e.evaluate(&r.ctx(), c.now()).notify.is_empty());
        // A new transition notifies again.
        r.status = RunStatus::Running;
        e.evaluate(&r.ctx(), c.now());
        r.status = RunStatus::NeedsInput;
        let out = e.evaluate(&r.ctx(), c.now());
        assert_eq!(out.notify.len(), 1);
        assert!(out.changed.last().unwrap().browser);
    }

    #[test]
    fn removed_rules_resolve() {
        let (c, r) = setup("claude-code/s1", RunStatus::NeedsInput);
        let mut e = AlertEngine::new(default_rules(), 1);
        e.evaluate(&r.ctx(), c.now());
        let out = e.set_rules(vec![], c.now());
        assert_eq!(out.changed.len(), 1);
        assert_eq!(out.changed[0].state, AlertState::Resolved);
    }
}
