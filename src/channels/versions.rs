//! Channel saves and catalog confirmations need different projections of
//! the same Key selections. Never keep an account's full mapping per member.
use super::*;
use rusqlite::types::ValueRef;
use sha2::Sha256;
use std::{borrow::Cow, cell::OnceCell, collections::HashMap};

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
    fn version(&self) -> Option<&str> {
        if self.routes.is_null() {
            return None;
        }
        Some(
            self.digest
                .get_or_init(|| crate::privacy::digest(&self.routes.to_string())),
        )
    }

    pub fn full(&self) -> Projection<'_> {
        Projection::Full(self.version().map(Cow::Borrowed))
    }

    pub fn detail(&self, model: &str) -> Projection<'_> {
        Projection::Detail(self.routes.is_object(), Cow::Borrowed(&self.routes[model]))
    }

    pub fn deletion<'a>(&'a self, keys: &Keys<'a>) -> Projection<'a> {
        Projection::Deletion(
            self.version().map(Cow::Borrowed),
            keys.pending,
            keys.shared_by.map(Cow::Borrowed),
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

pub(crate) struct Keys<'a> {
    pub channel: &'a str,
    pub groups: Option<&'a str>,
    pub pending: i64,
    pub shared_by: Option<&'a str>,
    pub ids: &'a [i64],
}

pub(crate) fn visit(
    c: &Connection,
    scope: Scope<'_>,
    mut apply: impl FnMut(&Keys<'_>, &Selection, &mut MemberDigests) -> Result<()>,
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
    let mut digests = MemberDigests::default();
    let mut grouped = Vec::new();
    while let Some(row) = rows.next_row()? {
        let raw = row.get_ref(5)?;
        let ids = match &raw {
            ValueRef::Integer(id) => std::slice::from_ref(id),
            _ => {
                grouped.clear();
                selections::visit_ids(raw, |id| grouped.push(id))?;
                &grouped
            }
        };
        let keys = Keys {
            channel: row.get_ref(0)?.as_str().map_err(|_| Error::internal())?,
            groups: row
                .get_ref(1)?
                .as_str_or_null()
                .map_err(|_| Error::internal())?,
            pending: row.get(2)?,
            shared_by: row
                .get_ref(3)?
                .as_str_or_null()
                .map_err(|_| Error::internal())?,
            ids,
        };
        apply(&keys, selections.selection(row.get_ref(4)?), &mut digests)?;
    }
    Ok(())
}

// The discriminant separates lookups but must never enter the version bytes.
#[derive(PartialEq, Eq, Hash, serde::Serialize)]
#[serde(untagged)]
pub(crate) enum Projection<'a> {
    Full(Option<Cow<'a, str>>),
    Detail(bool, Cow<'a, Value>),
    Deletion(Option<Cow<'a, str>>, i64, Option<Cow<'a, str>>),
}

fn own(s: Cow<'_, str>) -> Cow<'static, str> {
    Cow::Owned(s.into_owned())
}

impl Projection<'_> {
    fn into_owned(self) -> Projection<'static> {
        match self {
            Self::Full(version) => Projection::Full(version.map(own)),
            Self::Detail(explicit, target) => {
                Projection::Detail(explicit, Cow::Owned(target.into_owned()))
            }
            Self::Deletion(version, pending, shared) => {
                Projection::Deletion(version.map(own), pending, shared.map(own))
            }
        }
    }
}

type MemberKey<'a> = (Cow<'a, str>, Option<Cow<'a, str>>, Projection<'a>);

// Borrow every attribute on hits. Keep only small projected fields on misses,
// with a single budget for all channels and projections in this query.
#[derive(Default)]
pub(crate) struct MemberDigests {
    scratch: Vec<u8>,
    cache: HashMap<MemberKey<'static>, [u8; 32]>,
    bytes: usize,
    #[cfg(test)]
    serialized: usize,
    #[cfg(test)]
    computed: usize,
}

impl MemberDigests {
    fn resolve(&mut self, keys: &Keys<'_>, fields: Projection<'_>) -> Result<[u8; 32]> {
        const MAX_BYTES: usize = 1 << 20;
        let key = (
            Cow::Borrowed(keys.channel),
            keys.groups.map(Cow::Borrowed),
            fields,
        );
        let cache: &HashMap<MemberKey<'_>, _> = &self.cache;
        if let Some(digest) = cache.get(&key) {
            return Ok(*digest);
        }
        #[cfg(test)]
        {
            self.serialized += 1;
        }
        self.scratch.clear();
        serde_json::to_writer(&mut self.scratch, &key).map_err(|_| Error::internal())?;
        #[cfg(test)]
        {
            self.computed += 1;
        }
        let digest = Sha256::digest(&self.scratch).into();
        if self.scratch.len() > MAX_BYTES {
            self.scratch = Vec::new();
            return Ok(digest);
        }
        // Legacy JSON targets can compare equal but serialize differently
        // (for example 0.0 and -0.0). Only cache string targets and absence.
        if matches!(&key.2, Projection::Detail(_, v) if !v.is_null() && !v.is_string()) {
            return Ok(digest);
        }
        if self.cache.len() >= 1024 || self.bytes + self.scratch.len() > MAX_BYTES {
            self.cache.clear();
            self.bytes = 0;
        }
        self.bytes += self.scratch.len();
        self.cache
            .insert((own(key.0), key.1.map(own), key.2.into_owned()), digest);
        Ok(digest)
    }
}

// Membership, not the query plan, grouping or JSON key order, defines a
// version. Keep fixed-size pairs so swapping two Keys' selections is visible.
#[derive(Default)]
pub(crate) struct Members(Vec<(i64, [u8; 32])>);

impl Members {
    pub fn add(
        &mut self,
        keys: &Keys<'_>,
        fields: Projection<'_>,
        digests: &mut MemberDigests,
    ) -> Result<()> {
        let digest = digests.resolve(keys, fields)?;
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
    fn sqlite_serializes_and_hashes_each_projection_once_for_repeated_keys() -> Result<()> {
        let c = Connection::open_in_memory()?;
        c.execute_batch(
            r#"CREATE TABLE accounts(id INTEGER PRIMARY KEY,channel TEXT,group_ids TEXT,status TEXT,meta TEXT);
               WITH RECURSIVE ids(n) AS (VALUES(1) UNION ALL SELECT n+1 FROM ids WHERE n<10000)
               INSERT INTO accounts SELECT n,'demo','[7]','unchecked',
                   '{"model_routes":{"m":"target"},"shared_by":"owner"}' FROM ids"#,
        )?;
        let mut full = Members::default();
        let mut detail = Members::default();
        let mut delete = Members::default();
        let mut serialized = [0; 3];
        let mut computed = [0; 3];
        visit(&c, Scope::Catalog, |keys, selection, digests| {
            assert_eq!(keys.ids.len(), 1);
            for (index, (members, projection)) in [
                (&mut full, selection.full()),
                (&mut detail, selection.detail("m")),
                (&mut delete, selection.deletion(keys)),
            ]
            .into_iter()
            .enumerate()
            {
                let before = (digests.serialized, digests.computed);
                members.add(keys, projection, digests)?;
                serialized[index] += digests.serialized - before.0;
                computed[index] += digests.computed - before.1;
            }
            Ok(())
        })?;
        assert_eq!(serialized, [1; 3]);
        assert_eq!(computed, [1; 3]);

        // Compare each output to the original JSON + numeric ID byte stream.
        let version = crate::privacy::digest(r#"{"m":"target"}"#);
        for (members, fields) in [
            (full, json!(version)),
            (detail, json!([true, "target"])),
            (delete, json!([version, 1, "owner"])),
        ] {
            let digest = Sha256::digest(json!(["demo", "[7]", fields]).to_string());
            let mut expected = Sha256::new();
            for id in 1_i64..=10_000 {
                expected.update(id.to_be_bytes());
                expected.update(digest);
            }
            let mut actual = Sha256::new();
            members.write(&mut actual);
            assert_eq!(actual.finalize(), expected.finalize());
        }
        Ok(())
    }

    #[test]
    fn member_digests_distinguish_projected_attributes_and_bound_retained_keys() -> Result<()> {
        let keys = Keys {
            channel: "demo",
            groups: None,
            pending: 0,
            shared_by: None,
            ids: &[1],
        };
        let mut digests = MemberDigests::default();
        let selection = Selection {
            routes: json!({"m":"a"}),
            ..Selection::default()
        };
        let other = Selection {
            routes: json!({"m":"b"}),
            ..Selection::default()
        };
        let mut delete = |k: &Keys<'_>| digests.resolve(k, selection.deletion(k));
        let base = delete(&keys)?;
        for changed in [
            Keys {
                channel: "other",
                ..keys
            },
            Keys {
                groups: Some("[]"),
                ..keys
            },
            Keys { pending: 1, ..keys },
            Keys {
                shared_by: Some("owner"),
                ..keys
            },
        ] {
            assert_ne!(delete(&changed)?, base);
        }
        assert_ne!(digests.resolve(&keys, other.deletion(&keys))?, base);
        assert_ne!(
            digests.resolve(&keys, Selection::default().detail("missing"))?,
            digests.resolve(&keys, selection.detail("missing"))?
        );
        assert_ne!(
            digests.resolve(&keys, selection.detail("m"))?,
            digests.resolve(&keys, other.detail("m"))?
        );
        let legacy = Selection {
            routes: json!({"m":0.0, "n":-0.0}),
            ..Selection::default()
        };
        assert_ne!(
            digests.resolve(&keys, legacy.detail("m"))?,
            digests.resolve(&keys, legacy.detail("n"))?
        );
        for n in 0..1100 {
            let value = n.to_string();
            digests.resolve(&keys, Projection::Full(Some(Cow::Borrowed(&value))))?;
            assert!(digests.cache.len() <= 1024);
        }
        assert_eq!(digests.resolve(&keys, selection.deletion(&keys))?, base);
        Ok(())
    }

    #[test]
    fn key_membership_uses_numeric_ids_and_ignores_group_emission_order() {
        let fingerprint = |groups: Vec<(Vec<i64>, &str)>| {
            let mut members = Members::default();
            let mut digests = MemberDigests::default();
            for (ids, value) in groups {
                let keys = Keys {
                    channel: "demo",
                    groups: None,
                    pending: 0,
                    shared_by: None,
                    ids: &ids,
                };
                members
                    .add(
                        &keys,
                        Projection::Full(Some(Cow::Borrowed(value))),
                        &mut digests,
                    )
                    .unwrap();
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
