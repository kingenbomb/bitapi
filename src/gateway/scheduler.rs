//! Per-instance conversation affinity. Only retain a scoped digest and route IDs.
use super::*;
use std::collections::{BTreeSet, VecDeque};
use tokio::sync::oneshot;

const BINDING_TTL: Duration = Duration::from_secs(3600);
const MAX_BINDINGS: usize = 16_384;
pub(super) const WAIT: Duration = Duration::from_secs(3);
const PER_ACCOUNT: usize = 3;
const MAX_WAITING: usize = 128;

pub(super) fn channel_draw(key: &str, channel: &str) -> f64 {
    use std::hash::{DefaultHasher, Hash, Hasher};
    let mut hash = DefaultHasher::new();
    (key, channel).hash(&mut hash);
    (hash.finish() >> 11) as f64 / (1_u64 << 53) as f64
}

#[derive(Default)]
pub(crate) struct Scheduler {
    sessions: Mutex<Sessions>,
    queues: Mutex<Queues>,
    // Mounted accounts have no inventory row. Their IDs are local to a channel.
    injected: Mutex<HashMap<String, i64>>,
}

#[derive(Clone, PartialEq, Eq)]
pub(super) struct Target {
    channel: String,
    aid: i64,
    injected: bool,
}

impl Target {
    pub(super) fn matches(&self, r: &Route) -> bool {
        self.channel == r.name && self.aid == r.aid && self.injected == r.injected
    }
}

impl From<&Route> for Target {
    fn from(r: &Route) -> Self {
        Self {
            channel: r.name.clone(),
            aid: r.aid,
            injected: r.injected,
        }
    }
}

#[derive(Default)]
struct Sessions {
    targets: HashMap<String, (Instant, Target)>,
    ages: BTreeSet<(Instant, String)>,
}

impl Sessions {
    fn expire(&mut self, at: Instant) {
        while self
            .ages
            .first()
            .is_some_and(|(t, _)| at.duration_since(*t) >= BINDING_TTL)
        {
            self.evict();
        }
    }

    fn evict(&mut self) {
        if let Some((_, key)) = self.ages.pop_first() {
            self.targets.remove(&key);
        }
    }
}

pub(super) struct Session {
    key: String,
    observed: Option<Target>,
    pub pinned: bool,
}

impl Scheduler {
    pub(super) fn order(
        &self,
        app: &App,
        choices: &mut [Route],
        key: String,
        preferred: Option<i64>,
    ) -> Result<Session> {
        let observed = {
            let mut sessions = self.sessions.lock().map_err(|_| Error::internal())?;
            sessions.expire(Instant::now());
            sessions.targets.get(&key).map(|(_, target)| target.clone())
        };
        // A stored Responses continuation has already been placed first.
        let mut pinned = preferred == Some(choices[0].aid);
        if !pinned {
            if let Some(target) = &observed {
                // Keep administrative priority changes and zero-weight backups effective.
                let tier = choices[0].channel_tier;
                let end = choices.partition_point(|r| r.channel_tier == tier);
                if let Some(i) = choices[..end].iter().position(|r| r.name == target.channel) {
                    let len = choices[i..end]
                        .iter()
                        .take_while(|r| r.name == target.channel)
                        .count();
                    choices[..i + len].rotate_right(len);
                    let priority = choices[0].account_priority;
                    if let Some(j) = choices[..len]
                        .iter()
                        .take_while(|r| r.account_priority == priority)
                        .position(|r| target.matches(r))
                    {
                        choices[..=j].rotate_right(1);
                        pinned = true;
                    }
                }
            }
            if !pinned && choices.len() > 1 {
                // New conversations prefer capacity. Preserve the session hash for ties.
                let active = app.active.lock().map_err(|_| Error::internal())?;
                if !active.is_empty() {
                    for tier in choices.chunk_by_mut(|a, b| {
                        a.name == b.name && a.account_priority == b.account_priority
                    }) {
                        tier.sort_by_cached_key(|r| {
                            let n = active
                                .get(&r.account_bucket().active_key())
                                .copied()
                                .unwrap_or(0);
                            i128::from(n) * 1_000_000 / i128::from(r.concurrency.max(1))
                        });
                    }
                }
            }
        }
        Ok(Session {
            key,
            observed,
            pinned,
        })
    }

    // Only a complete, settled response can create or move a binding. A late
    // response from the old account must not undo a concurrent failover.
    pub(super) fn complete(&self, session: Session, target: Target) {
        let Ok(mut sessions) = self.sessions.lock() else {
            return;
        };
        let at = Instant::now();
        sessions.expire(at);
        let key = session.key;
        if let Some((stamp, current)) = sessions.targets.get(&key) {
            if Some(current) != session.observed.as_ref() && current != &target {
                return;
            }
            let entry = (*stamp, key.clone());
            sessions.ages.remove(&entry);
        } else if sessions.targets.len() >= MAX_BINDINGS {
            sessions.evict();
        }
        sessions.ages.insert((at, key.clone()));
        sessions.targets.insert(key, (at, target));
    }

    pub(super) fn injected_ready(&self, route: &Route) -> bool {
        !route.injected
            || self.injected.lock().is_ok_and(|limits| {
                limits
                    .get(&route.account_bucket().active_key())
                    .is_none_or(|until| *until <= now())
            })
    }

    pub(super) fn cool_injected(&self, route: &Route, until: i64) {
        if let Ok(mut limits) = self.injected.lock() {
            let at = now();
            limits.retain(|_, t| *t > at);
            let t = limits
                .entry(route.account_bucket().active_key())
                .or_default();
            *t = (*t).max(until);
        }
    }

    // Check and subscribe under the permit lock, in the same lock order as Drop.
    // No database connection, wallet hold, or RPM reservation travels into the wait.
    pub(super) fn wait_if_busy(self: &Arc<Self>, app: &App, r: &Route) -> Result<Option<Waiter>> {
        if r.concurrency <= 0 {
            return Ok(None);
        }
        let key = r.account_bucket().active_key();
        let active = app.active.lock().map_err(|_| Error::internal())?;
        if active.get(&key).copied().unwrap_or(0) < r.concurrency {
            return Ok(None);
        }
        if r.rpm > 0 {
            let at = now();
            let rpm = app.throttle.lock().map_err(|_| Error::internal())?;
            if rpm.get(&r.account_bucket().rpm_key()).is_some_and(|hits| {
                hits.iter()
                    .filter(|&&t| t == PENDING_PROBE || t > at - 60)
                    .count() as i64
                    >= r.rpm
            }) {
                return Ok(None);
            }
        }
        let mut queues = self.queues.lock().map_err(|_| Error::internal())?;
        if queues.total >= MAX_WAITING {
            return Ok(None);
        }
        let queue = queues.by_account.entry(key.clone()).or_default();
        if queue.len() >= PER_ACCOUNT {
            return Ok(None);
        }
        let (tx, rx) = oneshot::channel();
        queue.push_back(tx);
        queues.total += 1;
        Ok(Some(Waiter {
            scheduler: self.clone(),
            key,
            rx,
        }))
    }

    pub(super) fn wake(&self, key: &str) {
        let Ok(mut queues) = self.queues.lock() else {
            return;
        };
        if let Some(queue) = queues.by_account.get_mut(key) {
            let before = queue.len();
            while let Some(tx) = queue.pop_front() {
                if tx.send(()).is_ok() {
                    break;
                }
            }
            let removed = before - queue.len();
            if queue.is_empty() {
                queues.by_account.remove(key);
            }
            queues.total -= removed;
        }
    }
}

#[derive(Default)]
struct Queues {
    by_account: HashMap<String, VecDeque<oneshot::Sender<()>>>,
    total: usize,
}

pub(super) struct Waiter {
    scheduler: Arc<Scheduler>,
    key: String,
    pub rx: oneshot::Receiver<()>,
}

impl Drop for Waiter {
    fn drop(&mut self) {
        self.rx.close();
        let Ok(mut queues) = self.scheduler.queues.lock() else {
            return;
        };
        if let Some(queue) = queues.by_account.get_mut(&self.key) {
            let before = queue.len();
            queue.retain(|tx| !tx.is_closed());
            let removed = before - queue.len();
            if queue.is_empty() {
                queues.by_account.remove(&self.key);
            }
            queues.total -= removed;
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn route(name: &str, aid: i64) -> Route {
        Route {
            name: name.into(),
            aid,
            concurrency: 1,
            ..Route::default()
        }
    }

    #[tokio::test]
    async fn only_the_bound_account_wakes_waiters_and_cancel_returns_capacity() -> Result<()> {
        let dir = tempfile::tempdir().unwrap();
        let app = super::super::tests::gateway_test_app(&dir.path().join("wait.db"));
        let mut primary = route("west", 1);
        let permit = Permit::acquire(&app, primary.account_bucket().active_key(), 1)?;
        let queue = || app.scheduler.wait_if_busy(&app, &primary).unwrap();
        let mut first = queue().unwrap();
        let cancelled = queue().unwrap();
        let last = queue().unwrap();
        assert!(queue().is_none());
        drop(cancelled);
        let replacement = queue().unwrap();
        let injected = AccountBucket::Injected("west", 1);
        drop(Permit::acquire(&app, injected.active_key(), 1)?);
        assert!(matches!(
            first.rx.try_recv(),
            Err(oneshot::error::TryRecvError::Empty)
        ));
        drop(permit);
        assert!(first.rx.try_recv().is_ok());
        drop((first, last, replacement));
        assert_eq!(app.scheduler.queues.lock().unwrap().total, 0);
        assert!(queue().is_none());
        primary.rpm = 1;
        let _busy = choose(&app, [primary.clone()].into_iter())?;
        assert!(app.scheduler.wait_if_busy(&app, &primary)?.is_none());
        Ok(())
    }

    #[tokio::test]
    async fn late_completion_cannot_move_a_rebound_session_or_override_priority() -> Result<()> {
        let dir = tempfile::tempdir().unwrap();
        let app = super::super::tests::gateway_test_app(&dir.path().join("session.db"));
        let s = &app.scheduler;
        let a = route("east", 1);
        let b = route("west", 2);
        let mut choices = [a.clone(), route("west", 3), b.clone()];
        let order = |routes: &mut [Route]| s.order(&app, routes, "key".into(), None);
        s.complete(order(&mut choices)?, Target::from(&a));
        let late = order(&mut choices)?;
        s.complete(order(&mut choices)?, Target::from(&b));
        s.complete(late, Target::from(&a));
        assert!(order(&mut choices)?.pinned);
        assert_eq!(choices[0].aid, 2);
        assert_eq!(choices[1].aid, 3);
        let mut higher = a.clone();
        higher.channel_tier = (1, false);
        assert!(!order(&mut [higher, b.clone()])?.pinned);
        let mut priority = route("west", 3);
        priority.account_priority = -1;
        assert!(!order(&mut [priority, b.clone()])?.pinned);
        assert!(s.order(&app, &mut [a, b], "key".into(), Some(1))?.pinned);
        let mut state = s.sessions.lock().unwrap();
        assert_eq!(state.ages.len(), 1);
        state.expire(Instant::now() + BINDING_TTL);
        assert!(state.targets.is_empty() && state.ages.is_empty());
        Ok(())
    }
}
