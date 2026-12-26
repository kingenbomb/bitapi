//! Per-query model selection processing for inventory, routing and editor snapshots.
use super::*;
use rusqlite::types::ValueRef;

#[derive(Default)]
struct ByChannel<T> {
    inherited: Option<T>,
    explicit: BTreeMap<Vec<u8>, T>,
}

// A borrowed SQLite field lets us skip copies and JSON decoding on hits.
// Scope the results to one query or snapshot and bound all channels together.
#[derive(Default)]
pub(crate) struct SelectionCache<T> {
    channels: BTreeMap<String, ByChannel<T>>,
    entries: usize,
    bytes: usize,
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
        let size = channel.len() + bytes.map_or(0, <[u8]>::len);
        if self.entries >= 1024 || self.bytes + size > 1 << 20 {
            // A single oversized legacy document can occupy the cache alone.
            let hit = self
                .channels
                .get(channel)
                .is_some_and(|bucket| match bytes {
                    Some(key) => bucket.explicit.contains_key(key),
                    None => bucket.inherited.is_some(),
                });
            if !hit {
                *self = Self::default();
            }
        }
        if !self.channels.contains_key(channel) {
            self.channels
                .insert(channel.to_owned(), ByChannel::default());
        }
        let bucket = self.channels.get_mut(channel).unwrap();
        let Some(key) = bytes else {
            return bucket.inherited.get_or_insert_with(|| {
                self.entries += 1;
                self.bytes += size;
                build(Value::Null)
            });
        };
        if !bucket.explicit.contains_key(key) {
            self.entries += 1;
            self.bytes += size;
            let raw = Value::String(String::from_utf8_lossy(key).into_owned());
            bucket
                .explicit
                .insert(key.to_vec(), build(key_routes(&raw)));
        }
        bucket.explicit.get_mut(key).unwrap()
    }

    #[cfg(test)]
    pub fn len(&self) -> usize {
        self.entries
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
    let sql = if c.is_postgres() {
        let documents = pg_key_documents(
            "channel,group_concat(CAST(id AS TEXT),',') ids",
            &format!("({source}) candidates"),
            "channel",
        );
        format!(
            "SELECT channel,routes,group_concat(ids,',') FROM ({documents}) selected
             WHERE routes IS NOT NULL GROUP BY channel,routes"
        )
    } else {
        format!("SELECT channel,json_extract(meta,'$.model_routes'),id FROM ({source})")
    };
    let mut stmt = c.prepare_cached(&sql)?;
    let mut rows = stmt.query(crate::storage::params_from_iter(args.iter().map(bind)))?;
    while let Some(row) = rows.next_row()? {
        let raw = row.get_ref(1)?;
        if !matches!(raw, ValueRef::Null) {
            visit(&row.get::<String>(0)?, raw, row.get_ref(2)?)?;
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
}
