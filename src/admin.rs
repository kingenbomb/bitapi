use crate::storage::{Connection, params_from_iter};
use crate::{db::*, *};
use rusqlite::params;
use std::collections::{BTreeMap, BTreeSet};

fn yes(v: &Value) -> bool {
    v == true || v == 1
}
fn group_accounts(c: &Connection, id: i64) -> Result<Vec<Value>> {
    rows(
        c,
        "SELECT id,channel,name,identity FROM accounts WHERE ? IN (SELECT CAST(value AS BIGINT) FROM json_each(group_ids)) ORDER BY id",
        [id],
    )
}

fn set_rates(c: &Connection, gid: i64, b: &Value) -> Result<()> {
    let Some(rates) = b.get("user_rates") else {
        return Ok(());
    };
    let current = user_rates(c, gid)?;
    if b.get("expected_user_rates").unwrap_or(&json!({})) != &current {
        return Err(Error::conflict("用户专属倍率已变化，请重新打开分组"));
    }
    let rates = rates
        .as_object()
        .ok_or_else(|| Error::bad("请检查专属倍率"))?;
    let mut ids = vec![];
    for (uid, rate) in rates {
        let id = uid
            .parse::<i64>()
            .ok()
            .filter(|n| *n > 0 && n.to_string() == *uid)
            .ok_or_else(|| Error::bad("用户编号无效"))?;
        if !rate.as_f64().is_some_and(|v| v >= 0. && v.is_finite()) {
            return Err(Error::bad("专属倍率必须是非负数"));
        }
        ids.push(id);
    }
    if scalar(
        c,
        "SELECT count(*) FROM users WHERE id IN (SELECT value FROM json_each(?))",
        [json!(ids).to_string()],
    )? != ids.len() as i64
    {
        return Err(Error::bad("专属倍率对应的用户不存在"));
    }
    if current != b["user_rates"] {
        put_setting(c, &format!("group_user_rates:{gid}"), &b["user_rates"])?;
    }
    Ok(())
}

// Account membership has one owner, accounts.group_ids. Never turn a last
// unbind into an unrestricted, active credential.
fn bind_accounts(c: &Connection, id: i64, b: &Value) -> Result<()> {
    let Some(ids) = b.get("account_ids") else {
        return Ok(());
    };
    let desired = ids.as_array().ok_or_else(|| Error::bad("请选择上游账号"))?;
    let old = group_accounts(c, id)?;
    let before: Vec<_> = old.iter().map(|r| int(&r["id"])).collect();
    if let Some(expected) = b.get("expected_account_ids")
        && !same_members(expected, &json!(before))
    {
        return Err(Error::conflict("账号绑定已变化，请刷新分组后再试"));
    }
    let before: BTreeSet<_> = before.into_iter().collect();
    let selected = desired
        .iter()
        .map(|v| portal::record_id(v).ok_or_else(|| Error::bad("账号编号无效")))
        .collect::<Result<BTreeSet<_>>>()?;
    if selected.len() != desired.len() {
        return Err(Error::bad("上游账号重复"));
    }
    let changes: Vec<_> = before.symmetric_difference(&selected).copied().collect();
    if changes.is_empty() {
        return Ok(());
    }
    // Group membership is independent of the credential type. Never rewrite
    // credentials, mappings or provider-specific fields when selecting a channel.
    let changed = rows(
        c,
        "SELECT id,channel,group_ids,meta,json_type(secret,'$.api_key') credential FROM accounts WHERE id IN (SELECT value FROM json_each(?))",
        [json!(changes).to_string()],
    )?;
    if changed.len() != changes.len() {
        return Err(Error::conflict("账号列表已变化，请重新选择"));
    }
    let limits = channels::key_groups(c)?;
    for row in changed {
        let aid = int(&row["id"]);
        let mut groups = decode(&row["group_ids"], Value::Null);
        let list = groups
            .as_array_mut()
            .ok_or_else(|| Error::conflict("账号不存在或分组异常"))?;
        list.retain(|v| *v != id);
        if selected.contains(&aid) {
            if row["credential"] == "text"
                && decode(&row["meta"], Value::Null)["shared_by"].is_null()
            {
                channels::check_key_groups(&limits[text(&row["channel"])], &[json!(id)])?;
            }
            if list.len() >= 200 {
                return Err(Error::bad("账号绑定的用户分组不能超过 200 个"));
            }
            list.push(json!(id));
        }
        if list.is_empty() {
            let mut meta = decode(&row["meta"], Value::Null);
            if !meta.is_object() {
                return Err(Error::conflict("账号配置异常"));
            }
            meta["admin_paused"] = json!(true);
            c.execute(
                "UPDATE accounts SET group_ids='[]',meta=?,updated_at=? WHERE id=?",
                params![meta.to_string(), now(), aid],
            )?;
        } else {
            c.execute(
                "UPDATE accounts SET group_ids=?,updated_at=? WHERE id=?",
                params![groups.to_string(), now(), aid],
            )?;
        }
    }
    Ok(())
}
fn same_members(expected: &Value, stored: &Value) -> bool {
    let (Some(expected), Some(stored)) = (expected.as_array(), stored.as_array()) else {
        return false;
    };
    expected.len() == stored.len()
        && expected.iter().zip(stored).all(|(id, previous)| {
            portal::record_id(id).is_some_and(|n| previous.as_i64() == Some(n))
        })
}

// The list decodes supported_models, whereas the write snapshot reads the
// stored JSON. Hash the same configuration on both paths before adding any
// presentation fields or live inventory counts.
fn group_version(group: &Value, rates: &Value, notice: &Value) -> String {
    let mut config = group.clone();
    config["supported_models"] = decode(&group["supported_models"], json!([]));
    config["user_rates"] = rates.clone();
    if !text(notice).is_empty() {
        config["plaza_notice"] = notice.clone();
    }
    privacy::digest(&config.to_string())
}

fn stored_group_version(c: &Connection, group: &Value) -> Result<String> {
    let id = int(&group["id"]);
    Ok(group_version(
        group,
        &user_rates(c, id)?,
        &plaza_notice(c, id)?,
    ))
}

fn group_inventory(c: &Connection, cx: &Call, path: &[&str]) -> Result<Value> {
    if path.is_empty() {
        let mut groups = catalog::groups(c)?;
        let rules = channels::policies(c)?;
        let mut rates = BTreeMap::new();
        let mut notices = BTreeMap::new();
        for setting in rows(
            c,
            "SELECT g.id,s.key,s.value FROM groups g JOIN settings s
             ON s.key IN ('group_user_rates:'||g.id,'group_plaza_notice:'||g.id)",
            [],
        )? {
            let value =
                serde_json::from_str(text(&setting["value"])).map_err(|_| Error::internal())?;
            let map = if text(&setting["key"]).starts_with("group_plaza_notice:") {
                &mut notices
            } else {
                &mut rates
            };
            map.insert(int(&setting["id"]), value);
        }
        let mut counts = BTreeMap::<i64, BTreeMap<String, i64>>::new();
        for row in rows(
            c,
            "SELECT channel,group_ids,count(*) n FROM accounts GROUP BY channel,group_ids",
            [],
        )? {
            for id in decode(&row["group_ids"], Value::Null)
                .as_array()
                .into_iter()
                .flatten()
                .filter_map(Value::as_i64)
                .collect::<BTreeSet<_>>()
            {
                *counts
                    .entry(id)
                    .or_default()
                    .entry(text(&row["channel"]).to_owned())
                    .or_default() += int(&row["n"]);
            }
        }
        for g in &mut groups {
            let gid = int(&g["id"]);
            let overrides = rates.remove(&gid).unwrap_or_else(|| json!({}));
            let notice = notices.remove(&gid).unwrap_or_else(|| json!(""));
            g["config_version"] = json!(group_version(g, &overrides, &notice));
            g["plaza_notice"] = notice;
            g["account_channels"] = json!(counts.remove(&gid).unwrap_or_default());
            g["user_rates"] = overrides;
            g["key_user_ids"] = decode(&g["key_user_ids"], json!([]));
            portal::preserve_large_ids(g, &["id", "key_user_ids"]);
            g["excluded_models"] = json!(catalog::admin::exceptions(&rules, g));
        }
        return Ok(json!({"groups":groups}));
    }
    if path == ["accounts"] {
        let channel = cx.query("channel");
        if channel.is_empty() {
            let limits = channels::key_groups(c)?;
            let mut options = rows(c, "SELECT channel,count(*) total,
                SUM(CASE WHEN json_type(secret,'$.api_key')='text' AND json_extract(meta,'$.shared_by') IS NULL THEN 1 ELSE 0 END) managed
                FROM accounts GROUP BY channel ORDER BY channel", [])?;
            for row in &mut options {
                row["group_ids"] = limits[text(&row["channel"])].clone();
                portal::preserve_large_ids(row, &["group_ids"]);
            }
            return Ok(json!({"channels":options}));
        }
        let mut accounts = rows(
            c,
            "SELECT id,channel,name,identity,CASE WHEN json_type(secret,'$.api_key')='text' AND json_extract(meta,'$.shared_by') IS NULL THEN 1 ELSE 0 END managed FROM accounts WHERE channel=? ORDER BY id",
            [channel],
        )?;
        for account in &mut accounts {
            portal::preserve_large_ids(account, &["id"]);
        }
        return Ok(json!({"accounts":accounts}));
    }
    if let [id, "bindings"] = path {
        let gid = id.parse().map_err(|_| Error::missing())?;
        let g = one(c, "SELECT key_user_ids FROM groups WHERE id=?", [gid])?;
        if g.is_null() {
            return Err(Error::missing());
        }
        let rates = user_rates(c, gid)?;
        let rate_ids = rates
            .as_object()
            .into_iter()
            .flat_map(|r| r.keys())
            .filter_map(|id| id.parse::<i64>().ok())
            .collect::<Vec<_>>();
        let mut users = rows(
            c,
            "SELECT id,email,display_name FROM users WHERE id IN (SELECT value FROM json_each(?)) OR id IN (SELECT value FROM json_each(?)) ORDER BY id",
            params![text(&g["key_user_ids"]), json!(rate_ids).to_string()],
        )?;
        for user in &mut users {
            portal::preserve_large_ids(user, &["id"]);
        }
        let mut accounts = group_accounts(c, gid)?;
        for account in &mut accounts {
            portal::preserve_large_ids(account, &["id"]);
        }
        return Ok(json!({"users":users,"accounts":accounts}));
    }
    Err(Error::missing())
}

pub(crate) fn groups(c: &Connection, cx: &Call, path: &[&str], actor: i64) -> Result<Value> {
    if cx.method == "GET" {
        return read_snapshot(c, |tx| group_inventory(tx, cx, path));
    }
    write(c, |tx| {
        let mut g = match (cx.method.as_str(), path) {
            ("POST", []) => {
                json!({"rate_multiplier":1.0,"billing_policy":"free","status":"active","limit_unit":"requests","supported_models":[],"key_access":"exclusive","key_user_ids":[],
                    "concurrency_limit":0,"daily_limit":0,"weekly_limit":0,"monthly_limit":0,"price":0.0,"duration_hours":0})
            }
            ("DELETE" | "PATCH", [id]) => {
                let g = one(tx, "SELECT * FROM groups WHERE id=?", [*id])?;
                if g.is_null() {
                    return Err(Error::missing());
                }
                if let Some(expected) = cx.body.get("expected_config_version")
                    && expected != &stored_group_version(tx, &g)?
                {
                    return Err(Error::conflict("分组配置已变化，请刷新后再试"));
                }
                if cx.method == "DELETE" {
                    if yes(&g["is_default"]) {
                        return Err(Error::bad("不能删除默认分组"));
                    }
                    if scalar(
                        tx,
                        "SELECT count(*) FROM users WHERE group_id=?1 OR plan_group_id=?1",
                        [*id],
                    )? > 0
                    {
                        return Err(Error::conflict("分组仍有用户或套餐引用"));
                    }
                    if scalar(
                        tx,
                        "SELECT count(*) FROM api_keys WHERE route_group_id=?",
                        [*id],
                    )? > 0
                        || !group_accounts(tx, int(&g["id"]))?.is_empty()
                    {
                        return Err(Error::conflict("请先解除分组的密钥和上游账号绑定"));
                    }
                    if let Some((name, _)) =
                        channels::key_groups(tx)?.as_object().and_then(|limits| {
                            limits.iter().find(|(_, ids)| {
                                ids.as_array().is_some_and(|ids| ids.contains(&g["id"]))
                            })
                        })
                    {
                        return Err(Error::conflict(format!("请先从渠道「{name}」移除此分组")));
                    }
                    tx.execute("DELETE FROM model_pricing WHERE group_id=?", [*id])?;
                    let gid = int(&g["id"]);
                    tx.execute(
                        "DELETE FROM settings WHERE key IN (?,?)",
                        [
                            format!("group_user_rates:{gid}"),
                            format!("group_plaza_notice:{gid}"),
                        ],
                    )?;
                    tx.execute("DELETE FROM groups WHERE id=?", [*id])?;
                    return Ok(json!({"ok":true}));
                }
                g
            }
            _ => return Err(Error::missing()),
        };
        let fields = [
            "name",
            "rate_multiplier",
            "billing_policy",
            "status",
            "limit_unit",
            "supported_models",
            "key_access",
            "key_user_ids",
            "concurrency_limit",
            "daily_limit",
            "weekly_limit",
            "monthly_limit",
            "price",
            "duration_hours",
            "is_default",
            "listed",
            "notes",
        ];
        if let Some(expected) = cx.body.get("expected_supported_models")
            && expected != &decode(&g["supported_models"], json!([]))
        {
            return Err(Error::conflict("分组的模型授权已变化，请刷新后再试"));
        }
        let previous_members = decode(&g["key_user_ids"], json!([]));
        if let Some(expected) = cx.body.get("expected_key_user_ids")
            && !same_members(expected, &previous_members)
        {
            return Err(Error::conflict("专属用户已变化，请刷新后再试"));
        }
        for k in fields {
            if k != "key_user_ids" && !cx.body[k].is_null() {
                g[k] = cx.body[k].clone();
            }
        }
        let name = required(&g, "name")?.to_string();
        if name.chars().count() > 64
            || !matches!(text(&g["billing_policy"]), "free" | "balance" | "quota")
            || !matches!(text(&g["status"]), "active" | "disabled")
            || !matches!(text(&g["limit_unit"]), "requests" | "tokens")
            || ["rate_multiplier", "price"]
                .iter()
                .any(|k| g[*k].as_f64().is_none_or(|x| x < 0.))
            || [
                "concurrency_limit",
                "daily_limit",
                "weekly_limit",
                "monthly_limit",
                "duration_hours",
            ]
            .iter()
            .any(|k| g[*k].as_i64().is_none_or(|n| n < 0))
        {
            return Err(Error::bad("请检查分组策略、倍率和用量限制"));
        }
        if yes(&g["listed"]) {
            return Err(Error::bad("分组不再单独上架，请使用订阅套餐"));
        }
        if !matches!(text(&g["key_access"]), "public" | "exclusive") {
            return Err(Error::bad("分组可见范围只能选择公开或专属"));
        }
        if g["key_access"] == "exclusive" {
            if let Some(ids) = cx.body.get("key_user_ids") {
                let members = ids
                    .as_array()
                    .ok_or_else(|| Error::bad("专属用户格式错误"))?;
                let ids = members
                    .iter()
                    .map(|id| portal::record_id(id).ok_or_else(|| Error::bad("专属用户格式错误")))
                    .collect::<Result<Vec<_>>>()?;
                let encoded = serde_json::to_string(&ids).map_err(|_| Error::internal())?;
                let users = rows(
                    tx,
                    "SELECT id,status FROM users WHERE id IN (SELECT CAST(value AS BIGINT) FROM json_each(?))",
                    [&encoded],
                )?;
                if users.len() != members.len() {
                    return Err(Error::bad("专属用户重复或不存在"));
                }
                // A full edit re-sends retained grants. Only additions need fresh eligibility.
                let previous: BTreeSet<_> = previous_members
                    .as_array()
                    .into_iter()
                    .flatten()
                    .filter_map(Value::as_i64)
                    .collect();
                for user in users {
                    if previous.contains(&int(&user["id"])) {
                        continue;
                    }
                    if g["status"] == "disabled" {
                        return Err(Error::bad("停用的专属分组不能新增授权，请先启用分组"));
                    }
                    if user["status"] == "deleted" {
                        return Err(Error::bad("不能为已删除的账户新增专属分组授权"));
                    }
                }
                g["key_user_ids"] = Value::String(encoded);
            }
        } else {
            g["key_user_ids"] = json!([]);
        }
        g["name"] = json!(name);
        for k in ["is_default", "listed"] {
            g[k] = json!(i64::from(yes(&g[k])));
        }
        g["supported_models"] = json!(keys::list_values(&decode(
            &g["supported_models"],
            json!([])
        ))?);
        if cx.method == "PATCH" && cx.body.get("supported_models").is_some() {
            catalog::admin::sync_group(tx, &g, actor)?;
        }
        if g["is_default"] == 1 && cx.body.get("is_default").is_some() {
            if let Some(expected) = cx.body.get("expected_default_group_id") {
                let current = one(
                    tx,
                    "SELECT id FROM groups WHERE is_default=1 ORDER BY id LIMIT 1",
                    [],
                )?;
                let matches = if current.is_null() {
                    expected.is_null()
                } else {
                    portal::record_id(expected) == current["id"].as_i64()
                };
                if !matches {
                    return Err(Error::conflict("默认分组已变化，请刷新后再试"));
                }
            }
            tx.execute("UPDATE groups SET is_default=0 WHERE is_default=1", [])?;
        }
        let mut args: Vec<_> = fields.iter().map(|k| bind(&g[*k])).collect();
        let id = if cx.method == "POST" {
            args.push(bind(&json!(now())));
            tx.execute(
                &format!(
                    "INSERT INTO groups({},created_at) VALUES(?,?,?,?,?,?,?,?,?,?,?,?,?,?,?,?,?,?)",
                    fields.join(",")
                ),
                params_from_iter(args),
            )?;
            tx.last_insert_rowid()
        } else {
            args.push(bind(&g["id"]));
            tx.execute(
                &format!(
                    "UPDATE groups SET {} WHERE id=?",
                    fields.map(|s| format!("{s}=?")).join(",")
                ),
                params_from_iter(args),
            )?;
            int(&g["id"])
        };
        bind_accounts(tx, id, &cx.body)?;
        set_rates(tx, id, &cx.body)?;
        if let Some(notice) = cx.body.get("plaza_notice") {
            let notice = notice
                .as_str()
                .ok_or_else(|| Error::bad("模型广场提示须为文本"))?
                .trim();
            if notice.chars().count() > 500 {
                return Err(Error::bad("模型广场提示最多 500 个字符"));
            }
            let key = format!("group_plaza_notice:{id}");
            if notice.is_empty() {
                tx.execute("DELETE FROM settings WHERE key=?", [key])?;
            } else {
                put_setting(tx, &key, &json!(notice))?;
            }
        }
        let mut result = json!({"ok":true,"id":id});
        portal::preserve_large_ids(&mut result, &["id"]);
        if cx.body.get("expected_config_version").is_some() {
            // The user drawer may make another change without reopening.
            let stored = one(tx, "SELECT * FROM groups WHERE id=?", [id])?;
            result["config_version"] = json!(stored_group_version(tx, &stored)?);
        }
        Ok(result)
    })
}

fn list_users(c: &Connection, cx: &Call, actor: i64) -> Result<Value> {
    let at = now();
    let since = at - 86400 * cx.n("days", 7).clamp(1, 90);
    let tx = c.unchecked_transaction()?;
    let (limit, offset) = (cx.n("limit", 100).clamp(1, 500), cx.n("offset", 0).max(0));
    let mut filters = vec!["1=1"];
    let mut p = vec![];
    for (k, sql) in [
        ("role", "role=?"),
        ("status", "status=?"),
        ("user_id", "id=?"),
        (
            "group_id",
            "EXISTS (SELECT 1 FROM groups g WHERE g.id=? AND g.status='active' AND (g.key_access='public' OR (g.key_access='exclusive' AND users.id IN (SELECT CAST(value AS BIGINT) FROM json_each(g.key_user_ids)))))",
        ),
    ] {
        if !cx.query(k).is_empty() {
            filters.push(sql);
            p.push(json!(cx.query(k)));
        }
    }
    for (k, sql) in [
        ("totp", "(coalesce(totp_secret,'')<>'')=?"),
        ("verified", "(coalesce(email_verified_at,0)>0)=?"),
    ] {
        if !cx.query(k).is_empty() {
            filters.push(sql);
            p.push(json!(matches!(cx.query(k), "1" | "true")));
        }
    }
    let q = cx.query("q").trim();
    if !q.is_empty() {
        filters.push("(instr(lower(email),lower(?))>0 OR instr(lower(display_name),lower(?))>0 OR aff_code=upper(?) OR id IN (SELECT owner FROM referral_codes WHERE active=1 AND code=upper(?)) OR id=?)");
        p.extend(vec![json!(q); 4]);
        p.push(json!(
            q.trim_start_matches('#').parse::<i64>().unwrap_or(-1)
        ));
    }
    match cx.query("scope") {
        "team" => filters.push(
            "EXISTS(SELECT 1 FROM team_members m WHERE m.user_id=users.id AND m.ended IS NULL)",
        ),
        "personal" => filters.push(
            "NOT EXISTS(SELECT 1 FROM team_members m WHERE m.user_id=users.id AND m.ended IS NULL)",
        ),
        "created" => {
            filters.push("created_at>=?");
            p.push(json!(since));
        }
        "used" => {
            filters.push(
                "EXISTS(SELECT 1 FROM usage_logs l WHERE l.user_id=users.id AND l.created_at>=?)",
            );
            p.push(json!(since));
        }
        _ => (),
    }
    let order = match cx.query("sort") {
        "oldest" => "created_at ASC NULLS LAST,id ASC",
        "spent" => "total_spent DESC NULLS LAST,id DESC",
        "last" => {
            "(SELECT max(created_at) FROM usage_logs WHERE user_id=users.id) DESC NULLS LAST,id DESC"
        }
        "balance" => "balance DESC NULLS LAST,id DESC",
        _ => "id DESC",
    };
    let w = filters.join(" AND ");
    let total = scalar(
        &tx,
        &format!("SELECT count(*) FROM users WHERE {w}"),
        params_from_iter(p.iter().map(bind)),
    )?;
    p.extend([json!(limit), json!(offset)]);
    let mut users=rows(&tx,&format!("SELECT id,email,role,status,group_id,balance,total_spent,email_verified_at,display_name,avatar,
        inviter_id,aff_code,plan_group_id,plan_expires_at,created_at,password_changed_at,coalesce(totp_secret,'')<>'' totp_enabled,
        (SELECT code FROM referral_codes WHERE owner=users.id AND active=1) custom_code FROM users WHERE {w} ORDER BY {order} LIMIT ? OFFSET ?"),params_from_iter(p.iter().map(bind)))?;
    let activity = matches!(cx.query("include_activity"), "true" | "1");
    let mut details = json!({});
    if activity {
        let ids = users.iter().map(|v| int(&v["id"])).collect::<Vec<_>>();
        let source = reports::daily::window(None, since, None);
        let effective_groups = keys::EFFECTIVE_GROUPS;
        for mut row in rows(&tx,&format!("WITH page AS (SELECT * FROM users WHERE id IN (SELECT value FROM json_each(?1))), {effective_groups},
         activity AS (SELECT user_id,sum(requests) requests,
         sum(requests) FILTER (WHERE reason='done') succeeded,
         sum(input_tokens) input,sum(output_tokens) output,sum(actual_cost) cost FROM {source} WHERE user_id IN (SELECT id FROM page) GROUP BY user_id)
         SELECT u.id,s.issued_at login_at,s.login_network,lim.rpm,lim.concurrent,g.concurrency_limit,g.id effective_group_id,
         coalesce(l.requests,0) requests,coalesce(l.succeeded,0) succeeded,coalesce(l.input,0) input,coalesce(l.output,0) output,coalesce(l.cost,0) cost,
         (SELECT count(*) FROM api_keys WHERE user_id=u.id) keys,
         (SELECT count(*) FROM users WHERE inviter_id=u.id) invited,
         (SELECT coalesce(sum(amount),0) FROM credit_ledger WHERE user_id=u.id AND reason='affiliate') rewards,
         (SELECT group_concat(t.name,'、') FROM team_members m JOIN teams t ON m.team_id=t.id WHERE m.user_id=u.id AND m.ended IS NULL) teams,
         (SELECT max(created_at) FROM usage_logs WHERE user_id=u.id) last_call,
         (SELECT last_at FROM usage_totals WHERE user_id=u.id AND reason='done') last_success
         FROM page u LEFT JOIN activity l ON u.id=l.user_id LEFT JOIN signup_limits lim ON u.id=lim.user_id
         LEFT JOIN personal_sessions s ON s.sid=(SELECT sid FROM personal_sessions WHERE user_id=u.id ORDER BY issued_at DESC,rowid DESC LIMIT 1)
         LEFT JOIN effective e ON e.id=u.id LEFT JOIN groups g ON g.id=e.gid"),
         params![json!(ids).to_string()])?{
            let id=row["id"].to_string();
            row["concurrency"]=json!([int(&row["concurrent"]),int(&row["concurrency_limit"])].into_iter().filter(|n|*n>0).min().unwrap_or(0));
            details[id]=row;
        }
    }
    for u in &mut users {
        portal::preserve_large_ids(u, &["id", "inviter_id", "group_id", "plan_group_id"]);
        u["totp_enabled"] = json!(yes(&u["totp_enabled"]));
        if activity {
            u["activity"] = details[u["id"].to_string()].take();
            portal::preserve_large_ids(&mut u["activity"], &["effective_group_id"]);
        }
    }
    let mut result = json!({"users":users,"total":total,"limit":limit,"offset":offset});
    if matches!(cx.query("include_context"), "1" | "true") {
        result["context"] = json!({"groups":rows(&tx,"SELECT id,name,key_access FROM groups WHERE status='active' ORDER BY id",[])?,"actor_id":actor,"active_admins":scalar(&tx,"SELECT count(*) FROM users WHERE role='admin' AND status='active'",[])?});
        portal::preserve_large_ids(&mut result["context"], &["actor_id"]);
        for group in result["context"]["groups"].as_array_mut().unwrap() {
            portal::preserve_large_ids(group, &["id"]);
        }
        if activity {
            result["overview"]=one(&tx,"SELECT count(*) total,count(CASE WHEN created_at>=?1 THEN 1 END) created,
            count(CASE WHEN email_verified_at>0 THEN 1 END) verified,count(CASE WHEN status='active' THEN 1 END) enabled,
            (SELECT count(distinct l.user_id) FROM usage_totals l JOIN users u ON u.id=l.user_id WHERE l.last_at>=?1) used FROM users",[since])?;
        }
    }
    tx.commit()?;
    Ok(result)
}
pub(crate) fn users(c: &Connection, cx: &Call, path: &[&str], actor: i64) -> Result<Value> {
    if cx.method == "GET" && path.is_empty() {
        return list_users(c, cx, actor);
    }
    let id = path
        .first()
        .and_then(|s| s.parse::<i64>().ok())
        .ok_or_else(Error::missing)?;
    let b = &cx.body;
    let new_hash = if path.len() == 2 && path[1] == "password" && cx.method == "POST" {
        let password = text(&b["new_password"]);
        if !(6..=128).contains(&password.chars().count()) {
            return Err(Error::bad("密码长度不正确"));
        }
        Some(auth::hash(password))
    } else {
        None
    };
    write(c, |tx| {
        let u = one(
            tx,
            "SELECT id,role,status,group_id FROM users WHERE id=?",
            [id],
        )?;
        if u.is_null() {
            return Err(Error::missing());
        }
        if u["status"] == "deleted" {
            return Err(Error::conflict("账户已删除"));
        }
        match (cx.method.as_str(), path) {
            ("PATCH", [_]) => {
                let role = b["role"].as_str().unwrap_or(text(&u["role"]));
                let status = b["status"].as_str().unwrap_or(text(&u["status"]));
                if !matches!(role, "admin" | "user") || !matches!(status, "active" | "disabled") {
                    return Err(Error::bad("角色或状态无效"));
                }
                if (role != "admin" || status != "active")
                    && u["role"] == "admin"
                    && u["status"] == "active"
                    && scalar(
                        tx,
                        "SELECT count(*) FROM users WHERE role='admin' AND status='active'",
                        [],
                    )? <= 1
                {
                    return Err(Error::bad("不能停用或降级最后一名管理员"));
                }
                // Role and status edits must also work for accounts created before the cutover.
                let gid = if let Some(id) = b.get("group_id") {
                    let gid = portal::record_id(id).ok_or_else(|| Error::bad("分组编号无效"))?;
                    if scalar(
                        tx,
                        "SELECT count(*) FROM groups WHERE id=? AND status='active' AND key_access='public'",
                        [gid],
                    )? == 0
                    {
                        return Err(Error::bad("请选择已启用的公开分组，专属分组需单独授权"));
                    }
                    Some(gid)
                } else {
                    u["group_id"].as_i64()
                };
                tx.execute(
                    "UPDATE users SET role=?,status=?,group_id=? WHERE id=?",
                    params![role, status, gid, id],
                )?;
            }
            ("POST", [_, "balance"]) => {
                let amount = b["amount"]
                    .as_f64()
                    .filter(|n| n.is_finite() && *n != 0.)
                    .ok_or_else(|| Error::bad("调额金额必须为非零数值"))?;
                if amount < 0. && -amount > num(&wallet::funds(tx, id)?["available"]) + 1e-12 {
                    return Err(Error::bad("可用余额不足"));
                }
                let key = format!("admin:{actor}:{id}:{}", auth::random_hex::<16>());
                wallet::credit(
                    tx,
                    id,
                    amount,
                    "admin",
                    &key,
                    json!({"by":actor,"notes":b["notes"].as_str()}),
                )?;
                return Ok(json!({"ok":true,"balance":wallet::funds(tx, id)?["balance"]}));
            }
            ("POST", [_, "password"]) => {
                tx.execute(
                    "UPDATE users SET password_hash=?,password_changed_at=? WHERE id=?",
                    params![new_hash, now(), id],
                )?;
                tx.execute("UPDATE personal_sessions SET revoked_at=? WHERE user_id=? AND revoked_at IS NULL",params![now(),id])?;
                tx.execute("INSERT INTO personal_events(user_id,actor_id,action,item,at) VALUES(?,?,'管理员重置密码','',?)",params![id,actor,now()])?;
            }
            ("POST", [_, "2fa", "disable"]) => {
                if id == actor {
                    return Err(Error::bad("请在个人资料中验证身份后关闭二次验证"));
                }
                tx.execute("UPDATE users SET totp_secret=NULL,totp_pending=NULL,totp_last_step=0 WHERE id=?",[id])?;
            }
            _ => return Err(Error::missing()),
        }
        Ok(json!({"ok":true}))
    })
}

pub(crate) fn sources(c: &Connection, cx: &Call, user: &Value) -> Result<Value> {
    let uid = int(&user["id"]);
    let permissions = staff::permissions(c, user)?;
    let has = |p| channels::has(&permissions, p);
    if !has("desk") {
        return Err(Error::forbidden("缺少工作台权限"));
    }
    let tickets = i32::from(has("tickets"));
    let care = i32::from(has("care") && has("amounts"));
    let finances = i32::from(has("finance") && has("amounts"));
    let funds = i32::from(finances == 1 && has("funds"));
    let traces = i32::from(has("traces"));
    let incidents = i32::from(has("incidents"));
    let requests = i32::from(has("requests") || has("review"));
    let review = i32::from(has("review"));
    let q = cx.query("q").trim();
    let off = cx.n("offset", 0).max(0);
    let tx = c.unchecked_transaction()?;
    let request_key = usage_id_sql!("", "");
    let order_status = checkout::ORDER_STATUS;
    let sql=format!("WITH work AS (
        SELECT 1 kind_order,'case' source,id,title,state,user_id,assignee FROM service_cases x WHERE x.user_id IS NOT ?1
        AND (({tickets}=1 AND x.kind='ticket') OR ({care}=1 AND x.kind IN ('refund','invoice','dispute','complaint','chargeback','difference')))
        AND NOT EXISTS(SELECT 1 FROM org_members m WHERE m.org_id=-x.user_id AND m.user_id=?1 AND m.ended IS NULL)
        AND CASE WHEN ?2='' THEN x.state NOT IN ('closed','rejected','refunded','issued','red','corrected','won','lost','explained')
            ELSE CAST(x.id AS TEXT)=?2 OR order_no=?2 OR request_id=?2 OR external_ref=?2 OR ({care}=1 AND kind<>'ticket' AND (
                id IN (SELECT case_id FROM service_locks l JOIN orders o ON l.order_id=o.id WHERE o.out_trade_no=?2 OR l.execution=?2 OR o.payment_trade_no=?2 OR l.receipt=?2)
                OR id IN (SELECT case_id FROM service_invoices WHERE document=?2 OR red_document=?2)
                OR order_no IN (SELECT out_trade_no FROM orders WHERE payment_trade_no=?2))) END
        UNION ALL SELECT 2,'receipt',id,out_trade_no,reason,NULL,NULL FROM payment_checks WHERE {finances}=1 AND reason<>'matched' AND CASE WHEN ?2='' THEN reviewer IS NULL ELSE out_trade_no=?2 OR trade_no=?2 END
        UNION ALL SELECT 3,'order',id,out_trade_no,{order_status},user_id,NULL FROM orders o WHERE {finances}=1 AND CASE WHEN ?2='' THEN status IN ('paid','recharging') ELSE out_trade_no=?2 OR payment_trade_no=?2 END
        UNION ALL SELECT 4,'renewal',s.id,p.business_key,r.result,s.user_id,NULL FROM subscription_renewals r JOIN subscription_periods p ON p.id=r.period_id JOIN customer_subscriptions s ON p.subscription_id=s.id WHERE {finances}=1 AND CASE WHEN ?2='' THEN r.result<>'completed' AND p.id=s.current_period ELSE p.business_key=?2 END
        UNION ALL SELECT 5,'fund',id,action,state,user_id,NULL FROM wallet_changes WHERE {funds}=1 AND CASE WHEN ?2='' THEN state='pending' ELSE CAST(id AS TEXT)=?2 END
        UNION ALL SELECT 6,'usage',id,model,CASE WHEN billing_mode='unmetered' THEN 'rejected' ELSE 'settled' END,user_id,NULL FROM usage_logs WHERE {traces}=1 AND ?2<>'' AND ({request_key})=?2
        UNION ALL SELECT 7,'incident',id,model,state,NULL,owner FROM service_incidents WHERE {incidents}=1 AND CASE WHEN ?2='' THEN closed_at IS NULL ELSE CAST(id AS TEXT)=?2 END
        UNION ALL SELECT 8,'request',id,action,state,target_id,actor_id FROM staff_requests WHERE {requests}=1 AND ({review}=1 OR actor_id=?1) AND CASE WHEN ?2='' THEN state='pending' ELSE CAST(id AS TEXT)=?2 END)");
    let total = scalar(
        &tx,
        &format!("{sql} SELECT count(*) FROM work"),
        params![uid, q],
    )?;
    let items = rows(
        &tx,
        &format!(
            "{sql} SELECT id,source,title,state,user_id,assignee FROM work ORDER BY kind_order,id DESC LIMIT 20 OFFSET ?3"
        ),
        params![uid, q, off],
    )?;
    tx.commit()?;
    Ok(json!({"total":total,"items":items,"unavailable":[]}))
}

#[cfg(test)]
mod tests {
    use super::*;

    fn get(path: &str, query: &[(&str, &str)]) -> Call {
        Call {
            method: "GET".into(),
            path: path.into(),
            q: query.iter().map(|&(k, v)| (k.into(), v.into())).collect(),
            headers: Default::default(),
            ip: [127, 0, 0, 1].into(),
            body: Value::Null,
            models: vec![],
            session_uid: None,
            audio: None,
            image_edit: None,
            upstream_ws: None,
        }
    }

    #[test]
    fn directory_pages_follow_registration_time_and_keep_unverified_legacy_users() -> Result<()> {
        let c = Connection::open_in_memory()?;
        c.execute_batch(include_str!("schema.sql"))?;
        write(&c, reports::daily::install)?;
        c.execute_batch(
            "INSERT INTO groups(id,name,key_user_ids) VALUES (1,'free','[4]'),(2,'plan','[2]');
             INSERT INTO users(id,email,password_hash,aff_code,email_verified_at,group_id,plan_group_id,plan_expires_at,created_at)
             VALUES (1,'a@example.org','mock','a',0,1,NULL,NULL,200),
                    (2,'b@example.org','mock','b',NULL,1,2,NULL,100),
                    (3,'c@example.org','mock','c',50,1,2,0,80),
                    (4,'d@example.org','mock','d',0,1,2,10,100),
                    (5,'e@example.org','mock','e',0,1,NULL,0,NULL);",
        )?;
        let mut call = get(
            "/api/admin/users",
            &[
                ("verified", "false"),
                ("sort", "oldest"),
                ("limit", "2"),
                ("include_activity", "true"),
            ],
        );
        let first = list_users(&c, &call, 1)?;
        assert_eq!(first["total"], 4);
        assert_eq!(first["users"][0]["id"], 2);
        assert_eq!(first["users"][0]["activity"]["effective_group_id"], 2);
        assert_eq!(first["users"][1]["id"], 4);
        assert_eq!(first["users"][1]["activity"]["effective_group_id"], 1);
        call.q.insert("offset".into(), "2".into());
        let second = list_users(&c, &call, 1)?;
        assert_eq!(second["users"][0]["id"], 1);
        assert!(second["users"][0]["activity"]["effective_group_id"].is_null());
        assert_eq!(second["users"][1]["id"], 5);
        call.q.remove("offset");
        call.q.remove("verified");
        call.q.insert("group_id".into(), "2".into());
        let granted = list_users(&c, &call, 1)?;
        assert_eq!(granted["total"], 1);
        assert_eq!(granted["users"][0]["id"], 2);
        Ok(())
    }

    #[test]
    fn group_inventory_counts_each_account_once_and_preserves_rates() -> Result<()> {
        let c = Connection::open_in_memory()?;
        c.execute_batch(include_str!("schema.sql"))?;
        c.execute_batch(
            "INSERT INTO groups(id,name) VALUES (1,'one'),(2,'two');
             INSERT INTO accounts(channel,identity,group_ids) VALUES ('demo','m','[1,1,2]');",
        )?;
        put_setting(&c, "group_user_rates:2", &json!({"1":0}))?;
        let call = get("/api/admin/groups", &[]);
        let list = groups(&c, &call, &[], 1)?;
        assert_eq!(list["groups"][0]["account_channels"]["demo"], 1);
        assert_eq!(list["groups"][0]["user_rates"], json!({}));
        assert_eq!(list["groups"][1]["user_rates"], json!({"1":0}));
        let missing = groups(&c, &call, &["3", "bindings"], 1).unwrap_err();
        assert_eq!(missing.0, StatusCode::NOT_FOUND);
        Ok(())
    }
}
