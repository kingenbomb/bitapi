use crate::storage::Connection;
use crate::{db::*, *};
use rusqlite::params;
use std::{cmp::Reverse, collections::BTreeMap};
pub(crate) mod admin;
mod order;
pub(crate) use order::reorder;

fn model_names<'a>(
    rules: &'a Value,
    channels: &'a [Value],
) -> impl Iterator<Item = &'a str> + Clone {
    rules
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
        }))
}

pub fn groups(c: &Connection) -> Result<Vec<Value>> {
    let mut all = rows(c, "SELECT * FROM groups ORDER BY id", [])?;
    for g in &mut all {
        g["supported_models"] = decode(&g["supported_models"], json!([]));
    }
    Ok(all)
}
pub fn info(g: &Value) -> Value {
    json!({"id":g["id"],"name":g["name"],"policy":g["billing_policy"],"rate_multiplier":g["rate_multiplier"]})
}
pub(crate) fn admin_info(g: &Value) -> Value {
    let mut row = info(g);
    api_fields::preserve_large_ids(&mut row, &["id"]);
    row
}
// Reuse the same channel/account scope, publishing policies and price book
// across all the groups shown together in the plaza.
struct CatalogData {
    channels: Vec<Value>,
    scoped: pool::ModelAccess,
    policies: Value,
    prices: pricing::PriceBook,
}
impl CatalogData {
    fn load(tx: &Connection) -> Result<Self> {
        let (channels, access) = pool::ModelAccess::snapshot(tx)?;
        Ok(Self {
            channels,
            scoped: access,
            policies: channels::policies(tx)?,
            prices: pricing::list(tx)?,
        })
    }
}
pub fn inventory(c: &Connection, gid: i64, admin: bool) -> Result<Value> {
    read_snapshot(c, |tx| {
        inventory_in(tx, gid, admin, &groups(tx)?, &CatalogData::load(tx)?)
    })
}
fn inventory_in(
    c: &Connection,
    gid: i64,
    admin: bool,
    groups: &[Value],
    data: &CatalogData,
) -> Result<Value> {
    let CatalogData {
        channels,
        scoped,
        policies,
        prices,
    } = data;
    let g = groups
        .iter()
        .find(|r| {
            if gid == 0 {
                r["is_default"] == 1
            } else {
                r["id"] == gid
            }
        })
        .ok_or_else(Error::missing)?;
    let mut routes: BTreeMap<String, Vec<Value>> = BTreeMap::new();
    for name in policies.as_object().unwrap().keys() {
        if policies[name]["deleted"] != true {
            routes.entry(name.clone()).or_default();
        }
    }
    let delete_version = if admin {
        Some(admin::delete_version(
            c, groups, policies, prices, channels,
        )?)
    } else {
        None
    };
    // Tie the displayed date to this exact model revision, not the selected
    // group's price, a followed rule, or a change to an upstream account.
    let mut updated = BTreeMap::new();
    if admin {
        let revisions: Vec<_> = routes
            .keys()
            .filter_map(|name| policies[name]["revision"].as_i64())
            .collect();
        if !revisions.is_empty() {
            for row in rows(
                c,
                "SELECT id,created_at FROM catalog_changes WHERE kind='model' AND id IN (SELECT CAST(value AS BIGINT) FROM json_each(?))",
                [json!(revisions).to_string()],
            )? {
                updated.insert(int(&row["id"]), row["created_at"].clone());
            }
        }
    }
    for ch in channels {
        for name in api_fields::list_values(&ch["models"])? {
            let online = ch["disabled"] == false;
            let active = online
                && !api_fields::has(&ch["paused_models"], &name)
                && scoped.allows(g, text(&ch["name"]), &name);
            routes.entry(name.clone()).or_default().push(json!({"name":ch["name"],"online":online,"active":active,
                "shared_key":int(&ch["shared_key"])!=0,"priority":ch["priority"],"weight":ch["weight"],"chat":channels::chat_model(ch,&name),"kind":channels::model_kind(ch,&name)}));
        }
    }
    let mut models = Vec::new();
    for (name, mut r) in routes {
        r.sort_by_key(|a| Reverse((int(&a["priority"]), int(&a["weight"]))));
        let mut item = json!({"title":"","provider":"","description":"","featured":false,"display_order":0,
            "published":true,"replacement":null,"disabled_channels":[],"revision":0});
        if let Some(p) = policies[&name].as_object() {
            item.as_object_mut().unwrap().extend(p.clone());
        }
        let authorized = |grp: &Value| {
            grp["status"] == "active" && !channels::excluded(&item["excluded_groups"], grp)
        };
        let visible_groups = if admin {
            groups
        } else {
            std::slice::from_ref(g)
        };
        let allowed: Vec<_> = visible_groups
            .iter()
            .filter(|grp| {
                authorized(grp)
                    && r.iter()
                        .any(|route| scoped.allows(grp, text(&route["name"]), &name))
            })
            .map(|v| int(&v["id"]))
            .collect();
        let price = pricing::rate(c, prices, &name, int(&g["id"]))?;
        let state = if item["published"] == false {
            "hidden"
        } else if r.is_empty() {
            "unbound"
        } else if !authorized(g) {
            "denied"
        } else if !r.iter().any(|x| x["active"] == true) {
            "offline"
        } else if price.is_null() {
            "unpriced"
        } else {
            "listed"
        };
        if admin && state == "offline" && !allowed.contains(&int(&g["id"])) {
            item["account_issue"] = if r.iter().all(|x| scoped.all_pending(text(&x["name"]))) {
                json!("pending")
            } else {
                json!("scope")
            };
        }
        item["model"] = json!(name);
        item["state"] = json!(state);
        item["routes"] = Value::Array(r);
        item["price"] = price;
        if admin {
            item["updated_at"] = updated
                .remove(&int(&item["revision"]))
                .unwrap_or(Value::Null);
            item["pricing_model"] = json!(prices.links.get(&name));
        }
        item["allowed_groups"] = json!(allowed);
        if admin {
            api_fields::preserve_large_ids(&mut item, &["allowed_groups", "excluded_groups"]);
            api_fields::preserve_large_ids(&mut item["price"], &["id", "group_id"]);
        }
        models.push(item);
    }
    models.sort_by_key(|m| Reverse((m["featured"] == true, int(&m["display_order"]))));
    let describe = if admin { admin_info } else { info };
    let mut result = json!({"models":models,"group":describe(g),
        "groups":groups.iter().map(describe).collect::<Vec<_>>(),"delete_version":delete_version});
    if admin {
        result["pricing_version"] = json!(prices.version());
    }
    Ok(result)
}
fn policy(b: &Value) -> Result<Value> {
    let name = required(b, "model")?;
    if !channels::valid_model(name)
        || !b["published"].is_boolean()
        || !b["revision"].is_i64()
        || !(0..=99999).contains(&int(&b["display_order"]))
    {
        return Err(Error::bad("请检查发布参数"));
    }
    let disabled = api_fields::list_values(&b["disabled_channels"])?;
    let mut next = json!({"published":b["published"],"replacement":b["replacement"],"featured":b["featured"]==true,"display_order":int(&b["display_order"]),"disabled_channels":disabled});
    for (k, n) in [("title", 100), ("provider", 60), ("description", 500)] {
        let s = text(&b[k]).trim();
        if s.chars().count() > n {
            return Err(Error::bad("内容过长"));
        }
        next[k] = json!(s);
    }
    Ok(next)
}
pub fn price_access(flags: &Value, guest: bool) -> &'static str {
    if flags["model_prices"] != true {
        "hidden"
    } else if guest && flags["prices_login"] == true {
        "login"
    } else {
        "visible"
    }
}
fn catalog_access(c: &Connection, guest: bool) -> Result<&'static str> {
    let flags = &site::published(c)?["features"];
    if guest && flags["public_models"] != true {
        return Err(Error::unauthorized());
    }
    Ok(price_access(flags, guest))
}
// The playground and estimates without an explicit plaza group use the
// effective account or key group, which may be private.
fn customer_catalog(
    c: &Connection,
    u: &Value,
    team: Option<&wallet::Identity>,
) -> Result<(Value, &'static str)> {
    let guest = u.is_null();
    let access = catalog_access(c, guest)?;
    let effective = if let Some(id) = team {
        id.group.clone()
    } else if guest {
        one(
            c,
            "SELECT id,rate_multiplier FROM groups WHERE status='active' AND key_access='public' ORDER BY is_default DESC,id LIMIT 1",
            [],
        )?
    } else {
        keys::effective_group(c, u)?
    };
    // A missing group must not use inventory's administrator default.
    let Some(gid) = effective["id"].as_i64() else {
        return Ok((json!({"models":[],"group":null}), access));
    };
    let mut inv = inventory(c, gid, false)?;
    if access == "visible" {
        inv["group"]["base_rate_multiplier"] = inv["group"]["rate_multiplier"].clone();
    }
    inv["group"]["rate_multiplier"] = effective["rate_multiplier"].clone();
    if !guest && effective["status"] == "active" {
        inv["group"]["plaza_notice"] = plaza_notice(c, gid)?;
    }
    Ok((inv, access))
}

struct CatalogView {
    guest: bool,
    access: &'static str,
    at: i64,
    options: Value,
    state: Option<Arc<Value>>,
}
impl CatalogView {
    fn load(app: &App, tx: &Connection, guest: bool, access: &'static str) -> Result<Self> {
        let options = monitor::config(tx)?;
        let show = options["visible"] == true && (!guest || options["public"] == true);
        let state = show
            .then(|| monitor::market(app, tx, &options))
            .transpose()?;
        Ok(Self {
            guest,
            access,
            at: now(),
            options,
            state,
        })
    }
}

pub fn public(
    app: &App,
    c: &Connection,
    u: &Value,
    team: Option<&wallet::Identity>,
    previous: &str,
) -> Result<Value> {
    let (inv, view) = read_snapshot(c, |tx| {
        let (inv, access) = customer_catalog(tx, u, team)?;
        Ok((inv, CatalogView::load(app, tx, u.is_null(), access)?))
    })?;
    catalog_page(&inv, &view, team, previous)
}

fn catalog_page(
    inv: &Value,
    view: &CatalogView,
    team: Option<&wallet::Identity>,
    previous: &str,
) -> Result<Value> {
    let CatalogView {
        guest,
        access,
        at,
        ref options,
        ref state,
    } = *view;
    let show = state.is_some();
    let mut data = vec![];
    for m in inv["models"].as_array().unwrap() {
        if m["state"] != "listed" {
            continue;
        }
        if team.is_some_and(|id| !id.allows(text(&m["model"]))) {
            continue;
        }
        let routes = m["routes"].as_array().unwrap();
        let active = routes.iter().filter(|r| r["active"] == true);
        let chat = active.clone().any(|r| r["chat"] == true);
        let shared = active.clone().any(|r| r["shared_key"] == true);
        let first = active.clone().next().ok_or_else(Error::internal)?;
        // Expose only public identifiers, never routing order, weights or account data.
        let channels: std::collections::BTreeSet<_> = active
            .map(|route| {
                let name = text(&route["name"]);
                edition::current()
                    .channels
                    .map_or(name, |ext| ext.catalog_name(name))
            })
            .collect();
        let mut d = json!({
            "model":m["model"], "channels":channels, "chat":chat, "variants":[],
            "shared_key":shared, "kind":first["kind"]
        });
        if let Some(v) = state {
            d["status"] = v[text(&m["model"])].clone();
            monitor::annotate_interval(&mut d["status"], options, text(&m["model"]), at);
        }
        for k in [
            "title",
            "description",
            "provider",
            "featured",
            "display_order",
        ] {
            d[k] = m[k].clone();
        }
        if access == "visible" {
            for k in [
                "billing_mode",
                "input_price",
                "output_price",
                "cache_read_price",
                "cache_write_price",
                "per_request_price",
                "long_threshold",
                "long_input_price",
                "long_output_price",
                "long_cache_read_price",
                "long_cache_write_price",
                "price_rules",
            ] {
                d[k] = m["price"][k].clone();
            }
            d["price_source"] = m["price"]["source"].clone();
            if d["price_rules"]["windows"]
                .as_array()
                .is_some_and(|windows| !windows.is_empty())
            {
                // Keep list prices unchanged for existing callers. Use the same
                // calendar, cutoffs and timezone as a request made at this instant.
                let frozen = pricing::freeze(m["price"].clone(), &Value::Null, at, "");
                let dims = &frozen["_dimensions"];
                d["time_multiplier"] = json!(dims["time_multiplier"].as_f64().unwrap_or(1.));
                d["time_window"] = dims["time_window"].clone();
            }
        }
        data.push(d);
    }
    let g = &inv["group"];
    let replacement = inv["models"]
        .as_array()
        .into_iter()
        .flatten()
        .find(|m| {
            m["model"] == previous
                && team.is_none_or(|key| key.allows(previous))
                && m["allowed_groups"]
                    .as_array()
                    .is_some_and(|groups| groups.contains(&g["id"]))
        })
        .and_then(|m| m["replacement"].as_str())
        .filter(|candidate| data.iter().any(|m| m["model"] == *candidate));
    let mut page = json!({"data":data,"replacement":replacement,"guest":guest,"price_access":access,"show_status":show,"status_days":options["days"],
        "status_through":calendar::date(at),"group":g["name"],"group_description":g["description"],
        "plaza_notice":g["plaza_notice"],"price_as_of":at,"policy":g["policy"],"rate_multiplier":g["rate_multiplier"]});
    if access == "visible" {
        page["base_rate_multiplier"] = g["base_rate_multiplier"].clone();
    }
    Ok(page)
}

// Start with groups, not model routes: an empty public group is still a line.
// Load settings once for the whole selection. Never return these raw rows.
fn public_groups(c: &Connection, u: &Value, gid: Option<i64>) -> Result<Vec<Value>> {
    rows(
        c,
        "SELECT g.id,g.name,g.status,g.billing_policy,g.rate_multiplier,
                l.value line_json,n.value notice_json,r.value rates_json
         FROM groups g
         LEFT JOIN settings l ON l.key='group_plaza_line:'||g.id
         LEFT JOIN settings n ON n.key='group_plaza_notice:'||g.id AND CAST(?2 AS INTEGER)=1
         LEFT JOIN settings r ON r.key='group_user_rates:'||g.id AND CAST(?2 AS INTEGER)=1
         WHERE g.status='active' AND g.key_access='public'
           AND (CAST(?1 AS BIGINT) IS NULL OR g.id=?1)
         ORDER BY g.is_default DESC,g.id",
        params![gid, i64::from(!u.is_null())],
    )
}

fn public_inventory(
    c: &Connection,
    data: &CatalogData,
    g: &Value,
    u: &Value,
    access: &str,
) -> Result<Value> {
    let mut inv = inventory_in(c, int(&g["id"]), false, std::slice::from_ref(g), data)?;
    let group = &mut inv["group"];
    if access == "visible" {
        group["base_rate_multiplier"] = g["rate_multiplier"].clone();
        if let Some(raw) = g["rates_json"].as_str() {
            let rates: Value = serde_json::from_str(raw).map_err(|_| Error::internal())?;
            if let Some(rate) = rates.get(int(&u["id"]).to_string()) {
                group["rate_multiplier"] = rate.clone();
            }
        }
    }
    if !u.is_null() {
        group["plaza_notice"] = decode(&g["notice_json"], json!(""));
    }
    Ok(inv)
}

pub(crate) fn plaza(app: &App, c: &Connection, u: &Value) -> Result<Value> {
    read_snapshot(c, |tx| {
        let guest = u.is_null();
        let access = catalog_access(tx, guest)?;
        let view = CatalogView::load(app, tx, guest, access)?;
        let data = CatalogData::load(tx)?;
        let mut groups = Vec::new();
        for g in public_groups(tx, u, None)? {
            let inv = public_inventory(tx, &data, &g, u, access)?;
            let mut page = catalog_page(&inv, &view, None, "")?;
            page["group_id"] = g["id"].clone();
            api_fields::preserve_large_ids(&mut page, &["group_id"]);
            page["plaza_line"] = decode(&g["line_json"], json!(""));
            if access != "visible" {
                page.as_object_mut().unwrap().remove("rate_multiplier");
            }
            groups.push(page);
        }
        Ok(
            json!({"groups":groups, "guest":guest, "price_access":access,
            "show_status":view.state.is_some(), "price_as_of":view.at}),
        )
    })
}

pub fn media(c: &Connection, u: &Value) -> Result<Vec<Value>> {
    read_snapshot(c, |tx| media_in(tx, u))
}
fn media_in(c: &Connection, u: &Value) -> Result<Vec<Value>> {
    if site::published(c)?["features"]["media"] != true {
        return Err(Error::forbidden("媒体体验已关闭"));
    }
    let g = keys::effective_group(c, u)?;
    let Some(gid) = g["id"].as_i64() else {
        return Ok(vec![]);
    };
    let data = CatalogData::load(c)?;
    let inv = inventory_in(c, gid, false, &groups(c)?, &data)?;
    let specs_by_channel: BTreeMap<_, _> = data
        .channels
        .iter()
        .map(|ch| (text(&ch["name"]), &ch["video_specs"]))
        .collect();
    let mut items = vec![];
    for m in inv["models"].as_array().unwrap() {
        if m["state"] != "listed" {
            continue;
        }
        for kind in ["image", "speech", "video"] {
            let mut specs = std::collections::BTreeSet::new();
            let mut active = false;
            for r in m["routes"]
                .as_array()
                .unwrap()
                .iter()
                .filter(|r| r["active"] == true && r["kind"] == kind)
            {
                active = true;
                if let Some(values) = specs_by_channel.get(text(&r["name"])) {
                    specs.extend(api_fields::list_values(values)?);
                }
            }
            if !active {
                continue;
            }
            let mut item = json!({"kind":kind,"model":m["model"],"title":m["title"],"group":g["name"],"policy":g["billing_policy"],
                "multiplier":g["rate_multiplier"],"video_specs":specs,"max_n":if kind=="speech"{1}else{4},
                "formats":if kind=="image"{json!(["png","jpeg","webp"])}else{json!([])}});
            for k in [
                "billing_mode",
                "per_request_price",
                "input_price",
                "output_price",
                "cache_read_price",
                "price_rules",
            ] {
                item[k] = m["price"][k].clone();
            }
            items.push(item);
        }
    }
    Ok(items)
}
pub fn estimate(_app: &App, c: &Connection, u: &Value, b: &Value) -> Result<Value> {
    let (inv, access) = read_snapshot(c, |tx| {
        let Some(id) = b.get("group_id") else {
            return customer_catalog(tx, u, None);
        };
        let access = catalog_access(tx, u.is_null())?;
        let id = api_fields::record_id(id)
            .filter(|id| *id > 0)
            .ok_or_else(|| Error::bad("请选择有效的公开分组"))?;
        let group = public_groups(tx, u, Some(id))?
            .pop()
            .ok_or_else(Error::missing)?;
        Ok((
            public_inventory(tx, &CatalogData::load(tx)?, &group, u, access)?,
            access,
        ))
    })?;
    if access != "visible" {
        return Err(Error::forbidden("当前无法查看广场价格"));
    }
    let names = api_fields::list_values(&b["models"])?;
    if !(1..=3).contains(&names.len()) {
        return Err(Error::bad("请选择一至三个模型"));
    }
    let mut results = vec![];
    let g = &inv["group"];
    let at = now();
    let usage = pricing::sample(b)?;
    for name in names {
        let model = inv["models"]
            .as_array()
            .unwrap()
            .iter()
            .find(|v| v["model"] == name && v["state"] == "listed")
            .ok_or_else(Error::missing)?;
        let frozen = pricing::freeze(
            model["price"].clone(),
            &json!({"size":b["size"],"reasoning_effort":b["effort"]}),
            at,
            "",
        );
        let (cost, amount, snap) = pricing::cost(&frozen, usage, num(&g["rate_multiplier"]))?;
        results.push(json!({"model":name,"tier":snap["tier"],"mode":snap["mode"],"cost":cost,"amount":amount,"debit":if g["policy"]=="balance"{amount}else{0.}}));
    }
    Ok(json!({"results":results,"policy":g["policy"],"group":g["name"]}))
}

#[test]
fn admin_updated_at_matches_the_current_model_revision() -> Result<()> {
    let c = Connection::open_in_memory()?;
    c.execute_batch(include_str!("schema.sql"))?;
    c.execute_batch(
        "INSERT INTO groups(id,name,key_access,is_default) VALUES (1,'open','public',1);
         INSERT INTO catalog_changes(id,kind,target,actor_id,after_json,created_at) VALUES
         (1,'model','demo',1,'{}',100),(2,'model','demo',1,'{}',200),(3,'price','demo',1,'{}',300);",
    )?;
    let inventory = inventory(&c, 1, true)?;
    let row = &inventory["models"][0];
    assert_eq!(row["model"], "demo");
    assert_eq!(row["revision"], 2);
    assert_eq!(row["updated_at"], 200);
    Ok(())
}

#[test]
fn catalog_and_estimates_never_fall_back_to_a_private_default() -> Result<()> {
    let c = Connection::open_in_memory()?;
    c.execute_batch(include_str!("schema.sql"))?;
    c.execute_batch(
        "INSERT INTO groups(id,name,key_access,is_default,rate_multiplier,key_user_ids)
         VALUES (1,'private','exclusive',1,9,'[3]'),(2,'open','public',0,2,'[]');",
    )?;
    let guest = Value::Null;
    let user = json!({"id":2,"group_id":1,"plan_group_id":1});
    let granted = json!({"id":3,"group_id":1});
    for viewer in [&guest, &user] {
        let (inv, _) = customer_catalog(&c, viewer, None)?;
        assert_eq!(inv["group"]["name"], "open");
        assert_eq!(num(&inv["group"]["rate_multiplier"]), 2.);
    }
    let (inv, _) = customer_catalog(&c, &granted, None)?;
    assert_eq!(inv["group"]["name"], "private");
    c.execute("UPDATE groups SET status='disabled' WHERE id=2", [])?;
    for viewer in [&guest, &user] {
        let (inv, _) = customer_catalog(&c, viewer, None)?;
        assert_eq!(inv["models"], json!([]));
        assert!(inv["group"].is_null());
    }
    assert!(media(&c, &user)?.is_empty());
    Ok(())
}
