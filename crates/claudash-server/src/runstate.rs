//! Run state machine (§9): reported states plus derived `silent`, `lost`,
//! `waiting` and `queued`. Pure functions over a run's document; the engine
//! calls them on every message and on its ~1 s tick.
//!
//! Two halves, each in one place:
//! - **Inputs.** Everything that changes what a status is derived from
//!   (reported state, activity, leases, locks, awaited children, the
//!   implicit / lease-only lifecycle, dismissal, archiving) is a
//!   [`RunEvent`], applied by [`apply`]. The engine only does bookkeeping
//!   (dirty sets, events) with what [`Applied`] tells it.
//! - **Status.** [`derive`] picks the status from those inputs by the
//!   [`PRECEDENCE`] table; [`enter`] records a new status and says what
//!   follows from it (a dismissal ends, leases are released).

use crate::clock::{dur_us, us};
use crate::docs::{RunDoc, is_final};
use claudash_proto::api::{RunLock, RunStatus};
use claudash_proto::ingest::{Level, ReportedState};
use claudash_proto::{Duration, RunRef};
use jiff::Timestamp;
use std::mem;

#[derive(Debug, Clone, Copy)]
pub struct Defaults {
    pub silent_after: Duration,
    pub expect: Duration,
}

impl Default for Defaults {
    fn default() -> Self {
        Self { silent_after: Duration::from_secs(5 * 60), expect: Duration::from_secs(2 * 60) }
    }
}

// ------------------------------------------------------------ inputs

/// What kind of message touched a run.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Touch {
    /// record, metric, event: counts against `silent`.
    Activity,
    /// A reported `running`, `idle` or `needs_input`: activity, and the
    /// only thing that reopens a finished run.
    State,
    /// A reported `done` or `error`: activity, but never a reopening. A job
    /// that reports its end twice (or `error` after `done`) stays finished,
    /// and keeps the user's archive.
    Ended,
    /// run metadata.
    Meta,
    Heartbeat,
    /// A lease acquire or renew for this holder.
    Lease,
}

/// What a kind of message does to a run's lifecycle flags.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct TouchEffect {
    /// The run's own message: an implicit run becomes a real one, and its
    /// alerts are re-checked.
    pub own: bool,
    /// More than metadata and leases: no longer a lock holder only
    /// (`lease_only`).
    pub ends_lease_only: bool,
    /// Counts against `silent` (and for its owners).
    pub activity: bool,
    /// Reopens a run that is done or failed. Only an explicit state does:
    /// a late note or metric is stored on the run but leaves it closed.
    pub reopens: bool,
}

impl Touch {
    /// The effect table.
    pub fn effect(self) -> TouchEffect {
        let e = |own, ends_lease_only, activity, reopens| TouchEffect { own, ends_lease_only, activity, reopens };
        match self {
            Touch::Activity => e(true, true, true, false),
            Touch::State => e(true, true, true, true),
            Touch::Ended => e(true, true, true, false),
            Touch::Meta => e(true, false, false, false),
            Touch::Heartbeat => e(true, true, false, false),
            Touch::Lease => e(false, false, false, false),
        }
    }
}

/// Something that changes the inputs [`derive`] reads. Every such change
/// goes through [`apply`].
#[derive(Debug, Clone, PartialEq)]
pub enum RunEvent {
    /// A message for the run arrived (before its body is applied).
    Touched(Touch),
    /// A producer reported a state (a `state` message, or a record's state field).
    Reported { state: ReportedState, reason: Option<String> },
    /// A heartbeat's liveness fields (`None`: unchanged).
    Heartbeat { expect: Option<Duration>, alive: Option<bool> },
    /// Run metadata's timing fields (`None`: unchanged).
    Meta { expect: Option<Duration>, silent_after: Option<Duration> },
    /// The holder's last open lease was released (not expired).
    LastLeaseReleased,
    /// The run asked for a lease.
    LeaseRequested,
    /// The lock it now waits for or holds (from its leases).
    Lock(Option<RunLock>),
    /// The awaited child of it that is still running.
    WaitingOn(Option<RunRef>),
    /// The user dismissed it from "needs you", or took that back.
    Dismissed(bool),
    /// The user archived or unarchived it.
    ArchivedSelf(bool),
    /// Its effective archive state (its own flag, or its project's).
    Archived(bool),
}

/// What [`apply`] did, for the engine's bookkeeping.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct Applied {
    /// An input changed: re-derive the status (and re-check alerts).
    pub changed: bool,
    /// It was implicit and this was its first message of its own.
    pub first_own: bool,
    /// Activity, which its owners take on too.
    pub active: bool,
    /// Reopened from this final status (reported `running` again).
    pub reopened_from: Option<RunStatus>,
    /// Reopening undid the user's archive of it.
    pub unarchived: bool,
}

impl Applied {
    fn changed(changed: bool) -> Self {
        Self { changed, ..Default::default() }
    }
}

const LEASE_RELEASED: &str = "lease released";

fn touched(doc: &mut RunDoc, t: Touch, now: Timestamp) -> Applied {
    let e = t.effect();
    let mut out = Applied::changed(e.own);
    if e.ends_lease_only {
        doc.lease_only = false;
    }
    if e.own {
        out.first_own = mem::take(&mut doc.implicit);
    }
    if e.activity {
        doc.last_activity = now;
        out.active = true;
    }
    if e.reopens && is_final(doc.status) {
        out.reopened_from = Some(doc.status);
        doc.reported = ReportedState::Running;
        doc.reason = None;
        out.unarchived = mem::take(&mut doc.archived_self);
    }
    out
}

/// Sets `*slot` to `v`; whether it changed.
fn set<T: PartialEq>(slot: &mut T, v: T) -> bool {
    if *slot == v {
        return false;
    }
    *slot = v;
    true
}

/// Applies one event to a run's inputs: the transition table for them.
pub fn apply(doc: &mut RunDoc, ev: RunEvent, now: Timestamp) -> Applied {
    match ev {
        RunEvent::Touched(t) => touched(doc, t, now),
        RunEvent::Reported { state, reason } => {
            doc.reported = state;
            doc.reason = reason;
            Applied::changed(true)
        }
        RunEvent::Heartbeat { expect, alive } => {
            doc.heartbeat_seen = true;
            if expect.is_some() {
                doc.expect = expect;
            }
            if alive.is_some() {
                doc.alive = alive;
            }
            Applied::changed(true)
        }
        RunEvent::Meta { expect, silent_after } => {
            if expect.is_some() {
                doc.expect = expect;
            }
            if silent_after.is_some() {
                doc.silent_after = silent_after;
            }
            Applied::changed(true)
        }
        // A run that only ever held locks is over once its last lease is
        // released (an expired lease leaves it to go `lost`: its job died).
        RunEvent::LastLeaseReleased => {
            let ends = doc.lease_only && !is_final(doc.status);
            if ends {
                doc.reported = ReportedState::Done;
                doc.reason = Some(LEASE_RELEASED.into());
            }
            Applied::changed(ends)
        }
        // A lock holder that a release ended starts over with its next lease.
        RunEvent::LeaseRequested => {
            let restarts = doc.lease_only && is_final(doc.status);
            if restarts {
                doc.reported = ReportedState::Running;
                doc.reason = None;
            }
            Applied::changed(restarts)
        }
        RunEvent::Lock(want) => {
            if want == doc.lock {
                return Applied::default();
            }
            let was_waiting = doc.lock.as_ref().is_some_and(|l| !l.holding);
            // Getting the lock is a start: `silent` counts from here, not
            // from before the wait.
            if was_waiting && want.as_ref().is_some_and(|l| l.holding) {
                doc.last_activity = now;
            }
            doc.lock = want;
            Applied::changed(true)
        }
        RunEvent::WaitingOn(want) => Applied::changed(set(&mut doc.waiting_on, want)),
        RunEvent::Dismissed(d) => Applied::changed(set(&mut doc.dismissed, d)),
        RunEvent::ArchivedSelf(a) => Applied::changed(set(&mut doc.archived_self, a)),
        RunEvent::Archived(eff) => {
            let changed = set(&mut doc.archived, eff);
            if changed {
                // When it was put away, for "recently archived" (undo).
                doc.archived_at = eff.then_some(now);
            }
            Applied::changed(changed)
        }
    }
}

// ------------------------------------------------------------ status

/// The rules [`derive`] tries, in [`PRECEDENCE`] order; the first that
/// applies gives the status.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Rule {
    /// `done` and `error` stay.
    Final,
    /// Known only as an owner or lease holder: its reported state, or
    /// `queued` while it waits for a lock. No other derived states.
    Implicit,
    /// An idle agent with an awaited job still running: not waiting for you.
    Waiting,
    /// Nothing at all for 3× `expect`, if its liveness is watched.
    Lost,
    /// Waiting in a lock's queue: not quiet, nor idle; it can't go on yet.
    Queued,
    /// Running and alive, but no activity for `silent_after`.
    Silent,
    /// Otherwise, what it reported.
    Reported,
}

/// Highest first.
pub const PRECEDENCE: [Rule; 7] =
    [Rule::Final, Rule::Implicit, Rule::Waiting, Rule::Lost, Rule::Queued, Rule::Silent, Rule::Reported];

/// What the rules look at, worked out once.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct Facts {
    pub reported: RunStatus,
    pub implicit: bool,
    /// One of its leases is queued.
    pub queued: bool,
    /// Reported idle and has an awaited child still running.
    pub waiting_on_job: bool,
    /// Its liveness is watched and nothing came for 3× `expect`.
    pub lost: bool,
    /// Reported running, alive, and no activity for `silent_after`.
    pub silent: bool,
}

impl Facts {
    /// `last_any_us` is the last message of any kind (the `last_seen` column).
    ///
    /// `lost` applies to runs that have sent a heartbeat, and to runs that
    /// set `expect` or reported `running` unless they are waiting on a
    /// person (`idle`, `needs_input`): an agent session with no heartbeats
    /// isn't lost just for waiting for you.
    pub fn of(doc: &RunDoc, last_any_us: i64, now_us: i64, d: &Defaults) -> Facts {
        let expect = dur_us(doc.expect.unwrap_or(d.expect));
        let waiting_on_person = matches!(doc.reported, ReportedState::Idle | ReportedState::NeedsInput);
        let watches_liveness =
            doc.heartbeat_seen || (!waiting_on_person && (doc.expect.is_some() || doc.reported == ReportedState::Running));
        let silent_after = dur_us(doc.silent_after.unwrap_or(d.silent_after));
        Facts {
            reported: RunStatus::from(doc.reported),
            implicit: doc.implicit,
            queued: doc.lock.as_ref().is_some_and(|l| !l.holding),
            waiting_on_job: doc.reported == ReportedState::Idle && doc.waiting_on.is_some(),
            lost: watches_liveness && now_us - last_any_us >= expect.saturating_mul(3),
            silent: doc.reported == ReportedState::Running
                && doc.alive == Some(true)
                && now_us - us(doc.last_activity) >= silent_after,
        }
    }
}

impl Rule {
    /// The status this rule gives, if it applies.
    pub fn status(self, f: &Facts) -> Option<RunStatus> {
        match self {
            Rule::Final => is_final(f.reported).then_some(f.reported),
            Rule::Implicit => f.implicit.then_some(if f.queued { RunStatus::Queued } else { f.reported }),
            Rule::Waiting => f.waiting_on_job.then_some(RunStatus::Waiting),
            Rule::Lost => f.lost.then_some(RunStatus::Lost),
            Rule::Queued => f.queued.then_some(RunStatus::Queued),
            Rule::Silent => f.silent.then_some(RunStatus::Silent),
            Rule::Reported => Some(f.reported),
        }
    }
}

/// The status for these facts: the first rule in [`PRECEDENCE`] that applies.
pub fn status_of(f: &Facts) -> RunStatus {
    PRECEDENCE.iter().find_map(|r| r.status(f)).unwrap_or(f.reported)
}

/// The status a run should have now. `last_any_us` is the last message of
/// any kind (the `last_seen` column).
pub fn derive(doc: &RunDoc, last_any_us: i64, now_us: i64, d: &Defaults) -> RunStatus {
    status_of(&Facts::of(doc, last_any_us, now_us, d))
}

/// Does entering this status end the run's leases? A finished, failed or
/// lost run can't hold the GPU.
pub fn releases_leases(s: RunStatus) -> bool {
    match s {
        RunStatus::Done | RunStatus::Error | RunStatus::Lost => true,
        RunStatus::Running
        | RunStatus::Idle
        | RunStatus::NeedsInput
        | RunStatus::Silent
        | RunStatus::Waiting
        | RunStatus::Queued => false,
    }
}

/// What follows from entering a status.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct Entered {
    pub releases_leases: bool,
}

/// Records a new status. A dismissal lasts until the status changes.
pub fn enter(doc: &mut RunDoc, new: RunStatus, now: Timestamp) -> Entered {
    doc.status = new;
    doc.status_since = now;
    doc.dismissed = false;
    Entered { releases_leases: releases_leases(new) }
}

/// The event level for entering a status (as the relay levels states,
/// §3.3): `needs_input` → warn, `error` → error, everything else info.
pub fn status_level(s: RunStatus) -> Level {
    match s {
        RunStatus::Error => Level::Error,
        RunStatus::NeedsInput => Level::Warn,
        RunStatus::Running
        | RunStatus::Idle
        | RunStatus::Done
        | RunStatus::Silent
        | RunStatus::Lost
        | RunStatus::Waiting
        | RunStatus::Queued => Level::Info,
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::clock::{Clock, ManualClock, from_us};
    use claudash_proto::ResourceName;

    fn doc(reported: ReportedState, at: Timestamp) -> RunDoc {
        RunDoc {
            title: None,
            owner: None,
            status: reported.into(),
            status_since: at,
            reason: None,
            n: 0,
            attrs: Default::default(),
            latest: Default::default(),
            reported,
            last_activity: at,
            alive: None,
            expect: None,
            silent_after: None,
            heartbeat_seen: false,
            implicit: false,
            lease_only: false,
            archived_at: None,
            user_title: None,
            dismissed: false,
            lock: None,
            waiting_on: None,
            other_owners: vec![],
            project: None,
            archived_self: false,
            archived: false,
        }
    }

    const MIN: std::time::Duration = std::time::Duration::from_secs(60);

    fn t0() -> Timestamp {
        "2026-11-23T10:00:00Z".parse().unwrap()
    }

    fn lock(holding: bool) -> RunLock {
        RunLock { resource: ResourceName::new("gpu0").unwrap(), holding, since: t0(), position: (!holding).then_some(1) }
    }

    #[test]
    fn running_goes_silent_only_when_alive() {
        let clock = ManualClock::new(t0());
        let d = Defaults::default();
        let mut r = doc(ReportedState::Running, clock.now());
        r.alive = Some(true);
        r.heartbeat_seen = true;
        // Heartbeats keep last_any fresh, but no activity.
        clock.advance(4 * MIN);
        assert_eq!(derive(&r, us(clock.now()), us(clock.now()), &d), RunStatus::Running);
        clock.advance(MIN);
        assert_eq!(derive(&r, us(clock.now()), us(clock.now()), &d), RunStatus::Silent);
        r.alive = None;
        assert_eq!(derive(&r, us(clock.now()), us(clock.now()), &d), RunStatus::Running);
        // Activity resets it.
        r.alive = Some(true);
        r.last_activity = clock.now();
        assert_eq!(derive(&r, us(clock.now()), us(clock.now()), &d), RunStatus::Running);
    }

    #[test]
    fn lost_after_three_expects() {
        let clock = ManualClock::new(t0());
        let d = Defaults::default();
        let start = us(clock.now());
        let mut r = doc(ReportedState::Running, clock.now());
        r.expect = Some(Duration::from_secs(10));
        clock.advance(std::time::Duration::from_secs(29));
        assert_eq!(derive(&r, start, us(clock.now()), &d), RunStatus::Running);
        clock.advance(std::time::Duration::from_secs(1));
        assert_eq!(derive(&r, start, us(clock.now()), &d), RunStatus::Lost);
        // A heartbeat brings it back.
        assert_eq!(derive(&r, us(clock.now()), us(clock.now()), &d), RunStatus::Running);
        // Default expect: 2 min → lost after 6 min.
        r.expect = None;
        assert_eq!(derive(&r, start, start + dur_us(Duration::from_secs(359)), &d), RunStatus::Running);
        assert_eq!(derive(&r, start, start + dur_us(Duration::from_secs(360)), &d), RunStatus::Lost);
    }

    #[test]
    fn idle_without_heartbeats_is_not_lost() {
        let t0 = t0();
        let d = Defaults::default();
        let mut r = doc(ReportedState::Idle, t0);
        let later = us(t0) + 3_600_000_000;
        assert_eq!(derive(&r, us(t0), later, &d), RunStatus::Idle);
        r.heartbeat_seen = true;
        assert_eq!(derive(&r, us(t0), later, &d), RunStatus::Lost);
    }

    #[test]
    fn agent_sessions_waiting_or_thinking_are_not_lost() {
        // An agent session: no heartbeats, expect 30 min (the relay sets it).
        let t0 = t0();
        let d = Defaults::default();
        let mut r = doc(ReportedState::Idle, t0);
        r.expect = Some(Duration::from_secs(30 * 60));
        let hours = |h: i64| us(t0) + h * 3_600_000_000;
        assert_eq!(derive(&r, us(t0), hours(5), &d), RunStatus::Idle, "waiting for you: never lost");
        r.reported = ReportedState::NeedsInput;
        assert_eq!(derive(&r, us(t0), hours(5), &d), RunStatus::NeedsInput);
        // in a turn: a long think is fine, 90 min of nothing isn't
        r.reported = ReportedState::Running;
        assert_eq!(derive(&r, us(t0), us(t0) + 10 * 60_000_000, &d), RunStatus::Running);
        assert_eq!(derive(&r, us(t0), hours(2), &d), RunStatus::Lost);
    }

    #[test]
    fn final_and_implicit_stay() {
        let t0 = t0();
        let d = Defaults::default();
        let later = us(t0) + 3_600_000_000;
        let mut r = doc(ReportedState::Done, t0);
        r.heartbeat_seen = true;
        assert_eq!(derive(&r, us(t0), later, &d), RunStatus::Done);
        let mut r = doc(ReportedState::Running, t0);
        r.implicit = true;
        assert_eq!(derive(&r, us(t0), later, &d), RunStatus::Running);
        let _ = from_us(0);
    }

    /// Facts where every rule but `Reported` applies.
    fn all_facts() -> Facts {
        Facts {
            reported: RunStatus::Done,
            implicit: true,
            queued: true,
            waiting_on_job: true,
            lost: true,
            silent: true,
        }
    }

    #[test]
    fn precedence_order() {
        // Switch the rules off from the top: each time the next one wins.
        let mut f = all_facts();
        assert_eq!(status_of(&f), RunStatus::Done, "final first");
        f.reported = RunStatus::Idle;
        assert_eq!(status_of(&f), RunStatus::Queued, "implicit, waiting for a lock");
        f.queued = false;
        assert_eq!(status_of(&f), RunStatus::Idle, "implicit: its reported state");
        f.implicit = false;
        f.queued = true;
        assert_eq!(status_of(&f), RunStatus::Waiting, "waiting on its job beats lost and queued");
        f.waiting_on_job = false;
        assert_eq!(status_of(&f), RunStatus::Lost, "lost beats queued");
        f.lost = false;
        assert_eq!(status_of(&f), RunStatus::Queued, "queued beats silent");
        f.queued = false;
        assert_eq!(status_of(&f), RunStatus::Silent);
        f.silent = false;
        assert_eq!(status_of(&f), RunStatus::Idle, "else what it reported");
        // Every rule has its place, once.
        assert_eq!(PRECEDENCE.len(), 7);
        assert_eq!(PRECEDENCE.last(), Some(&Rule::Reported));
    }

    #[test]
    fn queued_replaces_silent_and_idle_but_not_lost() {
        let t0 = t0();
        let d = Defaults::default();
        let mut r = doc(ReportedState::Idle, t0);
        r.lock = Some(lock(false));
        assert_eq!(derive(&r, us(t0), us(t0), &d), RunStatus::Queued);
        r.reported = ReportedState::Running;
        r.alive = Some(true);
        r.heartbeat_seen = true;
        let later = us(t0) + 5 * 60_000_000;
        assert_eq!(derive(&r, later, later, &d), RunStatus::Queued, "would be silent");
        assert_eq!(derive(&r, us(t0), later + 60_000_000, &d), RunStatus::Lost);
        r.lock = Some(lock(true));
        assert_eq!(derive(&r, later, later, &d), RunStatus::Silent, "holding is not waiting");
    }

    #[test]
    fn touch_effect_table() {
        let row = |t: Touch| {
            let e = t.effect();
            (e.own, e.ends_lease_only, e.activity, e.reopens)
        };
        assert_eq!(row(Touch::Activity), (true, true, true, false));
        assert_eq!(row(Touch::State), (true, true, true, true));
        assert_eq!(row(Touch::Ended), (true, true, true, false));
        assert_eq!(row(Touch::Meta), (true, false, false, false));
        assert_eq!(row(Touch::Heartbeat), (true, true, false, false));
        assert_eq!(row(Touch::Lease), (false, false, false, false));
    }

    #[test]
    fn touches_end_implicit_and_lease_only() {
        let now = t0();
        let mut r = doc(ReportedState::Running, now);
        r.implicit = true;
        r.lease_only = true;
        let a = apply(&mut r, RunEvent::Touched(Touch::Lease), now);
        assert_eq!(a, Applied::default(), "a lease request changes nothing");
        assert!(r.implicit && r.lease_only);
        let a = apply(&mut r, RunEvent::Touched(Touch::Meta), now);
        assert!(a.first_own && !a.active && !r.implicit && r.lease_only, "metadata: a real run, still lock-only");
        let a = apply(&mut r, RunEvent::Touched(Touch::Meta), now);
        assert!(!a.first_own);
        apply(&mut r, RunEvent::Touched(Touch::Heartbeat), now);
        assert!(!r.lease_only);
    }

    #[test]
    fn only_a_state_reopens() {
        let t0 = t0();
        let later = t0 + jiff::SignedDuration::from_secs(60);
        let mut r = doc(ReportedState::Error, t0);
        r.reason = Some("boom".into());
        r.archived_self = true;
        let a = apply(&mut r, RunEvent::Touched(Touch::Activity), later);
        assert_eq!(a.reopened_from, None);
        assert_eq!((r.reported, r.last_activity), (ReportedState::Error, later));
        let a = apply(&mut r, RunEvent::Touched(Touch::State), later);
        assert_eq!(a.reopened_from, Some(RunStatus::Error));
        assert!(a.unarchived && !r.archived_self);
        assert_eq!((r.reported, r.reason.as_deref()), (ReportedState::Running, None));
        // A repeated end doesn't reopen, nor undo the archive.
        let mut done = doc(ReportedState::Done, t0);
        done.archived_self = true;
        let a = apply(&mut done, RunEvent::Touched(Touch::Ended), later);
        assert_eq!((a.reopened_from, a.unarchived), (None, false));
        assert!(done.archived_self && done.last_activity == later);
        // Open runs aren't reopened.
        r.status = RunStatus::Running;
        assert_eq!(apply(&mut r, RunEvent::Touched(Touch::State), later).reopened_from, None);
    }

    #[test]
    fn lock_only_holders_end_and_restart() {
        let now = t0();
        let mut r = doc(ReportedState::Running, now);
        r.lease_only = true;
        assert!(apply(&mut r, RunEvent::LeaseRequested, now) == Applied::default(), "open: nothing to restart");
        assert!(apply(&mut r, RunEvent::LastLeaseReleased, now).changed);
        assert_eq!((r.reported, r.reason.as_deref()), (ReportedState::Done, Some("lease released")));
        r.status = RunStatus::Done;
        assert!(!apply(&mut r, RunEvent::LastLeaseReleased, now).changed, "already over");
        assert!(apply(&mut r, RunEvent::LeaseRequested, now).changed);
        assert_eq!((r.reported, r.reason.as_deref()), (ReportedState::Running, None));
        // A run that did more than hold locks isn't ended by a release.
        let mut r = doc(ReportedState::Running, now);
        assert!(!apply(&mut r, RunEvent::LastLeaseReleased, now).changed);
        assert_eq!(r.reported, ReportedState::Running);
    }

    #[test]
    fn a_grant_counts_as_activity() {
        let t0 = t0();
        let later = t0 + jiff::SignedDuration::from_secs(600);
        let mut r = doc(ReportedState::Running, t0);
        assert!(apply(&mut r, RunEvent::Lock(Some(lock(false))), later).changed);
        assert_eq!(r.last_activity, t0, "asking isn't activity");
        assert!(!apply(&mut r, RunEvent::Lock(Some(lock(false))), later).changed);
        assert!(apply(&mut r, RunEvent::Lock(Some(lock(true))), later).changed);
        assert_eq!(r.last_activity, later);
        // Holding from the start (granted at once) isn't a grant after a wait.
        let mut r = doc(ReportedState::Running, t0);
        apply(&mut r, RunEvent::Lock(Some(lock(true))), later);
        assert_eq!(r.last_activity, t0);
    }

    #[test]
    fn archive_and_dismiss() {
        let t0 = t0();
        let mut r = doc(ReportedState::Idle, t0);
        assert!(apply(&mut r, RunEvent::Archived(true), t0).changed);
        assert_eq!(r.archived_at, Some(t0));
        assert!(!apply(&mut r, RunEvent::Archived(true), t0).changed);
        assert!(apply(&mut r, RunEvent::Archived(false), t0).changed);
        assert_eq!(r.archived_at, None);
        assert!(apply(&mut r, RunEvent::Dismissed(true), t0).changed);
        assert!(!apply(&mut r, RunEvent::Dismissed(true), t0).changed);
        // A new status ends the dismissal.
        let e = enter(&mut r, RunStatus::Running, t0);
        assert!(!r.dismissed && !e.releases_leases);
    }

    #[test]
    fn ending_statuses_release_leases() {
        let ends: Vec<RunStatus> = [
            RunStatus::Running,
            RunStatus::Idle,
            RunStatus::NeedsInput,
            RunStatus::Error,
            RunStatus::Done,
            RunStatus::Silent,
            RunStatus::Lost,
            RunStatus::Waiting,
            RunStatus::Queued,
        ]
        .into_iter()
        .filter(|s| releases_leases(*s))
        .collect();
        assert_eq!(ends, [RunStatus::Error, RunStatus::Done, RunStatus::Lost]);
    }
}
