//! Channel saves and catalog confirmations need different projections of
//! the same Key selections. Never keep an account's full mapping per member.
use super::*;
use rusqlite::types::ValueRef;
use sha2::Sha256;
use std::cell::OnceCell;

pub(crate) enum Scope<'a> {
    ChannelEdit(&'a [&'a str]),
    Catalog,
    Details(&'a [&'a str]),
}

#[derive(Default)]
pub(crate) struct Selection {
    pub routes: Value,
    digest: OnceCell<String>,
}

impl Selection {
    pub fn version(&self) -> Option<&str> {
        if self.routes.is_null() {
            return None;
        }
        Some(
            self.digest
                .get_or_init(|| crate::privacy::digest(&self.routes.to_string())),
        )
    }
}

type Selections = selections::SelectionCache<Selection>;

impl Selections {
    fn selection(&mut self, raw: ValueRef<'_>) -> &Selection {
        self.resolve("", raw, |routes| Selection {
            routes,
            digest: OnceCell::new(),
        })
    }
}

pub(crate) struct Keys {
    pub channel: String,
    pub groups: Option<String>,
    pub pending: i64,
    pub shared_by: Option<String>,
    pub ids: Vec<i64>,
}

pub(crate) fn visit(
    c: &Connection,
    scope: Scope<'_>,
    mut apply: impl FnMut(&Keys, &Selection) -> Result<()>,
) -> Result<()> {
    let (names, editing) = match scope {
        Scope::Catalog => (None, false),
        Scope::Details(names) => (Some(names), false),
        Scope::ChannelEdit(names) => (Some(names), true),
    };
    let (filter, param) = match names {
        Some([]) => return Ok(()),
        Some([name]) => ("WHERE channel=?1", Some((*name).to_owned())),
        Some(list) => (
            "WHERE channel IN (SELECT value FROM json_each(?1))",
            Some(json!(list).to_string()),
        ),
        None => ("", None),
    };
    let (attrs, flags, eligible) = if editing {
        (
            "json_type(secret,'$.api_key')='text' AS static_key",
            "0,CAST(NULL AS TEXT)",
            "WHERE json_extract(meta,'$.shared_by') IS NULL
             AND (static_key OR routes IS NOT NULL)",
        )
    } else {
        (
            "status='unchecked' AS unchecked",
            "CASE WHEN unchecked OR coalesce(json_extract(meta,'$.admin_paused'),0)<>0 THEN 1 ELSE 0 END,
             CAST(json_extract(meta,'$.shared_by') AS TEXT)",
            "",
        )
    };
    // Group repeated text before PostgreSQL's JSON conversion. The second
    // grouping also folds different metadata with identical selections.
    // SQLite reads borrowed rows locally, without sorting wide JSON values.
    let sql = if c.is_postgres() {
        let documents = pg_key_documents(
            &format!("channel,group_ids,{attrs},group_concat(CAST(id AS TEXT),',') ids"),
            &format!("accounts {filter}"),
            "1,2,3",
        );
        format!(
            "SELECT channel,group_ids,{flags},routes,group_concat(ids,',')
             FROM ({documents}) selected {eligible} GROUP BY 1,2,3,4,5"
        )
    } else {
        format!(
            "SELECT channel,group_ids,{flags},routes,id
             FROM (SELECT channel,group_ids,meta,{attrs},id,json_extract(meta,'$.model_routes') routes
                   FROM accounts {filter}) {eligible}"
        )
    };
    let mut stmt = c.prepare_cached(&sql)?;
    let mut rows = stmt.query(crate::storage::params_from_iter(param.iter()))?;
    let mut selections = Selections::default();
    while let Some(row) = rows.next_row()? {
        let mut ids = Vec::with_capacity(1);
        selections::visit_ids(row.get_ref(5)?, |id| ids.push(id))?;
        let keys = Keys {
            channel: row.get(0)?,
            groups: row.get(1)?,
            pending: row.get(2)?,
            shared_by: row.get(3)?,
            ids,
        };
        apply(&keys, selections.selection(row.get_ref(4)?))?;
    }
    Ok(())
}

// Membership, not the query plan, grouping or JSON key order, defines a
// version. Keep fixed-size pairs so swapping two Keys' selections is visible.
#[derive(Default)]
pub(crate) struct Members(Vec<(i64, [u8; 32])>);

impl Members {
    pub fn add(&mut self, keys: &Keys, fields: impl serde::Serialize) -> Result<()> {
        let mut state = Sha256::new();
        serde_json::to_writer(&mut state, &(&keys.channel, &keys.groups, fields))
            .map_err(|_| Error::internal())?;
        let digest: [u8; 32] = state.finalize().into();
        self.0.extend(keys.ids.iter().map(|&id| (id, digest)));
        Ok(())
    }

    pub fn write(mut self, hash: &mut Sha256) {
        self.0.sort_unstable_by_key(|entry| entry.0);
        for (id, digest) in self.0 {
            hash.update(id.to_be_bytes());
            hash.update(digest);
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn selection_versions_reuse_subsets_without_conflating_inheritance() {
        let mut seen = Selections::default();
        let raw = ValueRef::Text(br#"{"z":"last","a":"first"}"#);
        let expected = seen.selection(raw).version().unwrap().to_owned();
        let first = seen.selection(raw).version().unwrap().as_ptr();
        for _ in 0..10_000 {
            let version = seen.selection(raw).version().unwrap();
            assert_eq!(version, expected);
            assert_eq!(version.as_ptr(), first);
        }
        assert_eq!(seen.len(), 1);
        assert_eq!(
            seen.selection(ValueRef::Text(br#"{"a":"first","z":"last"}"#))
                .version()
                .unwrap(),
            expected
        );
        assert!(seen.selection(ValueRef::Text(b"{}")).version().is_some());
        assert_eq!(seen.selection(ValueRef::Null).version(), None);
        for i in 0..1100 {
            let variant = json!({"a":i.to_string()}).to_string();
            assert_ne!(
                seen.selection(ValueRef::Text(variant.as_bytes()))
                    .version()
                    .unwrap(),
                expected
            );
            assert!(seen.len() <= 1024);
        }
        assert_eq!(seen.selection(raw).version().unwrap(), expected);
    }

    #[test]
    fn key_membership_uses_numeric_ids_and_ignores_group_emission_order() {
        let fingerprint = |groups: Vec<(Vec<i64>, &str)>| {
            let mut members = Members::default();
            for (ids, value) in groups {
                let keys = Keys {
                    channel: "demo".into(),
                    groups: None,
                    pending: 0,
                    shared_by: None,
                    ids,
                };
                members.add(&keys, value).unwrap();
            }
            let mut hash = Sha256::new();
            members.write(&mut hash);
            hash.finalize()
        };
        let grouped = fingerprint(vec![(vec![10, 1], "a"), (vec![2], "b")]);
        assert_eq!(
            grouped,
            fingerprint(vec![(vec![1], "a"), (vec![2], "b"), (vec![10], "a")])
        );
        assert_ne!(
            grouped,
            fingerprint(vec![(vec![10, 2], "a"), (vec![1], "b")])
        );
    }
}
