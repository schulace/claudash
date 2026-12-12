//! Resources and leases (§8). Pure: the engine persists what changes.
//!
//! Queue order: higher `priority` first, then earlier `requested`, then
//! lower id. Grants happen strictly from the front of the queue, so an
//! exclusive request at the front blocks every later request (shared ones
//! included) and can't be starved by a stream of shared ones.
//!
//! Resources are keyed by [`ResourceKey`] (name + lock scope), so the same
//! name on two machines, or on a machine and globally, is separate locks.

use crate::clock::{dur_us, from_us, us};
use crate::docs::{LeaseDoc, LeasePhase, ResourceDoc};
use claudash_proto::api::{AcquireReq, DEFAULT_LEASE_TTL, LeaseId, LeaseState, LeaseView, LockMode, LockScope, ResourceView, RunLock};
use claudash_proto::{ResourceName, RunRef};
use jiff::Timestamp;
use std::collections::{BTreeMap, BTreeSet};

/// Ended leases stay in memory this long (for `Renew` errors and views).
const KEEP_ENDED_US: i64 = 3_600_000_000;

#[derive(Debug, Clone, PartialEq, Eq, thiserror::Error)]
pub enum LockError {
  #[error("no lease {0}")]
  NotFound(LeaseId),
  #[error("lease {id} is {}", phase.as_str())]
  Ended { id: LeaseId, phase: LeasePhase },
}

/// What can happen to one lease.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum LeaseEvent {
  /// The scheduler grants it, with this fence.
  Grant { fence: u64 },
  /// The holder renews it.
  Renew,
  /// The holder releases it (or cancels the request).
  Release,
  /// The server ends it: not renewed in time, or its holder run ended,
  /// went lost or was deleted.
  End,
}

/// What a [`LeaseEvent`] does to a lease in a given phase.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum LeaseStep {
  /// Queued → granted with this fence; grant time and expiry set.
  Grant(u64),
  /// Granted: expiry pushed back by its ttl.
  Extend,
  /// Ends in this phase (`released` or `expired`), at this time.
  End(LeasePhase),
  /// Nothing to do (a renew while queued, a release of an ended lease).
  Ignore,
  /// An error: the lease has ended (renewing it).
  Refuse,
}

/// The lease transition table.
pub fn lease_step(phase: LeasePhase, ev: LeaseEvent) -> LeaseStep {
  use LeaseEvent as E;
  use LeasePhase as P;
  match (phase, ev) {
    (P::Queued, E::Grant { fence }) => LeaseStep::Grant(fence),
    (P::Granted | P::Released | P::Expired, E::Grant { .. }) => LeaseStep::Ignore,
    (P::Granted, E::Renew) => LeaseStep::Extend,
    (P::Queued, E::Renew) => LeaseStep::Ignore,
    (P::Released | P::Expired, E::Renew) => LeaseStep::Refuse,
    (P::Queued | P::Granted, E::Release) => LeaseStep::End(P::Released),
    (P::Queued | P::Granted, E::End) => LeaseStep::End(P::Expired),
    (P::Released | P::Expired, E::Release | E::End) => LeaseStep::Ignore,
  }
}

/// Applies `ev` to a lease. `Ok(true)` if it changed.
fn step_lease(l: &mut LeaseDoc, ev: LeaseEvent, now: Timestamp) -> Result<bool, LockError> {
  let expiry = |l: &LeaseDoc| Some(from_us(us(now) + dur_us(l.ttl)));
  match lease_step(l.phase, ev) {
    LeaseStep::Grant(fence) => {
      l.phase = LeasePhase::Granted;
      l.fence = fence;
      l.granted = Some(now);
      l.expires = expiry(l);
      l.position = 0;
      Ok(true)
    }
    LeaseStep::Extend => {
      l.expires = expiry(l);
      Ok(true)
    }
    LeaseStep::End(phase) => {
      l.phase = phase;
      l.ended = Some(now);
      Ok(true)
    }
    LeaseStep::Ignore => Ok(false),
    LeaseStep::Refuse => Err(LockError::Ended { id: l.id, phase: l.phase }),
  }
}

/// Which instance of a resource name leases contend on: the name within
/// one lock scope ([`LockScope`]). Ordered by name first, so the resources
/// of a name sort together.
#[derive(Debug, Clone, PartialEq, Eq, PartialOrd, Ord, Hash)]
pub struct ResourceKey {
  pub name: ResourceName,
  pub scope: LockScope,
}

/// The scope an acquire runs under: the requested scope, with a
/// config-declared global resource promoting machine requests to global
/// (a config entry meant a global resource before scopes existed). An
/// absent scope (an older client) is global; `--lock-global` always wins.
pub fn resolve_scope(requested: Option<&LockScope>, declared: Option<&LockScope>) -> LockScope {
  match requested {
    Some(LockScope::Global) => LockScope::Global,
    Some(scope @ LockScope::Machine { .. }) => {
      if declared.is_some_and(LockScope::is_global) {
        LockScope::Global
      } else {
        scope.clone()
      }
    }
    None => LockScope::Global,
  }
}

/// Which instance a lease contends on.
pub fn lease_key(l: &LeaseDoc) -> ResourceKey {
  ResourceKey { name: l.resource.clone(), scope: l.scope.clone() }
}

/// What an operation changed, to persist and broadcast.
#[derive(Debug, Default, Clone, PartialEq, Eq)]
pub struct LockChanges {
  pub leases: BTreeSet<LeaseId>,
  pub resources: BTreeSet<ResourceKey>,
}

impl LockChanges {
  pub fn is_empty(&self) -> bool {
    self.leases.is_empty() && self.resources.is_empty()
  }
  pub fn merge(&mut self, other: LockChanges) {
    self.leases.extend(other.leases);
    self.resources.extend(other.resources);
  }
}

pub fn lease_view(l: &LeaseDoc) -> LeaseView {
  let state = match l.phase {
    LeasePhase::Queued => LeaseState::Queued { position: l.position },
    LeasePhase::Granted => LeaseState::Granted { fence: l.fence, granted: l.granted.unwrap_or(l.requested) },
    LeasePhase::Released => LeaseState::Released,
    LeasePhase::Expired => LeaseState::Expired,
  };
  LeaseView {
    id: l.id,
    resource: l.resource.clone(),
    scope: l.scope.clone(),
    mode: l.mode,
    holder: l.holder.clone(),
    state,
    priority: l.priority,
    note: l.note.clone(),
    requested: l.requested,
    expires: if l.phase == LeasePhase::Granted { l.expires } else { None },
  }
}

#[derive(Debug, Default)]
pub struct LockManager {
  resources: BTreeMap<ResourceKey, ResourceDoc>,
  leases: BTreeMap<LeaseId, LeaseDoc>,
  next_id: LeaseId,
}

fn queue_key(l: &LeaseDoc) -> (i64, i64, LeaseId) {
  (-(l.priority as i64), us(l.requested), l.id)
}

impl LockManager {
  pub fn new(next_id: LeaseId) -> Self {
    Self { next_id: next_id.max(1), ..Default::default() }
  }

  /// Restore stored state (open leases only need be given).
  pub fn load(&mut self, resources: Vec<(ResourceKey, ResourceDoc)>, leases: Vec<LeaseDoc>) {
    self.resources.extend(resources);
    for l in leases {
      self.next_id = self.next_id.max(l.id + 1);
      self.leases.insert(l.id, l);
    }
  }

  /// Declare a resource from config. Returns true if anything changed.
  pub fn configure(&mut self, key: ResourceKey, capacity: u32) -> bool {
    let capacity = capacity.max(1);
    let r = self.resources.entry(key).or_insert(ResourceDoc { capacity, next_fence: 1, configured: true });
    let changed = r.capacity != capacity || !r.configured;
    r.capacity = capacity;
    r.configured = true;
    changed
  }

  pub fn lease(&self, id: LeaseId) -> Option<&LeaseDoc> {
    self.leases.get(&id)
  }

  pub fn resource(&self, key: &ResourceKey) -> Option<&ResourceDoc> {
    self.resources.get(key)
  }

  pub fn view(&self, id: LeaseId) -> Option<LeaseView> {
    self.leases.get(&id).map(lease_view)
  }

  pub fn resource_view(&self, key: &ResourceKey) -> Option<ResourceView> {
    let r = self.resources.get(key)?;
    let mut holders: Vec<&LeaseDoc> = self.leases.values().filter(|l| lease_key(l) == *key && l.phase == LeasePhase::Granted).collect();
    holders.sort_by_key(|l| l.fence);
    let mut queue: Vec<&LeaseDoc> = self.leases.values().filter(|l| lease_key(l) == *key && l.phase == LeasePhase::Queued).collect();
    queue.sort_by_key(|l| queue_key(l));
    Some(ResourceView {
      name: key.name.clone(),
      scope: key.scope.clone(),
      capacity: r.capacity,
      holders: holders.into_iter().map(lease_view).collect(),
      queue: queue.into_iter().map(lease_view).collect(),
    })
  }

  pub fn resource_keys(&self) -> impl Iterator<Item = &ResourceKey> {
    self.resources.keys()
  }

  /// The lock `holder` waits for (its earliest queued request), else the
  /// one it has held longest.
  pub fn run_lock(&self, holder: &RunRef) -> Option<RunLock> {
    let open: Vec<&LeaseDoc> = self.leases.values().filter(|l| l.phase.is_open() && &l.holder == holder).collect();
    let waiting = open.iter().filter(|l| l.phase == LeasePhase::Queued).min_by_key(|l| us(l.requested)).map(|l| RunLock {
      resource: l.resource.clone(),
      scope: l.scope.clone(),
      holding: false,
      since: l.requested,
      position: Some(l.position),
    });
    let held = || {
      let granted = |l: &LeaseDoc| l.granted.unwrap_or(l.requested);
      open.iter().filter(|l| l.phase == LeasePhase::Granted).min_by_key(|l| us(granted(l))).map(|l| RunLock {
        resource: l.resource.clone(),
        scope: l.scope.clone(),
        holding: true,
        since: granted(l),
        position: None,
      })
    };
    waiting.or_else(held)
  }

  /// Queue a request and grant whatever can be granted. The scope must be
  /// resolved already (see [`resolve_scope`]); absent means global.
  pub fn acquire(&mut self, req: &AcquireReq, now: Timestamp) -> (LeaseId, LockChanges) {
    let id = self.next_id;
    self.next_id += 1;
    let mut ch = LockChanges::default();
    let key = ResourceKey { name: req.resource.clone(), scope: req.scope.clone().unwrap_or_default() };
    if !self.resources.contains_key(&key) {
      self.resources.insert(key.clone(), ResourceDoc { capacity: 1, next_fence: 1, configured: false });
    }
    self.leases.insert(
      id,
      LeaseDoc {
        id,
        resource: req.resource.clone(),
        scope: key.scope.clone(),
        mode: req.mode,
        holder: req.holder.clone(),
        priority: req.priority,
        note: req.note.clone(),
        requested: now,
        ttl: req.ttl.unwrap_or(DEFAULT_LEASE_TTL),
        phase: LeasePhase::Queued,
        position: 0,
        fence: 0,
        granted: None,
        expires: None,
        ended: None,
      },
    );
    ch.leases.insert(id);
    self.reschedule(&key, now, &mut ch);
    (id, ch)
  }

  pub fn renew(&mut self, id: LeaseId, now: Timestamp) -> Result<LockChanges, LockError> {
    let l = self.leases.get_mut(&id).ok_or(LockError::NotFound(id))?;
    let mut ch = LockChanges::default();
    if step_lease(l, LeaseEvent::Renew, now)? {
      ch.leases.insert(id);
      ch.resources.insert(lease_key(l));
    }
    Ok(ch)
  }

  /// Release a lease or cancel a queued request. Releasing an ended lease
  /// is a no-op.
  pub fn release(&mut self, id: LeaseId, now: Timestamp) -> Result<LockChanges, LockError> {
    let l = self.leases.get_mut(&id).ok_or(LockError::NotFound(id))?;
    let mut ch = LockChanges::default();
    if step_lease(l, LeaseEvent::Release, now)? {
      let res = lease_key(l);
      ch.leases.insert(id);
      self.reschedule(&res, now, &mut ch);
    }
    Ok(ch)
  }

  /// Expire granted leases past their expiry time.
  pub fn expire(&mut self, now: Timestamp) -> LockChanges {
    let due: Vec<LeaseId> =
      self.leases.values().filter(|l| l.phase == LeasePhase::Granted && l.expires.is_some_and(|e| e <= now)).map(|l| l.id).collect();
    self.end_all(due, now)
  }

  /// The holder run ended or went lost: end all its leases and requests.
  /// Does `holder` have a lease that is queued or granted?
  pub fn holds_any(&self, holder: &RunRef) -> bool {
    self.leases.values().any(|l| l.phase.is_open() && &l.holder == holder)
  }

  pub fn release_holder(&mut self, holder: &RunRef, now: Timestamp) -> LockChanges {
    let ids: Vec<LeaseId> = self.leases.values().filter(|l| l.phase.is_open() && &l.holder == holder).map(|l| l.id).collect();
    self.end_all(ids, now)
  }

  fn end_all(&mut self, ids: Vec<LeaseId>, now: Timestamp) -> LockChanges {
    let mut ch = LockChanges::default();
    let mut resources = BTreeSet::new();
    for id in ids {
      if let Some(l) = self.leases.get_mut(&id)
        && step_lease(l, LeaseEvent::End, now).unwrap_or(false)
      {
        ch.leases.insert(id);
        resources.insert(lease_key(l));
      }
    }
    for r in resources {
      self.reschedule(&r, now, &mut ch);
    }
    ch
  }

  /// Drop leases that ended more than an hour ago from memory.
  pub fn prune(&mut self, now: Timestamp) {
    let cutoff = us(now) - KEEP_ENDED_US;
    self.leases.retain(|_, l| l.phase.is_open() || l.ended.is_none_or(|e| us(e) > cutoff));
  }

  /// Grant from the front of the queue, then renumber the rest.
  fn reschedule(&mut self, resource: &ResourceKey, now: Timestamp, ch: &mut LockChanges) {
    ch.resources.insert(resource.clone());
    let Some(res) = self.resources.get_mut(resource) else { return };
    let mut holders: Vec<LockMode> =
      self.leases.values().filter(|l| lease_key(l) == *resource && l.phase == LeasePhase::Granted).map(|l| l.mode).collect();
    let mut queue: Vec<(i64, i64, LeaseId)> =
      self.leases.values().filter(|l| lease_key(l) == *resource && l.phase == LeasePhase::Queued).map(queue_key).collect();
    queue.sort();
    let mut position = 0u32;
    let mut blocked = false;
    for (_, _, id) in queue {
      let l = self.leases.get_mut(&id).expect("queued lease exists");
      if !blocked {
        let can = match l.mode {
          LockMode::Exclusive => holders.is_empty(),
          LockMode::Shared => !holders.contains(&LockMode::Exclusive) && (holders.len() as u32) < res.capacity,
        };
        if can && step_lease(l, LeaseEvent::Grant { fence: res.next_fence }, now).unwrap_or(false) {
          res.next_fence += 1;
          holders.push(l.mode);
          ch.leases.insert(id);
          continue;
        }
        blocked = true;
      }
      position += 1;
      if l.position != position {
        l.position = position;
        ch.leases.insert(id);
      }
    }
  }
}

#[cfg(test)]
mod tests {
  use super::*;
  use crate::clock::{Clock, ManualClock};
  use claudash_proto::Duration;

  fn req(res: &str, mode: LockMode, holder: &str, priority: i32) -> AcquireReq {
    AcquireReq {
      resource: ResourceName::new(res).unwrap(),
      mode,
      holder: holder.parse().unwrap(),
      ttl: None,
      wait: None,
      priority,
      note: None,
      scope: None, // an older client: global
    }
  }

  fn machine_req(res: &str, mode: LockMode, holder: &str, host: &str) -> AcquireReq {
    let mut r = req(res, mode, holder, 0);
    r.scope = Some(LockScope::Machine { host: host.into() });
    r
  }

  fn key(name: &str) -> ResourceKey {
    ResourceKey { name: ResourceName::new(name).unwrap(), scope: LockScope::Global }
  }

  fn state(m: &LockManager, id: LeaseId) -> LeaseState {
    m.view(id).unwrap().state
  }

  fn clock() -> ManualClock {
    ManualClock::new("2026-11-23T10:00:00Z".parse().unwrap())
  }

  const S: std::time::Duration = std::time::Duration::from_secs(1);

  #[test]
  fn lease_transition_table() {
    use LeaseEvent as E;
    use LeasePhase as P;
    let g = E::Grant { fence: 7 };
    let table = [
      (P::Queued, g, LeaseStep::Grant(7)),
      (P::Queued, E::Renew, LeaseStep::Ignore),
      (P::Queued, E::Release, LeaseStep::End(P::Released)),
      (P::Queued, E::End, LeaseStep::End(P::Expired)),
      (P::Granted, g, LeaseStep::Ignore),
      (P::Granted, E::Renew, LeaseStep::Extend),
      (P::Granted, E::Release, LeaseStep::End(P::Released)),
      (P::Granted, E::End, LeaseStep::End(P::Expired)),
      (P::Released, g, LeaseStep::Ignore),
      (P::Released, E::Renew, LeaseStep::Refuse),
      (P::Released, E::Release, LeaseStep::Ignore),
      (P::Released, E::End, LeaseStep::Ignore),
      (P::Expired, g, LeaseStep::Ignore),
      (P::Expired, E::Renew, LeaseStep::Refuse),
      (P::Expired, E::Release, LeaseStep::Ignore),
      (P::Expired, E::End, LeaseStep::Ignore),
    ];
    for (phase, ev, want) in table {
      assert_eq!(lease_step(phase, ev), want, "{phase:?} + {ev:?}");
    }
  }

  #[test]
  fn step_lease_sets_times() {
    let c = clock();
    let mut m = LockManager::new(1);
    m.configure(key("pool"), 2);
    let (a, _) = m.acquire(&req("pool", LockMode::Shared, "t/a", 0), c.now());
    let mut l = m.lease(a).unwrap().clone();
    assert_eq!(step_lease(&mut l, LeaseEvent::Grant { fence: 9 }, c.now()), Ok(false), "already granted");
    c.advance(10 * S);
    assert_eq!(step_lease(&mut l, LeaseEvent::Renew, c.now()), Ok(true));
    assert_eq!(l.expires, Some(from_us(us(c.now()) + dur_us(DEFAULT_LEASE_TTL))));
    assert_eq!(step_lease(&mut l, LeaseEvent::End, c.now()), Ok(true));
    assert_eq!((l.phase, l.ended), (LeasePhase::Expired, Some(c.now())));
    assert_eq!(step_lease(&mut l, LeaseEvent::Renew, c.now()), Err(LockError::Ended { id: a, phase: LeasePhase::Expired }));
  }

  #[test]
  fn exclusive_then_queue_fifo() {
    let c = clock();
    let mut m = LockManager::new(1);
    let (a, _) = m.acquire(&req("gpu0", LockMode::Exclusive, "t/a", 0), c.now());
    c.advance(S);
    let (b, _) = m.acquire(&req("gpu0", LockMode::Exclusive, "t/b", 0), c.now());
    c.advance(S);
    let (cc, _) = m.acquire(&req("gpu0", LockMode::Exclusive, "t/c", 0), c.now());
    assert!(matches!(state(&m, a), LeaseState::Granted { fence: 1, .. }));
    assert_eq!(state(&m, b), LeaseState::Queued { position: 1 });
    assert_eq!(state(&m, cc), LeaseState::Queued { position: 2 });
    let ch = m.release(a, c.now()).unwrap();
    assert!(ch.leases.contains(&a) && ch.leases.contains(&b) && ch.leases.contains(&cc));
    assert!(matches!(state(&m, b), LeaseState::Granted { fence: 2, .. }));
    assert_eq!(state(&m, cc), LeaseState::Queued { position: 1 });
    assert_eq!(state(&m, a), LeaseState::Released);
    // Releasing again is a no-op; renewing an ended lease is an error.
    assert!(m.release(a, c.now()).unwrap().is_empty());
    assert!(matches!(m.renew(a, c.now()), Err(LockError::Ended { .. })));
    assert_eq!(m.renew(999, c.now()), Err(LockError::NotFound(999)));
  }

  #[test]
  fn priority_goes_first() {
    let c = clock();
    let mut m = LockManager::new(1);
    let (a, _) = m.acquire(&req("gpu0", LockMode::Exclusive, "t/a", 0), c.now());
    c.advance(S);
    let (low, _) = m.acquire(&req("gpu0", LockMode::Exclusive, "t/low", 0), c.now());
    c.advance(S);
    let (high, _) = m.acquire(&req("gpu0", LockMode::Exclusive, "t/high", 5), c.now());
    assert_eq!(state(&m, high), LeaseState::Queued { position: 1 });
    assert_eq!(state(&m, low), LeaseState::Queued { position: 2 });
    m.release(a, c.now()).unwrap();
    assert!(matches!(state(&m, high), LeaseState::Granted { .. }));
  }

  #[test]
  fn exclusive_is_not_starved_by_shared() {
    let c = clock();
    let mut m = LockManager::new(1);
    m.configure(key("disk"), 3);
    let (s1, _) = m.acquire(&req("disk", LockMode::Shared, "t/s1", 0), c.now());
    let (s2, _) = m.acquire(&req("disk", LockMode::Shared, "t/s2", 0), c.now());
    assert!(matches!(state(&m, s2), LeaseState::Granted { .. }));
    c.advance(S);
    let (x, _) = m.acquire(&req("disk", LockMode::Exclusive, "t/x", 0), c.now());
    c.advance(S);
    // Capacity is free, but the exclusive request at the front blocks it.
    let (s3, _) = m.acquire(&req("disk", LockMode::Shared, "t/s3", 0), c.now());
    assert_eq!(state(&m, x), LeaseState::Queued { position: 1 });
    assert_eq!(state(&m, s3), LeaseState::Queued { position: 2 });
    m.release(s1, c.now()).unwrap();
    assert_eq!(state(&m, x), LeaseState::Queued { position: 1 });
    m.release(s2, c.now()).unwrap();
    assert!(matches!(state(&m, x), LeaseState::Granted { fence: 3, .. }));
    assert_eq!(state(&m, s3), LeaseState::Queued { position: 1 });
    m.release(x, c.now()).unwrap();
    assert!(matches!(state(&m, s3), LeaseState::Granted { fence: 4, .. }));
    let v = m.resource_view(&key("disk")).unwrap();
    assert_eq!(v.capacity, 3);
    assert_eq!(v.scope, LockScope::Global);
    assert_eq!(v.holders.len(), 1);
  }

  #[test]
  fn shared_capacity() {
    let c = clock();
    let mut m = LockManager::new(1);
    m.configure(key("pool"), 2);
    let ids: Vec<_> = (0..3).map(|i| m.acquire(&req("pool", LockMode::Shared, &format!("t/{i}"), 0), c.now()).0).collect();
    assert!(matches!(state(&m, ids[0]), LeaseState::Granted { .. }));
    assert!(matches!(state(&m, ids[1]), LeaseState::Granted { .. }));
    assert_eq!(state(&m, ids[2]), LeaseState::Queued { position: 1 });
  }

  #[test]
  fn expiry_renewal_and_fencing() {
    let c = clock();
    let mut m = LockManager::new(1);
    let mut r = req("gpu0", LockMode::Exclusive, "t/a", 0);
    r.ttl = Some(Duration::from_secs(60));
    let (a, _) = m.acquire(&r, c.now());
    let (b, _) = m.acquire(&req("gpu0", LockMode::Exclusive, "t/b", 0), c.now());
    c.advance(50 * S);
    m.renew(a, c.now()).unwrap();
    c.advance(50 * S);
    assert!(m.expire(c.now()).is_empty(), "renewed, so still held");
    c.advance(11 * S);
    let ch = m.expire(c.now());
    assert!(ch.leases.contains(&a));
    assert_eq!(state(&m, a), LeaseState::Expired);
    let LeaseState::Granted { fence, .. } = state(&m, b) else { panic!() };
    assert_eq!(fence, 2, "a new grant gets a higher fence");
    assert_eq!(m.view(b).unwrap().expires, Some(from_us(us(c.now()) + dur_us(DEFAULT_LEASE_TTL))));
  }

  #[test]
  fn holder_end_releases_and_prune() {
    let c = clock();
    let mut m = LockManager::new(1);
    let (a, _) = m.acquire(&req("gpu0", LockMode::Exclusive, "t/a", 0), c.now());
    let (a2, _) = m.acquire(&req("gpu1", LockMode::Exclusive, "t/a", 0), c.now());
    let (b, _) = m.acquire(&req("gpu0", LockMode::Exclusive, "t/b", 0), c.now());
    let ch = m.release_holder(&"t/a".parse().unwrap(), c.now());
    assert!(ch.leases.contains(&a) && ch.leases.contains(&a2) && ch.leases.contains(&b));
    assert!(matches!(state(&m, b), LeaseState::Granted { .. }));
    c.advance(3601 * S);
    m.prune(c.now());
    assert!(m.lease(a).is_none());
    assert!(m.lease(b).is_some());
  }

  #[test]
  fn scope_splits_the_namespace() {
    let c = clock();
    let mut m = LockManager::new(1);
    // exclusive gpu0 on enclave holds; chef and global don't queue behind it
    let (a, _) = m.acquire(&machine_req("gpu0", LockMode::Exclusive, "t/a", "enclave"), c.now());
    c.advance(S);
    let (b, _) = m.acquire(&machine_req("gpu0", LockMode::Exclusive, "t/b", "chef"), c.now());
    let (g, _) = m.acquire(&req("gpu0", LockMode::Exclusive, "t/g", 0), c.now());
    assert!(matches!(state(&m, a), LeaseState::Granted { .. }));
    assert!(matches!(state(&m, b), LeaseState::Granted { .. }), "a different machine");
    assert!(matches!(state(&m, g), LeaseState::Granted { .. }), "global is its own instance");
    assert_eq!(m.view(a).unwrap().scope, LockScope::Machine { host: "enclave".into() });
    // the same machine still queues behind itself
    let (a2, _) = m.acquire(&machine_req("gpu0", LockMode::Exclusive, "t/a2", "enclave"), c.now());
    assert_eq!(state(&m, a2), LeaseState::Queued { position: 1 });
    let views: Vec<_> = m.resource_keys().collect();
    assert_eq!(views.len(), 3, "gpu0 global, enclave and chef are three resources");
  }

  #[test]
  fn resolve_scope_promotes_config_globals() {
    let global = LockScope::Global;
    let machine = LockScope::Machine { host: "enclave".into() };
    let some_g = Some(&global);
    assert_eq!(resolve_scope(Some(&global), None), global, "--lock-global wins");
    assert_eq!(resolve_scope(Some(&global), Some(&machine)), global);
    assert_eq!(resolve_scope(Some(&machine), some_g), global, "config-declared global promotes");
    assert_eq!(resolve_scope(Some(&machine), Some(&machine)), machine);
    assert_eq!(resolve_scope(Some(&machine), None), machine);
    assert_eq!(resolve_scope(None, Some(&machine)), global, "an older client is global");
    assert_eq!(resolve_scope(None, None), global);
  }

  #[test]
  fn load_restores_counters() {
    let c = clock();
    let mut m = LockManager::new(1);
    let (a, _) = m.acquire(&req("gpu0", LockMode::Exclusive, "t/a", 0), c.now());
    let res: Vec<_> = m.resources.iter().map(|(k, v)| (k.clone(), v.clone())).collect();
    let leases: Vec<_> = m.leases.values().cloned().collect();
    let mut m2 = LockManager::new(1);
    m2.load(res, leases);
    let (b, _) = m2.acquire(&req("gpu0", LockMode::Exclusive, "t/b", 0), c.now());
    assert!(b > a);
    m2.release(a, c.now()).unwrap();
    assert!(matches!(state(&m2, b), LeaseState::Granted { fence: 2, .. }));
  }
}
