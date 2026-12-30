use super::*;
use crate::channels::versions;
use sha2::{Digest, Sha256};
use std::collections::BTreeSet;

pub(crate) fn history(c: &Connection, cx: &Call) -> Result<Value> {
    let kind = cx.query("kind");
    if !matches!(kind, "model" | "price" | "official_price") {
        return Err(Error::bad("未知的记录类型"));
    }
    let target = cx.query("target");
    let before = cx.query("before").parse::<i64>().ok();
    let bound = if before.is_some() { "<" } else { "<=" };
    let mut changes = rows(
        c,
        &format!("SELECT id,target,actor_id,before_json,after_json,created_at
        FROM catalog_changes WHERE kind=? AND (?='' OR target=?) AND id{bound}? ORDER BY id DESC LIMIT ?"),
        params![
            kind,
            target,
            target,
            before.unwrap_or(i64::MAX),
            cx.n("limit", 10).clamp(1, 100)
        ],
    )?;
    for item in &mut changes {
        api_fields::preserve_large_ids(item, &["id", "actor_id"]);
        for k in ["before", "after"] {
            let raw = item
                .as_object_mut()
                .unwrap()
                .remove(&format!("{k}_json"))
                .unwrap_or_default();
            item[k] = decode(&raw, Value::Null);
            api_fields::preserve_large_ids(&mut item[k], &["group_id", "excluded_groups"]);
        }
    }
    Ok(json!({"changes":changes}))
}

fn editable(ch: &Value) -> bool {
    channels::ordinary_channel(ch)
}

fn upstream<'a>(ch: &'a Value, model: &'a str) -> &'a str {
    ch["model_map"][model].as_str().unwrap_or(model)
}

// The list and the DELETE transaction use the same snapshot. Usage counters,
// credential refreshes and other runtime state do not change the version.
pub(crate) fn delete_version(
    c: &Connection,
    groups: &[Value],
    rules: &Value,
    prices: &pricing::PriceBook,
    channels: &[Value],
) -> Result<String> {
    let mut hash = Sha256::new();
    hash.update(prices.version());
    hash.update(rules.to_string());
    for g in groups {
        hash.update(
            json!([
                g["id"],
                g["status"],
                g["key_access"],
                g["billing_policy"],
                g["supported_models"],
                g["rate_multiplier"]
            ])
            .to_string(),
        );
    }
    for ch in channels {
        hash.update(
            json!([
                ch["name"],
                ch["type"],
                editable(ch),
                ch["disabled"],
                ch["models"],
                ch["default_models"],
                ch["model_map"]
            ])
            .to_string(),
        );
    }
    let mut members = versions::Members::default();
    versions::visit(c, versions::Scope::Catalog, |keys, selection, digests| {
        members.add(keys, selection.deletion(keys), digests)
    })?;
    members.write(&mut hash);
    Ok(hex::encode(hash.finalize()))
}

// Only publish summaries. The version also covers account membership and
// overrides so an old confirmation can't detach a Key added in another tab.
pub(crate) fn bindings(c: &Connection, model: &str) -> Result<Value> {
    read_snapshot(c, |tx| bindings_in(tx, model, false))
}
fn bindings_in(c: &Connection, model: &str, details_only: bool) -> Result<Value> {
    let channels = channels::load(c)?;
    let mut groups = groups(c)?
        .into_iter()
        .map(|g| {
            json!({
                "id":g["id"],"name":g["name"],"status":g["status"],"key_access":g["key_access"],
                "rate_multiplier":g["rate_multiplier"],"supported_models":g["supported_models"]
            })
        })
        .collect::<Vec<_>>();
    let mut hash = Sha256::new();
    if !details_only {
        hash.update(json!([model, groups, channels::key_groups(c)?]).to_string());
    }
    let mut details = Sha256::new();
    details.update(json!([model, groups]).to_string());
    let bound_channels: BTreeMap<_, _> = channels
        .iter()
        .filter(|ch| api_fields::has(&ch["models"], model))
        .map(|ch| (text(&ch["name"]), ch))
        .collect();
    let editable_channels: BTreeSet<_> = channels
        .iter()
        .filter(|ch| editable(ch))
        .map(|ch| text(&ch["name"]))
        .collect();
    let mut rename_locked = bound_channels.values().any(|ch| !editable(ch));
    let mut counts = BTreeMap::<String, (usize, usize, usize, usize)>::new();
    let bound = bound_channels.keys().copied().collect::<Vec<_>>();
    let scope = if details_only {
        versions::Scope::Details(&bound)
    } else {
        versions::Scope::Catalog
    };
    let mut full_members = versions::Members::default();
    let mut detail_members = versions::Members::default();
    versions::visit(c, scope, |keys, selection, digests| {
        let channel = keys.channel;
        let count = match counts.get_mut(channel) {
            Some(count) => count,
            None => counts.entry(channel.to_owned()).or_default(),
        };
        let n = keys.ids.len();
        count.0 += n;
        let routes = &selection.routes;
        // Changing a target can make a donation inactive without releasing
        // the fixed public ID recorded when the contribution was verified.
        if !rename_locked
            && keys.shared_by.is_some()
            && routes.get(model).is_some()
            && editable_channels.contains(channel)
        {
            rename_locked = true;
        }
        if !routes.is_object() {
            count.1 += n;
        } else if bound_channels
            .get(channel)
            .is_some_and(|ch| channels::key_target(ch, routes, model).is_some())
        {
            count.2 += n;
            if keys.shared_by.is_some() {
                count.3 += n;
            }
        }
        // Changing a channel binding resets all its key selections.
        if !details_only {
            full_members.add(keys, selection.full(), digests)?;
        }
        if bound_channels.contains_key(channel) {
            detail_members.add(keys, selection.detail(model), digests)?;
        }
        Ok(())
    })?;
    full_members.write(&mut hash);
    detail_members.write(&mut details);
    let mut options = vec![];
    for ch in &channels {
        let name = text(&ch["name"]);
        let (keys, inheriting, overrides, shared) = counts.get(name).copied().unwrap_or_default();
        let bound = bound_channels.contains_key(name);
        if details_only && !bound {
            continue;
        }
        // Adding a binding resets existing Keys even on a previously unbound
        // channel. Bound definitions are already included via details below.
        if !bound && editable_channels.contains(name) {
            serde_json::to_writer(&mut hash, &(name, &ch["models"], &ch["model_map"]))
                .map_err(|_| Error::internal())?;
        }
        let default = api_fields::has(ch.get("default_models").unwrap_or(&ch["models"]), model);
        options.push(
            json!({"name":name,"type":ch["type"],"editable":editable(ch),"bound":bound,
            "default":default,"upstream":upstream(ch,model),"disabled":ch["disabled"],
            "keys":keys,"inheriting":inheriting,"overrides":overrides,"shared":shared}),
        );
    }
    let prices = exact_prices(c, model)?;
    let book = pricing::list(c)?;
    let pricing_version = book.version();
    for (target, source) in book.links {
        if target == model || source == model {
            let link = json!([target, source]).to_string();
            hash.update(&link);
            details.update(&link);
        }
    }
    let policies = channels::policies(c)?;
    let references = policies
        .as_object()
        .unwrap()
        .iter()
        .filter(|(_, p)| p["replacement"] == model)
        .map(|(id, _)| id)
        .collect::<Vec<_>>();
    // Non-destructive edits do not depend on other channels' Key settings.
    // Keep the full version for operations that can reset or move selections.
    for option in options.iter().filter(|o| o["bound"] == true) {
        let ch = bound_channels[text(&option["name"])];
        serde_json::to_writer(&mut details, &(option, &ch["models"], &ch["model_map"]))
            .map_err(|_| Error::internal())?;
    }
    details.update(json!([prices, references, policies[model]["revision"]]).to_string());
    // A full confirmation must also expire when a bound channel changes the
    // set from which a previously inheriting Key would form its selection.
    let details = details.finalize();
    let details_version = format!("details-{}", hex::encode(details));
    if details_only {
        return Ok(json!({"details_version":details_version,"pricing_version":pricing_version}));
    }
    hash.update(json!([options, prices, references, policies[model]["revision"]]).to_string());
    hash.update(details);
    for group in &mut groups {
        api_fields::preserve_large_ids(group, &["id"]);
    }
    Ok(
        json!({"channels":options,"groups":groups,"prices":prices.len(),"references":references,"rename_locked":rename_locked,
        "details_version":details_version,"pricing_version":pricing_version,
        "version":hex::encode(hash.finalize()),"revision":int(&policies[model]["revision"])}),
    )
}

fn matches_binding_version(
    c: &Connection,
    model: &str,
    expected: &Value,
    details_only: bool,
    pricing_change: Option<&Value>,
) -> Result<bool> {
    let Some(expected) = expected.as_str() else {
        return Ok(false);
    };
    // An unprefixed value can be a full confirmation or a legacy details
    // digest. Both are computed by a single pass through the bound keys.
    let abbreviated = expected.starts_with("details-");
    if abbreviated && !details_only {
        return Ok(false);
    }
    let both = bindings_in(c, model, abbreviated)?;
    // Confirm the entire price book before a rename can change any prices or
    // links. A model's own details version doesn't cover the other targets.
    if pricing_change.is_some_and(|change| change["version"] != both["pricing_version"]) {
        return Err(Error::conflict("价格或定价绑定已变化，请重新打开模型"));
    }
    if abbreviated {
        return Ok(expected == both["details_version"]);
    }
    Ok(both["version"] == expected
        || (details_only
            && text(&both["details_version"]).strip_prefix("details-") == Some(expected)))
}

pub(super) fn record(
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

// Only an administrator explicitly mapping a previously removed ID can add it
// back. Keep discovery, shared submissions and stale editors behind the tombstone.
pub(crate) fn restore_mappings(c: &Connection, b: &Value, models: &Value, uid: i64) -> Result<()> {
    let Some(request) = b.get("restore_models") else {
        return Ok(());
    };
    let entries = request
        .as_object()
        .ok_or_else(|| Error::bad("请检查重新添加的型号"))?;
    let policies = channels::policies(c)?;
    for (name, revision) in entries {
        if !api_fields::has(models, name)
            && !models.as_object().is_some_and(|m| m.contains_key(name))
        {
            return Err(Error::bad("只能重新添加本次映射的对外模型"));
        }
        let old = &policies[name];
        if old["deleted"] != true || old["revision"] != *revision {
            return Err(Error::conflict(format!(
                "型号 {name} 已变更，请重新打开映射"
            )));
        }
        let next = policy(
            &json!({"model":name,"published":true,"revision":revision,"disabled_channels":[]}),
        )?;
        record(c, name, uid, old, Some(&next))?;
    }
    Ok(())
}

fn changes<'a>(b: &'a Value, field: &str) -> Result<&'a [Value]> {
    match b.get(field) {
        None => Ok(&[]),
        Some(Value::Array(values)) => Ok(values),
        _ => Err(Error::bad("请检查绑定参数")),
    }
}

#[derive(Clone, Copy)]
enum Mapping<'a> {
    Save(&'a str, &'a str),
    Remove(&'a BTreeSet<&'a str>),
}

// Explicit channel edits replace key selections. Catalog-only renames and
// deletions must preserve unrelated restrictions, including empty selections.
fn routes(c: &Connection, channels: &[Value], action: Mapping<'_>, edits: &[Value]) -> Result<()> {
    let mut updates = BTreeMap::new();
    let mut renamed = BTreeSet::new();
    let mut reset = BTreeSet::new();
    let limits = channels::key_groups(c)?;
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
            if let Mapping::Save(old, new) = action
                && new != old
                && api_fields::has(&ch["models"], old)
            {
                return Err(Error::conflict(
                    "固定来源的模型 ID 不可修改，可编辑展示名或下架",
                ));
            }
            continue;
        }
        let edit = updates.get(channel).copied().filter(|requested| {
            let Mapping::Save(old, _) = action else {
                return false;
            };
            let current = api_fields::has(&ch["models"], old).then(|| upstream(ch, old));
            *requested != current
        });
        if edit.is_none() && matches!(action,Mapping::Save(old,new) if new==old) {
            continue;
        }
        // Preserve any hidden entries when editing just one catalog model.
        let raw = one(
            c,
            "SELECT models,model_map FROM channels WHERE name=?",
            [channel],
        )?;
        let mut models = api_fields::list_values(&decode(&raw["models"], json!([])))?;
        let mut mapping = decode(&raw["model_map"], json!({}));
        let map = mapping.as_object_mut().ok_or_else(Error::internal)?;
        match action {
            Mapping::Remove(names) => {
                let len = models.len();
                models.retain(|name| !names.contains(name.as_str()));
                if models.len() == len {
                    continue;
                }
                map.retain(|name, _| !names.contains(name.as_str()));
            }
            Mapping::Save(old, name) => {
                if !models.iter().any(|s| s == old) && edit.is_none() {
                    continue;
                }
                let dest = edit.unwrap_or_else(|| Some(upstream(ch, old)));
                map.remove(old);
                if let Some(id) = dest {
                    if old != name {
                        renamed.insert(channel);
                    }
                    if let Some(at) = models.iter().position(|s| s == old) {
                        models[at] = name.to_owned();
                    } else {
                        models.push(name.to_owned());
                    }
                    channels::check_public_models(models.iter().map(String::as_str))?;
                    if name != id {
                        map.insert(name.to_owned(), json!(id));
                    }
                } else {
                    models.retain(|s| s != old);
                }
            }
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
        if edit.is_some() {
            reset.insert(channel);
        }
    }
    // A rename and an upstream edit can arrive together. Check the original
    // selections for aliases and donated references before any channel reset.
    if !matches!(action,Mapping::Save(old,new) if new==old) {
        update_key_routes(c, channels, action, &renamed, &reset)?;
    }
    for channel in reset {
        channels::reset_key_overrides(c, channel, &limits[channel])?;
    }
    Ok(())
}

fn update_key_routes(
    c: &Connection,
    channels: &[Value],
    action: Mapping<'_>,
    renamed: &BTreeSet<&str>,
    reset: &BTreeSet<&str>,
) -> Result<()> {
    let editable_channels = channels
        .iter()
        .filter(|ch| editable(ch))
        .map(|ch| text(&ch["name"]))
        .collect::<BTreeSet<_>>();
    let target = match action {
        Mapping::Save(_, name) => name.to_lowercase(),
        Mapping::Remove(_) => String::new(),
    };
    // Check collisions before any reset, even on Keys that never selected
    // the old ID. Group identical selections and fetch full metadata only
    // for the accounts whose selection actually needs a rewrite.
    let mut edits = Vec::new();
    let mut cache = channels::selections::SelectionCache::default();
    channels::selections::visit_explicit(
        c,
        "SELECT id,channel,meta FROM accounts WHERE channel IN (SELECT value FROM json_each(?))",
        &[Value::String(json!(editable_channels).to_string())],
        |channel, raw, ids| {
            let (affected, conflict) = *cache.resolve(channel, raw, |routes| {
                let Some(map) = routes.as_object() else {
                    return (false, false);
                };
                match action {
                    Mapping::Save(old, _) => {
                        let selected = map.contains_key(old);
                        let collision = (selected || renamed.contains(channel))
                            && map
                                .keys()
                                .any(|id| id != old && id.to_lowercase() == target);
                        (selected, collision)
                    }
                    Mapping::Remove(names) => {
                        (map.keys().any(|id| names.contains(id.as_str())), false)
                    }
                }
            });
            if conflict {
                return Err(Error::conflict("Key 已存在同名映射"));
            }
            if affected {
                channels::selections::visit_ids(ids, |id| edits.push(id))?;
            }
            Ok(())
        },
    )?;
    for ids in edits.chunks(128) {
        for row in rows(
            c,
            "SELECT id,channel,meta FROM accounts WHERE id IN (SELECT CAST(value AS BIGINT) FROM json_each(?))",
            [json!(ids).to_string()],
        )? {
            let channel = text(&row["channel"]);
            let mut meta = pool::account_meta(&row["meta"]);
            if !meta["shared_by"].is_null() {
                if matches!(action, Mapping::Save(..)) {
                    return Err(Error::conflict("共享 Key 只可使用已验证的原型号，不能改名"));
                }
                continue;
            }
            if reset.contains(channel) {
                continue;
            }
            let Some(map) = meta["model_routes"].as_object_mut() else {
                continue;
            };
            match action {
                Mapping::Remove(names) => {
                    map.retain(|name, _| !names.contains(name.as_str()));
                }
                Mapping::Save(old, name) => {
                    let Some(dest) = map.remove(old) else {
                        continue;
                    };
                    map.insert(name.to_owned(), dest);
                }
            }
            c.execute(
                "UPDATE accounts SET meta=?,updated_at=? WHERE id=?",
                params![meta.to_string(), now(), int(&row["id"])],
            )?;
        }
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
        if !api_fields::has(names, model) && keys::matches_name(names, model) {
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
    action: Mapping<'_>,
    old: &Value,
    edits: &[Value],
) -> Result<(Vec<i64>, Vec<String>)> {
    let mut updates = BTreeMap::new();
    for edit in edits {
        let id = api_fields::record_id(&edit["id"]).ok_or_else(|| Error::bad("请检查分组授权"))?;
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
        let mut names = api_fields::list_values(current)?;
        match action {
            Mapping::Remove(ids) => names.retain(|name| !ids.contains(name.as_str())),
            Mapping::Save(from, name) => {
                let was_allowed = !channels::excluded(&old["excluded_groups"], &group);
                let listed = api_fields::has(current, from);
                let change = updates.remove(&id);
                if name != from || change.is_some() {
                    names.retain(|v| v != from);
                }
                // Preserve explicit model pauses on rename. Legacy names are
                // metadata only and cannot authorize an unbound account.
                let allowed = change.unwrap_or(was_allowed);
                if allowed
                    && (listed || change.is_some())
                    && !keys::matches_name(&json!(names), name)
                {
                    names.push(name.to_owned());
                }
                if !allowed {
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
            .rules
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
    let aid = api_fields::record_id(&b["account_id"]).unwrap_or(0);
    let add = b["allowed"]
        .as_bool()
        .ok_or_else(|| Error::bad("请选择是否映射此模型"))?;
    write(c, |tx| {
        let row = one(
            tx,
            "SELECT channel,meta,secret FROM accounts WHERE id=? AND json_type(secret,'$.api_key')='text'",
            [aid],
        )?;
        let channels = channels::load(tx)?;
        let old = channels::policies(tx)?[name].clone();
        if old["deleted"] == true
            || (old.is_null()
                && !channels
                    .iter()
                    .any(|ch| api_fields::has(&ch["models"], name)))
        {
            return Err(Error::conflict("型号不存在，请刷新或先新增模型"));
        }
        let ch = channels
            .iter()
            .find(|ch| ch["name"] == row["channel"] && editable(ch))
            .ok_or_else(|| Error::conflict("此 Key 未绑定对应渠道"))?;
        let mut meta = pool::account_meta(&row["meta"]);
        if !pool::supports_account_edits(&decode(&row["secret"], Value::Null))
            || !meta["shared_by"].is_null()
            || (b.get("channel").is_some() && b["channel"] != row["channel"])
            || !matches_binding_version(tx, name, &b["version"], true, None)?
            || b["expected_model_routes"] != meta["model_routes"]
        {
            return Err(Error::conflict("Key 或模型已变化，请重新读取"));
        }
        if !api_fields::has(&ch["models"], name) {
            return Err(Error::bad("请先在渠道中绑定该模型"));
        }
        let dest = upstream(ch, name);
        if b.get("upstream").is_some_and(|v| v != dest) {
            return Err(Error::bad("上游 ID 须与渠道映射一致"));
        }
        if channels::key_target(ch, &meta["model_routes"], name).is_some() == add {
            return Err(Error::conflict("Key 映射已变化，请刷新"));
        }
        // Freeze inherited defaults once, but leave unrelated historical
        // selections intact when editing just one model on an explicit Key.
        if meta["model_routes"].is_null() {
            let routes = channels::selected_routes(ch, &Value::Null);
            meta.as_object_mut()
                .ok_or_else(Error::internal)?
                .insert("model_routes".into(), routes);
        }
        let map = meta["model_routes"]
            .as_object_mut()
            .ok_or_else(Error::internal)?;
        if add {
            pool::check_key_target(tx, text(&row["channel"]), name, dest)?;
            map.insert(name.to_owned(), json!(dest));
            channels::check_public_models(map.keys().map(String::as_str))?;
        } else {
            // An explicit opt-out of the last mapping must never enable inherited defaults.
            map.remove(name);
        }
        tx.execute(
            "UPDATE accounts SET meta=?,updated_at=? WHERE id=?",
            params![meta.to_string(), now(), aid],
        )?;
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

pub(crate) fn remove(c: &Connection, b: &Value, uid: i64) -> Result<Value> {
    if !changes(b, "route_changes")?.is_empty() || !changes(b, "group_changes")?.is_empty() {
        return Err(Error::bad("删除时不能同时修改绑定"));
    }
    let mut names = BTreeSet::new();
    let batch = b.get("models").is_some();
    if batch {
        let ids = changes(b, "models")?;
        if ids.is_empty() || b.get("model").is_some() || b.get("confirm").is_some() {
            return Err(Error::bad("请选择要删除的模型"));
        }
        for id in ids {
            let name = text(id);
            if !channels::valid_model(name) || !names.insert(name) {
                return Err(Error::bad("模型 ID 无效或重复"));
            }
        }
    } else {
        let name = required(b, "model")?;
        if !channels::valid_model(name)
            || !b["revision"].is_i64()
            || b.get("confirm").is_some_and(|v| v != name)
        {
            return Err(Error::bad("请检查模型 ID 和版本"));
        }
        names.insert(name);
    }
    write(c, |tx| {
        let rules = channels::policies(tx)?;
        let channels = channels::load(tx)?;
        for &name in &names {
            if rules[name]["deleted"] == true
                || (rules[name].is_null()
                    && !channels
                        .iter()
                        .any(|ch| api_fields::has(&ch["models"], name)))
            {
                return Err(Error::conflict("模型已删除或改名，请刷新"));
            }
        }
        if batch {
            if b["version"]
                != delete_version(tx, &groups(tx)?, &rules, &pricing::list(tx)?, &channels)?
            {
                return Err(Error::conflict("模型、绑定或定价已变化，请重新选择"));
            }
        } else {
            let name = text(&b["model"]).trim();
            if int(&rules[name]["revision"]) != int(&b["revision"])
                || b["version"] != bindings(tx, name)?["version"]
            {
                return Err(Error::conflict("模型或绑定已变化，请刷新"));
            }
        }
        let action = Mapping::Remove(&names);
        routes(tx, &channels, action, &[])?;
        grants(tx, action, &Value::Null, &[])?;
        for (id, p) in rules.as_object().unwrap() {
            if !names.contains(id.as_str()) && names.contains(text(&p["replacement"])) {
                replace_reference(tx, uid, id, p, None)?;
            }
        }
        let mut revision = 0;
        for &name in &names {
            revision = retire(tx, uid, name, &rules[name])?;
        }
        Ok(json!({"ok":true,"deleted":names.len(),"revision":revision}))
    })
}

fn replace_reference(
    tx: &Connection,
    uid: i64,
    id: &str,
    p: &Value,
    target: Option<&str>,
) -> Result<()> {
    let mut next = p.clone();
    next["replacement"] = json!(target);
    next.as_object_mut().unwrap().remove("revision");
    next.as_object_mut().unwrap().remove("changes");
    record(tx, id, uid, p, Some(&next))?;
    Ok(())
}

fn retire(tx: &Connection, uid: i64, name: &str, old: &Value) -> Result<i64> {
    if old.is_null() {
        record(tx, name, uid, &json!({"model":name}), None)
    } else {
        record(tx, name, uid, old, None)
    }
}

pub(crate) fn change(c: &Connection, cx: &Call, uid: i64) -> Result<Value> {
    let b = &cx.body;
    let name = required(b, "model")?;
    let creating = cx.method == "POST";
    let from = if cx.method == "PUT" && b.get("original_model").is_some() {
        required(b, "original_model")?
    } else {
        name
    };
    let rename = from != name;
    let route_edits = changes(b, "route_changes")?;
    let group_edits = changes(b, "group_changes")?;
    let pricing_change = b.get("pricing_change");
    if pricing_change.is_some() && b.get("official_binding").is_some() {
        return Err(Error::bad("请勿同时提交模型定价与独立官方价绑定"));
    }
    if !channels::valid_model(from) || !channels::valid_model(name) || !b["revision"].is_i64() {
        return Err(Error::bad("请检查模型 ID 和版本"));
    }
    write(c, |tx| {
        let rules = channels::policies(tx)?;
        let channels = channels::load(tx)?;
        let catalog = model_names(&rules, &channels);
        let exists = |id: &str| catalog.clone().any(|m| m == id);
        if (rename || creating) && exists(name) {
            return Err(Error::conflict("模型 ID 已存在，请直接编辑"));
        }
        if !creating && b.get("original_model").is_some() && !exists(from) {
            return Err(Error::conflict("模型已删除或改名，请刷新"));
        }
        let old = if creating { &Value::Null } else { &rules[from] };
        if int(&old["revision"]) != int(&b["revision"]) || old["deleted"] == true {
            return Err(Error::conflict("模型已变更，请刷新"));
        }
        if (rename
            || !route_edits.is_empty()
            || !group_edits.is_empty()
            || pricing_change.is_some()
            || b.get("version").is_some())
            && !matches_binding_version(
                tx,
                if creating { "" } else { from },
                &b["version"],
                !creating && !rename && route_edits.is_empty() && group_edits.is_empty(),
                pricing_change,
            )?
        {
            return Err(Error::conflict(
                "渠道、Key、授权或定价已变化，请重新打开模型",
            ));
        }
        if channels.iter().any(|ch| ch["name"] == name) {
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
            pricing::rename_links(tx, uid, from, name)?;
        }
        let action = Mapping::Save(from, name);
        routes(tx, &channels, action, route_edits)?;
        let (excluded, mut summary) = grants(tx, action, old, group_edits)?;
        if let Some(binding) = b.get("official_binding") {
            pricing::official::apply_global(tx, uid, name, binding)?;
            summary.push(format!("绑定官方定价 {}", text(&binding["official_model"])));
        }
        if let Some(change) = pricing_change {
            let updated = pricing::save_model_prices(
                tx,
                uid,
                name,
                change,
                catalog.filter(|id| *id != from && rules[*id]["deleted"] != true),
            )?;
            summary.push(format!("更新 {updated} 个模型的定价"));
        }
        if rename {
            for (id, p) in rules.as_object().unwrap() {
                if p["replacement"] == from {
                    replace_reference(tx, uid, id, p, Some(name))?;
                }
            }
            retire(tx, uid, from, old)?;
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
        if api_fields::list_values(&next["disabled_channels"])?
            .iter()
            .any(|n| {
                !current
                    .iter()
                    .any(|ch| ch["name"] == *n && api_fields::has(&ch["models"], name))
            })
        {
            return Err(Error::bad("暂停的渠道未绑定此模型"));
        }
        if let Some(repl) = next["replacement"].as_str()
            && (repl == name
                || b["published"] == true
                || !current.iter().any(|ch| {
                    api_fields::has(&ch["models"], repl)
                        && !api_fields::has(&ch["paused_models"], repl)
                }))
        {
            return Err(Error::bad("替代模型应已上架且绑定渠道"));
        }
        Ok(json!({"ok":true,"revision":id}))
    })
}

#[cfg(test)]
mod model_price_tests {
    use super::*;

    fn request(body: Value) -> Call {
        Call {
            method: if body.get("original_model").is_some() {
                "PUT"
            } else {
                "POST"
            }
            .into(),
            path: "/api/admin/models".into(),
            q: Default::default(),
            headers: Default::default(),
            ip: [127, 0, 0, 1].into(),
            body,
            models: vec![],
            session_uid: None,
            audio: None,
            image_edit: None,
            upstream_ws: None,
        }
    }

    #[test]
    fn model_and_exact_prices_share_the_snapshot_and_transaction() -> Result<()> {
        let c = Connection::open_in_memory()?;
        c.execute_batch(include_str!("../schema.sql"))?;
        let group = 9_007_199_254_740_993_i64;
        c.execute("INSERT INTO groups(id,name) VALUES (?,'test')", [group])?;
        record(
            &c,
            "second",
            1,
            &Value::Null,
            Some(&json!({"published":true})),
        )?;
        c.execute(
            "INSERT INTO model_pricing(model_pattern,input_price) VALUES ('s*',1)",
            [],
        )?;
        let fresh = bindings(&c, "")?;
        let mut body = json!({"model":"first","revision":0,"published":true,"version":fresh["version"],
            "pricing_change":{"version":fresh["pricing_version"],"models":["first","second"],"rule":{
                "model_pattern":"first","group_id":group.to_string(),"billing_mode":"token","input_price":2,"output_price":4}}});
        let rev = change(&c, &request(body.clone()), 2)?["revision"].clone();
        let book = pricing::list(&c)?;
        assert_eq!(book.rules.len(), 3);
        assert_eq!(
            num(&pricing::rate(&c, &book, "second", 1)?["input_price"]),
            1.
        );
        for model in ["first", "second"] {
            assert_eq!(
                num(&pricing::rate(&c, &book, model, group)?["input_price"]),
                2.
            );
        }
        let snapshot = bindings(&c, "first")?;
        body["revision"] = rev;
        body["original_model"] = json!("first");
        body["version"] = snapshot["details_version"].clone();
        body["pricing_change"]["version"] = snapshot["pricing_version"].clone();
        body["pricing_change"]["rule"]["input_price"] = json!(5);
        // Only the second model changed. The edited model's version is still current.
        c.execute(
            "UPDATE model_pricing SET input_price=10 WHERE model_pattern='second'",
            [],
        )?;
        assert_eq!(bindings(&c, "first")?["details_version"], body["version"]);
        assert_eq!(
            change(&c, &request(body.clone()), 2).unwrap_err().0,
            StatusCode::CONFLICT
        );
        let current = bindings(&c, "first")?;
        let before = scalar(&c, "SELECT count(*) FROM catalog_changes", [])?;
        body["model"] = json!("renamed");
        body["version"] = current["version"].clone();
        body["pricing_change"]["version"] = current["pricing_version"].clone();
        body["pricing_change"]["models"][0] = json!("renamed");
        body["pricing_change"]["rule"]["model_pattern"] = json!("renamed");
        // Reference validation happens after both price writes and the rename.
        body["replacement"] = json!("missing");
        assert_eq!(
            change(&c, &request(body.clone()), 2).unwrap_err().0,
            StatusCode::BAD_REQUEST
        );
        assert_eq!(
            scalar(&c, "SELECT count(*) FROM catalog_changes", [])?,
            before
        );
        assert_eq!(
            bindings(&c, "first")?["pricing_version"],
            current["pricing_version"]
        );
        body["replacement"] = Value::Null;
        change(&c, &request(body), 2)?;
        let final_prices = pricing::list(&c)?;
        assert!(exact_prices(&c, "first")?.is_empty());
        assert_eq!(final_prices.rules.len(), 3);
        for model in ["renamed", "second"] {
            assert_eq!(
                num(&pricing::rate(&c, &final_prices, model, group)?["input_price"]),
                5.
            );
        }
        Ok(())
    }

    #[test]
    fn editing_an_alias_requires_detachment_and_never_overwrites_its_source() -> Result<()> {
        let c = Connection::open_in_memory()?;
        c.execute_batch(include_str!("../schema.sql"))?;
        for model in ["alias", "source"] {
            record(&c, model, 1, &Value::Null, Some(&json!({"published":true})))?;
        }
        c.execute(
            "INSERT INTO model_pricing(model_pattern,input_price) VALUES ('source',7)",
            [],
        )?;
        c.execute("INSERT INTO catalog_changes(kind,target,actor_id,after_json,created_at) VALUES('price_link','alias',1,'\"source\"',1)",[])?;
        let edit = |model: &str| -> Result<Value> {
            let snapshot = bindings(&c, model)?;
            Ok(
                json!({"model":model,"original_model":model,"published":true,"revision":snapshot["revision"],
                "version":snapshot["details_version"],"pricing_change":{"version":snapshot["pricing_version"],
                "models":[model],"rule":{"model_pattern":model,"billing_mode":"token","input_price":4,"output_price":8}}}),
            )
        };
        assert_eq!(
            change(&c, &request(edit("source")?), 1).unwrap_err().0,
            StatusCode::CONFLICT
        );
        let mut body = edit("alias")?;
        assert_eq!(
            change(&c, &request(body.clone()), 1).unwrap_err().0,
            StatusCode::CONFLICT
        );
        body["pricing_change"]["rule"]["use_own_price"] = json!(true);
        change(&c, &request(body), 1)?;
        let book = pricing::list(&c)?;
        assert!(book.links.is_empty());
        assert_eq!(
            num(&pricing::rate(&c, &book, "alias", 1)?["input_price"]),
            4.
        );
        assert_eq!(
            num(&pricing::rate(&c, &book, "source", 1)?["input_price"]),
            7.
        );
        Ok(())
    }
}
