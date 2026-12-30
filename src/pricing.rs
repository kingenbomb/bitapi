use crate::storage::Connection;
use crate::{Call, Error, Result, calendar, db::*, int, now, num, required, text};
use rusqlite::params;
use serde_json::{Value, json};
use std::borrow::Cow;
use std::collections::{BTreeMap, BTreeSet};
use std::sync::LazyLock;
use time::{
    Date, OffsetDateTime, Time,
    macros::{format_description, offset},
};
mod feed;
pub(crate) mod official;

static SEED: LazyLock<Value> = LazyLock::new(|| {
    let mut catalog: Value =
        serde_json::from_str(include_str!("../data/pricing_seed.json")).expect("内置价目表");
    let extra = crate::edition::current().extra_prices;
    if !extra.is_empty() {
        let prices: Value = serde_json::from_str(extra).expect("发行版参考价格");
        catalog["pricing"].as_array_mut().unwrap().extend(
            prices["pricing"]
                .as_array()
                .expect("pricing")
                .iter()
                .cloned(),
        );
    }
    catalog
});
pub fn seed_json() -> &'static str {
    static JSON: LazyLock<String> = LazyLock::new(|| SEED.to_string());
    if crate::edition::current().extra_prices.is_empty() {
        include_str!("../data/pricing_seed.json")
    } else {
        JSON.as_str()
    }
}
pub fn status() -> Value {
    let n = SEED["pricing"].as_array().unwrap().len();
    feed::status(n)
}
const PRICES: [&str; 9] = [
    "input_price",
    "output_price",
    "cache_read_price",
    "cache_write_price",
    "long_input_price",
    "long_output_price",
    "long_cache_read_price",
    "long_cache_write_price",
    "per_request_price",
];
#[derive(Clone)]
pub(crate) struct PriceBook {
    pub rules: Vec<Value>,
    pub links: BTreeMap<String, String>,
}

impl PriceBook {
    pub fn version(&self) -> String {
        crate::sha256_hex(serde_json::to_vec(&(&self.rules, &self.links)).expect("JSON"))
    }

    fn source<'a>(&'a self, model: &'a str) -> Result<&'a str> {
        let mut name = model;
        let mut visited = BTreeSet::new();
        while let Some(next) = self.links.get(name) {
            if !visited.insert(name) {
                return Err(Error::bad("定价不能循环绑定"));
            }
            name = next;
        }
        Ok(name)
    }
}

pub(crate) fn list(c: &Connection) -> Result<PriceBook> {
    read_snapshot(c, list_in)
}
fn list_in(c: &Connection) -> Result<PriceBook> {
    let rules = decode_rules(rows(c, "SELECT * FROM model_pricing ORDER BY id", [])?);
    let links = decode_links(rows(
        c,
        "SELECT target,after_json FROM catalog_changes WHERE id IN
        (SELECT max(id) FROM catalog_changes WHERE kind='price_link' GROUP BY target) AND after_json IS NOT NULL",
        [],
    )?)?;
    Ok(PriceBook { rules, links })
}

fn decode_rules(mut rules: Vec<Value>) -> Vec<Value> {
    for r in &mut rules {
        r["price_rules"] = decode(&r["price_rules"], json!({}));
        official::upgrade_flash_binding(&mut r["price_rules"]);
    }
    rules
}

fn decode_links(changes: Vec<Value>) -> Result<BTreeMap<String, String>> {
    let mut links = BTreeMap::new();
    for row in changes {
        let source: String =
            serde_json::from_str(text(&row["after_json"])).map_err(|_| Error::internal())?;
        links.insert(text(&row["target"]).to_owned(), source);
    }
    Ok(links)
}

fn record_link(
    c: &Connection,
    uid: i64,
    model: &str,
    old: Option<&str>,
    new: Option<&str>,
) -> Result<()> {
    if old != new {
        c.execute("INSERT INTO catalog_changes(kind,target,actor_id,before_json,after_json,created_at) VALUES('price_link',?,?,?,?,?)",
            params![model,uid,old.map(|s|json!(s).to_string()),new.map(|s|json!(s).to_string()),now()])?;
    }
    Ok(())
}

// A public ID has one price source, irrespective of the channel or Key used.
// Only explicit changes from the mapping editor participate in this transaction.
pub(crate) fn apply_links(c: &Connection, b: &Value, models: &Value, uid: i64) -> Result<()> {
    let Some(edits) = b.get("pricing_links") else {
        return Ok(());
    };
    let edits = edits
        .as_array()
        .ok_or_else(|| Error::bad("请检查定价绑定"))?;
    if edits.is_empty() {
        return Ok(());
    }
    let mut book = list(c)?;
    let version = book.version();
    let groups = crate::catalog::groups(c)?;
    let previous = book.links.clone();
    let mut changed = BTreeSet::new();
    for edit in edits {
        let name = required(edit, "model")?;
        if !crate::channels::valid_model(name)
            || !(crate::api_fields::has(models, name)
                || models.as_object().is_some_and(|map| map.contains_key(name)))
            || !changed.insert(name)
        {
            return Err(Error::bad("请只为本次映射的型号绑定一次定价"));
        }
        if edit["version"] != version {
            return Err(Error::conflict("价格或绑定已更新，请刷新价格后重新选择"));
        }
        match edit.get("pricing_model") {
            Some(Value::Null) => {
                book.links.remove(name);
            }
            Some(Value::String(source))
                if crate::channels::valid_model(source)
                    || (source.ends_with('*')
                        && book.rules.iter().any(|p| p["model_pattern"] == *source)) =>
            {
                book.links.insert(name.into(), source.clone());
            }
            _ => return Err(Error::bad("请选择定价来源")),
        }
    }
    for edit in edits {
        let name = required(edit, "model")?;
        let source = book.links.get(name).map(String::as_str);
        if source.is_some() {
            let gid = crate::api_fields::record_id(&edit["group_id"])
                .filter(|id| groups.iter().any(|g| g["id"] == *id))
                .ok_or_else(|| Error::bad("请选择有效分组"))?;
            if rate(c, &book, name, gid)?.is_null() {
                return Err(Error::bad(format!("{name} 的定价来源在所选分组没有价格")));
            }
        }
        record_link(c, uid, name, previous.get(name).map(String::as_str), source)?;
    }
    Ok(())
}

pub(crate) fn rename_links(c: &Connection, uid: i64, from: &str, to: &str) -> Result<()> {
    let book = list(c)?;
    if book.links.contains_key(to) {
        return Err(Error::conflict("目标型号已有定价绑定，请先核对"));
    }
    if let Some(source) = book.links.get(from) {
        let mut next = book.clone();
        next.links.insert(to.into(), source.clone());
        next.source(to)?;
        record_link(c, uid, from, Some(source), None)?;
        record_link(c, uid, to, None, Some(source))?;
    }
    for (name, source) in &book.links {
        if source == from {
            record_link(c, uid, name, Some(from), Some(to))?;
        }
    }
    Ok(())
}

pub(crate) fn targets(c: &Connection, b: &Value) -> Result<Value> {
    read_snapshot(c, |tx| targets_in(tx, b))
}
fn targets_in(c: &Connection, b: &Value) -> Result<Value> {
    let groups = crate::catalog::groups(c)?;
    let selected = group_id(b)?;
    let group = groups
        .iter()
        .find(|g| match selected {
            Some(id) => g["id"] == id,
            None => g["is_default"] == 1,
        })
        .ok_or_else(|| Error::bad("请选择有效分组"))?;
    let gid = int(&group["id"]);
    let policies = crate::channels::policies(c)?;
    let mut catalog = std::collections::BTreeSet::new();
    for ch in crate::channels::load(c)? {
        catalog.extend(crate::api_fields::list_values(&ch["models"])?);
    }
    catalog.extend(
        policies
            .as_object()
            .unwrap()
            .iter()
            .filter(|(_, v)| v["deleted"] != true)
            .map(|(name, _)| name.clone()),
    );
    let rules = list(c)?;
    for rule in rules
        .rules
        .iter()
        .chain(SEED["pricing"].as_array().unwrap())
    {
        let id = text(&rule["model_pattern"]);
        if (rule["group_id"].is_null() || rule["group_id"] == gid)
            && crate::channels::valid_model(id)
            && policies[id]["deleted"] != true
        {
            catalog.insert(id.to_owned());
        }
    }
    let mut names = catalog.clone();
    names.extend(rules.links.values().cloned());
    // A retained price or a wildcard is a valid price source, not a new callable ID.
    for rule in &rules.rules {
        if rule["group_id"].is_null() || rule["group_id"] == gid {
            names.insert(text(&rule["model_pattern"]).to_owned());
        }
    }
    let requested = crate::api_fields::list_values(&b["models"])?;
    if requested.len() > 1000 {
        return Err(Error::bad("每次最多预览 1000 个模型"));
    }
    names.extend(
        requested
            .into_iter()
            .filter(|s| crate::channels::valid_model(s)),
    );
    let summary = |p: Value| {
        if p.is_null() {
            Value::Null
        } else {
            json!({"source":p["source"],"pattern":p["model_pattern"],"billing_mode":p["billing_mode"],
                "official_model":p["price_rules"]["official_model"],
                "price_rules":{"image_tokens":p["price_rules"]["image_tokens"],
                    "cache_write_1h_price":p["price_rules"]["cache_write_1h_price"]},
               "input_price":p["input_price"],"output_price":p["output_price"],"per_request_price":p["per_request_price"]})
        }
    };
    let mut options = Vec::with_capacity(names.len());
    for id in names {
        let p = rate(c, &rules, &id, gid)?;
        let mut item = json!({"id":id,"known":catalog.contains(&id),"published":policies[&id]["published"]!=false,
            "pricing_model":rules.links.get(&id),
            "allowed":group["status"]=="active" && !crate::channels::excluded(&policies[&id]["excluded_groups"],group),
            "price":summary(p)});
        if rules.links.contains_key(&id) {
            item["own_price"] = summary(direct_rate(c, &rules.rules, &id, gid)?);
        }
        options.push(item);
    }
    let deleted: BTreeMap<_, _> = policies
        .as_object()
        .unwrap()
        .iter()
        .filter(|(_, p)| p["deleted"] == true)
        .map(|(id, p)| (id, &p["revision"]))
        .collect();
    let info = crate::catalog::admin_info(group);
    Ok(json!({"options":options,"deleted":deleted,"group":info,"version":rules.version()}))
}
fn matches_pattern(name: &str, pattern: &str, case_sensitive: bool) -> bool {
    let (pattern, prefix) = pattern
        .strip_suffix('*')
        .map_or((pattern, false), |p| (p, true));
    if case_sensitive {
        return if prefix {
            name.starts_with(pattern)
        } else {
            name == pattern
        };
    }
    if pattern.is_ascii() && name.is_ascii() {
        let candidate = if prefix {
            name.get(..pattern.len()).unwrap_or(name)
        } else {
            name
        };
        return candidate.eq_ignore_ascii_case(pattern);
    }
    let (name, pattern) = (name.to_lowercase(), pattern.to_lowercase());
    if prefix {
        name.starts_with(&pattern)
    } else {
        name == pattern
    }
}

fn best<'a>(
    rows: &'a [Value],
    name: &str,
    gid: Option<i64>,
    case_sensitive: bool,
) -> Option<&'a Value> {
    // The previous store read ORDER BY model_pattern, then matched without
    // regard to case. Preserve its first match even for a reordered preview.
    // The bundled price catalog has always kept case-sensitive identifiers.
    rows.iter()
        .filter(|r| {
            let pattern = text(&r["model_pattern"]);
            r["group_id"].as_i64() == gid && matches_pattern(name, pattern, case_sensitive)
        })
        .max_by_key(|v| {
            let p = text(&v["model_pattern"]);
            (!p.ends_with('*'), p.chars().count(), std::cmp::Reverse(p))
        })
}
fn resolve(rules: &[Value], model: &str, group: i64) -> Value {
    resolve_with(
        rules,
        model,
        group,
        !crate::edition::current().legacy_prices,
    )
}
fn resolve_with(rules: &[Value], model: &str, group: i64, case_sensitive: bool) -> Value {
    // Most published models have an explicit tariff. Do not scan lower-priority
    // catalogs for every group and model after finding the effective rule.
    let (source, rule) = if let Some(rule) = best(rules, model, Some(group), case_sensitive) {
        ("group", rule)
    } else if let Some(rule) = best(rules, model, None, case_sensitive) {
        ("global", rule)
    } else if let Some(rule) = best(SEED["pricing"].as_array().unwrap(), model, None, true) {
        ("builtin", rule)
    } else {
        return feed::lookup(model);
    };
    let mut out = rule.clone();
    out["source"] = json!(source);
    out
}
pub(crate) fn rate(c: &Connection, book: &PriceBook, model: &str, group: i64) -> Result<Value> {
    let source = book.source(model)?;
    let mut price = if source.ends_with('*') {
        [Some(group), None]
            .into_iter()
            .find_map(|scope| {
                let mut rule = book
                    .rules
                    .iter()
                    .find(|p| p["model_pattern"] == source && p["group_id"].as_i64() == scope)?
                    .clone();
                rule["source"] = json!(if scope.is_some() { "group" } else { "global" });
                Some(rule)
            })
            .unwrap_or(Value::Null)
    } else {
        direct_rate(c, &book.rules, source, group)?
    };
    if source != model && price.is_object() {
        price["pricing_model"] = json!(source);
    }
    Ok(price)
}
// A reservation already owns the payer transaction. Follow only this model's
// latest links via idx_catalog_target. UNION stops cycles so source() can
// reject them, and a tombstone ends the chain without reviving older links.
pub(crate) fn request_rate(c: &Connection, model: &str, group: i64) -> Result<Value> {
    read_snapshot(c, |tx| {
        let links = decode_links(rows(
            tx,
            "WITH RECURSIVE links(target,after_json) AS (
                SELECT target,after_json FROM catalog_changes WHERE id=(
                    SELECT id FROM catalog_changes WHERE kind='price_link' AND target=? ORDER BY id DESC LIMIT 1)
                UNION
                SELECT c.target,c.after_json FROM links l JOIN catalog_changes c ON c.id=(
                    SELECT id FROM catalog_changes WHERE kind='price_link' AND target=json_extract(l.after_json,'$') ORDER BY id DESC LIMIT 1)
            ) SELECT target,after_json FROM links WHERE after_json IS NOT NULL",
            [model],
        )?)?;
        let mut book = PriceBook {
            rules: Vec::new(),
            links,
        };
        let source = book.source(model)?;
        let reference = price_reference(source);
        let case_sensitive = !crate::edition::current().legacy_prices;
        // Match the narrow projection with the same Unicode and prefix logic
        // used by previews. Fetch the full matching documents in one batch.
        let mut ids = Vec::new();
        {
            let mut stmt = tx.prepare_cached(
                "SELECT id,model_pattern FROM model_pricing WHERE group_id=? OR group_id IS NULL",
            )?;
            let mut candidates = stmt.query([group])?;
            while let Some(r) = candidates.next_row()? {
                let pattern = r.get::<String>(1)?;
                if matches_pattern(source, &pattern, case_sensitive)
                    || reference
                        .is_some_and(|(id, _)| matches_pattern(id, &pattern, case_sensitive))
                {
                    ids.push(r.get::<i64>(0)?);
                }
            }
        }
        if !ids.is_empty() {
            book.rules = decode_rules(rows(
                tx,
                "SELECT * FROM model_pricing WHERE id IN (SELECT CAST(value AS BIGINT) FROM json_each(?)) ORDER BY id",
                [json!(ids).to_string()],
            )?);
        }
        rate(tx, &book, model, group)
    })
}

fn price_reference(model: &str) -> Option<(&str, Option<&str>)> {
    if model == "gpt-image-2-web" {
        return Some(("gpt-image-2.5-flare", None));
    }
    let (channel, id) = model.strip_prefix("shared/")?.split_once('/')?;
    Some((id, Some(channel)))
}

fn direct_rate(c: &Connection, rules: &[Value], model: &str, group: i64) -> Result<Value> {
    let direct = resolve(rules, model, group);
    if matches!(text(&direct["source"]), "group" | "global") {
        return Ok(direct);
    }
    let Some((id, channel)) = price_reference(model) else {
        return Ok(direct);
    };
    if let Some(channel) = channel
        && scalar(
            c,
            "SELECT count(*) FROM channels ch,json_each(ch.model_map) m WHERE ch.name=? AND ch.shared_key=1 AND m.key=? AND m.value=?",
            params![channel, model, id],
        )? != 1
    {
        return Ok(direct);
    }
    let mut reference = resolve(rules, id, group);
    if reference.is_object() {
        reference["model_pattern"] = json!(model);
        reference["pricing_model"] = json!(id);
    }
    Ok(reference)
}
#[derive(Default, Clone, Copy)]
pub struct Usage {
    pub input: i64,
    pub output: i64,
    pub read: i64,
    // Subsets of input and read, respectively. Never add these to the context again.
    pub image_input: i64,
    pub image_read: i64,
    pub write: i64,
    pub units: i64,
    pub reported_read: Option<i64>,
    pub read_field: Option<&'static str>,
    pub reported_write: Option<i64>,
    pub ttls: Option<(i64, i64)>,
    pub short_ttls: Option<(i64, i64)>,
}

// Chat and Responses details may coexist on a single frame. Keep explicit
// zeros, and never assemble a TTL split from different objects.
fn alias_detail<'a>(primary: &Value, alias: &'a Value, field: &str) -> Option<&'a Value> {
    let other = alias.get(field)?;
    if field == "cache_write_tokens_details" {
        return (primary[field].is_null() && !other.is_null()).then_some(other);
    }
    let valid = |value: &Value| value.as_i64().is_some_and(|n| n >= 0);
    (!valid(&primary[field]) && valid(other)).then_some(other)
}

pub(crate) fn merged_usage_details<'a>(u: &'a Value, primary: &str, alias: &str) -> Cow<'a, Value> {
    let (first, second) = (&u[primary], &u[alias]);
    if !first.is_object() {
        return Cow::Borrowed(second);
    }
    let mut out = Cow::Borrowed(first);
    if second.is_object() {
        let fields: &[&str] = if matches!(primary, "prompt_tokens_details" | "input_tokens_details")
        {
            &[
                "cached_tokens",
                "cache_write_tokens",
                "cache_write_tokens_details",
            ]
        } else {
            &["reasoning_tokens"]
        };
        for &field in fields {
            if let Some(value) = alias_detail(first, second, field) {
                if field == "cache_write_tokens_details" {
                    let mut split = json!({});
                    for key in [
                        "ttl_30m_tokens",
                        "ttl_12h_tokens",
                        "ttl_5m_tokens",
                        "ttl_1h_tokens",
                    ] {
                        if let Some(n) = value.get(key) {
                            split[key] = json!(n.as_i64());
                        }
                    }
                    out.to_mut()[field] = split;
                } else {
                    out.to_mut()[field] = value.clone();
                }
            }
        }
    }
    out
}

// A malformed breakdown is different from a missing one: it must never
// trigger the more expensive request-TTL fallback.
fn short_write_split(v: &Value, split: &Value, total: Option<i64>) -> Option<(i64, i64)> {
    let pair = |obj: &Value, five: &str, hour: &str| {
        if !obj.is_null() && !obj.is_object() {
            return Some((-1, -1));
        }
        if obj.get(five).is_none() && obj.get(hour).is_none() {
            return None;
        }
        let count = |k: &str| match obj.get(k) {
            Some(n) => n.as_i64().unwrap_or(-1),
            None if total.is_some() => 0,
            None => -1,
        };
        Some((count(five), count(hour)))
    };
    let native = pair(
        &v["cache_creation"],
        "ephemeral_5m_input_tokens",
        "ephemeral_1h_input_tokens",
    );
    let chat = |split: &Value| pair(split, "ttl_5m_tokens", "ttl_1h_tokens");
    [native, chat(split), chat(&v["cache_write_tokens_details"])]
        .into_iter()
        .flatten()
        .reduce(|a, b| if a == b { a } else { (-1, -1) })
}

fn split_total((a, b): (i64, i64)) -> Option<i64> {
    if a < 0 || b < 0 {
        return None;
    }
    a.checked_add(b)
}

impl Usage {
    pub(crate) fn image(v: &Value, units: i64, edit: bool) -> Option<Self> {
        let input = v["input_tokens"].as_i64().filter(|n| *n >= 0)?;
        let output = v["output_tokens"].as_i64().filter(|n| *n > 0)?;
        let details = &v["input_tokens_details"];
        let split = |d: &Value, total: i64, default: Option<i64>| {
            let image = match (d.get("image_tokens"), d.get("text_tokens")) {
                (Some(i), _) => i.as_i64()?,
                (_, Some(t)) => total.checked_sub(t.as_i64()?)?,
                _ => default?,
            };
            ((0..=total).contains(&image)
                && d.get("text_tokens")
                    .is_none_or(|t| t.as_i64() == Some(total - image)))
            .then_some(image)
        };
        let images = split(details, input, (!edit || input == 0).then_some(0))?;
        let cached = &details["cached_tokens_details"];
        // Both supported totals describe the same cache hit. A conflict
        // cannot safely determine the number of full-price image tokens.
        if let (Some(nested), Some(flat)) = (
            details.get("cached_tokens"),
            v.get("cache_read_input_tokens").filter(|n| !n.is_null()),
        ) && nested.as_i64()? != flat.as_i64()?
        {
            return None;
        }
        let reported_read = match details
            .get("cached_tokens")
            .or_else(|| v.get("cache_read_input_tokens"))
        {
            Some(n) => Some(n.as_i64()?),
            None if cached.is_object() => Some(
                cached["image_tokens"]
                    .as_i64()?
                    .checked_add(cached["text_tokens"].as_i64()?)?,
            ),
            None => None,
        };
        let read = reported_read.unwrap_or(0);
        if !(0..=input).contains(&read) {
            return None;
        }
        // A single cached total determines the split only for a single modality
        // or a fully cached input. Never guess how a mixed partial hit was priced.
        let low = (read - (input - images)).max(0);
        let high = read.min(images);
        let image_read = split(cached, read, (low == high).then_some(low))?;
        if !(low..=high).contains(&image_read) {
            return None;
        }
        Some(Self {
            input: input - read,
            output,
            read,
            image_input: images - image_read,
            image_read,
            reported_read,
            units,
            ..Self::default()
        })
    }

    pub(crate) fn input_count(v: &Value) -> Option<i64> {
        ["prompt_tokens", "input_tokens"]
            .into_iter()
            .find_map(|k| v[k].as_i64().filter(|&n| n >= 0))
    }
    pub(crate) fn output_count(v: &Value) -> Option<i64> {
        ["completion_tokens", "output_tokens"]
            .into_iter()
            .find_map(|k| v[k].as_i64().filter(|&n| n >= 0))
    }
    // Preserve each reported dimension (including corrected zeros). A total
    // alone does not tell us which rate applies to the tokens.
    pub(crate) fn text_meter(
        v: &Value,
        units: i64,
        input: i64,
        output: impl FnOnce() -> i64,
    ) -> (Self, bool) {
        let mut meter = Self::upstream(v, units);
        let estimate_input = Self::input_count(v).is_none();
        let estimate_output = Self::output_count(v).is_none();
        if estimate_input {
            meter.input = input
                .saturating_sub(meter.read)
                .saturating_sub(meter.write)
                .max(0);
        }
        if estimate_output {
            meter.output = output();
        } else if !estimate_input {
            // Some providers report reasoning outside visible completion
            // tokens. Only bill the part confirmed by the reported total,
            // accounting for cache tokens already removed from input.
            let reasoning = ["completion_tokens_details", "output_tokens_details"]
                .into_iter()
                .find_map(|k| v[k]["reasoning_tokens"].as_i64().filter(|&n| n >= 0))
                .unwrap_or_default();
            let accounted = meter
                .input
                .saturating_add(meter.read)
                .saturating_add(meter.write)
                .saturating_add(meter.output);
            if let Some(total) = v["total_tokens"].as_i64().filter(|&n| n > accounted) {
                meter.output += reasoning.min(total - accounted);
            }
        }
        (meter, estimate_input || estimate_output)
    }
    pub fn upstream(v: &Value, units: i64) -> Self {
        let reported_input = Self::input_count(v);
        let input = reported_input.unwrap_or_default();
        let output = Self::output_count(v).unwrap_or_default();
        let alias = &v["input_tokens_details"];
        let details = v
            .get("prompt_tokens_details")
            .filter(|v| v.is_object())
            .unwrap_or(alias);
        let field = |key: &str| alias_detail(details, alias, key).unwrap_or(&details[key]);
        // An omitted total is not a measured zero. Keep independent counters
        // when text_meter has to estimate the rest of the prompt. Anthropic
        // reports ordinary input separately from reads and writes.
        let inclusive = !v["prompt_tokens"].is_null() || details.is_object() || alias.is_object();
        let valid_read =
            |n: &i64| *n >= 0 && (!inclusive || reported_input.is_none_or(|total| *n <= total));
        let standard = [
            ("cache_read_input_tokens", &v["cache_read_input_tokens"]),
            ("cached_tokens", field("cached_tokens")),
        ]
        .into_iter()
        .filter_map(|(field, value)| value.as_i64().filter(valid_read).map(|n| (field, n)));
        // DeepSeek reports hits as a subset of total prompt tokens. Misses are
        // ordinary input, never evidence of a cache write. Some proxies also send
        // a zero placeholder in the OpenAI details alongside the actual hit count.
        let hits = v["prompt_cache_hit_tokens"].as_i64().filter(|&n| {
            n >= 0
                && reported_input.is_none_or(|total| n <= total)
                && v.get("prompt_cache_miss_tokens")
                    .is_none_or(|m| reported_input.is_some() && m.as_i64() == Some(input - n))
        });
        // Prefer the first positive measurement, retaining explicit zero when
        // nothing hit. The same hit may appear in multiple equivalent fields.
        let reads = standard.chain(hits.map(|n| ("prompt_cache_hit_tokens", n)));
        let max_read = reads.clone().map(|(_, n)| n).max().unwrap_or(0);
        let measurement = reads.reduce(|a, b| if a.1 == 0 { b } else { a });
        let read_field = measurement.map(|(field, _)| field);
        let reported_read = measurement.map(|(_, n)| n);
        let read = reported_read.unwrap_or(0);
        let explicit_write = v["cache_creation_input_tokens"]
            .as_i64()
            .or_else(|| field("cache_write_tokens").as_i64())
            .or_else(|| v["cache_write_tokens"].as_i64());
        let split = field("cache_write_tokens_details");
        let mut short_ttls = short_write_split(v, split, explicit_write);
        let mut ttls = [split, &v["cache_write_tokens_details"]]
            .into_iter()
            .filter(|split| {
                split.is_object()
                    && (short_ttls.is_none()
                        || split.get("ttl_30m_tokens").is_some()
                        || split.get("ttl_12h_tokens").is_some())
            })
            .map(|split| {
                (
                    split["ttl_30m_tokens"].as_i64().unwrap_or(-1),
                    split["ttl_12h_tokens"].as_i64().unwrap_or(-1),
                )
            })
            .reduce(|a, b| if a == b { a } else { (-1, -1) });
        // Neither an explicit write count nor a breakdown may displace
        // known hits or promote a request beyond its actual context tier.
        let includes_cache = inclusive || read_field == Some("prompt_cache_hit_tokens");
        let inconsistent = |write: i64| {
            write < 0
                || includes_cache && reported_input.is_some_and(|total| write > total - max_read)
        };
        let invalid_write = explicit_write.is_some_and(inconsistent);
        let conflict = invalid_write || (short_ttls.is_some() && ttls.is_some());
        for pair in [&mut short_ttls, &mut ttls].into_iter().flatten() {
            if conflict
                || split_total(*pair).is_none_or(|n| {
                    explicit_write.is_some_and(|total| n > total) || inconsistent(n)
                })
            {
                *pair = (-1, -1);
            }
        }
        let reported_write = explicit_write
            .filter(|_| !invalid_write)
            .or_else(|| ttls.and_then(split_total))
            .or_else(|| short_ttls.and_then(split_total));
        let write = reported_write.unwrap_or(0);
        let uncached = if includes_cache {
            input.saturating_sub(read).saturating_sub(write).max(0)
        } else {
            input
        };
        Self {
            input: uncached,
            output,
            read,
            write,
            units,
            reported_read,
            read_field,
            reported_write,
            ttls,
            short_ttls,
            ..Self::default()
        }
    }
}
// 国办发明电〔2025〕7号、〔2026〕10号。周末调休上班也不计入周一至周五。
// 未公布放假安排的年份不加收高峰倍率。
fn cn_weekday(date: Date) -> bool {
    if date.weekday().number_from_monday() > 5 {
        return false;
    }
    let day = u16::from(date.month() as u8) * 100 + u16::from(date.day());
    match date.year() {
        2026 => {
            !matches!(day, 101..=103 | 215..=223 | 404..=406 | 501..=505 | 619..=621 | 925..=927 | 1001..=1007)
        }
        2027 => {
            !matches!(day, 101..=103 | 205..=213 | 403..=405 | 501..=505 | 609 | 915 | 1001..=1007)
        }
        _ => false,
    }
}

pub(crate) fn cache_write_ttl(body: &Value, endpoint: &str) -> Option<&'static str> {
    let (first, second) = if endpoint.ends_with("/messages") {
        ("cache_control", "prompt_cache_options")
    } else {
        ("prompt_cache_options", "cache_control")
    };
    match body[first]
        .get("ttl")
        .unwrap_or(&body[second]["ttl"])
        .as_str()?
    {
        "1h" => Some("1h"),
        "5m" => Some("5m"),
        _ => None,
    }
}

pub fn freeze(mut p: Value, b: &Value, at: i64, endpoint: &str) -> Value {
    let mut dims = json!({"endpoint":endpoint});
    let rules = &p["price_rules"];
    if rules["cache_write_1h_price"].is_number()
        && let Some(ttl) = cache_write_ttl(b, endpoint)
    {
        dims["cache_write_requested_ttl"] = json!(ttl);
    }
    let effort = text(
        b.get("reasoning_effort")
            .unwrap_or(&b["reasoning"]["effort"]),
    );
    if !effort.is_empty() && p["billing_mode"] == "token" {
        dims["reasoning_effort"] = json!(effort);
        if rules["effort"][effort].is_number() {
            dims["effort_multiplier"] = rules["effort"][effort].clone();
        }
    }
    if endpoint.contains("images/") || endpoint.is_empty() {
        let size = b["size"].as_str().unwrap_or("1024x1024").to_uppercase();
        let resolution = if let Some(edge) = size
            .split_once(['X', '×'])
            .and_then(|(x, y)| Some(x.parse::<u32>().ok()?.min(y.parse::<u32>().ok()?)))
        {
            if edge <= 1024 {
                "1K"
            } else if edge <= 2048 {
                "2K"
            } else {
                "4K"
            }
        } else {
            &size
        };
        if matches!(resolution, "1K" | "2K" | "4K") {
            dims["resolution"] = json!(resolution);
            dims["image_price"] = rules["image"][resolution].clone();
        }
    }
    let minute = (at + calendar::OFFSET).rem_euclid(calendar::DAY) / 60;
    let clock = format!("{:02}:{:02}", minute / 60, minute % 60);
    for w in rules["windows"].as_array().into_iter().flatten() {
        if w["calendar"] == "cn_weekday"
            && !OffsetDateTime::from_unix_timestamp(at + calendar::OFFSET)
                .is_ok_and(|local| cn_weekday(local.date()))
        {
            continue;
        }
        let (start, end) = (text(&w["start"]), text(&w["end"]));
        if if start > end {
            clock.as_str() >= start || clock.as_str() < end
        } else {
            clock.as_str() >= start && clock.as_str() < end
        } {
            dims["time_multiplier"] = w["multiplier"].clone();
            dims["time_window"] = json!(format!("{start}–{end}"));
            break;
        }
    }
    p["_dimensions"] = dims;
    p
}

// Reserve the more expensive of ordinary input and a requested one-hour
// cache fill. Only actual upstream writes are priced this way at settlement.
pub(crate) fn estimate(p: &Value, u: Usage, rate: f64) -> Result<f64> {
    let (_, amount, _) = cost(p, u, rate)?;
    if p["_dimensions"]["cache_write_requested_ttl"] != "1h" || u.input == 0 {
        return Ok(amount);
    }
    let fill = Usage {
        input: 0,
        write: u.input,
        short_ttls: Some((0, u.input)),
        ..u
    };
    Ok(amount.max(cost(p, fill, rate)?.1))
}

fn short_write_cost(snap: &mut Value, u: Usage, five_price: f64, hour_price: f64) -> f64 {
    snap["cache_write_5m_price"] = json!(five_price);
    snap["cache_write_1h_price"] = json!(hour_price);
    let base = five_price * u.write as f64;
    if u.write == 0 && u.short_ttls.is_none() {
        return base;
    }
    let (pair, source) = match u.short_ttls {
        Some(pair) => (
            pair,
            if u.reported_write.is_some() {
                "upstream"
            } else {
                "sample"
            },
        ),
        None if u.ttls.is_some() => ((-1, -1), "invalid"),
        None if snap["cache_write_requested_ttl"] == "1h" => ((0, u.write), "request"),
        None if snap["cache_write_requested_ttl"] == "5m" => ((u.write, 0), "request"),
        None => ((u.write, 0), "default"),
    };
    let Some(known) = split_total(pair).filter(|&n| n <= u.write) else {
        snap["cache_write_ttl_valid"] = json!(false);
        return base;
    };
    let (five, hour) = pair;
    snap["cache_write_ttl_valid"] = json!(true);
    snap["cache_write_ttl_source"] = json!(source);
    snap["cache_write_5m_tokens"] = json!(five);
    snap["cache_write_1h_tokens"] = json!(hour);
    snap["cache_write_unclassified_tokens"] = json!(u.write - known);
    five_price * (u.write - hour) as f64 + hour_price * hour as f64
}

pub fn cost(p: &Value, u: Usage, rate: f64) -> Result<(f64, f64, Value)> {
    let mut snap = p["_dimensions"].clone();
    if snap.is_null() {
        snap = json!({})
    }
    if let Some(name) = p["pricing_model"].as_str() {
        snap["pricing_model"] = json!(name);
    }
    if let Some(name) = p["price_rules"]["official_model"].as_str() {
        snap["official_model"] = json!(name);
        snap["official_revision"] = p["price_rules"]["official_revision"].clone();
    }
    let multiplier = rate
        * snap["effort_multiplier"].as_f64().unwrap_or(1.)
        * snap["time_multiplier"].as_f64().unwrap_or(1.);
    let ctx = u.input.saturating_add(u.read).saturating_add(u.write);
    let mut tier = "official";
    let mut long_writes = 0;
    let hour_price = p["price_rules"]["cache_write_1h_price"].as_f64();
    if hour_price.is_none()
        && let Some((a, b)) = u.ttls
    {
        let valid = split_total((a, b)).is_some_and(|sum| sum <= u.write);
        snap["cache_write_ttl_valid"] = json!(valid);
        if valid {
            long_writes = b;
            snap["cache_write_30m_tokens"] = json!(a);
            snap["cache_write_12h_tokens"] = json!(b);
            snap["cache_write_unclassified_tokens"] = json!(u.write - a - b);
        }
    }
    let base = match text(&p["billing_mode"]) {
        "free" => 0.,
        "per_request" => {
            let price = snap["image_price"]
                .as_f64()
                .unwrap_or_else(|| num(&p["per_request_price"]));
            snap["per_request_price"] = json!(price);
            price * (u.units.max(1) as f64)
        }
        "token" => {
            let tiers = p["price_rules"]["tiers"].as_array();
            let is_long = tiers.is_none_or(Vec::is_empty)
                && int(&p["long_threshold"]) > 0
                && ctx > int(&p["long_threshold"]);
            let selected = tiers.into_iter().flatten().find(|t| {
                ctx >= int(&t["minimum"]) && ctx <= t["maximum"].as_i64().unwrap_or(i64::MAX)
            });
            if let Some(t) = selected {
                tier = "context";
                snap["context_min"] = t["minimum"].clone();
                snap["context_max"] = t["maximum"].clone();
            }
            if is_long {
                tier = "long"
            }
            let mut sum = 0.;
            let (mut text_input, mut text_read) = (u.input, u.read);
            let image = &p["price_rules"]["image_tokens"];
            if image.is_object() {
                text_input -= u.image_input;
                text_read -= u.image_read;
                sum += num(&image["input_price"]) * u.image_input as f64
                    + num(&image["cache_read_price"]) * u.image_read as f64;
                snap["image_input_price"] = image["input_price"].clone();
                snap["image_cache_read_price"] = image["cache_read_price"].clone();
                snap["image_input_tokens"] = json!(u.image_input);
                snap["image_cache_read_tokens"] = json!(u.image_read);
                snap["text_input_tokens"] = json!(text_input);
                snap["text_cache_read_tokens"] = json!(text_read);
            }
            for (key, n) in PRICES[..4]
                .iter()
                .zip([text_input, u.output, text_read, u.write])
            {
                let special = if is_long {
                    p[format!("long_{key}")].as_f64()
                } else {
                    selected.and_then(|t| t[*key].as_f64())
                };
                let price = special.unwrap_or_else(|| num(&p[*key]));
                snap[*key] = json!(price);
                if *key == "cache_write_price"
                    && let Some(hour) = hour_price
                {
                    sum += short_write_cost(&mut snap, u, price, hour);
                    continue;
                }
                sum += price * (n as f64);
                if *key == "cache_write_price" && snap["cache_write_ttl_valid"] == true {
                    snap["cache_write_30m_price"] = json!(price);
                    snap["cache_write_12h_price"] = json!(price * 2.);
                    sum += price * (long_writes as f64);
                }
            }
            sum / 1_000_000.
        }
        _ => return Err(Error::forbidden("请先配置模型价格")),
    };
    let amount = base * multiplier;
    if !amount.is_finite() || amount < 0. || base < 0. || multiplier < 0. {
        return Err(Error::bad("计费金额或倍率无效"));
    }
    snap.as_object_mut().unwrap().extend(json!({"tier":tier,"total_ctx":ctx,"mode":p["billing_mode"],"units":u.units.max(1),
        "source":p["source"],"rate_multiplier":multiplier,"cache_read_tokens":u.read,"cache_write_tokens":u.write}).as_object().unwrap().clone());
    Ok((base, amount, snap))
}
fn validate(c: &Connection, b: &Value) -> Result<Value> {
    if !b["price_rules"]["official_model"].is_null() {
        return official::bind(c, b);
    }
    validate_fields(c, b)
}

fn validate_windows(windows: &Value) -> Result<()> {
    if windows.is_null() {
        return Ok(());
    }
    let windows = windows
        .as_array()
        .ok_or_else(|| Error::bad("时段规则无效"))?;
    let minute = |v: &Value| {
        Time::parse(text(v), format_description!("[hour]:[minute]"))
            .map(|t| usize::from(t.hour()) * 60 + usize::from(t.minute()))
            .map_err(|_| Error::bad("时段规则无效"))
    };
    const DAY: usize = 24 * 60;
    let mut occupied = [false; DAY];
    for w in windows {
        let start = minute(&w["start"])?;
        let end = if w["end"] == "24:00" {
            DAY
        } else {
            minute(&w["end"])?
        };
        if start == end
            || w["multiplier"].as_f64().is_none_or(|x| x < 0.)
            || !(w["calendar"].is_null()
                || w["calendar"] == "cn_weekday"
                || w["calendar"] == "daily")
        {
            return Err(Error::bad("时段规则无效"));
        }
        // Both calendars include working days. A wrapped interval also occupies
        // the minutes after midnight, with its end excluded.
        let end = if end < start { end + DAY } else { end };
        for i in start..end {
            if occupied[i % DAY] {
                return Err(Error::bad("时段不能重叠"));
            }
            occupied[i % DAY] = true;
        }
    }
    Ok(())
}

fn group_id(b: &Value) -> Result<Option<i64>> {
    b.get("group_id")
        .filter(|id| !id.is_null())
        .map(|id| crate::api_fields::record_id(id).ok_or_else(|| Error::bad("请选择有效分组")))
        .transpose()
}

fn validate_fields(c: &Connection, b: &Value) -> Result<Value> {
    let pattern = required(b, "model_pattern")?;
    if pattern.len() > 256
        || pattern.strip_suffix('*').unwrap_or(pattern).contains('*')
        || pattern.chars().any(char::is_whitespace)
        || !matches!(text(&b["billing_mode"]), "token" | "per_request" | "free")
    {
        return Err(Error::bad("请检查模型和计费方式"));
    }
    let mut r = b.clone();
    if let Some(id) = group_id(b)? {
        if scalar(c, "SELECT COUNT(*) FROM groups WHERE id=?", [id])? == 0 {
            return Err(Error::bad("分组不存在"));
        }
        r["group_id"] = json!(id);
    }
    r["model_pattern"] = json!(pattern);
    for k in PRICES {
        if r[k].is_null() && !k.starts_with("long_") {
            r[k] = json!(0)
        }
        if !r[k].is_null() && r[k].as_f64().is_none_or(|x| x < 0.) {
            return Err(Error::bad("单价必须为非负数"));
        }
    }
    if !r["long_threshold"].is_null() && r["long_threshold"].as_i64().is_none_or(|n| n < 0) {
        return Err(Error::bad("阈值应为非负整数"));
    }
    if r["price_rules"].is_null() {
        r["price_rules"] = json!({})
    }
    let rules = &r["price_rules"];
    if !rules.is_object() {
        return Err(Error::bad("价格规则应为对象"));
    }
    if let Some(price) = rules.get("cache_write_1h_price")
        && (r["billing_mode"] != "token"
            || !rules["image_tokens"].is_null()
            || price.as_f64().is_none_or(|n| n < 0.))
    {
        return Err(Error::bad(
            "1 小时缓存写入价仅适用于文本 Token 定价，单价须为非负数",
        ));
    }
    if let Some(image) = rules.get("image_tokens")
        && (r["billing_mode"] != "token"
            || int(&r["long_threshold"]) != 0
            || rules["tiers"].as_array().is_some_and(|t| !t.is_empty())
            || ["input_price", "output_price", "cache_read_price"]
                .iter()
                .any(|k| b[*k].is_null())
            || ["input_price", "cache_read_price"]
                .iter()
                .any(|k| image[*k].as_f64().is_none_or(|n| n < 0.)))
    {
        return Err(Error::bad(
            "图片 Token 需完整配置文字和图片单价，不支持上下文分档",
        ));
    }
    for k in ["image", "effort"] {
        if let Some(v) = rules.get(k)
            && !v
                .as_object()
                .is_some_and(|m| m.values().all(|x| x.as_f64().is_some_and(|n| n >= 0.)))
        {
            return Err(Error::bad("价格和倍率必须为非负数"));
        }
    }
    validate_windows(&rules["windows"])?;
    if !rules["tiers"].is_null() && !rules["tiers"].is_array() {
        return Err(Error::bad("上下文区间应为数组"));
    }
    let mut upper = -1;
    for t in rules["tiers"].as_array().into_iter().flatten() {
        let min = t["minimum"]
            .as_i64()
            .ok_or_else(|| Error::bad("上下文区间下限应为整数"))?;
        if min <= upper
            || (!t["maximum"].is_null() && t["maximum"].as_i64().is_none_or(|n| n < min))
            || PRICES[..4]
                .iter()
                .any(|k| !t[*k].is_null() && t[*k].as_f64().is_none_or(|n| n < 0.))
        {
            return Err(Error::bad("上下文区间或单价无效"));
        }
        upper = t["maximum"].as_i64().unwrap_or(i64::MAX);
    }
    Ok(r)
}
fn save(c: &Connection, b: &Value, uid: i64) -> Result<i64> {
    let r = validate(c, b)?;
    save_rule(c, &r, uid)
}

// The model editor owns this transaction and checks the price book's version
// before moving any renamed rules. Only write exact model prices here.
pub(crate) fn save_model_prices<'a>(
    tx: &Connection,
    uid: i64,
    model: &str,
    change: &Value,
    catalog: impl Iterator<Item = &'a str>,
) -> Result<usize> {
    let ids = change["models"]
        .as_array()
        .filter(|ids| (1..=100).contains(&ids.len()))
        .ok_or_else(|| Error::bad("请选择 1 至 100 个定价模型"))?;
    let mut selected = BTreeSet::new();
    for id in ids {
        let id = text(id);
        if id.len() > 256 || !crate::channels::valid_model(id) || !selected.insert(id) {
            return Err(Error::bad("定价模型必须使用精确名称且不可重复"));
        }
    }
    let rule = &change["rule"];
    if !selected.contains(model) || rule["model_pattern"] != model {
        return Err(Error::bad("定价必须包含当前模型，并使用保存后的模型名称"));
    }
    let known: BTreeSet<_> = catalog.collect();
    if selected
        .iter()
        .any(|&id| id != model && !known.contains(id))
    {
        return Err(Error::conflict("定价模型不存在或已改名，请重新选择"));
    }
    // Materialize the official quote once, including its revision check.
    let mut price = validate(tx, rule)?;
    let book = list(tx)?;
    let legacy = crate::edition::current().legacy_prices;
    let canonical = |s: &str| {
        if legacy {
            s.to_lowercase()
        } else {
            s.to_owned()
        }
    };
    let targets: BTreeSet<_> = selected.iter().map(|id| canonical(id)).collect();
    if legacy
        && (targets.len() != selected.len()
            || known
                .iter()
                .any(|id| !selected.contains(id) && targets.contains(&canonical(id))))
    {
        return Err(Error::conflict(
            "另一个大小写不同的型号会共用这些价格，请先核对",
        ));
    }
    for (alias, source) in &book.links {
        if selected.contains(alias.as_str()) {
            if rule["use_own_price"] != true {
                return Err(Error::conflict(format!(
                    "{alias} 正在跟随其他定价，请先确认改用自身定价"
                )));
            }
        } else if targets.contains(&canonical(source)) {
            return Err(Error::conflict(format!(
                "{alias} 正在跟随所选模型，请到定价规则中核对影响范围"
            )));
        }
    }
    // Legacy matching ignores case. Update a unique exact rule in its original
    // spelling instead of creating a new, potentially shadowed price.
    let mut patterns = BTreeMap::new();
    for current in book
        .rules
        .iter()
        .filter(|r| r["group_id"] == price["group_id"])
    {
        let pattern = text(&current["model_pattern"]);
        let key = canonical(pattern);
        if targets.contains(&key) && patterns.insert(key, pattern).is_some() {
            return Err(Error::conflict("同一范围存在大小写冲突的定价，请先核对"));
        }
    }
    for &id in &selected {
        let pattern = patterns.get(&canonical(id)).copied().unwrap_or(id);
        price["model_pattern"] = json!(pattern);
        save_rule(tx, &price, uid)?;
        if let Some(source) = book.links.get(id) {
            record_link(tx, uid, id, Some(source), None)?;
        }
    }
    Ok(selected.len())
}

fn existing_rule(c: &Connection, r: &Value) -> Result<Value> {
    one(
        c,
        "SELECT * FROM model_pricing WHERE group_id IS ? AND model_pattern=?",
        params![group_id(r)?, required(r, "model_pattern")?],
    )
}
fn import_rule(c: &Connection, patch: &Value, uid: i64) -> Result<i64> {
    // Read inside the import transaction so a second line can amend the first.
    // An absent field retains its value; an explicit null still clears it.
    let before = existing_rule(c, patch)?;
    let mut merged = patch.clone();
    if !before.is_null() {
        for k in PRICES
            .into_iter()
            .chain(["billing_mode", "long_threshold", "notes"])
        {
            if patch.get(k).is_none() {
                merged[k] = before[k].clone();
            }
        }
        if patch.get("price_rules").is_none() {
            merged["price_rules"] = decode(&before["price_rules"], json!({}));
        }
    }
    let rule = validate(c, &merged)?;
    store_rule(c, &rule, uid, before)
}
fn save_rule(c: &Connection, r: &Value, uid: i64) -> Result<i64> {
    store_rule(c, r, uid, existing_rule(c, r)?)
}
fn store_rule(c: &Connection, r: &Value, uid: i64, before: Value) -> Result<i64> {
    let fields = [
        "model_pattern",
        "group_id",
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
        "notes",
        "price_rules",
    ];
    let mut values: Vec<_> = fields.iter().map(|k| r[*k].clone()).collect();
    values.push(json!(now()));
    let id = if before.is_null() {
        c.execute(
            &format!(
                "INSERT INTO model_pricing({},updated_at) VALUES(?,?,?,?,?,?,?,?,?,?,?,?,?,?,?,?)",
                fields.join(",")
            ),
            crate::storage::params_from_iter(values.iter().map(bind)),
        )?;
        c.last_insert_rowid()
    } else {
        values.push(before["id"].clone());
        let sets = fields.map(|n| format!("{n}=?")).join(",");
        c.execute(
            &format!("UPDATE model_pricing SET {sets},updated_at=? WHERE id=?"),
            crate::storage::params_from_iter(values.iter().map(bind)),
        )?;
        int(&before["id"])
    };
    c.execute("INSERT INTO catalog_changes(kind,target,actor_id,before_json,after_json,created_at) VALUES('price',?,?,?,?,?)",params![id.to_string(),uid,before.to_string(),r.to_string(),now()])?;
    Ok(id)
}
fn remove_rule(tx: &Connection, uid: i64, id: &str) -> Result<()> {
    let before = one(tx, "SELECT * FROM model_pricing WHERE id=?", [id])?;
    if before.is_null() {
        return Err(Error::missing());
    }
    tx.execute("DELETE FROM model_pricing WHERE id=?", [id])?;
    tx.execute("INSERT INTO catalog_changes(kind,target,actor_id,before_json,created_at) VALUES('price',?,?,?,?)",params![id,uid,before.to_string(),now()])?;
    Ok(())
}

// Bind the preview to the complete selection and the catalog that uses it.
fn removal(c: &Connection, book: &PriceBook, b: &Value) -> Result<(BTreeSet<i64>, String)> {
    let selection = b["remove_ids"]
        .as_array()
        .filter(|v| !v.is_empty())
        .ok_or_else(|| Error::bad("请选择需要删除的定价"))?;
    let mut ids = BTreeSet::new();
    for entry in selection {
        let id = crate::api_fields::record_id(entry)
            .filter(|id| *id > 0)
            .ok_or_else(|| Error::bad("定价编号无效"))?;
        if !ids.insert(id) {
            return Err(Error::bad("定价编号重复"));
        }
    }
    if book
        .rules
        .iter()
        .filter(|r| ids.contains(&int(&r["id"])))
        .count()
        != ids.len()
    {
        return Err(Error::conflict("定价已变化，请刷新列表"));
    }
    let catalog = crate::catalog::admin::delete_version(
        c,
        &crate::catalog::groups(c)?,
        &crate::channels::policies(c)?,
        book,
        &crate::channels::load(c)?,
    )?;
    let version = crate::sha256_hex(serde_json::to_vec(&(catalog, &ids)).expect("JSON"));
    Ok((ids, version))
}

pub(crate) fn handle(c: &Connection, cx: &Call, uid: i64, path: &[&str]) -> Result<Value> {
    let b = &cx.body;
    if let ["official", tail @ ..] = path {
        if cx.method == "GET" {
            return read_snapshot(c, |tx| official::handle(tx, cx, uid, tail));
        }
        return official::handle(c, cx, uid, tail);
    }
    if cx.method == "POST" && path == ["preview"] {
        return read_snapshot(c, |tx| preview(tx, b));
    }
    if cx.method == "GET" && path.is_empty() {
        let rules = list(c)?;
        let gid = cx.n("group_id", 0);
        let filtered = rules
            .rules
            .iter()
            .filter(|x| gid == 0 || int(&x["group_id"]) == gid)
            .cloned()
            .map(|mut row| {
                crate::api_fields::preserve_large_ids(&mut row, &["id", "group_id"]);
                row
            })
            .collect::<Vec<_>>();
        return Ok(
            json!({"pricing":filtered,"links":rules.links,"version":rules.version(),"catalog":status(),"case_sensitive":!crate::edition::current().legacy_prices}),
        );
    }
    write(c, |tx| {
        let old = list(tx)?;
        let ver = old.version();
        if !cx.query("version").is_empty() && cx.query("version") != ver {
            return Err(Error::conflict("价格已变更，请刷新"));
        }
        match (cx.method.as_str(), path) {
            ("POST", []) => {
                let id = save(tx, b, uid)?;
                if b["use_own_price"] == true {
                    let name = required(b, "model_pattern")?;
                    record_link(tx, uid, name, old.links.get(name).map(String::as_str), None)?;
                }
                let mut result = json!({"ok":true,"id":id,"version":list(tx)?.version()});
                crate::api_fields::preserve_large_ids(&mut result, &["id"]);
                Ok(result)
            }
            ("DELETE", []) => {
                let (ids, version) = removal(tx, &old, b)?;
                if b["delete_version"] != version {
                    return Err(Error::conflict("价格、分组或路由已改变，请重新预览"));
                }
                for id in &ids {
                    remove_rule(tx, uid, &id.to_string())?;
                }
                Ok(json!({"ok":true,"deleted":ids.len(),"version":list(tx)?.version()}))
            }
            ("DELETE", [id]) => {
                remove_rule(tx, uid, id)?;
                Ok(json!({"ok":true,"version":list(tx)?.version()}))
            }
            ("POST", ["import"]) => {
                if b["replace"] == true {
                    return Err(Error::bad("仅支持合并导入"));
                }
                let mut imported = 0;
                let mut skipped = vec![];
                for (i, v) in b["pricing"]
                    .as_array()
                    .ok_or_else(|| Error::bad("需要价格列表"))?
                    .iter()
                    .enumerate()
                {
                    match import_rule(tx, v, uid) {
                        Ok(_) => imported += 1,
                        Err(e) if e.0 == axum::http::StatusCode::BAD_REQUEST => {
                            skipped.push(json!({"row":i+1,"error":e.1}))
                        }
                        Err(e) => return Err(e),
                    }
                }
                Ok(json!({"ok":true,"imported":imported,"skipped":skipped}))
            }
            _ => Err(Error::missing()),
        }
    })
}

fn preview_time(b: &Value) -> Result<i64> {
    let zone = offset!(+8);
    let local = OffsetDateTime::now_utc().to_offset(zone);
    let date = if let Some(day) = b["date"].as_str().filter(|s| !s.is_empty()) {
        Date::parse(day, format_description!("[year]-[month]-[day]"))
            .map_err(|_| Error::bad("日期无效"))?
    } else {
        local.date()
    };
    let time = if let Some(clock) = b["clock"].as_str().filter(|s| !s.is_empty()) {
        let (h, m) = clock
            .split_once(':')
            .ok_or_else(|| Error::bad("时间无效"))?;
        Time::from_hms(h.parse().unwrap_or(255), m.parse().unwrap_or(255), 0)
            .map_err(|_| Error::bad("时间无效"))?
    } else {
        local.time()
    };
    Ok(date.with_time(time).assume_offset(zone).unix_timestamp())
}

fn preview(c: &Connection, b: &Value) -> Result<Value> {
    let old = list(c)?;
    let mut new = old.clone();
    if b.get("remove_ids").is_some() {
        if b["version"] != old.version() {
            return Err(Error::conflict("定价已变化，请刷新列表"));
        }
        let (ids, version) = removal(c, &old, b)?;
        new.rules.retain(|r| !ids.contains(&int(&r["id"])));
        let impacts = price_impacts(c, b, &old, &new, None)?;
        return Ok(json!({"impacts":impacts,"delete_version":version,"version":old.version()}));
    }
    let rule = validate(c, &b["rule"])?;
    let mut prev = Value::Null;
    if let Some(i) = new.rules.iter().position(|row| {
        row["model_pattern"] == rule["model_pattern"] && row["group_id"] == rule["group_id"]
    }) {
        prev = new.rules.remove(i);
    }
    let unlink = b["removing"] != true
        && b["rule"]["use_own_price"] == true
        && old.links.contains_key(text(&rule["model_pattern"]));
    if b["removing"] != true {
        new.rules.push(rule.clone());
        if unlink {
            new.links.remove(text(&rule["model_pattern"]));
        }
    } else if prev.is_null() {
        return Err(Error::conflict("规则已删除"));
    }
    let scope = if unlink {
        None
    } else {
        rule["group_id"].as_i64()
    };
    let impacts = price_impacts(c, b, &old, &new, scope)?;
    crate::api_fields::preserve_large_ids(&mut prev, &["id", "group_id"]);
    Ok(json!({"impacts":impacts,"version":old.version(),"previous":prev}))
}

fn price_impacts(
    c: &Connection,
    b: &Value,
    old: &PriceBook,
    new: &PriceBook,
    scope: Option<i64>,
) -> Result<Vec<Value>> {
    let mut names = BTreeSet::new();
    let (channels, access) = crate::pool::ModelAccess::snapshot(c)?;
    for ch in &channels {
        names.extend(crate::api_fields::list_values(&ch["models"])?);
    }
    let at = preview_time(b)?;
    let u = sample(b)?;
    let mut impacts = vec![];
    let policies = crate::channels::policies(c)?;
    for g in crate::catalog::groups(c)? {
        if scope.is_some_and(|id| g["id"] != id) {
            continue;
        }
        let gid = int(&g["id"]);
        let quote = |p: Value| -> Result<Value> {
            if p.is_null() {
                return Ok(Value::Null);
            }
            let p = freeze(
                p,
                &json!({"size":b["size"],"reasoning_effort":b["effort"]}),
                at,
                "",
            );
            let (_, amount, mut snap) = cost(&p, u, num(&g["rate_multiplier"]))?;
            snap["pattern"] = p["model_pattern"].clone();
            snap["amount"] = json!(amount);
            Ok(snap)
        };
        for name in &names {
            if !channels.iter().any(|ch| {
                crate::api_fields::has(&ch["models"], name)
                    && access.allows(&g, text(&ch["name"]), name)
            }) || crate::channels::excluded(&policies[name]["excluded_groups"], &g)
            {
                continue;
            }
            let before = rate(c, old, name, gid)?;
            let after = rate(c, new, name, gid)?;
            if before != after {
                impacts.push(json!({"model":name,"group":crate::catalog::admin_info(&g),"before":quote(before)?,"after":quote(after)?}));
            }
        }
    }
    Ok(impacts)
}

pub fn sample(b: &Value) -> Result<Usage> {
    let count = |key: &str, default: i64| {
        if b[key].is_null() {
            Ok(default)
        } else {
            b[key]
                .as_i64()
                .ok_or_else(|| Error::bad("样例用量应为整数"))
        }
    };
    let mut u = Usage {
        input: count("in_tok", 1000)?,
        output: count("out_tok", 500)?,
        read: count("cache_read", 0)?,
        write: count("cache_write", 0)?,
        image_input: count("image_input", 0)?,
        image_read: count("image_cache_read", 0)?,
        units: count("units", 1)?,
        ..Usage::default()
    };
    let hourly = count("cache_write_1h", 0)?;
    if [
        u.input,
        u.output,
        u.read,
        u.write,
        hourly,
        u.image_input,
        u.image_read,
    ]
    .iter()
    .any(|x| !(0..=1_000_000_000).contains(x))
        || !(1..=1_000_000).contains(&u.units)
    {
        return Err(Error::bad("样例用量超出范围"));
    }
    u.input += u.image_input;
    u.read += u.image_read;
    if hourly > 0 {
        u.short_ttls = Some((u.write, hourly));
        u.write += hourly;
    }
    Ok(u)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[tokio::test]
    async fn reservation_matches_the_catalog_in_the_callers_snapshot() -> Result<()> {
        let c = match std::env::var("BITAPI_PG_TEST_URL") {
            Ok(url) => {
                let target = crate::test_postgres::test_database(&url).await;
                let c = Connection::postgres(target.as_str())?;
                crate::storage::schema::create(&c)?;
                c
            }
            Err(_) => {
                let c = Connection::open_in_memory()?;
                c.execute_batch(include_str!("schema.sql"))?;
                c
            }
        };
        c.execute_batch(
            r#"INSERT INTO channels(name,base_url,shared_key,model_map)
               VALUES('demo','',1,'{"shared/demo/m":"m"}');
               INSERT INTO model_pricing(model_pattern,group_id,input_price,price_rules) VALUES
                 ('m',NULL,1,'{"effort":{"high":2}}'),('m*',3,2,'{}'),
                 ('m',4,3,'{}'),('model*',3,4,'{}'),('gpt-image-2.5-flare',NULL,5,'{}'),
                 ('Äbc',NULL,6,'{}'),('äbc',NULL,7,'{}'),('unlinked',NULL,8,'{}');
               INSERT INTO catalog_changes(kind,target,actor_id,after_json,created_at) VALUES
                 ('price_link','a',1,'"obsolete"',3),('price_link','a',1,'"b"',2),
                 ('price_link','b',1,'"m"',1),('price_link','wild',1,'"model*"',1),
                 ('price_link','unlinked',1,'"a"',1),('price_link','unlinked',1,NULL,1),
                 ('price_link','loop',1,'"loop"',1);"#,
        )?;
        let all = list(&c)?;
        for name in [
            "a",
            "wild",
            "model-1",
            "unlinked",
            "gpt-image-2-web",
            "shared/demo/m",
            "shared/missing/m",
            "äbc",
            "unknown",
            "gpt-4o",
        ] {
            for group in [3, 4, 5] {
                assert_eq!(
                    request_rate(&c, name, group)?,
                    rate(&c, &all, name, group)?,
                    "{name}/{group}"
                );
            }
        }
        assert!(request_rate(&c, "loop", 3).is_err());
        assert_eq!(request_rate(&c, "a", 3)?["input_price"], 2.0);
        let tx = c.write_transaction()?;
        record_link(&tx, 1, "b", Some("m"), Some("unlinked"))?;
        assert_eq!(request_rate(&tx, "a", 3)?["input_price"], 8.0);
        assert!(!tx.is_autocommit());
        tx.rollback()?;
        assert_eq!(request_rate(&c, "a", 3)?["input_price"], 2.0);
        Ok(())
    }

    #[test]
    fn merged_import_keeps_unmentioned_fields_and_honors_explicit_null() -> Result<()> {
        let c = Connection::open_in_memory()?;
        c.execute_batch(include_str!("schema.sql"))?;
        write(&c, |tx| {
            let id = save(
                tx,
                &json!({"model_pattern":" demo ","billing_mode":"token",
                "input_price":1,"output_price":3,"long_threshold":10,"long_input_price":5,
                "price_rules":{"effort":{"high":2}},"notes":"initial"}),
                1,
            )?;
            assert_eq!(
                import_rule(tx, &json!({"model_pattern":"demo","input_price":0.25}), 1)?,
                id
            );
            assert_eq!(
                import_rule(
                    tx,
                    &json!({"model_pattern":"demo","long_input_price":null}),
                    1
                )?,
                id
            );
            Ok(())
        })?;
        let book = list(&c)?;
        assert_eq!(book.rules.len(), 1);
        let p = &book.rules[0];
        assert_eq!(p["model_pattern"], "demo");
        assert_eq!(p["notes"], "initial");
        assert_eq!(p["long_threshold"], 10);
        assert!(p["long_input_price"].is_null());
        let frozen = freeze(p.clone(), &json!({"reasoning_effort":"high"}), 0, "chat");
        let u = sample(&json!({"in_tok":1_000_000,"out_tok":1_000_000}))?;
        assert_eq!(cost(&frozen, u, 1.)?.1, 6.5);
        Ok(())
    }

    #[test]
    fn invalid_context_bounds_and_sample_counts_never_fall_back_to_a_different_price() -> Result<()>
    {
        let c = Connection::open_in_memory()?;
        let mut price =
            json!({"model_pattern":"demo","billing_mode":"token","long_threshold":"100"});
        assert!(validate_fields(&c, &price).is_err());
        price["long_threshold"] = json!(0);
        for bad in [
            json!({}),
            json!([{}]),
            json!([{"minimum":0.1}]),
            json!([{"minimum":0,"maximum":"9"}]),
        ] {
            price["price_rules"]["tiers"] = bad;
            assert!(validate_fields(&c, &price).is_err());
        }
        price["price_rules"]["tiers"] =
            json!([{"minimum":0,"maximum":0},{"minimum":1,"maximum":null}]);
        assert!(validate_fields(&c, &price).is_ok());
        assert!(sample(&json!({"cache_read":"30"})).is_err());
        assert!(sample(&json!({"units":1.5})).is_err());
        assert_eq!(sample(&json!({"in_tok":0}))?.input, 0);
        assert!(preview_time(&json!({"clock":"","date":""})).is_ok());
        Ok(())
    }

    #[test]
    fn cache_hit_aliases_do_not_double_count_or_invent_writes() {
        let mut u =
            json!({"prompt_tokens":100,"prompt_cache_hit_tokens":80,"prompt_cache_miss_tokens":20});
        for nested in [Value::Null, json!(0), json!(80)] {
            u["prompt_tokens_details"]["cached_tokens"] = nested;
            let m = Usage::upstream(&u, 1);
            assert_eq!((m.input, m.read, m.reported_write), (20, 80, None));
        }
        let measure = |u: Value| {
            let m = Usage::upstream(&u, 1);
            (m.input, m.reported_read, m.reported_write)
        };
        assert_eq!(
            measure(json!({"prompt_tokens":100,"prompt_cache_miss_tokens":80})),
            (100, None, None)
        );
        assert_eq!(
            measure(json!({"prompt_tokens":100,"prompt_cache_hit_tokens":0})),
            (100, Some(0), None)
        );
        assert_eq!(
            measure(
                json!({"prompt_tokens":100,"prompt_cache_hit_tokens":80,"cache_write_tokens":10})
            ),
            (10, Some(80), Some(10))
        );
        assert_eq!(
            measure(json!({"prompt_tokens":100,"prompt_cache_hit_tokens":101})),
            (100, None, None)
        );
        assert_eq!(
            measure(
                json!({"prompt_tokens":100,"prompt_cache_hit_tokens":80,"prompt_cache_miss_tokens":30})
            ),
            (100, None, None)
        );
        assert_eq!(
            measure(
                json!({"input_tokens":20,"cache_read_input_tokens":80,"cache_creation_input_tokens":7})
            ),
            (20, Some(80), Some(7))
        );
    }

    #[test]
    fn mixed_details_use_each_counter_once_and_keep_the_preferred_zero() {
        for first in [
            json!({}),
            json!({"audio_tokens":5}),
            json!({"cached_tokens":-1}),
        ] {
            let raw = json!({"prompt_tokens":100,"completion_tokens":2,
                "prompt_tokens_details":first,
                "input_tokens_details":{"cached_tokens":70,"cache_write_tokens":20,
                    "cache_write_tokens_details":{"ttl_30m_tokens":15,"ttl_12h_tokens":5,"ignored":1},
                    "ignored":1}});
            let meter = Usage::upstream(&raw, 1);
            assert_eq!(
                (meter.input, meter.read, meter.write, meter.ttls),
                (10, 70, 20, Some((15, 5)))
            );
            let merged =
                merged_usage_details(&raw, "prompt_tokens_details", "input_tokens_details");
            assert!(merged.get("ignored").is_none());
            assert_eq!(
                merged["cache_write_tokens_details"],
                json!({"ttl_30m_tokens":15,"ttl_12h_tokens":5})
            );
        }
        let raw = json!({"prompt_tokens":100,"prompt_tokens_details":{"cached_tokens":0,"cache_write_tokens":10},
            "input_tokens_details":{"cached_tokens":70,"cache_write_tokens":10}});
        let meter = Usage::upstream(&raw, 1);
        assert_eq!(
            (meter.input, meter.reported_read, meter.write),
            (90, Some(0), 10)
        );
    }

    #[test]
    fn image_cache_totals_must_agree_before_splitting_modalities() {
        let mut raw = json!({"input_tokens":100,"output_tokens":500,"cache_read_input_tokens":20,
            "input_tokens_details":{"text_tokens":30,"image_tokens":70,"cached_tokens":20,
                "cached_tokens_details":{"text_tokens":10,"image_tokens":10}}});
        for edit in [false, true] {
            for flat in [0, 15, 100] {
                raw["cache_read_input_tokens"] = json!(flat);
                assert!(Usage::image(&raw, 1, edit).is_none());
            }
            raw["cache_read_input_tokens"] = json!(20);
            let measured = Usage::image(&raw, 1, edit).unwrap();
            assert_eq!(
                (measured.input, measured.read, measured.image_read),
                (80, 20, 10)
            );
        }
    }

    #[test]
    fn invalid_writes_do_not_displace_cache_hits_or_raise_the_context_tier() -> Result<()> {
        let price = json!({"billing_mode":"token","input_price":3,"output_price":10,
            "cache_read_price":1,"cache_write_price":5,"long_threshold":100,
            "long_output_price":20,"long_cache_write_price":10});
        for count in [-1, 60, 1000, i64::MAX] {
            for raw in [
                json!({"prompt_tokens":100,"completion_tokens":2,
                    "prompt_tokens_details":{"cached_tokens":80,"cache_write_tokens":count}}),
                json!({"input_tokens":100,"output_tokens":2,"input_tokens_details":{"cached_tokens":80},
                    "cache_creation_input_tokens":count}),
                json!({"prompt_tokens":100,"completion_tokens":2,"prompt_cache_hit_tokens":80,
                    "prompt_cache_miss_tokens":20,"cache_write_tokens":count,
                    "cache_write_tokens_details":{"ttl_30m_tokens":0,"ttl_12h_tokens":20}}),
            ] {
                let u = Usage::upstream(&raw, 1);
                assert_eq!((u.input, u.read, u.reported_write), (20, 80, None));
                let (cost, charge, snap) = cost(&price, u, 0.5)?;
                assert_eq!(snap["total_ctx"], 100);
                assert_eq!(snap["tier"], "official");
                assert_eq!((cost, charge), (0.00016, 0.00008));
            }
        }
        let valid = Usage::upstream(
            &json!({"prompt_tokens":100,"completion_tokens":2,
            "prompt_tokens_details":{"cached_tokens":80,"cache_write_tokens":20}}),
            1,
        );
        assert_eq!(
            (valid.input, valid.read, valid.reported_write),
            (0, 80, Some(20))
        );
        assert_eq!(cost(&price, valid, 1.)?.1, 0.0002);
        Ok(())
    }

    #[test]
    fn missing_input_preserves_measured_cache_counts_but_zero_input_excludes_them() {
        for mut raw in [
            json!({"completion_tokens":2,"prompt_tokens_details":{"cached_tokens":7,"cache_write_tokens":3}}),
            json!({"output_tokens":2,"input_tokens_details":{"cached_tokens":7,
                "cache_write_tokens_details":{"ttl_30m_tokens":2,"ttl_12h_tokens":1}}}),
            json!({"completion_tokens":2,"prompt_cache_hit_tokens":7,"cache_write_tokens":3}),
        ] {
            for (estimated, ordinary) in [(20, 10), (1, 0)] {
                let (u, estimated) = Usage::text_meter(&raw, 1, estimated, || panic!());
                assert!(estimated);
                assert_eq!(
                    (u.input, u.reported_read, u.reported_write),
                    (ordinary, Some(7), Some(3))
                );
            }
            raw["prompt_tokens"] = json!(0);
            let (u, estimated) = Usage::text_meter(&raw, 1, 20, || panic!());
            assert!(!estimated);
            assert_eq!(
                (u.input, u.reported_read, u.reported_write),
                (0, None, None)
            );
        }
    }

    #[test]
    fn duplicated_long_write_splits_must_agree_before_charging_the_premium() -> Result<()> {
        let price =
            json!({"billing_mode":"token","input_price":3,"output_price":10,"cache_write_price":5});
        let mut raw = json!({"prompt_tokens":100,"completion_tokens":2,
            "prompt_tokens_details":{"cache_write_tokens":10,
                "cache_write_tokens_details":{"ttl_30m_tokens":0,"ttl_12h_tokens":10}},
            "cache_write_tokens_details":{"ttl_30m_tokens":10,"ttl_12h_tokens":0}});
        let (_, charge, snap) = cost(&price, Usage::upstream(&raw, 1), 1.)?;
        assert_eq!(charge, 0.00034);
        assert_eq!(snap["cache_write_ttl_valid"], false);
        raw["cache_write_tokens_details"] =
            raw["prompt_tokens_details"]["cache_write_tokens_details"].clone();
        let (_, charge, snap) = cost(&price, Usage::upstream(&raw, 1), 1.)?;
        assert_eq!(charge, 0.00039);
        assert_eq!(snap["cache_write_ttl_valid"], true);
        Ok(())
    }

    #[test]
    fn pricing_windows_reject_invalid_times_and_overlap_across_midnight() {
        let night = json!({"start":"22:00","end":"06:00","multiplier":0.5});
        let day = json!({"start":"06:00","end":"22:00","calendar":"cn_weekday","multiplier":2});
        assert!(validate_windows(&json!([night, day])).is_ok());
        let mut overlap = day.clone();
        overlap["start"] = json!("05:59");
        assert!(validate_windows(&json!([night, overlap])).is_err());
        let mut overlap = day;
        overlap["end"] = json!("22:01");
        assert!(validate_windows(&json!([overlap, night])).is_err());
        let mut full = json!({"start":"00:00","end":"24:00","multiplier":1});
        assert!(validate_windows(&json!([full])).is_ok());
        for invalid in ["", "1:00", "09:60", "24:00", "00:00:00"] {
            full["start"] = json!(invalid);
            assert!(validate_windows(&json!([full])).is_err());
        }
    }

    #[test]
    fn peak_prices_follow_beijing_dates_and_leave_daily_windows_unchanged() {
        let mut p = json!({"billing_mode":"token","input_price":0.15,"cache_read_price":0.003,
        "output_price":0.60,"price_rules":{"windows":[
            {"calendar":"cn_weekday","start":"09:00","end":"12:00","multiplier":2},
            {"calendar":"cn_weekday","start":"14:00","end":"18:00","multiplier":2}
        ]}});
        let amount = |p: &Value, date: &str, clock: &str| {
            let at = preview_time(&json!({"date":date,"clock":clock})).unwrap();
            let frozen = freeze(p.clone(), &json!({}), at, "");
            let usage = Usage {
                input: 1_000_000,
                read: 1_000_000,
                output: 1_000_000,
                ..Usage::default()
            };
            cost(&frozen, usage, 0.1).unwrap().1
        };
        for clock in ["09:00", "11:59", "14:00", "17:59"] {
            assert!((amount(&p, "2026-12-18", clock) - 0.1506).abs() < 1e-10);
        }
        for clock in ["08:59", "12:00", "13:59", "18:00"] {
            assert!((amount(&p, "2026-12-18", clock) - 0.0753).abs() < 1e-10);
        }
        for date in [
            "2026-10-07",
            "2026-10-10",
            "2026-12-19",
            "2027-01-01",
            "2027-02-12",
            "2027-02-14",
            "2027-09-15",
            "2028-01-03",
        ] {
            assert!((amount(&p, date, "10:30") - 0.0753).abs() < 1e-10);
        }
        assert!((amount(&p, "2027-02-15", "10:30") - 0.1506).abs() < 1e-10);
        p["price_rules"]["windows"][0]
            .as_object_mut()
            .unwrap()
            .remove("calendar");
        assert!((amount(&p, "2027-01-01", "10:30") - 0.1506).abs() < 1e-10);
        assert!(preview_time(&json!({"date":"2027-02-29"})).is_err());
    }

    #[test]
    fn rate_precedence_matches_legacy_store_and_preview() {
        let mut rows = vec![
            json!({"model_pattern":"glm-5.3-flash","input_price":0.15}),
            json!({"model_pattern":"GLM-5.3-Flash","input_price":0.1}),
            json!({"model_pattern":"GLM-*","input_price":0.2}),
            json!({"model_pattern":"Glm-5*","input_price":0.3}),
            json!({"model_pattern":"glm-*","group_id":3,"input_price":0.4}),
        ];
        for _ in 0..2 {
            assert_eq!(
                resolve_with(&rows, "glm-5.3-flash", 1, false)["input_price"],
                0.1
            );
            assert_eq!(
                resolve_with(&rows, "GLM-5.3-FLASH", 1, false)["input_price"],
                0.1
            );
            assert_eq!(resolve_with(&rows, "glm-5.1", 1, false)["input_price"], 0.3);
            assert_eq!(
                resolve_with(&rows, "glm-5.3-flash", 3, false)["input_price"],
                0.4
            );
            rows.reverse();
        }
        assert!(
            best(&rows, "GLM-5.3-FLASH", None, true).is_some_and(|r| r["model_pattern"] == "GLM-*")
        );
    }
    #[test]
    fn hourly_cache_writes_require_consistent_measurements_and_preserve_context() -> Result<()> {
        let p = json!({"billing_mode":"token","input_price":0.3,"cache_write_price":0.3,
            "price_rules":{"cache_write_1h_price":0.6}});
        let frozen = freeze(
            p.clone(),
            &json!({"cache_control":{"type":"ephemeral","ttl":"1h"}}),
            0,
            "/v1/messages",
        );
        let prompt = Usage {
            input: 1_000_000,
            ..Default::default()
        };
        assert_eq!(estimate(&frozen, prompt, 0.5)?, 0.3);
        assert_eq!(cost(&frozen, prompt, 0.5)?.1, 0.15);
        assert_eq!(estimate(&p, prompt, 0.5)?, 0.15);
        let mut raw = json!({"input_tokens":10,"cache_creation_input_tokens":50,
            "cache_creation":{"ephemeral_5m_input_tokens":10,"ephemeral_1h_input_tokens":30}});
        let u = Usage::upstream(&raw, 1);
        let (_, amount, snap) = cost(&frozen, u, 1.)?;
        assert_eq!(snap["total_ctx"], 60);
        assert_eq!(snap["cache_write_unclassified_tokens"], 10);
        assert_eq!(snap["cache_write_ttl_source"], "upstream");
        assert_eq!(amount, 27e-6);
        for bad in [json!(-1), json!(41), json!("30"), json!(i64::MAX)] {
            raw["cache_creation"]["ephemeral_1h_input_tokens"] = bad;
            let (_, amount, snap) = cost(&frozen, Usage::upstream(&raw, 1), 1.)?;
            assert_eq!(snap["cache_write_ttl_valid"], false);
            assert!(snap["cache_write_1h_tokens"].is_null());
            assert_eq!(amount, 18e-6);
        }
        for bad in [json!("unknown"), json!([]), json!(false)] {
            for raw in [
                json!({"input_tokens":10,"cache_creation_input_tokens":50,"cache_creation":bad}),
                json!({"prompt_tokens":60,"cache_write_tokens":50,"cache_write_tokens_details":bad}),
                json!({"prompt_tokens":60,"prompt_tokens_details":{"cache_write_tokens":50,
                    "cache_write_tokens_details":bad}}),
            ] {
                let (_, amount, snap) = cost(&frozen, Usage::upstream(&raw, 1), 1.)?;
                assert_eq!(snap["cache_write_ttl_valid"], false);
                assert_eq!(amount, 18e-6);
            }
        }
        let u = Usage::upstream(
            &json!({"input_tokens":60,"input_tokens_details":{"cached_tokens":10,
            "cache_write_tokens_details":{"ttl_5m_tokens":20,"ttl_1h_tokens":30}}}),
            1,
        );
        assert_eq!((u.input, u.read, u.write), (0, 10, 50));
        assert_eq!(cost(&frozen, u, 1.)?.1, 24e-6);
        let bad = Usage::upstream(
            &json!({"prompt_tokens":60,"prompt_tokens_details":{"cached_tokens":50,
            "cache_write_tokens_details":{"ttl_5m_tokens":0,"ttl_1h_tokens":30}}}),
            1,
        );
        assert_eq!((bad.input, bad.read, bad.reported_write), (10, 50, None));
        assert!(sample(&json!({"cache_write_1h":-1})).is_err());
        Ok(())
    }
    #[test]
    fn lifetime_prices_use_frozen_context_tier_and_valid_counts() {
        let tariff = json!({"billing_mode":"token","long_threshold":100,"long_cache_write_price":1.,"cache_write_price":0.25});
        let mut usage = json!({"prompt_tokens":110,"prompt_tokens_details":{"cache_write_tokens_details":{"ttl_30m_tokens":30,"ttl_12h_tokens":50}}});
        let u = Usage::upstream(&usage, 1);
        assert_eq!((u.input, u.write, u.reported_read), (30, 80, None));
        let (_, amount, snap) = cost(&tariff, u, 1.).unwrap();
        assert_eq!(snap["tier"], "long");
        assert_eq!(snap["cache_write_12h_price"], 2.0);
        assert!((amount - 0.00013).abs() < 1e-10);
        usage["cache_write_tokens"] = json!(25);
        let (_, amount, snap) = cost(&tariff, Usage::upstream(&usage, 1), 1.).unwrap();
        assert_eq!(snap["cache_write_ttl_valid"], false);
        assert!((amount - 0.000025).abs() < 1e-10);
        for mut report in [
            json!({"prompt_tokens":60,"prompt_tokens_details":{"cached_tokens":50}}),
            json!({"prompt_tokens":60,"prompt_cache_hit_tokens":50,"prompt_cache_miss_tokens":10}),
        ] {
            for split in [
                json!({"ttl_30m_tokens":0,"ttl_12h_tokens":30}),
                json!({"ttl_5m_tokens":0,"ttl_1h_tokens":30}),
            ] {
                report["cache_write_tokens_details"] = split;
                let u = Usage::upstream(&report, 1);
                assert_eq!((u.input, u.read, u.reported_write), (10, 50, None));
            }
        }
    }
}
