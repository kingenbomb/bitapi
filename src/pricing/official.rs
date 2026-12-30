//! Official prices are opt-in templates, never a fallback for an unpriced model.
//! Keep effective rates and the binding in model_pricing so every billing path
//! reads the same snapshot. A price change updates its bindings in one transaction.
use super::*;
pub(super) mod sources;
pub(crate) mod sync;

type Catalog = BTreeMap<String, Value>;

fn digest(value: &impl serde::Serialize) -> String {
    hex::encode(Sha256::digest(serde_json::to_vec(value).expect("JSON")))
}

static DEFAULTS: LazyLock<Catalog> = LazyLock::new(|| {
    let rows: Vec<Value> =
        serde_json::from_str(include_str!("../../data/official_pricing.json")).expect("官方价格表");
    rows.into_iter()
        .map(|v| (text(&v["model_pattern"]).to_owned(), v))
        .collect()
});

// Only upgrade bindings to the original, single-rate built-in Flash template.
// Administrator versions, existing holds and settled snapshots stay untouched.
pub(super) fn upgrade_flash_binding(rules: &mut Value) {
    const FLASH: &str = "kimi-k3.2-flash";
    const ORIGINAL: &str = "39ec858c91f4df9cdde6705113d1da017654a3f1a6cafdd6cb520372980b3490";
    if rules["official_model"] == FLASH
        && rules["official_revision"] == ORIGINAL
        && rules["cache_write_1h_price"].is_null()
        && let Some(template) = DEFAULTS.get(FLASH)
    {
        rules["cache_write_1h_price"] = template["price_rules"]["cache_write_1h_price"].clone();
        rules["official_revision"] = json!(digest(template));
    }
}

fn catalog_state(c: &Connection) -> Result<(Catalog, BTreeSet<String>)> {
    let mut result = DEFAULTS.clone();
    let mut protected = BTreeSet::new();
    for row in rows(
        c,
        "SELECT target,after_json FROM catalog_changes WHERE id IN
        (SELECT max(id) FROM catalog_changes WHERE kind='official_price' GROUP BY target)",
        [],
    )? {
        let name = text(&row["target"]);
        if row["after_json"].is_null() {
            result.remove(name);
            protected.insert(name.into());
        } else {
            let value: Value =
                serde_json::from_str(text(&row["after_json"])).map_err(|_| Error::internal())?;
            // Hide legacy automatic reseller quotes without changing historic
            // events or previously materialized prices.
            if value["sync_source"] == "xingdu"
                || value["sync_source"] == "litellm"
                    && !sources::vendor_source(text(&value["provider"]), text(&value["source_url"]))
            {
                continue;
            }
            // Includes administrator edits saved before synchronization existed.
            if value["sync_source"].is_null() {
                protected.insert(name.into());
            }
            result.insert(name.into(), value);
        }
    }
    Ok((result, protected))
}

fn catalog(c: &Connection) -> Result<Catalog> {
    Ok(catalog_state(c)?.0)
}

fn record(
    c: &Connection,
    uid: i64,
    name: &str,
    before: Option<&Value>,
    next: Option<&Value>,
) -> Result<()> {
    c.execute(
        "INSERT INTO catalog_changes(kind,target,actor_id,before_json,after_json,created_at)
        VALUES('official_price',?,?,?,?,?)",
        params![
            name,
            uid,
            before.map(Value::to_string),
            next.map(Value::to_string),
            now()
        ],
    )?;
    Ok(())
}

fn materialize(c: &Connection, target: &Value, template: &Value) -> Result<Value> {
    let mut row = template.clone();
    for k in ["provider", "source_url", "sync_source"] {
        row.as_object_mut().unwrap().remove(k);
    }
    for k in ["model_pattern", "group_id", "notes"] {
        row[k] = target[k].clone();
    }
    row["price_rules"]["official_model"] = template["model_pattern"].clone();
    row["price_rules"]["official_revision"] = json!(digest(template));
    validate_fields(c, &row)
}

pub(super) fn bind(c: &Connection, target: &Value) -> Result<Value> {
    let binding = &target["price_rules"];
    let name = required(binding, "official_model")?;
    let prices = catalog(c)?;
    let template = prices
        .get(name)
        .ok_or_else(|| Error::conflict("官方价已删除，请重新选择"))?;
    if binding["official_revision"] != digest(template) {
        return Err(Error::conflict("官方价已更新，请重新选择并预览"));
    }
    materialize(c, target, template)
}

// The model editor may fill a missing global price in its own transaction.
// Replacing a price or detaching another source requires the pricing preview.
pub(crate) fn apply_global(c: &Connection, uid: i64, name: &str, binding: &Value) -> Result<()> {
    let book = list(c)?;
    if book.links.contains_key(name)
        || book.rules.iter().any(|r| {
            let pattern = text(&r["model_pattern"]);
            r["group_id"].is_null()
                && (pattern == name
                    || (crate::edition::current().legacy_prices
                        && pattern.to_lowercase() == name.to_lowercase()))
        })
    {
        return Err(Error::conflict(
            "已配置全局价或定价绑定，请在模型定价中预览并修改",
        ));
    }
    let rule = bind(c, &json!({"model_pattern":name,"price_rules":binding}))?;
    save_rule(c, &rule, uid)?;
    Ok(())
}

fn template(c: &Connection, b: &Value) -> Result<Value> {
    let name = required(b, "model_pattern")?;
    if !crate::channels::valid_model(name)
        || !b["group_id"].is_null()
        || !b["price_rules"]["official_model"].is_null()
    {
        return Err(Error::bad(
            "官方定价需要精确的模型 ID，不支持分组、通配符或嵌套绑定",
        ));
    }
    let url = text(&b["source_url"]).trim();
    if !url.is_empty()
        && !url::Url::parse(url).is_ok_and(|u| {
            u.scheme() == "https"
                && u.has_host()
                && u.username().is_empty()
                && u.password().is_none()
        })
    {
        return Err(Error::bad("来源请填写 HTTPS 网址"));
    }
    let mut row = json!({"model_pattern":name,"provider":text(&b["provider"]).trim(),
        "source_url":url,"notes":text(&b["notes"]).trim(),"billing_mode":b["billing_mode"],
        "long_threshold":b["long_threshold"],"price_rules":b["price_rules"]});
    for field in PRICES {
        row[field] = b[field].clone();
    }
    if b["follow_sync"] == true {
        row["sync_source"] = json!("pending");
    }
    validate_fields(c, &row)
}

pub(super) fn handle(c: &Connection, cx: &Call, uid: i64, path: &[&str]) -> Result<Value> {
    let b = &cx.body;
    let preview = match (cx.method.as_str(), path) {
        ("GET", []) => {
            let (prices, protected) = catalog_state(c)?;
            let book = list(c)?;
            let mut counts = BTreeMap::new();
            for rule in &book.rules {
                if let Some(n) = rule["price_rules"]["official_model"].as_str() {
                    *counts.entry(n).or_insert(0) += 1;
                }
            }
            let version = digest(&(&prices, book.version()));
            let items = prices
                .into_iter()
                .map(|(name, mut row)| {
                    row["revision"] = json!(digest(&row));
                    row["manual"] = json!(protected.contains(&name));
                    row["bound_count"] = json!(counts.get(name.as_str()).copied().unwrap_or(0));
                    row
                })
                .collect::<Vec<_>>();
            return Ok(json!({"pricing":items,"version":version,"sync":sync::status(c)?}));
        }
        ("PUT", ["schedule"]) => return sync::schedule(c, b),
        ("POST", ["preview"]) => true,
        ("POST" | "DELETE", []) => false,
        _ => return Err(Error::missing()),
    };
    let removing = if preview {
        b["removing"] == true
    } else {
        cx.method == "DELETE"
    };
    write(c, |tx| {
        let prices = catalog(tx)?;
        let old = list(tx)?;
        let version = digest(&(&prices, old.version()));
        if b["version"] != version {
            return Err(Error::conflict("官方价或模型定价已改变，请刷新后重试"));
        }
        let name = required(&b["rule"], "model_pattern")?;
        let before = prices.get(name);
        let next = if removing {
            if before.is_none() {
                return Err(Error::missing());
            }
            None
        } else {
            Some(template(tx, &b["rule"])?)
        };
        let mut book = old.clone();
        let mut bound = vec![];
        for r in &mut book.rules {
            if r["price_rules"]["official_model"] != name {
                continue;
            }
            let Some(t) = &next else {
                return Err(Error::conflict(
                    "仍有模型使用此官方价，请先在模型定价中解除或更换绑定",
                ));
            };
            *r = materialize(tx, r, t)?;
            bound.push(r);
        }
        let routes = crate::catalog::admin::delete_version(
            tx,
            &crate::catalog::groups(tx)?,
            &crate::channels::policies(tx)?,
            &old,
            &crate::channels::load(tx)?,
        )?;
        let confirmation = digest(&(&version, name, &next, routes));
        if preview {
            let linked = bound
                .iter()
                .map(|r| {
                    let mut row = json!({"model":r["model_pattern"],"group_id":r["group_id"]});
                    crate::api_fields::preserve_large_ids(&mut row, &["group_id"]);
                    row
                })
                .collect::<Vec<_>>();
            let impacts = price_impacts(tx, b, &old, &book, None)?;
            let mut image_sample = None;
            let mut cache_write_sample = None;
            if let Some(t) = &next
                && (t["price_rules"]["image_tokens"].is_object()
                    || t["price_rules"]["cache_write_1h_price"].is_number())
            {
                let frozen = freeze(t.clone(), b, preview_time(b)?, "");
                let amount = cost(&frozen, sample(b)?, 1.)?.1;
                if t["price_rules"]["image_tokens"].is_object() {
                    image_sample = Some(amount);
                } else {
                    cache_write_sample = Some(amount);
                }
            }
            return Ok(
                json!({"version":version,"confirmation":confirmation,"previous":before,
                "bound":linked,"impacts":impacts,"image_sample":image_sample,"cache_write_sample":cache_write_sample}),
            );
        }
        if b["confirmation"] != confirmation {
            return Err(Error::conflict("变更内容或路由已变化，请重新预览"));
        }
        record(tx, uid, name, before, next.as_ref())?;
        let count = bound.len();
        for row in bound {
            save_rule(tx, row, uid)?;
        }
        Ok(json!({"ok":true,"updated":count}))
    })
}
