//! Channel status display preferences. Updating these never schedules a probe.
use super::*;

const KEY: &str = "channel_status_categories";
type Categories = Vec<(String, Vec<(i64, Vec<String>)>)>;
type Eligibility = BTreeMap<i64, (String, BTreeSet<Pair>)>;
type Choices = BTreeMap<i64, (String, BTreeSet<String>)>;

// Both the editor and the subscriber board use one account snapshot, even
// when several categories refer to the same group. Keep the internal channel
// in the key until the subscriber's own visibility has been intersected.
pub(super) fn eligible(c: &Connection, ids: &BTreeSet<i64>) -> Result<Eligibility> {
    eligible_models(c, ids, None)
}

fn eligible_models(
    c: &Connection,
    ids: &BTreeSet<i64>,
    selected: Option<&BTreeMap<i64, BTreeSet<&str>>>,
) -> Result<Eligibility> {
    let (channels, access) = pool::ModelAccess::snapshot(c)?;
    let prices = pricing::list(c)?;
    let mut routes = BTreeMap::<&str, Vec<&str>>::new();
    for ch in channels.iter().filter(|ch| target_channel(ch)) {
        for model in channel_models(ch).filter(|model| target_model(ch, model)) {
            routes.entry(model).or_default().push(text(&ch["name"]));
        }
    }
    let mut out = BTreeMap::new();
    for group in catalog::groups(c)? {
        let id = int(&group["id"]);
        if group["status"] != "active" || (!ids.is_empty() && !ids.contains(&id)) {
            continue;
        }
        let mut pairs = BTreeSet::new();
        for (&model, channels) in &routes {
            if selected
                .is_some_and(|by_id| by_id.get(&id).is_none_or(|models| !models.contains(model)))
            {
                continue;
            }
            let mut allowed = channels
                .iter()
                .filter(|ch| access.allows(&group, ch, model))
                .peekable();
            if allowed.peek().is_some() && !pricing::rate(c, &prices, model, id)?.is_null() {
                pairs.extend(allowed.map(|ch| ((*ch).to_owned(), model.to_owned())));
            }
        }
        if !pairs.is_empty() {
            out.insert(id, (text(&group["name"]).to_owned(), pairs));
        }
    }
    Ok(out)
}

fn current(c: &Connection) -> Result<Value> {
    setting(c, KEY, json!({"categories": null, "version": "0"}))
}

// Null selects the original, automatic board. An explicitly saved empty
// list is different: removing the last category must not expose all routes.
fn parse(value: &Value) -> Result<Option<Categories>> {
    if value.is_null() {
        return Ok(None);
    }
    let items = value
        .as_array()
        .ok_or_else(|| Error::bad("渠道分类格式无效"))?;
    let mut names = BTreeSet::new();
    let mut count = 0;
    let mut categories = Vec::new();
    for item in items {
        let name = required(item, "name")?;
        if name.chars().count() > 60 || name.chars().any(char::is_control) {
            return Err(Error::bad("分类名称不能超过 60 个字或包含控制字符"));
        }
        if !names.insert(name.to_lowercase()) {
            return Err(Error::bad("分类名称重复"));
        }
        let entries = item["groups"]
            .as_array()
            .filter(|v| !v.is_empty())
            .ok_or_else(|| Error::bad("每个分类至少选择一个分组"))?;
        let mut seen = BTreeSet::new();
        let mut groups = Vec::new();
        for entry in entries {
            let raw = text(&entry["group_id"]);
            let id = raw
                .parse::<i64>()
                .ok()
                .filter(|&id| id > 0 && id.to_string() == raw)
                .ok_or_else(|| Error::bad("分组编号无效"))?;
            if !seen.insert(id) {
                return Err(Error::bad("同一分类不能重复选择相同分组"));
            }
            let models = entry["models"]
                .as_array()
                .filter(|v| !v.is_empty())
                .ok_or_else(|| Error::bad("每个分组至少选择一个模型"))?;
            count += models.len();
            if count > 1000 {
                return Err(Error::bad("所有分类合计最多选择 1000 个模型"));
            }
            channels::check_public_models(models.iter().map(text))?;
            groups.push((id, models.iter().map(|m| text(m).to_owned()).collect()));
        }
        categories.push((name.to_owned(), groups));
    }
    Ok(Some(categories))
}

pub(super) fn configured(c: &Connection) -> Result<Option<Categories>> {
    let value = current(c)?;
    parse(value.get("categories").ok_or_else(Error::internal)?)
}

fn choices(c: &Connection, selected: Option<&Categories>) -> Result<Choices> {
    let mut requested = BTreeMap::<i64, BTreeSet<&str>>::new();
    for (_, entries) in selected.into_iter().flatten() {
        for (id, models) in entries {
            requested
                .entry(*id)
                .or_default()
                .extend(models.iter().map(String::as_str));
        }
    }
    let ids = requested.keys().copied().collect();
    Ok(eligible_models(c, &ids, selected.map(|_| &requested))?
        .into_iter()
        .map(|(id, (name, pairs))| {
            let models: BTreeSet<_> = pairs.into_iter().map(|(_, model)| model).collect();
            (id, (name, models))
        })
        .collect())
}

fn checked(update: Option<Categories>, choices: &Choices) -> Result<Value> {
    let Some(items) = update else {
        return Ok(Value::Null);
    };
    let mut out = Vec::new();
    for (name, groups) in items {
        let mut entries = Vec::new();
        for (id, models) in groups {
            let Some((_, allowed)) = choices.get(&id) else {
                return Err(Error::bad("所选分组暂无可监测模型，请重新选择"));
            };
            if !models.iter().all(|model| allowed.contains(model)) {
                return Err(Error::bad("所选模型在此分组不可用，请重新选择"));
            }
            entries.push(json!({"group_id":id.to_string(),"models":models}));
        }
        out.push(json!({"name":name,"groups":entries}));
    }
    Ok(Value::Array(out))
}

fn editor(mut value: Value, choices: Choices) -> Value {
    value["options"] = Value::Array(choices.into_iter().map(|(id,(name,models))|
        json!({"group_id":id.to_string(),"name":name,"models":models})).collect());
    value
}

pub(super) fn get(c: &Connection) -> Result<Value> {
    read_snapshot(c, |tx| Ok(editor(current(tx)?, choices(tx, None)?)))
}

pub(super) fn save(c: &Connection, body: &Value) -> Result<Value> {
    let update = parse(
        body.get("categories")
            .ok_or_else(|| Error::bad("缺少渠道分类"))?,
    )?;
    let tx = c.channel_categories_transaction()?;
    let value = current(&tx)?;
    if !body["version"].is_string() || value["version"] != body["version"] {
        return Err(Error::conflict("渠道分类已更新，请刷新后再试"));
    }
    // The drawer already has its option list. Validate its exact selection
    // against current accounts and prices, not the snapshot from when it opened.
    let full = body["include_options"] != false;
    let available = if full {
        choices(&tx, None)?
    } else if let Some(items) = update.as_ref().filter(|v| !v.is_empty()) {
        choices(&tx, Some(items))?
    } else {
        Choices::new()
    };
    let categories = checked(update, &available)?;
    let saved = json!({"categories":categories,"version":crate::identifiers::random_hex::<16>()});
    put_setting(&tx, KEY, &saved)?;
    tx.commit()?;
    Ok(if full {
        editor(saved, available)
    } else {
        saved
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn categories_recheck_scope_and_keep_empty_distinct_from_automatic() -> Result<()> {
        let c = Connection::open_in_memory()?;
        c.execute_batch(include_str!("../schema.sql"))?;
        c.execute_batch(
            r#"
            INSERT INTO groups(id,name) VALUES(1,'One'),(9007199254740993,'Two');
            INSERT INTO channels(name,base_url,models) VALUES
              ('left','https://example.invalid','["only-one","common"]'),
              ('right','https://example.invalid','["common","no-price"]');
            INSERT INTO accounts(channel,identity,status,group_ids) VALUES
              ('left','a','active','[1]'), ('right','b','active','[9007199254740993]');
            INSERT INTO model_pricing(model_pattern) VALUES ('only-one'),('common');
        "#,
        )?;
        let first = get(&c)?;
        assert!(configured(&c)?.is_none());
        assert_eq!(
            first["options"],
            json!([
                {"group_id":"1","name":"One","models":["common","only-one"]},
                {"group_id":"9007199254740993","name":"Two","models":["common"]}
            ])
        );
        let options = json!([{"name":"Custom","groups":[
            {"group_id":"9007199254740993","models":["common"]},
            {"group_id":"1","models":["only-one","common"]}
        ]}]);
        let request = json!({"version":first["version"], "categories":options});
        let saved = save(&c, &request)?;
        assert_eq!(get(&c)?, saved);
        assert_eq!(saved["categories"], options);
        assert!(current(&c)?.get("options").is_none());
        assert_eq!(save(&c, &request).unwrap_err().0, StatusCode::CONFLICT);
        let mut compact =
            json!({"version":saved["version"],"categories":options,"include_options":false});
        let saved = save(&c, &compact)?;
        assert_eq!(saved["categories"], options);
        assert!(saved.get("options").is_none());
        assert_eq!(save(&c, &compact).unwrap_err().0, StatusCode::CONFLICT);
        compact["version"] = saved["version"].clone();
        let mut other = json!({"version":saved["version"],"categories":options});
        other["categories"][0]["groups"][0]["models"] = json!(["only-one"]);
        assert_eq!(save(&c, &other).unwrap_err().0, StatusCode::BAD_REQUEST);
        c.execute(
            "UPDATE accounts SET group_ids='[]' WHERE channel='left'",
            [],
        )?;
        assert_eq!(save(&c, &saved).unwrap_err().0, StatusCode::BAD_REQUEST);
        assert_eq!(save(&c, &compact).unwrap_err().0, StatusCode::BAD_REQUEST);
        assert_eq!(get(&c)?["categories"], options);
        let empty = save(&c, &json!({"version":saved["version"], "categories":[]}))?;
        assert_eq!(configured(&c)?, Some(vec![]));
        save(&c, &json!({"version":empty["version"], "categories":null}))?;
        assert!(configured(&c)?.is_none());
        Ok(())
    }
}
