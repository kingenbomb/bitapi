//! Per-instance conversation affinity. Only digests, measurements and route IDs are retained.
use super::*;
use crate::wallet::subsidy::{Policy, Switch};
use hmac::{Hmac, Mac};
use sha2::Sha256;
use std::collections::BTreeSet;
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

#[derive(Clone, PartialEq, Eq, Hash)]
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
    targets: HashMap<String, Entry>,
    ages: BTreeSet<(Instant, String)>,
}

struct Entry {
    stamp: Instant,
    // Keep this allocation for renewals, replace it on every actual rebind.
    target: Arc<Target>,
    sample: Option<Arc<Sample>>,
}

struct Sample {
    digest: [u8; 32],
    count: usize,
    read: i64,
}

// The previous complete input must still be a prefix. A client-provided cache
// key alone is never evidence. Normalize a Responses string like responses::prepare.
fn fingerprint(cx: &Call, overrides: &Value, previous: Option<&Sample>) -> Option<(Sample, bool)> {
    static KEY: std::sync::LazyLock<[u8; 32]> = std::sync::LazyLock::new(rand::random);
    let body = cx.body.as_object()?;
    let field = if body.contains_key("messages") {
        "messages"
    } else {
        "input"
    };
    let single;
    let items = match &cx.body[field] {
        Value::Array(items) if !items.is_empty() => items.as_slice(),
        Value::String(s) if field == "input" && !s.is_empty() => {
            single = [json!({"role":"user","content":s})];
            &single
        }
        _ => return None,
    };
    let mut mac = Hmac::<Sha256>::new_from_slice(KEY.as_slice()).ok()?;
    let context: std::collections::BTreeMap<_, _> = body
        .iter()
        .filter(|(k, _)| {
            k.as_str() != field
                && !matches!(
                    k.as_str(),
                    "stream"
                        | "stream_options"
                        | "store"
                        | "max_tokens"
                        | "max_output_tokens"
                        | "max_completion_tokens"
                        | "request_id"
                        | "metadata"
                )
        })
        .collect();
    mac.update(&serde_json::to_vec(&(&cx.path, field, overrides, context)).ok()?);
    let mut verified = false;
    for (i, item) in items.iter().enumerate() {
        mac.update(&[0]);
        mac.update(&serde_json::to_vec(item).ok()?);
        if let Some(previous) = previous
            && previous.count == i + 1
        {
            verified = mac.clone().verify_slice(&previous.digest).is_ok();
        }
    }
    Some((
        Sample {
            digest: mac.finalize().into_bytes().into(),
            count: items.len(),
            read: 0,
        },
        verified,
    ))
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
    observed: Option<Arc<Target>>,
    primary: Option<Target>,
    pub subsidy: Option<Policy>,
    previous: Option<Arc<Sample>>,
    sample: Option<Sample>,
    verified: bool,
}

impl Session {
    // The preceding measurement is single-use, shared by concurrent turns
    // and deliberately not persisted. A restart cannot recreate its claim.
    pub(super) fn may_subsidize(&self) -> bool {
        self.subsidy.is_some() && self.previous.as_ref().is_some_and(|s| s.read > 0)
    }

    pub(super) fn pinned(&self) -> bool {
        self.primary.is_some()
    }

    // A busy primary may only become dispatchable after a fallback fails.
    // Only a rejection of that credential can end a temporary spill.
    pub(super) fn credential_rejected(&mut self, route: &Route) {
        if self.primary.as_ref().is_some_and(|p| p.matches(route)) {
            self.primary = None;
        }
    }

    pub(super) fn prepare(&mut self, cx: &Call, route: &Route) {
        if self.subsidy.is_some()
            && let Some((sample, verified)) =
                fingerprint(cx, &route.param_override, self.previous.as_deref())
        {
            self.sample = Some(sample);
            self.verified = verified;
        }
    }
}

impl Scheduler {
    pub(super) fn order(
        &self,
        app: &App,
        choices: &mut [Route],
        key: String,
        preferred: Option<i64>,
    ) -> Result<Session> {
        let (observed, mut previous) = {
            let mut sessions = self.sessions.lock().map_err(|_| Error::internal())?;
            sessions.expire(Instant::now());
            sessions
                .targets
                .get(&key)
                .map(|e| (Some(e.target.clone()), e.sample.clone()))
                .unwrap_or_default()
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
        // A forced continuation to a different account or an intentional
        // priority change is not a capacity or upstream failover.
        if let Some(old) = &observed
            && (preferred.is_some_and(|aid| aid != old.aid)
                || !pinned && choices.iter().any(|r| old.matches(r)))
        {
            previous = None;
        }
        Ok(Session {
            key,
            observed,
            primary: pinned.then(|| Target::from(&choices[0])),
            previous,
            sample: None,
            verified: false,
            subsidy: None,
        })
    }

    // The winning complete response consumes the original measurement even
    // for a temporary spill. Pending settlement saves the quote, not this digest.
    pub(super) fn measured(
        &self,
        s: &mut Session,
        target: &Target,
        usage: &Value,
    ) -> Option<Switch> {
        if let Some(sample) = &mut s.sample {
            sample.read = pricing::Usage::upstream(usage, 1)
                .reported_read
                .unwrap_or(0);
        }
        if s.observed.as_deref() == Some(target) {
            return None;
        }
        let previous = s.previous.as_ref()?;
        let mut sessions = self.sessions.lock().ok()?;
        sessions.expire(Instant::now());
        let entry = sessions.targets.get_mut(&s.key)?;
        if !Arc::ptr_eq(entry.sample.as_ref()?, previous) {
            return None;
        }
        entry.sample = None;
        s.verified.then_some(Switch {
            previous_read: previous.read,
            policy: s.subsidy?,
        })
    }

    // Only a complete, settled response can create or move a binding. A late
    // response from the old account must not undo a concurrent failover.
    pub(super) fn complete(&self, session: Session, target: Target) {
        if session.primary.as_ref().is_some_and(|p| *p != target) {
            return;
        }
        let Ok(mut sessions) = self.sessions.lock() else {
            return;
        };
        let at = Instant::now();
        sessions.expire(at);
        let key = session.key;
        let mut renewal = None;
        if let Some(current) = sessions.targets.get(&key) {
            if current.target.as_ref() == &target {
                renewal = Some(current.target.clone());
            } else if !session
                .observed
                .as_ref()
                .is_some_and(|old| Arc::ptr_eq(old, &current.target))
            {
                // A -> C -> A is a new binding. A slow fallback from the
                // first A cannot move the second A to another account.
                return;
            }
            let entry = (current.stamp, key.clone());
            sessions.ages.remove(&entry);
        } else if sessions.targets.len() >= MAX_BINDINGS {
            sessions.evict();
        }
        sessions.ages.insert((at, key.clone()));
        let sample = session.sample.filter(|s| s.read > 0).map(Arc::new);
        sessions.targets.insert(
            key,
            Entry {
                stamp: at,
                target: renewal.unwrap_or_else(|| Arc::new(target)),
                sample,
            },
        );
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
        queue.push(tx);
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
        let Some(queue) = queues.by_account.remove(key) else {
            return;
        };
        queues.total -= queue.len();
        drop(queues);
        // A notification grants no permit. The first waiter may disconnect
        // or fail revalidation without ever releasing another slot. Notify
        // this account's bounded batch in arrival order so all can recheck.
        for tx in queue {
            let _ = tx.send(());
        }
    }
}

#[derive(Default)]
struct Queues {
    by_account: HashMap<String, Vec<oneshot::Sender<()>>>,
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
    async fn cancelled_or_ineligible_head_cannot_strand_an_idle_slot() -> Result<()> {
        let dir = tempfile::tempdir().unwrap();
        let app = super::super::tests::gateway_test_app(&dir.path().join("handoff.db"));
        let primary = route("west", 1);
        let acquire = || Permit::acquire(&app, primary.account_bucket().active_key(), 1);
        let wait = || app.scheduler.wait_if_busy(&app, &primary).unwrap().unwrap();
        let busy = acquire()?;
        let cancelled = wait();
        let mut denied = wait();
        let mut eligible = wait();
        drop(busy);
        // One client disconnects before reading the notification. Another
        // reads it but no longer passes admission. Neither releases a permit.
        drop(cancelled);
        assert!(denied.rx.try_recv().is_ok());
        drop(denied);
        assert!(eligible.rx.try_recv().is_ok());
        let active = acquire()?;
        assert!(acquire().is_err());
        let mut next = wait();
        drop(eligible);
        assert_eq!(app.scheduler.queues.lock().unwrap().total, 1);
        assert!(matches!(
            next.rx.try_recv(),
            Err(oneshot::error::TryRecvError::Empty)
        ));
        drop(active);
        assert!(next.rx.try_recv().is_ok());
        assert_eq!(app.scheduler.queues.lock().unwrap().total, 0);
        Ok(())
    }

    #[tokio::test]
    async fn delayed_failover_cannot_replace_a_new_binding_to_the_same_account() -> Result<()> {
        let dir = tempfile::tempdir().unwrap();
        let app = super::super::tests::gateway_test_app(&dir.path().join("rebind.db"));
        let scheduler = &app.scheduler;
        let a = route("west", 1);
        let b = route("west", 2);
        let c = route("west", 3);
        let order = |expected: &Route| -> Result<Session> {
            let mut choices = [b.clone(), a.clone(), c.clone()];
            let turn = scheduler.order(&app, &mut choices, "key".into(), None)?;
            assert!(turn.pinned());
            assert_eq!(choices[0].aid, expected.aid);
            Ok(turn)
        };
        let initial = scheduler.order(&app, &mut [a.clone()], "key".into(), None)?;
        scheduler.complete(initial, Target::from(&a));
        let mut slow = order(&a)?;
        slow.credential_rejected(&a);
        let mut fast = order(&a)?;
        fast.credential_rejected(&a);
        scheduler.complete(fast, Target::from(&c));
        let mut back = order(&c)?;
        back.credential_rejected(&c);
        scheduler.complete(back, Target::from(&a));
        scheduler.complete(slow, Target::from(&b));

        // A successful renewal keeps ownership. A concurrent rejection of
        // that same binding must still be able to switch it away from A.
        let mut switch = order(&a)?;
        scheduler.complete(order(&a)?, Target::from(&a));
        switch.credential_rejected(&a);
        scheduler.complete(switch, Target::from(&b));
        order(&b)?;
        assert_eq!(scheduler.sessions.lock().unwrap().ages.len(), 1);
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
        let mut switched = order(&mut choices)?;
        switched.credential_rejected(&a);
        s.complete(switched, Target::from(&b));
        s.complete(late, Target::from(&a));
        assert!(order(&mut choices)?.pinned());
        assert_eq!(choices[0].aid, 2);
        assert_eq!(choices[1].aid, 3);
        let mut higher = a.clone();
        higher.channel_tier = (1, false);
        assert!(!order(&mut [higher, b.clone()])?.pinned());
        let mut priority = route("west", 3);
        priority.account_priority = -1;
        assert!(!order(&mut [priority, b.clone()])?.pinned());
        assert!(s.order(&app, &mut [a, b], "key".into(), Some(1))?.pinned());
        let mut state = s.sessions.lock().unwrap();
        assert_eq!(state.ages.len(), 1);
        state.expire(Instant::now() + BINDING_TTL);
        assert!(state.targets.is_empty() && state.ages.is_empty());
        Ok(())
    }
}
