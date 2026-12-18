use crate::storage::Connection;
use crate::{db::*, *};
use rusqlite::params;
use std::{cmp::Reverse, collections::BTreeMap};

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
pub fn inventory(c: &Connection, gid: i64) -> Result<Value> {
    let groups = groups(c)?;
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
    let policies = channels::policies(c)?;
    let prices = pricing::list(c)?;
    let mut routes: BTreeMap<String, Vec<Value>> = BTreeMap::new();
    for name in policies.as_object().unwrap().keys() {
        routes.entry(name.clone()).or_default();
    }
    let channels = channels::load(c)?;
    let scoped = pool::ModelAccess::load(c, &channels)?;
    for ch in channels {
        for name in keys::list_values(&ch["models"])? {
            let online = ch["disabled"] == false;
            let active = online
                && !channels::has(&ch["paused_models"], &name)
                && scoped.allows(g, text(&ch["name"]), &name);
            routes.entry(name.clone()).or_default().push(json!({"name":ch["name"],"online":online,"active":active,
                "shared_key":int(&ch["shared_key"])!=0,"priority":ch["priority"],"weight":ch["weight"],"chat":channels::chat_model(&ch,&name),"kind":channels::model_kind(&ch,&name)}));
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
        let allowed: Vec<_> = groups
            .iter()
            .filter(|grp| {
                grp["status"] == "active"
                    && keys::matches_name(&grp["supported_models"], &name)
                    && (r.is_empty()
                        || r.iter()
                            .any(|route| scoped.allows(grp, text(&route["name"]), &name)))
            })
            .map(|v| int(&v["id"]))
            .collect();
        let price = pricing::rate(c, &prices, &name, int(&g["id"]))?;
        let state = if item["published"] == false {
            "hidden"
        } else if r.is_empty() {
            "unbound"
        } else if !allowed.contains(&int(&g["id"])) {
            "denied"
        } else if !r.iter().any(|x| x["active"] == true) {
            "offline"
        } else if price.is_null() {
            "unpriced"
        } else {
            "listed"
        };
        item["model"] = json!(name);
        item["state"] = json!(state);
        item["routes"] = Value::Array(r);
        item["price"] = price;
        item["allowed_groups"] = json!(allowed);
        models.push(item);
    }
    models.sort_by_key(|m| Reverse((m["featured"] == true, int(&m["display_order"]))));
    Ok(
        json!({"models":models,"group":info(g),"groups":groups.iter().map(info).collect::<Vec<_>>()}),
    )
}
pub fn publish(c: &Connection, b: &Value, uid: i64) -> Result<Value> {
    let name = required(b, "model")?;
    if !channels::valid_model(name)
        || !b["published"].is_boolean()
        || !b["revision"].is_i64()
        || !(0..=99999).contains(&int(&b["display_order"]))
    {
        return Err(Error::bad("请检查发布参数"));
    }
    let disabled = keys::list_values(&b["disabled_channels"])?;
    let mut next = json!({"published":b["published"],"replacement":b["replacement"],"featured":b["featured"]==true,"display_order":int(&b["display_order"]),"disabled_channels":disabled});
    for (k, n) in [("title", 100), ("provider", 60), ("description", 500)] {
        let s = text(&b[k]).trim();
        if s.chars().count() > n {
            return Err(Error::bad("内容过长"));
        }
        next[k] = json!(s);
    }
    write(c, |tx| {
        let old = channels::policies(tx)?[name].clone();
        if int(&old["revision"]) != int(&b["revision"]) {
            return Err(Error::conflict("模型已变更，请刷新"));
        }
        let chs = channels::load(tx)?;
        if chs.iter().any(|ch| ch["name"] == name)
            || disabled.iter().any(|n| {
                !chs.iter()
                    .any(|ch| ch["name"] == *n && channels::has(&ch["models"], name))
            })
        {
            return Err(Error::bad("请检查模型与渠道绑定"));
        }
        if let Some(repl) = b["replacement"].as_str()
            && (repl == name
                || b["published"] == true
                || !chs.iter().any(|ch| {
                    channels::has(&ch["models"], repl) && !channels::has(&ch["paused_models"], repl)
                }))
        {
            return Err(Error::bad("替代模型应已上架且绑定渠道"));
        }
        tx.execute("INSERT INTO catalog_changes(kind,target,actor_id,before_json,after_json,created_at) VALUES('model',?,?,?,?,?)",params![name,uid,old.to_string(),next.to_string(),now()])?;
        Ok(json!({"ok":true,"revision":tx.last_insert_rowid()}))
    })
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
pub fn public(
    app: &App,
    c: &Connection,
    u: &Value,
    team: Option<&wallet::Identity>,
    previous: &str,
) -> Result<Value> {
    let guest = u.is_null();
    let flags = &portal::site(c)?["features"];
    if guest && flags["public_models"] != true {
        return Err(Error::unauthorized());
    }
    let gid = if let Some(id) = team {
        int(&id.group["id"])
    } else if guest {
        0
    } else {
        int(&group(c, u)?["id"])
    };
    let access = price_access(flags, guest);
    let inv = inventory(c, gid)?;
    let options = monitor::config(c)?;
    let show = options["visible"] == true && (!guest || options["public"] == true);
    let state = if show {
        Some(monitor::market(app, c, &options)?)
    } else {
        None
    };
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
            "shared_key":routes.iter().any(|r|r["shared_key"]==true), "kind":routes[0]["kind"]
        });
        if let Some(v) = &state {
            d["status"] = v[text(&m["model"])].clone();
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
    Ok(
        json!({"data":data,"replacement":replacement,"guest":guest,"price_access":access,"show_status":show,"status_days":options["days"],
        "status_through":reports::date(now()),"group":g["name"],"policy":g["policy"],"rate_multiplier":g["rate_multiplier"]}),
    )
}

pub fn media(c: &Connection, u: &Value) -> Result<Vec<Value>> {
    if portal::site(c)?["features"]["media"] != true {
        return Err(Error::forbidden("媒体体验已关闭"));
    }
    if portal::site(c)?["features"]["media"] != true {
        return Err(Error::forbidden("媒体生成功能已关闭"));
    }
    let g = group(c, u)?;
    let chs = channels::load(c)?;
    let mut items = vec![];
    for m in inventory(c, int(&g["id"]))?["models"].as_array().unwrap() {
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
                if let Some(ch) = chs.iter().find(|ch| ch["name"] == r["name"]) {
                    specs.extend(keys::list_values(&ch["video_specs"])?);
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
                "price_rules",
            ] {
                item[k] = m["price"][k].clone();
            }
            items.push(item);
        }
    }
    Ok(items)
}
pub fn estimate(app: &App, c: &Connection, u: &Value, b: &Value) -> Result<Value> {
    let inv = public(app, c, u, None, "")?;
    if inv["price_access"] != "visible" {
        return Err(Error::forbidden("当前无法查看广场价格"));
    }
    let names = keys::list_values(&b["models"])?;
    if !(1..=3).contains(&names.len()) {
        return Err(Error::bad("请选择一至三个模型"));
    }
    let mut results = vec![];
    let at = now();
    let usage = pricing::sample(b)?;
    for name in names {
        let model = inv["data"]
            .as_array()
            .unwrap()
            .iter()
            .find(|v| v["model"] == name)
            .ok_or_else(Error::missing)?;
        let frozen = pricing::freeze(
            model.clone(),
            &json!({"size":b["size"],"reasoning_effort":b["effort"]}),
            at,
            "",
        );
        let (cost, amount, snap) = pricing::cost(&frozen, usage, num(&inv["rate_multiplier"]))?;
        results.push(json!({"model":name,"tier":snap["tier"],"mode":snap["mode"],"cost":cost,"amount":amount,"debit":if inv["policy"]=="balance"{amount}else{0.}}));
    }
    Ok(json!({"results":results,"policy":inv["policy"],"group":inv["group"]}))
}
