//! Run state machine (§9): reported states plus derived `silent` and `lost`.
//! Pure functions over a run's timing; the engine calls them on every
//! message and on its ~1 s tick.

use crate::clock::{dur_us, us};
use crate::docs::{RunDoc, is_final};
use claudash_proto::Duration;
use claudash_proto::api::RunStatus;
use claudash_proto::ingest::ReportedState;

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

/// What kind of message touched a run.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Touch {
    /// record, metric, event: counts against `silent`.
    Activity,
    /// A reported state: activity, and the only thing that reopens a run.
    State,
    /// run metadata.
    Meta,
    Heartbeat,
    /// A lease acquire or renew for this holder.
    Lease,
}

impl Touch {
    /// Does this message reopen a run that is done or failed? Only an
    /// explicit state does: a late note or metric is stored on the run but
    /// leaves it closed.
    pub fn reopens(self) -> bool {
        self == Touch::State
    }
    /// Does it count against `silent`?
    pub fn is_activity(self) -> bool {
        matches!(self, Touch::Activity | Touch::State)
    }
}

/// The status a run should have now. `last_any_us` is the last message of
/// any kind (the `last_seen` column).
///
/// - Final reported states (`done`, `error`) stay.
/// - Implicit runs (only known as owners or lease holders) keep their
///   reported state, or are `queued` while they wait for a lock.
/// - `lost`: nothing for 3× `expect`. Applies to runs that have sent a
///   heartbeat, and to runs that set `expect` or reported `running`
///   unless they are waiting on a person (`idle`, `needs_input`): an agent
///   session with no heartbeats isn't lost just for waiting for you.
/// - `queued`: waiting in a lock's queue (`lock`), instead of `silent` or
///   `idle`: it can't go on until the lock is free.
/// - `silent`: reported `running`, the relay says the process is alive,
///   and no activity for `silent_after`.
pub fn derive(doc: &RunDoc, last_any_us: i64, now_us: i64, d: &Defaults) -> RunStatus {
    let reported = RunStatus::from(doc.reported);
    let queued = doc.lock.as_ref().is_some_and(|l| !l.holding);
    if is_final(reported) {
        return reported;
    }
    if doc.implicit {
        return if queued { RunStatus::Queued } else { reported };
    }
    // An idle agent with a job it waits on still running: not waiting for you.
    if doc.reported == ReportedState::Idle && doc.waiting_on.is_some() {
        return RunStatus::Waiting;
    }
    let expect = dur_us(doc.expect.unwrap_or(d.expect));
    // Waiting on a person (idle, needs input) is quiet by nature: only a
    // run that sends heartbeats (a process the relay watches) can be lost then.
    let waiting_on_person = matches!(doc.reported, ReportedState::Idle | ReportedState::NeedsInput);
    let watches_liveness =
        doc.heartbeat_seen || (!waiting_on_person && (doc.expect.is_some() || doc.reported == ReportedState::Running));
    if watches_liveness && now_us - last_any_us >= expect.saturating_mul(3) {
        return RunStatus::Lost;
    }
    // Waiting for a lock: quiet, or idle, because it can't start yet.
    if queued {
        return RunStatus::Queued;
    }
    let silent_after = dur_us(doc.silent_after.unwrap_or(d.silent_after));
    if doc.reported == ReportedState::Running && doc.alive == Some(true) && now_us - us(doc.last_activity) >= silent_after {
        return RunStatus::Silent;
    }
    reported
}

/// The event level for entering a status (as the relay levels states,
/// §3.3): `needs_input` → warn, `error` → error, everything else info.
pub fn status_level(s: RunStatus) -> claudash_proto::ingest::Level {
    use claudash_proto::ingest::Level;
    match s {
        RunStatus::Error => Level::Error,
        RunStatus::NeedsInput => Level::Warn,
        _ => Level::Info,
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::clock::{Clock, ManualClock, from_us};
    use jiff::Timestamp;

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

    #[test]
    fn running_goes_silent_only_when_alive() {
        let clock = ManualClock::new("2026-11-23T10:00:00Z".parse().unwrap());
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
        let clock = ManualClock::new("2026-11-23T10:00:00Z".parse().unwrap());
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
        let t0: Timestamp = "2026-11-23T10:00:00Z".parse().unwrap();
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
        let t0: Timestamp = "2026-11-23T10:00:00Z".parse().unwrap();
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
        let t0: Timestamp = "2026-11-23T10:00:00Z".parse().unwrap();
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
}
