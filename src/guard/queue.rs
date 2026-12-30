//! New asynchronous scans never spool text to disk. Queued, running and
//! delayed retries share one reservation until the task finishes.
use super::*;
use std::collections::VecDeque;

struct Slot {
    item: Arc<Value>,
    revision: i64,
    bytes: u64,
    tries: u8,
    after: i64,
    running: bool,
    cancelled: bool,
}

#[derive(Default)]
pub(super) struct Queue {
    slots: VecDeque<Slot>,
    bytes: u64,
    revision: i64,
}

impl Queue {
    pub(super) fn push(&mut self, item: Arc<Value>, cfg: &Policy, limit: u64) -> bool {
        // Account for the owned variable-length fields without making a
        // serialized copy of the entire prompt. Capacity also bounds slot overhead.
        let bytes = ["text", "owner", "model", "rid", "endpoint"]
            .iter()
            .map(|key| text(&item[*key]).len() as u64)
            .sum::<u64>();
        if cfg.revision < self.revision
            || self.slots.len() >= cfg.capacity as usize
            || self.bytes.saturating_add(bytes) > limit
        {
            return false;
        }
        self.bytes += bytes;
        self.slots.push_back(Slot {
            item,
            revision: cfg.revision,
            bytes,
            tries: 0,
            after: 0,
            running: false,
            cancelled: false,
        });
        true
    }

    fn cancel(&mut self, matches: impl Fn(&Slot) -> bool) {
        self.slots.retain_mut(|slot| {
            if !matches(slot) {
                return true;
            }
            if slot.running {
                slot.cancelled = true;
                return true;
            }
            self.bytes -= slot.bytes;
            false
        });
    }

    pub(super) fn forget(&mut self, owner: &str) {
        self.cancel(|s| s.item["owner"] == owner);
    }

    pub(super) fn discard_before(&mut self, revision: i64) {
        self.revision = self.revision.max(revision);
        self.cancel(|s| s.revision < revision);
    }

    pub(super) fn add_counts(&self, counts: &mut Value) {
        for slot in &self.slots {
            let state = if slot.running {
                "processing"
            } else if slot.tries > 0 {
                "retry"
            } else {
                "queued"
            };
            counts[state] = json!(int(&counts[state]) + 1);
        }
    }

    pub(super) fn take(&mut self, revision: i64, at: i64) -> Option<Arc<Value>> {
        self.cancel(|s| s.revision < revision || int(&s.item["expires"]) <= at);
        let slot = self
            .slots
            .iter_mut()
            .find(|s| !s.running && s.revision == revision && s.after <= at)?;
        slot.running = true;
        slot.tries += 1;
        Some(slot.item.clone())
    }

    fn index(&self, item: &Arc<Value>) -> Option<usize> {
        self.slots.iter().position(|s| Arc::ptr_eq(&s.item, item))
    }

    pub(super) fn active(&self, item: &Arc<Value>) -> bool {
        self.index(item).is_some_and(|i| !self.slots[i].cancelled)
    }

    pub(super) fn retry(&mut self, item: &Arc<Value>, at: i64) -> bool {
        let Some(i) = self.index(item) else {
            return false;
        };
        let slot = &mut self.slots[i];
        if slot.cancelled || slot.tries >= 3 || int(&slot.item["expires"]) <= at + 3 {
            return false;
        }
        slot.running = false;
        slot.after = at + 3;
        true
    }

    pub(super) fn finish(&mut self, item: &Arc<Value>) {
        if let Some(i) = self.index(item)
            && let Some(slot) = self.slots.remove(i)
        {
            self.bytes -= slot.bytes;
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn budget_covers_processing_retries_and_revocation() {
        let c = Connection::open_in_memory().unwrap();
        c.execute_batch("CREATE TABLE settings(key TEXT PRIMARY KEY,value TEXT)")
            .unwrap();
        let mut cfg = Policy::load(&c).unwrap();
        cfg.capacity = 2;
        let mut queue = Queue::default();
        let item = || Arc::new(json!({"owner":"a","text":"文","expires":200}));
        assert!(!queue.push(item(), &cfg, 3));
        assert!(queue.push(item(), &cfg, 4));
        let first = queue.take(0, 100).unwrap();
        assert!(!queue.push(item(), &cfg, 4));
        assert!(queue.retry(&first, 100));
        assert!(queue.take(0, 102).is_none());
        assert!(!queue.push(item(), &cfg, 4));
        let second = queue.take(0, 103).unwrap();
        assert!(Arc::ptr_eq(&first, &second));
        assert!(queue.retry(&second, 103));
        let third = queue.take(0, 106).unwrap();
        assert!(!queue.retry(&third, 106));
        queue.finish(&third);
        assert_eq!(queue.bytes, 0);
        assert!(queue.push(item(), &cfg, 8));
        assert!(queue.push(item(), &cfg, 8));
        let running = queue.take(0, 107).unwrap();
        queue.forget("a");
        assert!(!queue.active(&running));
        assert!(!queue.retry(&running, 108));
        assert_eq!(queue.bytes, 4);
        queue.finish(&running);
        assert_eq!(queue.bytes, 0);
        assert!(queue.push(item(), &cfg, 4));
        queue.discard_before(1);
        assert!(!queue.push(item(), &cfg, 4));
        cfg.revision = 1;
        assert!(queue.push(item(), &cfg, 4));
        assert!(queue.take(1, 200).is_none());
        assert_eq!(queue.bytes, 0);
    }
}
