//! Per-query model selection processing for inventory, routing and editor snapshots.
use super::*;
use bytes::Bytes;
use rusqlite::types::ValueRef;
use std::{borrow::Cow, sync::Arc};

const MAX_ENTRIES: usize = 1024;
const MAX_BYTES: usize = 1 << 20;

#[derive(Default)]
struct ByChannel {
    inherited: Option<u64>,
    explicit: BTreeMap<Bytes, u64>,
}

struct Cached<T> {
    channel: Arc<str>,
    raw: Option<Bytes>,
    value: T,
}

// The channel index maps borrowed SQLite fields to access numbers. Moving a
// hit to the end of the global LRU only compares integers, even for wide keys.
#[derive(Default)]
pub(crate) struct SelectionCache<T> {
    channels: BTreeMap<Arc<str>, ByChannel>,
    entries: BTreeMap<u64, Cached<T>>,
    clock: u64,
    bytes: usize,
}

// Reuse the decoder's String for both indexes. Lossy UTF-8 replacement must
// never change the cache key for a malformed legacy document.
fn decode_explicit(key: &[u8]) -> (Bytes, Value) {
    let text = String::from_utf8_lossy(key);
    let valid = matches!(text, Cow::Borrowed(_));
    let raw = Value::String(text.into_owned());
    let routes = key_routes(&raw);
    let bytes = match raw {
        Value::String(s) if valid => Bytes::from(s),
        _ => Bytes::copy_from_slice(key),
    };
    (bytes, routes)
}

impl<T: Default> SelectionCache<T> {
    pub fn resolve(
        &mut self,
        channel: &str,
        raw: ValueRef<'_>,
        build: impl FnOnce(Value) -> T,
    ) -> &mut T {
        let bytes = match raw {
            ValueRef::Null => None,
            ValueRef::Text(s) => Some(s),
            _ => Some(&b"{}"[..]),
        };
        let hit = self
            .channels
            .get_mut(channel)
            .and_then(|bucket| match bytes {
                Some(key) => bucket.explicit.get_mut(key),
                None => bucket.inherited.as_mut(),
            });
        if hit.as_deref() == Some(&self.clock) {
            return &mut self.entries.get_mut(&self.clock).unwrap().value;
        }
        self.clock += 1;
        let entry = if let Some(last) = hit {
            let old = std::mem::replace(last, self.clock);
            self.entries.remove(&old).unwrap()
        } else {
            let size = channel.len() + bytes.map_or(0, <[u8]>::len);
            // Keep one oversized legacy document alone, so repeats still hit.
            while !self.entries.is_empty()
                && (self.entries.len() >= MAX_ENTRIES || self.bytes + size > MAX_BYTES)
            {
                self.evict_oldest();
            }
            let channel = Arc::<str>::from(channel);
            let bucket = self.channels.entry(channel.clone()).or_default();
            let (raw, routes) = match bytes {
                Some(key) => {
                    let (raw, routes) = decode_explicit(key);
                    bucket.explicit.insert(raw.clone(), self.clock);
                    (Some(raw), routes)
                }
                None => {
                    bucket.inherited = Some(self.clock);
                    (None, Value::Null)
                }
            };
            self.bytes += size;
            Cached {
                channel,
                raw,
                value: build(routes),
            }
        };
        &mut self.entries.entry(self.clock).or_insert(entry).value
    }

    fn evict_oldest(&mut self) {
        let (_, entry) = self.entries.pop_first().unwrap();
        let bucket = self.channels.get_mut(&entry.channel).unwrap();
        self.bytes -= entry.channel.len();
        if let Some(raw) = entry.raw {
            bucket.explicit.remove(&raw);
            self.bytes -= raw.len();
        } else {
            bucket.inherited = None;
        }
        if bucket.explicit.is_empty() && bucket.inherited.is_none() {
            self.channels.remove(&entry.channel);
        }
    }

    #[cfg(test)]
    pub fn len(&self) -> usize {
        self.entries.len()
    }
}

impl SelectionCache<Value> {
    // Injected routes can already be decoded. SQL projections carry text.
    pub fn routes<'a>(&'a mut self, raw: &'a Value) -> &'a Value {
        match raw {
            Value::String(s) => {
                self.resolve("", ValueRef::Text(s.as_bytes()), std::convert::identity)
            }
            other => other,
        }
    }
}

// PostgreSQL sends one member list per projection. SQLite streams numeric
// IDs, so repeated wide selections never become temporary GROUP BY keys.
pub(crate) fn visit_ids(raw: ValueRef<'_>, mut visit: impl FnMut(i64)) -> Result<()> {
    match raw {
        ValueRef::Integer(id) => visit(id),
        ValueRef::Text(bytes) => {
            let ids = std::str::from_utf8(bytes).map_err(|_| Error::internal())?;
            for id in ids.split(',') {
                visit(id.parse().map_err(|_| Error::internal())?);
            }
        }
        _ => return Err(Error::internal()),
    }
    Ok(())
}

pub(crate) fn visit_explicit(
    c: &Connection,
    source: &str,
    args: &[Value],
    mut visit: impl FnMut(&str, ValueRef<'_>, ValueRef<'_>) -> Result<()>,
) -> Result<()> {
    visit_selections(c, source, args, false, |channel, raw, ids, _| {
        visit(channel, raw, ids)
    })
}

// Editors act on stored selections only. For scheduling, an inherited Key
// may also have an explicit verification scope that restricts its models.
pub(crate) fn visit_selections(
    c: &Connection,
    source: &str,
    args: &[Value],
    verify: bool,
    mut visit: impl FnMut(&str, ValueRef<'_>, ValueRef<'_>, Option<&str>) -> Result<()>,
) -> Result<()> {
    let verification = if verify {
        crate::sharing::inventory_meta_sql(c.is_postgres())
    } else {
        "NULL".to_owned()
    };
    let sql = if c.is_postgres() {
        let documents = pg_key_documents(
            "channel,group_concat(CAST(id AS TEXT),',') ids",
            &format!("({source}) candidates"),
            "channel",
        );
        format!(
            "SELECT channel,routes,group_concat(ids,','),verification
             FROM (SELECT channel,routes,ids,{verification} verification FROM ({documents}) selected) scoped
             WHERE routes IS NOT NULL OR verification IS NOT NULL GROUP BY channel,routes,verification"
        )
    } else {
        format!(
            "SELECT channel,json_extract(meta,'$.model_routes'),id,{verification} FROM ({source})"
        )
    };
    let mut stmt = c.prepare_cached(&sql)?;
    let mut rows = stmt.query(crate::storage::params_from_iter(args.iter().map(bind)))?;
    while let Some(row) = rows.next_row()? {
        let raw = row.get_ref(1)?;
        let verification = row
            .get_ref(3)?
            .as_str_or_null()
            .map_err(|_| Error::internal())?;
        if !matches!(raw, ValueRef::Null) || verification.is_some() {
            visit(&row.get::<String>(0)?, raw, row.get_ref(2)?, verification)?;
        }
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn repeated_subsets_are_evaluated_once_per_channel() {
        let mut calls = 0;
        let mut cache = SelectionCache::default();
        let routes = json!(
            (0..999)
                .map(|i| (format!("m{i}"), format!("target-{i}")))
                .collect::<BTreeMap<_, _>>()
        )
        .to_string();
        let raw = ValueRef::Text(routes.as_bytes());
        for _ in 0..10000 {
            for (name, target, expected) in
                [("east", "target-1", true), ("west", "obsolete", false)]
            {
                let matched = cache.resolve(name, raw, |r| {
                    calls += 1;
                    r["m1"] == target
                });
                assert_eq!(*matched, expected);
            }
        }
        assert_eq!(calls, 2);
        assert!(*cache.resolve("east", ValueRef::Null, |r| r.is_null()));
        assert!(!*cache.resolve("east", ValueRef::Text(b""), |r| r.is_null()));
        assert!(!*cache.resolve("east", ValueRef::Integer(42), |r| r.is_null()));
    }

    #[test]
    fn repeated_wide_key_selection_builds_once() {
        let mut routes = json!({});
        for i in 0..999 {
            routes[format!("model-{i}")] = json!(format!("target-{i}"));
        }
        let raw = routes.to_string();
        let mut cache = SelectionCache::default();
        let mut builds = 0;
        for _ in 0..10_000 {
            let size = cache.resolve("channel", ValueRef::Text(raw.as_bytes()), |value| {
                builds += 1;
                assert_eq!(value, routes);
                value.as_object().unwrap().len()
            });
            assert_eq!(*size, 999);
        }
        assert_eq!(builds, 1);
        assert_eq!(cache.len(), 1);
    }

    #[test]
    fn wide_hot_selection_survives_evictions_across_channels() {
        let mut cache = SelectionCache::default();
        let prefix = "x".repeat(400 * 1024);
        let documents = ["A", "B", "C", "D"].map(|tag| format!(r#"{{"m":"{prefix}{tag}"}}"#));
        let mut builds = [0; 4];
        for i in [0, 1, 0, 2, 0, 3, 0] {
            let channel = ["east", "east", "west", "west"][i];
            let raw = ValueRef::Text(documents[i].as_bytes());
            let result = cache.resolve(channel, raw, |routes| {
                builds[i] += 1;
                routes["m"].as_str().unwrap().as_bytes()[prefix.len()]
            });
            assert_eq!(*result, b"ABCD"[i]);
            assert!(cache.bytes <= MAX_BYTES);
        }
        assert_eq!(builds, [1; 4]);
        assert_eq!(cache.len(), 2);
        assert_eq!(cache.bytes, 2 * ("east".len() + documents[0].len()));
    }

    #[test]
    fn entry_limit_evicts_one_cold_channel_and_preserves_mutations() {
        let mut cache = SelectionCache::default();
        for i in 0..MAX_ENTRIES {
            cache.resolve(&i.to_string(), ValueRef::Null, |_| i);
        }
        *cache.resolve("0", ValueRef::Null, |_| panic!("full-cache miss")) += 10;
        cache.resolve("new", ValueRef::Text(b"{}"), |_| 20);
        assert_eq!(cache.len(), MAX_ENTRIES);
        assert_eq!(cache.channels.len(), MAX_ENTRIES);
        assert!(!cache.channels.contains_key("1"));
        assert_eq!(
            *cache.resolve("0", ValueRef::Null, |_| panic!("hot miss")),
            10
        );
    }

    #[test]
    fn oversized_selection_stays_alone_until_the_next_miss() {
        let mut cache = SelectionCache::default();
        cache.resolve("east", ValueRef::Null, |r| r);
        cache.resolve("west", ValueRef::Text(b"{}"), |r| r);
        let document = format!("{}{{}}", " ".repeat(MAX_BYTES));
        let raw = ValueRef::Text(document.as_bytes());
        assert_eq!(*cache.resolve("east", raw, |r| r), json!({}));
        assert_eq!(
            *cache.resolve("east", raw, |_| panic!("oversized miss")),
            json!({})
        );
        assert_eq!(cache.len(), 1);
        assert_eq!(cache.bytes, document.len() + "east".len());
        assert!(cache.resolve("east", ValueRef::Null, |r| r).is_null());
        assert_eq!(cache.len(), 1);
        assert_eq!(cache.bytes, "east".len());
        assert_eq!(
            *cache.resolve("east", ValueRef::Integer(1), |r| r),
            json!({})
        );
        assert_eq!(
            *cache.resolve("east", ValueRef::Text(b"{}"), |_| panic!("explicit miss")),
            json!({})
        );
        assert_eq!(cache.len(), 2);
    }
}
