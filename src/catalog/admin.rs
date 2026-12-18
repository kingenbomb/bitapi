use super::*;
use sha2::{Digest, Sha256};

pub(crate) fn history(c: &Connection, cx: &Call) -> Result<Value> {
    let kind = cx.query("kind");
    if !matches!(kind, "model" | "price") {
        return Err(Error::bad("未知的记录类型"));
    }
    let target = cx.query("target");
    let mut changes = rows(
        c,
        "SELECT id,target,actor_id,before_json,after_json,created_at
        FROM catalog_changes WHERE kind=? AND (?='' OR target=?) AND id<? ORDER BY id DESC LIMIT ?",
        params![
            kind,
            target,
            target,
            cx.n("before", i64::MAX),
            cx.n("limit", 10).clamp(1, 100)
        ],
    )?;
    for item in &mut changes {
        for k in ["before", "after"] {
            let raw = item
                .as_object_mut()
                .unwrap()
                .remove(&format!("{k}_json"))
                .unwrap_or_default();
            item[k] = decode(&raw, Value::Null);
        }
    }
    Ok(json!({"changes":changes}))
}

fn editable(ch: &Value) -> bool {
    ch["private"] != true && ch["type"] != "gpt" && int(&ch["shared_key"]) == 0
}

fn upstream<'a>(ch: &'a Value, model: &'a str) -> &'a str {
    ch["model_map"][model].as_str().unwrap_or(model)
}

// Only publish summaries. The version also covers account membership and
// overrides so an old confirmation can't detach a Key added in another tab.
pub(crate) fn bindings(c: &Connection, model: &str) -> Result<Value> {
    let channels = channels::load(c)?;
    let groups = groups(c)?
        .into_iter()
        .map(|g| {
            json!({
                "id":g["id"],"name":g["name"],"status":g["status"],"key_access":g["key_access"],
                "rate_multiplier":g["rate_multiplier"],"supported_models":g["supported_models"]
            })
        })
        .collect::<Vec<_>>();
    let mut hash = Sha256::new();
    hash.update(json!([model, groups]).to_string());
    let mut counts = BTreeMap::<String, (usize, usize, usize, usize)>::new();
    for key in rows(
        c,
        "SELECT id,channel,json_extract(meta,'$.model_routes') routes,
            json_extract(meta,'$.shared_by') shared_by FROM accounts ORDER BY id",
        [],
    )? {
        let count = counts.entry(text(&key["channel"]).to_string()).or_default();
        count.0 += 1;
        let routes = decode(&key["routes"], Value::Null);
        if !routes.is_object() {
            count.1 += 1;
        } else if routes.get(model).is_some() {
            count.2 += 1;
            if !key["shared_by"].is_null() {
                count.3 += 1;
            }
        }
        hash.update(
            json!([key["id"], key["channel"], routes.is_object(), routes[model]]).to_string(),
        );
    }
    let mut options = vec![];
    for ch in &channels {
        let name = text(&ch["name"]);
        let (keys, inheriting, overrides, shared) = counts.get(name).copied().unwrap_or_default();
        let bound = channels::has(&ch["models"], model);
        let default = channels::has(ch.get("default_models").unwrap_or(&ch["models"]), model);
        options.push(
            json!({"name":name,"type":ch["type"],"editable":editable(ch),"bound":bound,
            "default":default,"upstream":upstream(ch,model),"disabled":ch["disabled"],
            "keys":keys,"inheriting":inheriting,"overrides":overrides,"shared":shared}),
        );
    }
    let prices = exact_prices(c, model)?;
    let policies = channels::policies(c)?;
    let references = policies
        .as_object()
        .unwrap()
        .iter()
        .filter(|(_, p)| p["replacement"] == model)
        .map(|(id, _)| id)
        .collect::<Vec<_>>();
    hash.update(json!([options, prices, references, policies[model]["revision"]]).to_string());
    Ok(
        json!({"channels":options,"groups":groups,"prices":prices.len(),"references":references,
        "version":hex::encode(hash.finalize()),"revision":int(&policies[model]["revision"])}),
    )
}

fn record(
    c: &Connection,
    name: &str,
    uid: i64,
    before: &Value,
    after: Option<&Value>,
) -> Result<i64> {
    c.execute("INSERT INTO catalog_changes(kind,target,actor_id,before_json,after_json,created_at) VALUES('model',?,?,?,?,?)",
        params![name,uid,before.to_string(),after.map(Value::to_string),now()])?;
    Ok(c.last_insert_rowid())
}

fn changes<'a>(b: &'a Value, field: &str) -> Result<&'a [Value]> {
    match b.get(field) {
        None => Ok(&[]),
        Some(Value::Array(values)) => Ok(values),
        _ => Err(Error::bad("请检查绑定参数")),
    }
}

// Modify the channel defaults separately from explicit per-Key overrides.
// An empty override means no models. Removing that object would grant all defaults.
fn routes(
    c: &Connection,
    channels: &[Value],
    old: &str,
    new: Option<&str>,
    edits: &[Value],
) -> Result<()> {
    let mut updates = BTreeMap::new();
    for edit in edits {
        let name = required(edit, "channel")?;
        let id = match edit.get("upstream") {
            Some(Value::Null) => None,
            Some(Value::String(s)) if channels::valid_model(s) => Some(s.as_str()),
            _ => return Err(Error::bad("请填写有效的上游模型 ID")),
        };
        if !channels.iter().any(|ch| ch["name"] == name && editable(ch))
            || updates.insert(name, id).is_some()
        {
            return Err(Error::bad("所选渠道不可编辑或重复"));
        }
    }
    for ch in channels {
        let channel = text(&ch["name"]);
        if !editable(ch) {
            if new.is_some_and(|n| n != old) && channels::has(&ch["models"], old) {
                return Err(Error::conflict(
                    "固定来源的模型 ID 不可修改，可编辑展示名或下架",
                ));
            }
            continue;
        }
        let edit = updates.get(channel);
        if edit.is_none() && new == Some(old) {
            continue;
        }
        // Do not write the computed union of channel defaults and Key aliases.
        let raw = one(
            c,
            "SELECT models,model_map FROM channels WHERE name=?",
            [channel],
        )?;
        let mut models = keys::list_values(&decode(&raw["models"], json!([])))?;
        let mut mapping = decode(&raw["model_map"], json!({}));
        let map = mapping.as_object_mut().ok_or_else(Error::internal)?;
        let had = models.iter().any(|s| s == old);
        if !had && edit.is_none() {
            continue;
        }
        let dest = edit.copied().unwrap_or_else(|| Some(upstream(ch, old)));
        map.remove(old);
        if let (Some(name), Some(id)) = (new, dest) {
            if let Some(at) = models.iter().position(|s| s == old) {
                models[at] = name.to_owned();
            } else {
                models.push(name.to_owned());
            }
            if name != id {
                map.insert(name.to_owned(), json!(id));
            }
        } else {
            models.retain(|s| s != old);
        }
        c.execute(
            "UPDATE channels SET models=?,model_map=?,updated_at=? WHERE name=? AND shared_key=0",
            params![
                json!(models).to_string(),
                mapping.to_string(),
                now(),
                channel
            ],
        )?;
    }
    if new == Some(old) {
        return Ok(());
    }
    for row in rows(
        c,
        "SELECT id,channel,meta FROM accounts WHERE json_extract(meta,'$.model_routes') IS NOT NULL",
        [],
    )? {
        if !channels
            .iter()
            .any(|ch| ch["name"] == row["channel"] && editable(ch))
        {
            continue;
        }
        let mut meta = decode(&row["meta"], Value::Null);
        if !meta["shared_by"].is_null() {
            if new.is_some() && meta["model_routes"].get(old).is_some() {
                return Err(Error::conflict("共享 Key 只可使用已验证的原型号，不能改名"));
            }
            continue;
        }
        let Some(map) = meta["model_routes"].as_object_mut() else {
            continue;
        };
        let Some(dest) = map.remove(old) else {
            continue;
        };
        if let Some(name) = new {
            if map.keys().any(|m| m.eq_ignore_ascii_case(name)) {
                return Err(Error::conflict("Key 已存在同名映射"));
            }
            map.insert(name.to_owned(), dest);
        }
        c.execute(
            "UPDATE accounts SET meta=?,updated_at=? WHERE id=?",
            params![meta.to_string(), now(), int(&row["id"])],
        )?;
    }
    Ok(())
}

pub(crate) fn exceptions<'a>(rules: &'a Value, group: &Value) -> Vec<&'a str> {
    rules
        .as_object()
        .unwrap()
        .iter()
        .filter(|(_, p)| channels::excluded(&p["excluded_groups"], group))
        .map(|(name, _)| name.as_str())
        .collect()
}

// A direct grant from the group editor supersedes a wildcard exception.
// Drop obsolete exceptions when the corresponding wildcard is removed.
pub(crate) fn sync_group(c: &Connection, group: &Value, uid: i64) -> Result<()> {
    let rules = channels::policies(c)?;
    let names = &group["supported_models"];
    for model in exceptions(&rules, group) {
        if !channels::has(names, model) && keys::matches_name(names, model) {
            continue;
        }
        let mut next = rules[model].clone();
        next.as_object_mut().unwrap().remove("revision");
        next.as_object_mut().unwrap().remove("changes");
        next["excluded_groups"]
            .as_array_mut()
            .unwrap()
            .retain(|gid| gid != &group["id"]);
        record(c, model, uid, &rules[model], Some(&next))?;
    }
    Ok(())
}

fn grants(
    c: &Connection,
    from: &str,
    to: Option<&str>,
    old: &Value,
    edits: &[Value],
) -> Result<(Vec<i64>, Vec<String>)> {
    let mut updates = BTreeMap::new();
    for edit in edits {
        let id = int(&edit["id"]);
        let allow = edit["allowed"]
            .as_bool()
            .ok_or_else(|| Error::bad("请检查分组授权"))?;
        if updates.insert(id, allow).is_some() {
            return Err(Error::bad("分组不能重复"));
        }
    }
    let mut excluded = vec![];
    let mut summary = vec![];
    for group in groups(c)? {
        let id = int(&group["id"]);
        let current = &group["supported_models"];
        let was_allowed = keys::matches_name(current, from)
            && !channels::excluded(&old["excluded_groups"], &group);
        let mut names = keys::list_values(current)?;
        let change = updates.remove(&id);
        if to != Some(from) || change.is_some() {
            names.retain(|v| v != from);
        }
        if let Some(name) = to {
            // On rename keep permissions stable, including when the new ID
            // falls in a different wildcard range. Never expand a wildcard.
            let allowed = change.unwrap_or(was_allowed);
            if allowed && !keys::matches_name(&json!(names), name) {
                names.push(name.to_owned());
            }
            if !allowed && keys::matches_name(&json!(names), name) {
                excluded.push(id);
            }
            if change.is_some() && allowed != was_allowed {
                summary.push(format!(
                    "{} {}",
                    text(&group["name"]),
                    if allowed { "授权" } else { "取消授权" }
                ));
            }
        }
        if &json!(names) != current {
            c.execute(
                "UPDATE groups SET supported_models=? WHERE id=?",
                params![json!(names).to_string(), id],
            )?;
        }
    }
    if !updates.is_empty() {
        return Err(Error::conflict("分组已变化，请刷新"));
    }
    Ok((excluded, summary))
}

fn exact_prices(c: &Connection, name: &str) -> Result<Vec<Value>> {
    if crate::edition::current().legacy_prices {
        return Ok(pricing::list(c)?
            .into_iter()
            .filter(|rule| text(&rule["model_pattern"]).to_lowercase() == name.to_lowercase())
            .collect());
    }
    rows(
        c,
        "SELECT * FROM model_pricing WHERE model_pattern=? ORDER BY id",
        [name],
    )
}

fn move_prices(c: &Connection, from: &str, to: &str, uid: i64) -> Result<()> {
    let prices = exact_prices(c, from)?;
    let mut scopes = std::collections::BTreeSet::new();
    if prices
        .iter()
        .any(|r| !scopes.insert(r["group_id"].as_i64()))
        || exact_prices(c, to)?
            .iter()
            .any(|r| !prices.iter().any(|old| old["id"] == r["id"]))
    {
        return Err(Error::conflict(
            "存在同名或相互冲突的精确定价，请先核对定价",
        ));
    }
    for before in prices {
        let id = int(&before["id"]);
        let mut after = before.clone();
        after["model_pattern"] = json!(to);
        after["updated_at"] = json!(now());
        c.execute(
            "UPDATE model_pricing SET model_pattern=?,updated_at=? WHERE id=?",
            params![to, int(&after["updated_at"]), id],
        )?;
        c.execute("INSERT INTO catalog_changes(kind,target,actor_id,before_json,after_json,created_at) VALUES('price',?,?,?,?,?)",
            params![id.to_string(),uid,before.to_string(),after.to_string(),now()])?;
    }
    Ok(())
}

pub(crate) fn change_key(c: &Connection, b: &Value, uid: i64) -> Result<Value> {
    let name = required(b, "model")?;
    let aid = int(&b["account_id"]);
    let add = b["allowed"]
        .as_bool()
        .ok_or_else(|| Error::bad("请选择是否映射此模型"))?;
    write(c, |tx| {
        let row = one(tx, "SELECT channel,meta FROM accounts WHERE id=?", [aid])?;
        let channels = channels::load(tx)?;
        let old = channels::policies(tx)?[name].clone();
        if old["deleted"] == true
            || (old.is_null() && !channels.iter().any(|ch| channels::has(&ch["models"], name)))
        {
            return Err(Error::conflict("型号不存在，请刷新或先新增模型"));
        }
        let ch = channels
            .iter()
            .find(|ch| {
                ch["name"] == row["channel"]
                    && editable(ch)
                    && matches!(text(&ch["type"]), "openai" | "video" | "image" | "speech")
            })
            .ok_or_else(|| Error::conflict("此 Key 未绑定对应渠道"))?;
        let mut meta = decode(&row["meta"], Value::Null);
        if !meta["shared_by"].is_null()
            || (b.get("channel").is_some() && b["channel"] != row["channel"])
            || b["version"] != bindings(tx, name)?["version"]
            || b["expected_model_routes"] != meta["model_routes"]
        {
            return Err(Error::conflict("Key 或模型已变化，请重新读取"));
        }
        let mut routes = meta["model_routes"].clone();
        if routes.is_null() {
            routes = json!({});
            for id in keys::list_values(ch.get("default_models").unwrap_or(&ch["models"]))? {
                routes[&id] = json!(upstream(ch, &id));
            }
        }
        let map = routes.as_object_mut().ok_or_else(Error::internal)?;
        if map.contains_key(name) == add {
            return Err(Error::conflict("Key 映射已变化，请刷新"));
        }
        if add {
            let dest = if b.get("upstream").is_some() {
                required(b, "upstream")?
            } else {
                upstream(ch, name)
            };
            map.insert(name.to_owned(), json!(dest));
        } else {
            map.remove(name);
        }
        if map.is_empty() {
            // An explicit opt-out of the last mapping must never enable inherited defaults.
            meta["model_routes"] = routes;
            tx.execute(
                "UPDATE accounts SET meta=?,updated_at=? WHERE id=?",
                params![meta.to_string(), now(), aid],
            )?;
        } else {
            pool::save(tx, &json!({"model_routes":routes}), Some(aid))?;
        }
        let mut next = if old.is_null() {
            policy(&json!({"model":name,"revision":0,"published":true}))?
        } else {
            old.clone()
        };
        next.as_object_mut().unwrap().remove("revision");
        next["changes"] = json!([format!(
            "{} · Key #{} {}",
            text(&row["channel"]),
            aid,
            if add { "添加映射" } else { "解除映射" }
        )]);
        let revision = record(tx, name, uid, &old, Some(&next))?;
        Ok(json!({"ok":true,"revision":revision}))
    })
}

pub(crate) fn change(c: &Connection, cx: &Call, uid: i64) -> Result<Value> {
    let b = &cx.body;
    let name = required(b, "model")?;
    let creating = cx.method == "POST";
    let deleting = cx.method == "DELETE";
    let from = if cx.method == "PUT" && b.get("original_model").is_some() {
        required(b, "original_model")?
    } else {
        name
    };
    let rename = from != name;
    let target = (!deleting).then_some(name);
    let route_edits = changes(b, "route_changes")?;
    let group_edits = changes(b, "group_changes")?;
    if !channels::valid_model(from) || !channels::valid_model(name) || !b["revision"].is_i64() {
        return Err(Error::bad("请检查模型 ID 和版本"));
    }
    if deleting && (b["confirm"] != from || !route_edits.is_empty() || !group_edits.is_empty()) {
        return Err(Error::bad("请输入完整的模型 ID 确认删除"));
    }
    write(c, |tx| {
        let rules = channels::policies(tx)?;
        let channels = channels::load(tx)?;
        let catalog = rules
            .as_object()
            .unwrap()
            .iter()
            .filter(|(_, p)| p["deleted"] != true)
            .map(|(id, _)| id.as_str())
            .chain(channels.iter().flat_map(|ch| {
                ch["models"]
                    .as_array()
                    .into_iter()
                    .flatten()
                    .filter_map(Value::as_str)
            }));
        let exists = |id: &str| catalog.clone().any(|m| m == id);
        if (rename || creating) && exists(name) {
            return Err(Error::conflict("模型 ID 已存在，请直接编辑"));
        }
        if !creating && (deleting || b.get("original_model").is_some()) && !exists(from) {
            return Err(Error::conflict("模型已删除或改名，请刷新"));
        }
        let old = if creating { &Value::Null } else { &rules[from] };
        if int(&old["revision"]) != int(&b["revision"]) || old["deleted"] == true {
            return Err(Error::conflict("模型已变更，请刷新"));
        }
        if (rename
            || deleting
            || !route_edits.is_empty()
            || !group_edits.is_empty()
            || b.get("version").is_some())
            && b["version"] != bindings(tx, if creating { "" } else { from })?["version"]
        {
            return Err(Error::conflict(
                "渠道、Key、授权或定价已变化，请重新打开模型",
            ));
        }
        if !deleting && channels.iter().any(|ch| ch["name"] == name) {
            return Err(Error::bad("模型 ID 不能与渠道同名"));
        }
        if rename {
            if crate::edition::current().legacy_prices
                && !exact_prices(tx, from)?.is_empty()
                && catalog.clone().any(|id| {
                    id != from
                        && (id.to_lowercase() == from.to_lowercase()
                            || id.to_lowercase() == name.to_lowercase())
                })
            {
                return Err(Error::conflict(
                    "另一个大小写不同的型号会共用这些价格，请先核对",
                ));
            }
            move_prices(tx, from, name, uid)?;
        }
        routes(tx, &channels, from, target, route_edits)?;
        let (excluded, mut summary) = grants(tx, from, target, old, group_edits)?;
        if rename || deleting {
            for (id, p) in rules.as_object().unwrap() {
                if p["replacement"] == from {
                    let mut next = p.clone();
                    next["replacement"] = json!(target);
                    next.as_object_mut().unwrap().remove("revision");
                    next.as_object_mut().unwrap().remove("changes");
                    record(tx, id, uid, p, Some(&next))?;
                }
            }
            let before = if old.is_null() {
                json!({"model":from})
            } else {
                old.clone()
            };
            let rev = record(tx, from, uid, &before, None)?;
            if deleting {
                return Ok(json!({"ok":true,"revision":rev}));
            }
            summary.push(format!("模型 ID {from} → {name}"));
        }
        let mut next = policy(b)?;
        next["excluded_groups"] = json!(excluded);
        for row in route_edits {
            summary.push(format!(
                "{} → {}",
                text(&row["channel"]),
                row["upstream"].as_str().unwrap_or("解除默认映射")
            ));
        }
        if !summary.is_empty() {
            next["changes"] = json!(summary);
        }
        let id = record(tx, name, uid, old, Some(&next))?;
        let current = channels::load(tx)?;
        if keys::list_values(&next["disabled_channels"])?
            .iter()
            .any(|n| {
                !current
                    .iter()
                    .any(|ch| ch["name"] == *n && channels::has(&ch["models"], name))
            })
        {
            return Err(Error::bad("暂停的渠道未绑定此模型"));
        }
        if let Some(repl) = next["replacement"].as_str()
            && (repl == name
                || b["published"] == true
                || !current.iter().any(|ch| {
                    channels::has(&ch["models"], repl) && !channels::has(&ch["paused_models"], repl)
                }))
        {
            return Err(Error::bad("替代模型应已上架且绑定渠道"));
        }
        Ok(json!({"ok":true,"revision":id}))
    })
}
