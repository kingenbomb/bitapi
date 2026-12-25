use crate::storage::{Connection, params_from_iter};
use crate::{db::*, *};
use rusqlite::params;
use std::collections::BTreeMap;
pub(crate) mod batch;
pub(crate) mod legacy;
pub(crate) mod native;

fn native_parent(row: &Value, secret: &Value) -> bool {
    secret["native"].is_string()
        || edition::current().legacy_accounts
            && (secret["access_token"].is_string() || !text(&row["token"]).is_empty())
}
mod transfer;

pub(crate) fn permits(group: &Value, ids: &Value) -> bool {
    ids.as_array()
        .is_some_and(|list| list.contains(&group["id"]) || (list.is_empty() && group["id"] == 0))
}

fn account_models(ch: &Value, meta: &Value) -> Value {
    if ch["type"] == "gpt" {
        json!(
            native::visible(meta)
                .into_iter()
                .filter(|id| channels::has(&ch["models"], id))
                .collect::<Vec<_>>()
        )
    } else if meta["model_routes"].is_null() {
        ch.get("default_models").unwrap_or(&ch["models"]).clone()
    } else {
        Value::Array(
            ch["models"]
                .as_array()
                .into_iter()
                .flatten()
                .filter(|m| channels::key_target(ch, &meta["model_routes"], text(m)).is_some())
                .cloned()
                .collect(),
        )
    }
}

// A single pass over configured account scopes serves all key choices and
// catalog groups. Load and transient cooldowns do not change membership.
#[derive(Default)]
pub(crate) struct ModelAccess {
    scopes: BTreeMap<String, Vec<(Value, std::collections::BTreeSet<String>)>>,
    excluded: BTreeMap<String, Value>,
}

impl ModelAccess {
    pub(crate) fn load(c: &Connection, channels: &[Value]) -> Result<Self> {
        let mut access = Self::default();
        for ch in channels {
            if let Some(map) = ch["model_exclusions"].as_object() {
                access.excluded.extend(map.clone());
            }
        }
        let accounts = rows(c, "SELECT DISTINCT channel,group_ids,json_extract(meta,'$.model_routes') routes,
            CASE WHEN channel='gpt' THEN meta END native_meta,
            CASE WHEN status='unchecked' OR coalesce(json_extract(meta,'$.admin_paused'),0)<>0 THEN 1 ELSE 0 END pending
            FROM accounts", [])?;
        for row in accounts {
            let name = text(&row["channel"]);
            let Some(ch) = channels.iter().find(|ch| ch["name"] == name) else {
                continue;
            };
            let scopes = access.scopes.entry(name.into()).or_default();
            if row["pending"] == 1 {
                continue;
            }
            let meta = if ch["type"] == "gpt" {
                decode(&row["native_meta"], json!({}))
            } else {
                json!({"model_routes":channels::key_routes(&row["routes"])})
            };
            let ids = decode(&row["group_ids"], Value::Null);
            let names = keys::list_values(&account_models(ch, &meta))?;
            if let Some((_, models)) = scopes.iter_mut().find(|(groups, _)| groups == &ids) {
                models.extend(names);
            } else {
                scopes.push((ids, names.into_iter().collect()));
            }
        }
        Ok(access)
    }

    pub(crate) fn all_pending(&self, channel: &str) -> bool {
        self.scopes.get(channel).is_some_and(Vec::is_empty)
    }

    pub(crate) fn allows(&self, group: &Value, channel: &str, model: &str) -> bool {
        if self
            .excluded
            .get(model)
            .is_some_and(|ids| channels::excluded(ids, group))
        {
            return false;
        }
        match self.scopes.get(channel) {
            None => group["id"] == 0,
            Some(entries) => entries
                .iter()
                .any(|(ids, models)| permits(group, ids) && models.contains(model)),
        }
    }
}

const USAGE:&str="coalesce(sum(requests),0) requests,coalesce(sum(pool_tokens),0) tokens,
    coalesce(sum(costed),0) costed,coalesce(sum(account_cost),0) cost,coalesce(sum(actual_cost),0) user_cost,coalesce(sum(cost),0) standard_cost";
const TYPE:&str="coalesce(nullif(account_type,''),CASE WHEN channel='gpt' OR json_extract(secret,'$.refresh_token') IS NOT NULL THEN 'oauth'
    WHEN json_extract(secret,'$.api_key') IS NOT NULL THEN 'apikey' WHEN json_extract(secret,'$.password') IS NOT NULL THEN 'password' ELSE 'token' END)";
const FIELDS: [&str; 17] = [
    "name",
    "priority",
    "concurrency",
    "rate_multiplier",
    "group_ids",
    "account_expires_at",
    "auto_pause_on_expired",
    "temp_until",
    "temp_reason",
    "proxy_id",
    "quota_limit",
    "quota_daily_limit",
    "quota_weekly_limit",
    "base_rpm",
    "window_cost_limit",
    "status",
    "account_type",
];
fn quota_windows() -> [(&'static str, i64); 4] {
    [
        ("quota_limit", 0),
        ("quota_daily_limit", reports::today()),
        ("quota_weekly_limit", now() - 7 * 86400),
        ("window_cost_limit", now() - 18000),
    ]
}
pub fn over_limit(c: &Connection, v: &Value) -> Result<bool> {
    for (field, since) in quota_windows() {
        let limit = num(&v[field]);
        if limit <= 0. {
            continue;
        }
        let spent = one(
            c,
            "SELECT sum(account_cost) cost FROM usage_logs WHERE upstream_account_id=? AND id>? AND created_at>=? AND account_cost IS NOT NULL",
            params![int(&v["id"]), int(&v["quota_reset_log_id"]), since],
        )?;
        if num(&spent["cost"]) >= limit {
            return Ok(true);
        }
    }
    Ok(false)
}
fn windows(c: &Connection, ids: &[i64], start: i64) -> Result<HashMap<i64, Value>> {
    let source = reports::daily::window(None, start, None);
    let data = rows(
        c,
        &format!(
            "SELECT upstream_account_id,{USAGE} FROM {source} WHERE upstream_account_id IN (SELECT value FROM json_each(?)) AND first_at>=0 GROUP BY upstream_account_id"
        ),
        [json!(ids).to_string()],
    )?;
    Ok(data
        .into_iter()
        .map(|r| (int(&r["upstream_account_id"]), r))
        .collect())
}
fn options(c: &Connection) -> Result<Value> {
    let limits = channels::key_groups(c)?;
    let mut channels = BTreeMap::new();
    for ch in channels::load(c)? {
        let name = text(&ch["name"]);
        if ch["type"] == "gpt" {
            let mut option = native::option();
            option["loaded"] = json!(ch["disabled"] == false);
            option["models"] = ch["models"].clone();
            channels.insert(name.to_owned(), option);
            continue;
        }
        channels.insert(
            name.to_owned(),
            json!({"name":name,"loaded":ch["disabled"]==false,"models":ch["models"],"group_ids":limits[name],
            "default_models":ch.get("default_models").unwrap_or(&ch["models"]),"model_map":ch["model_map"],
            "capabilities":ch.get("capabilities").cloned().unwrap_or_else(||json!([ch["kind"]])),"can_proxy":int(&ch["shared_key"])==0,"pool_kinds":[if ch["stateless_keys"]==false{"account"}else{"key"}]}),
        );
    }
    channels
        .entry("gpt".to_owned())
        .or_insert_with(native::option);
    for row in rows(
        c,
        &format!("SELECT channel,{TYPE} kind FROM accounts GROUP BY channel,kind"),
        [],
    )? {
        let name = text(&row["channel"]);
        let kind = if row["kind"] == "apikey" {
            "key"
        } else {
            "account"
        };
        let opt=channels.entry(name.to_owned()).or_insert_with(||json!({"name":name,"loaded":false,"models":[],"capabilities":[],"can_proxy":false,"pool_kinds":[]}));
        if !channels::has(&opt["pool_kinds"], kind) {
            opt["pool_kinds"].as_array_mut().unwrap().push(json!(kind));
        }
    }
    Ok(
        json!({"channels":channels.into_values().collect::<Vec<_>>(),"groups":rows(c,"SELECT id,name,key_access,status FROM groups ORDER BY id",[])?,
        "proxies":rows(c,"SELECT id,name,enabled FROM pool_proxies ORDER BY id",[])?}),
    )
}
fn query(c: &Connection, cx: &Call, field: Option<i64>) -> Result<(String, Vec<Value>)> {
    let channels = channels::load(c)?;
    let native = channels
        .iter()
        .any(|ch| ch["name"] == "gpt" && ch["type"] == "gpt");
    let enabled: Vec<_> = channels
        .into_iter()
        .filter(|ch| ch["disabled"] == false)
        .map(|ch| ch["name"].clone())
        .collect();
    let mut p = vec![
        json!(now()),
        json!(enabled),
        json!(native),
        json!(edition::current().legacy_accounts),
    ];
    // Apply the same limits before filtering and pagination as in the per-account view.
    let mut limits = String::new();
    for (field, since) in quota_windows() {
        p.push(json!(since));
        limits.push_str(&format!(" AND CASE WHEN base.{field}>0 THEN coalesce((SELECT sum(account_cost) FROM usage_logs
            WHERE upstream_account_id=base.id AND id>coalesce(base.quota_reset_log_id,0) AND created_at>=?{} AND account_cost IS NOT NULL),0)<base.{field} ELSE TRUE END",p.len()));
    }
    let mut w = String::from("1=1");
    if let Some(id) = field {
        w.push_str(" AND id=?");
        p.push(json!(id));
    }
    for (k, col) in [
        ("channel", "channel"),
        ("account_type", "kind"),
        ("proxy_id", "proxy_id"),
        ("pool_kind", "pool_kind"),
    ] {
        if !matches!(cx.query(k), "" | "all") {
            w.push_str(&format!(" AND {col}=?"));
            p.push(json!(cx.query(k)));
        }
    }
    match cx.query("status") {
        "" | "all" => (),
        "paused" => w.push_str(" AND paused"),
        "temporary" => w.push_str(" AND temp_until>?1"),
        "expired" => w.push_str(" AND expired"),
        "expiring" => w.push_str(" AND token_exp>?1 AND token_exp<=?1+3600"),
        s => {
            w.push_str(" AND status=?");
            p.push(json!(s));
        }
    }
    match cx.query("schedulable") {
        "true" | "1" => w.push_str(" AND ready"),
        "false" | "0" => w.push_str(" AND NOT ready"),
        _ => (),
    }
    match cx.query("privacy_mode") {
        "" | "all" => (),
        "__unset__" => w.push_str(" AND json_extract(meta,'$.pool_privacy_mode') IS NULL"),
        s => {
            w.push_str(" AND json_extract(meta,'$.pool_privacy_mode')=?");
            p.push(json!(s));
        }
    }
    match cx.query("group_id") {
        "" | "all" => (),
        "ungrouped" => w.push_str(" AND json_array_length(group_ids)=0"),
        _ => {
            w.push_str(" AND ? IN (SELECT value FROM json_each(group_ids))");
            p.push(json!(cx.n("group_id", -1)));
        }
    }
    let s = cx.query("q").trim();
    if !s.is_empty() {
        w.push_str(" AND (instr(lower(name),lower(?))>0 OR instr(lower(identity),lower(?))>0 OR CAST(id AS TEXT)=? OR instr(lower(json_extract(meta,'$.note')),lower(?))>0)");
        p.extend(vec![json!(s); 4]);
    }
    let sql=format!("WITH base AS (SELECT accounts.*,{TYPE} kind,coalesce(json_extract(meta,'$.admin_paused'),0) paused,
        account_expires_at>0 AND account_expires_at<=?1 expired,
        channel='gpt' AND ?3=1 AND (coalesce(json_extract(secret,'$.native'),'')!='' OR
            (?4=1 AND json_extract(secret,'$.native') IS NULL AND (coalesce(token,'')!='' OR
             coalesce(json_extract(secret,'$.access_token'),'')!='' OR coalesce(json_extract(secret,'$.refresh_token'),'')!=''))) native_auth
        FROM accounts),
        list AS (SELECT *,CASE WHEN kind='apikey' THEN 'key' ELSE 'account' END pool_kind,
        status='active' AND paused=0 AND temp_until<=?1 AND upstream_until<=?1 AND (auto_pause_on_expired=0 OR NOT expired) AND
        CASE WHEN channel='gpt' AND ?3=1 THEN
          CASE WHEN json_type(meta,'$.parent_account_id')='integer' THEN EXISTS (
            SELECT 1 FROM base parent WHERE parent.id=json_extract(base.meta,'$.parent_account_id')
            AND parent.native_auth AND parent.status='active' AND parent.paused=0 AND parent.temp_until<=?1
            AND (parent.auto_pause_on_expired=0 OR NOT parent.expired))
          ELSE native_auth END
        ELSE kind='apikey' AND coalesce(json_extract(secret,'$.api_key'),'')!='' END AND
        (coalesce(proxy_id,0)=0 OR proxy_id IN (SELECT id FROM pool_proxies WHERE enabled=1 AND url!='')) AND (coalesce(json_extract(meta,'$.shared_by'),0)=0 OR channel IN (SELECT name FROM channels WHERE type='openai')) AND coalesce(json_extract(meta,'$.shared_key'),0)=coalesce((SELECT shared_key FROM channels WHERE name=base.channel),0) AND channel IN (SELECT value FROM json_each(?2)) {limits} ready FROM base)
        SELECT * FROM list WHERE {w}");
    Ok((sql, p))
}
fn summary(c: &Connection, cx: &Call) -> Result<Value> {
    let (sql, p) = query(c, cx, None)?;
    let data = rows(
        c,
        &format!(
            "SELECT channel,status,count(*) total,sum(paused) paused,sum(token_exp>?1 AND token_exp<=?1+3600) expiring,sum(ready) schedulable FROM ({sql}) GROUP BY channel,status"
        ),
        params_from_iter(p.iter().map(bind)),
    )?;
    let mut grouped = BTreeMap::new();
    let mut total = json!({"total":0,"active":0,"dead":0,"cooldown":0,"exhausted":0,"unchecked":0,"paused":0,"expiring":0,"schedulable":0});
    for v in data {
        let ch = text(&v["channel"]);
        let s = text(&v["status"]);
        let r=grouped.entry(ch.to_string()).or_insert_with(||json!({"channel":ch,"by_status":{"active":0,"dead":0,"cooldown":0,"exhausted":0,"unchecked":0}}));
        for k in ["total", "paused", "expiring", "schedulable"] {
            r[k] = json!(int(&r[k]) + int(&v[k]));
            total[k] = json!(int(&total[k]) + int(&v[k]));
        }
        r["by_status"][s] = v["total"].clone();
        total[s] = json!(int(&total[s]) + int(&v["total"]));
    }
    let cats = one(
        c,
        &format!(
            "SELECT count(CASE WHEN {TYPE}='apikey' THEN 1 END) key,count(CASE WHEN {TYPE}<>'apikey' THEN 1 END) account FROM accounts"
        ),
        [],
    )?;
    Ok(
        json!({"totals":total,"channels":grouped.into_values().collect::<Vec<_>>(),"categories":cats,"generated_at":now(),
        "unassigned_today":scalar(c,"SELECT count(*) FROM usage_logs WHERE upstream_account_id IS NULL AND created_at>=? AND coalesce(billing_mode,'')<>'unmetered'",[reports::today()])?,
        "tracking_since":setting(c,"pool_usage_tracking_since",Value::Null)?}),
    )
}
fn list(app: &App, c: &Connection, cx: &Call, id: Option<i64>) -> Result<Value> {
    let (limit, offset) = if id.is_some() { (1, 0) } else { cx.page() };
    let (sql, mut p) = query(c, cx, id)?;
    let total = scalar(
        c,
        &format!("SELECT count(*) FROM ({sql})"),
        params_from_iter(p.iter().map(bind)),
    )?;
    p.extend([json!(limit), json!(offset)]);
    let field = match cx.query("sort") {
        s @ ("priority" | "last_used_at" | "created_at" | "updated_at" | "last_check" | "name"
        | "balance" | "account_expires_at" | "token_exp") => s,
        _ => "id",
    };
    let order = if cx.query("order") == "asc" {
        "ASC"
    } else {
        "DESC"
    };
    let rows = rows(
        c,
        &format!("{sql} ORDER BY {field} {order},id DESC LIMIT ? OFFSET ?"),
        params_from_iter(p.iter().map(bind)),
    )?;
    let ids = rows.iter().map(|v| int(&v["id"])).collect::<Vec<_>>();
    let at = now();
    let channels = channels::load(c)?;
    let mut costs = [
        ("today", windows(c, &ids, reports::today())?),
        ("week", windows(c, &ids, at - 604800)?),
        ("total_usage", windows(c, &ids, 0)?),
    ];
    let mut accounts = vec![];
    for row in rows {
        let aid = int(&row["id"]);
        let mut item = json!({});
        for k in FIELDS.into_iter().chain([
            "id",
            "channel",
            "identity",
            "last_used_at",
            "last_check",
            "last_error",
            "balance",
            "updated_at",
            "created_at",
            "pool_kind",
            "upstream_until",
            "upstream_reason",
        ]) {
            item[k] = row[k].clone();
        }
        let sec = decode(&row["secret"], json!({}));
        let meta = decode(&row["meta"], json!({}));
        if text(&item["name"]).is_empty() {
            item["name"] = row["identity"].clone();
        }
        item["note"] = json!(text(&meta["note"]));
        item["account_type"] = row["kind"].clone();
        item["group_ids"] = decode(&row["group_ids"], json!([]));
        item["privacy_mode"] = meta["pool_privacy_mode"].clone();
        item["credential_fields"] = json!(
            sec.as_object()
                .into_iter()
                .flat_map(|m| m.keys())
                .collect::<Vec<_>>()
        );
        item["has_api_key"] = json!(!text(&sec["api_key"]).is_empty());
        item["has_refresh_token"] =
            json!(sec["refreshable"] == true || !text(&sec["refresh_token"]).is_empty());
        item["paused"] = json!(row["paused"] == 1);
        item["expired"] = json!(row["expired"] == 1);
        item["schedulable"] = json!(row["ready"] == 1);
        let label = if item["paused"] == true {
            "已停用"
        } else if int(&row["temp_until"]) > at {
            "临时暂停"
        } else if item["expired"] == true {
            "已到期"
        } else if int(&row["upstream_until"]) > at {
            "上游限流"
        } else {
            match text(&row["status"]) {
                "active" => "可用",
                "cooldown" => "冷却",
                "dead" => "失效",
                "exhausted" => "耗尽",
                _ => "待检",
            }
        };
        item["status_label"] = json!(label);
        let exp = int(&row["token_exp"]);
        item["expires_at"] = json!((exp > 0).then_some(exp));
        item["expires_in"] = json!((exp > 0).then_some(exp - at));
        item["token_expired"] = json!(exp > 0 && exp <= at);
        item["expiry_warning"] = json!(exp > at && exp <= at + 3600);
        let ch = channels.iter().find(|v| v["name"] == row["channel"]);
        item["channel_loaded"] = json!(ch.is_some());
        item["can_proxy"] =
            json!(ch.is_some_and(|r| int(&r["shared_key"]) == 0) && row["kind"] == "apikey");
        item["capabilities"] = ch.map(|v| json!([v["kind"]])).unwrap_or(json!([]));
        item["models"] = ch.map(|v| account_models(v, &meta)).unwrap_or(json!([]));
        item["model_routes"] = meta["model_routes"].clone();
        item["can_map_models"] = json!(ch.is_some_and(|v| int(&v["shared_key"]) == 0
            && meta["shared_by"].is_null()
            && (v["type"] == "gpt" && !meta["parent_account_id"].is_i64()
                || v["private"] != true && v["type"] != "gpt" && sec["api_key"].is_string())));
        let gpt = row["channel"] == "gpt" && native_parent(&row, &sec);
        if gpt || meta["parent_account_id"].is_i64() {
            item["can_usage"] = json!(true);
            item["can_privacy"] = json!(gpt);
            if sec["refreshable"] == true
                || edition::current().legacy_accounts && sec["refresh_token"].is_string()
            {
                item["capabilities"] = json!(["chat", "refresh_token"]);
            }
            item["parent_account_id"] = meta["parent_account_id"].clone();
            item["gpt_auto_reset_state"] = meta["gpt_auto_reset_state"].clone();
            item["can_proxy"] = json!(meta["parent_account_id"].is_null());
            item["gpt_sync"] = meta["pool_gpt_sync"].clone();
            item["gpt_settings"] = meta["gpt_settings"].clone();
            let profile = &meta["pool_gpt_profile"];
            for key in ["email", "workspace_name", "subscription_expires_at"] {
                item[key] = profile[key].clone();
            }
            item["chatgpt_account_id"] = profile["account_id"].clone();
            item["plan_type"] = [
                &meta["gpt_settings"]["plan_override"],
                &profile["plan_type"],
                &meta["pool_upstream_usage"]["plan_type"],
            ]
            .into_iter()
            .find(|v| !text(v).trim().is_empty())
            .cloned()
            .unwrap_or_default();
            item["auth_mode"] = sec.get("auth_mode").cloned().unwrap_or(json!("oauth"));
            for k in [
                "gpt_profile",
                "gpt_reset_credits",
                "upstream_usage",
                "gpt_referrals",
            ] {
                item[k] = meta[format!("pool_{k}")].clone();
            }
        }
        item["shared_key"] =
            json!(int(&meta["shared_by"]) > 0 || ch.is_some_and(|v| int(&v["shared_key"]) != 0));
        if let Some(ch) = ch {
            let models = test_models(ch, &item["models"], &meta);
            // Keep the configured catalog intact. Only send an override if the
            // probe picker needs a subset of that catalog.
            if models != item["models"] {
                item["test_models"] = models;
            }
        }
        item["inflight"] = json!(
            app.active
                .lock()
                .unwrap()
                .get(&format!("account:{aid}"))
                .copied()
                .unwrap_or(0)
        );
        item["current_rpm"] = json!(
            app.throttle
                .lock()
                .unwrap()
                .get(&format!("pool:{aid}"))
                .map_or(0, |v| v.iter().filter(|e| **e > at - 60).count())
        );
        for (key, map) in &mut costs {
            item[*key]=map.remove(&aid).unwrap_or(json!({"requests":0,"tokens":0,"cost":0,"user_cost":0,"standard_cost":0,"costed":0}));
        }
        accounts.push(item);
    }
    if id.is_some() {
        return Ok(json!({"account":accounts.first().ok_or_else(Error::missing)?}));
    }
    Ok(json!({"accounts":accounts,"total":total,"limit":limit,"offset":offset,"generated_at":at}))
}

pub(crate) fn save(c: &Connection, b: &Value, existing: Option<i64>) -> Result<i64> {
    let mut row = if let Some(id) = existing {
        let row = one(c, "SELECT * FROM accounts WHERE id=?", [id])?;
        if row.is_null() {
            return Err(Error::missing());
        }
        row
    } else {
        let ch = required(b, "channel")?;
        let key = required(&b["credentials"], "api_key")?;
        let generated;
        let identity = if b["identity"] == "" {
            generated = channels::import_identity(c, ch, key, true)?;
            if scalar(
                c,
                "SELECT count(*) FROM accounts WHERE channel=? AND identity=?",
                params![ch, generated],
            )? > 0
            {
                return Err(Error::conflict("该 Key 已在号池中，请编辑已有账号"));
            }
            generated.as_str()
        } else {
            required(b, "identity")?
        };
        if identity.len() > 300
            || !channels::load(c)?
                .iter()
                .any(|v| v["name"] == ch && v["private"] == true && v["stateless_keys"] == true)
                && scalar(
                    c,
                    "SELECT count(*) FROM channels WHERE name=? AND type IN ('openai','video','image','speech') AND shared_key=0",
                    [ch],
                )? == 0
        {
            return Err(Error::bad("无效的渠道或标识"));
        }
        if identity.contains(key) || text(&b["name"]).contains(key) {
            return Err(Error::bad("账号标识不可包含凭据"));
        }
        c.execute("INSERT INTO accounts(channel,identity,secret,meta,account_type,status,created_at,updated_at) VALUES(?,?,'{}','{}','apikey','unchecked',?,?)",params![ch,identity,now(),now()])?;
        one(
            c,
            "SELECT * FROM accounts WHERE id=?",
            [c.last_insert_rowid()],
        )?
    };
    let aid = int(&row["id"]);
    if let Some(before) = b.get("expected_group_ids")
        && before != &decode(&row["group_ids"], json!([]))
    {
        return Err(Error::conflict("账号的分组已变化，请重新读取后再保存"));
    }
    let mut sec = decode(&row["secret"], json!({}));
    let mut meta = decode(&row["meta"], json!({}));
    let native = row["channel"] == "gpt"
        && (native_parent(&row, &sec) || meta["parent_account_id"].is_i64());
    if !sec.is_object()
        || !meta.is_object()
        || !meta["shared_by"].is_null()
        || (sec["refresh_token"].is_string()
            && (!edition::current().legacy_accounts || !native && b["credentials"].is_object()))
    {
        return Err(Error::conflict("仅支持普通 API Key 账号"));
    }
    if b["credentials"].is_object() {
        if native || sec["magpie"].is_string() {
            return Err(Error::conflict("请使用对应渠道的授权入口"));
        }
        let key = required(&b["credentials"], "api_key")?;
        if key.len() > 4096 || !key.bytes().all(|x| x.is_ascii_graphic() && x != b',') {
            return Err(Error::bad("无效的上游密钥"));
        }
        sec["api_key"] = json!(key);
    }
    if sec["api_key"].is_string() && (existing.is_none() || b.get("group_ids").is_some()) {
        let limits = channels::key_groups(c)?;
        let allowed = &limits[text(&row["channel"])];
        if let Some(ids) = b["group_ids"].as_array() {
            channels::check_key_groups(allowed, ids)?;
        } else if existing.is_none() && allowed.is_array() {
            row["group_ids"] = allowed.clone();
        }
    }
    if !b["paused"].is_null() {
        meta["admin_paused"] = json!(
            b["paused"]
                .as_bool()
                .ok_or_else(|| Error::bad("暂停参数无效"))?
        );
    }
    if let Some(note) = b["note"].as_str() {
        meta["note"] = json!(note);
    }
    if let Some(routes) = b.get("model_routes") {
        if let Some(expected) = b.get("expected_model_routes")
            && expected != &meta["model_routes"]
        {
            return Err(Error::conflict("Key 的模型映射已变化，请重新读取"));
        }
        let mut ch = one(
            c,
            "SELECT models,model_map FROM channels WHERE name=? AND shared_key=0 AND type<>'gpt'",
            [text(&row["channel"])],
        )?;
        if native || !sec["api_key"].is_string() || ch.is_null() {
            return Err(Error::bad("仅自建渠道的普通 API Key 可以选择渠道模型"));
        }
        if routes.is_null() {
            meta.as_object_mut().unwrap().remove("model_routes");
        } else {
            let map = routes
                .as_object()
                .ok_or_else(|| Error::bad("请检查模型映射"))?;
            let mut names = std::collections::HashSet::new();
            if map.is_empty()
                || map.len() > 1000
                || map.iter().any(|(k, v)| {
                    !channels::valid_model(k)
                        || !channels::valid_model(text(v))
                        || !names.insert(k.to_lowercase())
                })
                || rows(c, "SELECT name FROM channels", [])?
                    .iter()
                    .any(|r| map.contains_key(text(&r["name"])))
            {
                return Err(Error::bad(
                    "请设置 1 至 1000 项有效映射，对外模型不能重复或与渠道同名",
                ));
            }
            channels::ensure_models(c, map.keys())?;
            let models = decode(&ch["models"], json!([]));
            ch["model_map"] = decode(&ch["model_map"], json!({}));
            if map.keys().any(|id| {
                !channels::has(&models, id) || channels::key_target(&ch, routes, id).is_none()
            }) {
                return Err(Error::bad("只能选择该渠道已配置的模型和对应上游 ID"));
            }
            meta["model_routes"] = routes.clone();
        }
    }
    if native && b["gpt_settings"].is_object() {
        meta["gpt_settings"] = native::policy(&b["gpt_settings"])?;
        if meta["parent_account_id"].is_i64() && meta["gpt_settings"]["auto_reset"] == true {
            return Err(Error::bad("影子账号不能独立自动重置"));
        }
        if meta["parent_account_id"].is_i64() && native::visible(&meta).is_empty() {
            return Err(Error::bad("影子账号必须保留模型白名单"));
        }
    }
    for k in FIELDS {
        let Some(value) = b.get(k) else { continue };
        match k {
            "priority" | "base_rpm" | "concurrency" | "account_expires_at" | "temp_until" => {
                let max = match k {
                    "concurrency" => 10000,
                    "priority" | "base_rpm" => 100000,
                    _ => i64::MAX,
                };
                if value.as_i64().is_none_or(|n| !(0..=max).contains(&n)) {
                    return Err(Error::bad("账号参数超出范围"));
                }
            }
            "window_cost_limit" | "quota_limit" | "quota_daily_limit" | "quota_weekly_limit"
            | "rate_multiplier" => {
                if value
                    .as_f64()
                    .is_none_or(|n| n < 0. || k == "rate_multiplier" && n > 10000.)
                {
                    return Err(Error::bad("倍率或额度不正确"));
                }
            }
            "status"
                if !matches!(
                    text(value),
                    "active" | "unchecked" | "dead" | "cooldown" | "exhausted"
                ) =>
            {
                return Err(Error::bad("账号状态无效"));
            }
            "account_type"
                if value != &row["account_type"]
                    && (value != "apikey" || native || sec["magpie"].is_string()) =>
            {
                return Err(Error::bad("不能更改账号凭据类型"));
            }
            "auto_pause_on_expired" if !value.is_boolean() && value != 0 && value != 1 => {
                return Err(Error::bad("到期设置无效"));
            }
            "name" | "temp_reason" if !value.is_string() || text(value).chars().count() > 500 => {
                return Err(Error::bad("名称或备注无效"));
            }
            "proxy_id"
                if !value.is_null()
                    && scalar(
                        c,
                        "SELECT count(*) FROM pool_proxies WHERE id=? AND enabled=1",
                        [int(value)],
                    )? == 0 =>
            {
                return Err(Error::bad("请选择已启用的代理"));
            }
            "group_ids" => channels::check_groups(c, value)?,
            _ => (),
        }
        row[k] = value.clone();
    }
    let set = FIELDS.map(|s| format!("{s}=?")).join(",");
    let mut args = FIELDS.iter().map(|k| bind(&row[*k])).collect::<Vec<_>>();
    args.extend([
        bind(&sec),
        bind(&meta),
        bind(&json!(now())),
        bind(&json!(aid)),
    ]);
    c.execute(
        &format!("UPDATE accounts SET {set},secret=?,meta=?,updated_at=? WHERE id=?"),
        params_from_iter(args),
    )?;
    if native && b["gpt_settings"].is_object() {
        native::rebuild(c)?
    }
    Ok(aid)
}
fn stats(c: &Connection, id: i64, days: i64) -> Result<Value> {
    let periods = |start| {
        let source = reports::daily::window(None, start, None);
        one(
            c,
            &format!("SELECT {USAGE} FROM {source} WHERE upstream_account_id=?"),
            [id],
        )
    };
    let since = now() - days * 86400;
    let source = reports::daily::window(None, since, None);
    let series = rows(
        c,
        &format!(
            "SELECT date(day,'unixepoch','+8 hours') AS day,{USAGE} FROM {source} WHERE upstream_account_id=? GROUP BY day ORDER BY day"
        ),
        [id],
    )?;
    let models = rows(
        c,
        &format!(
            "SELECT model,{USAGE} FROM {source} WHERE upstream_account_id=? GROUP BY model ORDER BY requests DESC"
        ),
        [id],
    )?;
    let recent = rows(
        c,
        "SELECT id,model,input_tokens,output_tokens,cost,actual_cost,account_cost,duration_ms,created_at FROM usage_logs WHERE upstream_account_id=? ORDER BY id DESC LIMIT 30",
        [id],
    )?;
    Ok(
        json!({"summary":periods(since)?,"days":days,"series":series,"models":models,"recent":recent,
        "tracking_since":setting(c,"pool_usage_tracking_since",Value::Null)?,"windows":{"5h":periods(now()-18000)?,"7d":periods(now()-604800)?}}),
    )
}

fn test_models(ch: &Value, models: &Value, meta: &Value) -> Value {
    if ch["plugin_blocked"] == true {
        return json!([]);
    }
    Value::Array(
        models
            .as_array()
            .into_iter()
            .flatten()
            .filter(|m| {
                channels::chat_model(ch, text(m))
                    && !channels::has(&ch["paused_models"], text(m))
                    && (int(&ch["shared_key"]) == 0
                        || sharing::verified_for_test(ch, meta, text(m)))
            })
            .cloned()
            .collect(),
    )
}

pub(crate) fn test_channel(c: &Connection, aid: i64, selection: &Value) -> Result<Value> {
    let acct = batch::checked(c, aid, selection)?;
    let mut ch = channels::load(c)?
        .into_iter()
        .find(|v| v["name"] == acct["channel"])
        .ok_or_else(Error::missing)?;
    if ch["plugin_blocked"] == true {
        return Err(Error::bad("渠道插件未启用"));
    }
    let meta = decode(&acct["meta"], json!({}));
    ch["models"] = account_models(&ch, &meta);
    ch["models"] = test_models(&ch, &ch["models"], &meta);
    Ok(ch)
}

pub(crate) fn handle(
    app: &App,
    c: &Connection,
    cx: &Call,
    tail: &[&str],
    uid: i64,
) -> Result<Value> {
    let id = || {
        tail.get(1)
            .and_then(|s| s.parse::<i64>().ok())
            .ok_or_else(Error::missing)
    };
    match (cx.method.as_str(), tail) {
        ("GET", ["options"]) => options(c),
        ("POST", ["accounts", _, "spark"]) => write(c, |tx| native::shadow(app, tx, id()?, cx)),
        ("POST", ["import", "preview"] | ["import"])
            if cx.body["channel"] == "gpt" && cx.body["pool_kind"] != "key" =>
        {
            native::import(app, c, &cx.body, tail.len() == 2)
        }
        ("POST", ["import", "preview"]) => transfer::import(c, &cx.body, true),
        ("POST", ["import"]) => transfer::import(c, &cx.body, false),
        ("POST", ["export"]) => transfer::export(c, cx),
        (_, ["proxies", p @ ..]) => proxies::legacy(c, cx, p),
        ("GET", ["summary"]) => summary(c, cx),
        ("GET", []) => list(app, c, cx, None),
        ("GET", ["accounts", _]) => list(app, c, cx, Some(id()?)),
        ("GET", ["accounts", _, "stats"]) => stats(c, id()?, cx.n("days", 30).clamp(1, 90)),
        ("GET", ["accounts", _, "models"]) => {
            let ch = test_channel(c, id()?, &Value::Null)?;
            if ch["type"] == "gpt" {
                let mut catalog = native::catalog(c, id()?)?;
                if let Some(items) = catalog["models"].as_array_mut() {
                    items.retain(|item| channels::has(&ch["models"], text(&item["id"])));
                }
                return Ok(catalog);
            }
            let models: Vec<_> = ch["models"]
                .as_array()
                .into_iter()
                .flatten()
                .map(|v| json!({"id":v,"name":v,"description":""}))
                .collect();
            Ok(json!({"models":models,"allow_custom":false,"source":"configured"}))
        }
        ("PUT", ["accounts", _, "plan"]) => write(c, |tx| {
            let aid = id()?;
            let ch = test_channel(tx, aid, &Value::Null)?;
            let model = required(&cx.body, "model")?;
            let interval = int(&cx.body["interval_seconds"]);
            let enabled = cx
                .body
                .get("enabled")
                .map_or(Some(true), Value::as_bool)
                .ok_or_else(|| Error::bad("开关无效"))?;
            if !channels::has(&ch["models"], model) || !(300..=2592000).contains(&interval) {
                return Err(Error::bad("请检查测试模型和间隔"));
            }
            tx.execute("INSERT INTO pool_test_plans(account_id,model,interval_seconds,enabled,next_run) VALUES(?,?,?,?,?)
                ON CONFLICT(account_id) DO UPDATE SET model=excluded.model,interval_seconds=excluded.interval_seconds,enabled=excluded.enabled,next_run=excluded.next_run",
                params![aid,model,interval,enabled,now()+interval])?;
            Ok(json!({"ok":true}))
        }),
        ("GET", ["accounts", _, "tests"]) => {
            let aid = id()?;
            if scalar(c, "SELECT count(*) FROM accounts WHERE id=?", [aid])? == 0 {
                return Err(Error::missing());
            }
            let plan = one(c, "SELECT * FROM pool_test_plans WHERE account_id=?", [aid])?;
            let mut history = rows(
                c,
                "SELECT id,created_at,result FROM pool_test_results WHERE account_id=? ORDER BY id DESC LIMIT 30",
                [aid],
            )?;
            for item in &mut history {
                let result = decode(&item["result"], json!({}));
                item.as_object_mut().unwrap().remove("result");
                if let Some(map) = result.as_object() {
                    item.as_object_mut().unwrap().extend(map.clone());
                }
            }
            Ok(json!({"plan":plan,"history":history}))
        }
        ("POST", ["accounts"]) | ("PATCH", ["accounts", _]) => write(c, |tx| {
            let routes = cx
                .body
                .get("model_routes")
                .unwrap_or(&cx.body["gpt_settings"]["model_mapping"]);
            crate::catalog::admin::restore_mappings(tx, &cx.body, routes, uid)?;
            let aid = save(
                tx,
                &cx.body,
                if cx.method == "PATCH" {
                    Some(id()?)
                } else {
                    None
                },
            )?;
            let mut data = list(app, tx, cx, Some(aid))?;
            if let Some(restored) = cx.body["restore_models"].as_object()
                && restored
                    .keys()
                    .any(|name| !channels::has(&data["account"]["models"], name))
            {
                return Err(Error::bad("重新添加的型号必须在本次账号映射中"));
            }
            crate::pricing::apply_links(tx, &cx.body, &data["account"]["models"], uid)?;
            data["ok"] = json!(true);
            Ok(data)
        }),
        ("POST", ["preview"]) => batch::preview(c, cx),
        ("POST", ["accounts", _, "duplicate"]) => {
            write(c, |tx| batch::duplicate(app, tx, cx, id()?))
        }
        ("POST", ["accounts", _, "action", action]) => batch::single(app, c, cx, id()?, action),
        _ => Err(Error::missing()),
    }
}
