use super::*;

type Row<'a> = (&'a str, i64);

// The catalog sorts equal ranks by model ID. Keep every existing rank we can,
// shifting neighbours only until the next pair is already in the right order.
fn assign<'a>(rows: &[Row<'a>], at: usize, rank: i64) -> Option<Vec<Row<'a>>> {
    let mut edits = Vec::new();
    let (name, old) = rows[at];
    if rank != old {
        edits.push((name, rank));
    }
    let (mut next, mut lower) = (name, rank);
    for &(id, current) in rows[..at].iter().rev() {
        lower += i64::from(id > next);
        if current >= lower {
            break;
        }
        edits.push((id, lower));
        next = id;
    }
    let (mut prev, mut upper) = (name, rank);
    for &(id, current) in &rows[at + 1..] {
        upper -= i64::from(id < prev);
        if current <= upper {
            break;
        }
        edits.push((id, upper));
        prev = id;
    }
    (lower <= 99999 && upper >= 0).then_some(edits)
}

fn plan<'a>(
    mut rows: Vec<Row<'a>>,
    model: &str,
    target: &str,
    before: bool,
) -> Result<Vec<Row<'a>>> {
    rows.sort_unstable_by_key(|&(id, rank)| (Reverse(rank), id));
    rows.dedup();
    let find = |rows: &[Row<'_>], name: &str| {
        rows.iter()
            .position(|&(id, _)| id == name)
            .ok_or_else(|| Error::bad("请选择两个不同的现有模型"))
    };
    let from = find(&rows, model)?;
    let moved = rows.remove(from);
    let at = find(&rows, target)? + usize::from(!before);
    if from == at {
        return Ok(Vec::new());
    }
    // Try touching only the moved model. For a tied or consecutive pair,
    // either side may have room, so choose the smaller set of history writes.
    let upper = rows[..at]
        .last()
        .map_or(99999, |&(id, n)| n - i64::from(id > model));
    let lower = rows.get(at).map_or(0, |&(id, n)| n + i64::from(id < model));
    rows.insert(at, moved);
    [lower, upper]
        .into_iter()
        .filter_map(|rank| assign(&rows, at, rank))
        .min_by_key(Vec::len)
        .ok_or_else(|| Error::bad("展示顺序超出范围，请先调整模型顺序"))
}

pub(crate) fn reorder(c: &Connection, b: &Value, uid: i64) -> Result<Value> {
    let model = required(b, "model")?;
    let target = required(b, "target")?;
    let before = b["before"]
        .as_bool()
        .ok_or_else(|| Error::bad("请选择排序位置"))?;
    write(c, |tx| {
        let rules = channels::policies(tx)?;
        let channels = channels::load(tx)?;
        if b["version"]
            != admin::delete_version(tx, &groups(tx)?, &rules, &pricing::list(tx)?, &channels)?
        {
            return Err(Error::conflict("模型、绑定或定价已变化，请刷新后重新排序"));
        }
        let featured = |name: &str| rules[name]["featured"] == true;
        if featured(model) != featured(target) {
            return Err(Error::bad("推荐模型与普通模型需分别排序"));
        }
        let rows = model_names(&rules, &channels)
            .filter(|name| featured(name) == featured(model))
            .map(|id| (id, int(&rules[id]["display_order"])))
            .collect();
        let edits = plan(rows, model, target, before)?;
        for &(id, rank) in &edits {
            let old = &rules[id];
            let mut next = if old.is_null() {
                policy(&json!({"model":id,"revision":0,"published":true}))?
            } else {
                old.clone()
            };
            next.as_object_mut().unwrap().remove("revision");
            next.as_object_mut().unwrap().remove("changes");
            next["display_order"] = json!(rank);
            admin::record(tx, id, uid, old, Some(&next))?;
        }
        Ok(json!({"ok":true,"changed":edits.len()}))
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn ties_limits_and_duplicate_channel_entries_keep_the_exact_requested_order() -> Result<()> {
        for ranks in [[0; 4], [99999; 4], [7, 9, 8, 8], [0, 1, 99999, 5]] {
            let mut rows: Vec<_> = ["a", "b", "c", "d"].into_iter().zip(ranks).collect();
            rows.sort_by_key(|&(id, n)| (Reverse(n), id));
            for &(model, _) in &rows {
                for &(target, _) in &rows {
                    if model == target {
                        continue;
                    }
                    for before in [true, false] {
                        let mut expected: Vec<_> = rows.iter().map(|r| r.0).collect();
                        expected.retain(|&id| id != model);
                        let to = expected.iter().position(|&id| id == target).unwrap();
                        expected.insert(to + usize::from(!before), model);
                        let edits = plan(rows.repeat(2), model, target, before)?;
                        let mut actual = rows.clone();
                        for (id, rank) in edits {
                            assert!((0..=99999).contains(&rank));
                            let row = actual.iter_mut().find(|r| r.0 == id).unwrap();
                            assert_ne!(row.1, rank);
                            row.1 = rank;
                        }
                        actual.sort_by_key(|&(id, n)| (Reverse(n), id));
                        assert_eq!(actual.iter().map(|r| r.0).collect::<Vec<_>>(), expected);
                    }
                }
            }
        }
        Ok(())
    }

    #[test]
    fn reorder_checks_the_catalog_snapshot_and_preserves_model_details() -> Result<()> {
        let c = Connection::open_in_memory()?;
        c.execute_batch(include_str!("../schema.sql"))?;
        c.execute(
            "INSERT INTO groups(id,name,is_default) VALUES (1,'g',1)",
            [],
        )?;
        for id in ["a", "b", "c", "top"] {
            let rule = json!({"featured":id=="top","published":false,"title":id,
                "excluded_groups":[1],"disabled_channels":["example"],"display_order":0});
            admin::record(&c, id, 1, &Value::Null, Some(&rule))?;
        }
        let start = inventory(&c, 1, true)?;
        assert_eq!(start["pricing_version"], pricing::list(&c)?.version());
        assert!(inventory(&c, 1, false)?.get("pricing_version").is_none());
        let mut request =
            json!({"version":start["delete_version"],"model":"a","target":"top","before":false});
        assert_eq!(
            reorder(&c, &request, 2).unwrap_err().0,
            StatusCode::BAD_REQUEST
        );
        request["target"] = json!("c");
        c.execute_batch(
            "CREATE TRIGGER reject_shift BEFORE INSERT ON catalog_changes
              WHEN NEW.actor_id=2 AND NEW.target='b' BEGIN SELECT RAISE(ABORT,'test'); END;",
        )?;
        assert!(reorder(&c, &request, 2).is_err());
        assert_eq!(channels::policies(&c)?["c"]["revision"], 3);
        assert_eq!(reorder(&c, &request, 3)?["changed"], 2);
        assert_eq!(
            reorder(&c, &request, 3).unwrap_err().0,
            StatusCode::CONFLICT
        );
        let end = inventory(&c, 1, true)?;
        request["version"] = end["delete_version"].clone();
        assert_eq!(reorder(&c, &request, 3)?["changed"], 0);
        let rows = end["models"].as_array().unwrap();
        assert_eq!(
            rows.iter().map(|r| text(&r["model"])).collect::<Vec<_>>(),
            ["top", "b", "c", "a"]
        );
        assert_eq!(rows[1]["state"], "hidden");
        assert_eq!(rows[1]["title"], "b");
        assert_eq!(rows[1]["excluded_groups"], json!([1]));
        assert_eq!(rows[1]["disabled_channels"], json!(["example"]));
        assert_eq!(rows[3]["revision"], 1);
        Ok(())
    }
}
