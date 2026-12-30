use crate::storage::Connection;
use crate::{Call, Error, Result, api_fields, db::*, int, now, num, site, text};
use ipnet::IpNet;
use rusqlite::params;
use serde_json::{Value, json};
use std::collections::BTreeSet;
use std::net::IpAddr;

pub(crate) mod admin;

const NAME_LIMIT: usize = 64;

pub fn matches_name(list: &Value, model: &str) -> bool {
    list.as_array().is_some_and(|arr| {
        arr.iter().any(|s| {
            s == model
                || text(s)
                    .strip_suffix('*')
                    .is_some_and(|p| model.starts_with(p))
        })
    })
}
pub fn available(c: &Connection, g: &Value) -> Result<BTreeSet<String>> {
    let (channels, access) = crate::pool::ModelAccess::snapshot(c)?;
    available_in(&channels, &access, g)
}
fn available_in(
    channels: &[Value],
    access: &crate::pool::ModelAccess,
    g: &Value,
) -> Result<BTreeSet<String>> {
    let mut set = BTreeSet::new();
    if g["status"] != "active" {
        return Ok(set);
    }
    for ch in channels {
        if ch["disabled"] == true {
            continue;
        }
        for name in api_fields::list_values(&ch["models"])? {
            if !api_fields::has(&ch["paused_models"], &name)
                && access.allows(g, text(&ch["name"]), &name)
            {
                set.insert(name);
            }
        }
    }
    Ok(set)
}
pub fn network(s: &str) -> Result<IpNet> {
    s.parse()
        .or_else(|_| s.parse::<IpAddr>().map(IpNet::from))
        .map_err(|_| Error::bad("无效的 IP 或 CIDR"))
}
pub(crate) fn selectable(g: &Value, uid: i64) -> bool {
    g["status"] == "active"
        && (g["key_access"] == "public"
            || g["key_access"] == "exclusive"
                && decode(&g["key_user_ids"], Value::Null)
                    .as_array()
                    .is_some_and(|a| a.contains(&json!(uid))))
}

fn for_user(c: &Connection, uid: i64, mut g: Value) -> Result<Value> {
    g.as_object_mut().unwrap().remove("key_user_ids");
    g.as_object_mut().unwrap().remove("supported_models");
    apply_user_rate(c, &mut g, uid)?;
    Ok(g)
}

pub(crate) fn selected_group(c: &Connection, uid: i64, gid: i64) -> Result<Value> {
    let g = one(c, "SELECT * FROM groups WHERE id=?", [gid])?;
    if !selectable(&g, uid) {
        return Err(Error::forbidden(
            "密钥所属分组已停用或未授权，请重新选择分组",
        ));
    }
    for_user(c, uid, g)
}

pub(crate) fn user_limits(c: &Connection, uid: i64) -> Result<Value> {
    let row = one(
        c,
        "SELECT concurrent,rpm FROM signup_limits WHERE user_id=?",
        [uid],
    )?;
    Ok(json!({"concurrent":int(&row["concurrent"]), "rpm":int(&row["rpm"])}))
}

// Account views use the effective group; requests use the group bound to
// their key. Both apply the same per-payer cap, with zero meaning unlimited.
pub(crate) fn effective_concurrency(group_limit: &Value, user_limit: &Value) -> i64 {
    [int(group_limit), int(user_limit)]
        .into_iter()
        .filter(|n| *n > 0)
        .min()
        .unwrap_or(0)
}

// Batch equivalent of effective_group. The caller scopes page(id, group_id)
// before resolving grants, including accounts which have no selectable group.
pub(crate) const EFFECTIVE_GROUPS: &str = "
    public_groups AS (SELECT id FROM groups WHERE status='active' AND key_access='public'),
    grants_by_user AS MATERIALIZED (
        SELECT CAST(m.value AS BIGINT) uid,g.id gid
        FROM groups g,json_each(CASE WHEN json_valid(g.key_user_ids) THEN g.key_user_ids ELSE '[]' END) m
        WHERE g.status='active' AND g.key_access='exclusive'
    ),
    effective(id,gid) AS (
        SELECT p.id,coalesce(a.id,max(CASE WHEN g.gid=p.group_id THEN g.gid END),
               (SELECT min(id) FROM public_groups),min(g.gid))
        FROM page p LEFT JOIN public_groups a ON a.id=p.group_id
        LEFT JOIN grants_by_user g ON g.uid=p.id GROUP BY p.id,a.id
    )";

// The keyless playground and its model picker must resolve the same group.
// An explicit key selection must never fall back to another group.
pub(crate) fn effective_group(c: &Connection, u: &Value) -> Result<Value> {
    let uid = int(&u["id"]);
    let current = one(
        c,
        "SELECT * FROM groups WHERE id=?",
        [u["group_id"].as_i64()],
    )?;
    if selectable(&current, uid) {
        return for_user(c, uid, current);
    }
    let public = one(
        c,
        "SELECT * FROM groups WHERE status='active' AND key_access='public' ORDER BY id LIMIT 1",
        [],
    )?;
    if !public.is_null() {
        return for_user(c, uid, public);
    }
    for g in rows(
        c,
        "SELECT * FROM groups WHERE status='active' AND key_access='exclusive' ORDER BY id",
        [],
    )? {
        if selectable(&g, uid) {
            return for_user(c, uid, g);
        }
    }
    Ok(Value::Null)
}

fn binding(c: &Connection, uid: i64, v: &Value) -> Result<i64> {
    let gid = api_fields::record_id(v).ok_or_else(|| Error::bad("请选择有效的分组"))?;
    selected_group(c, uid, gid)?;
    Ok(gid)
}
fn fields(b: &Value, rec: &Value) -> Result<Value> {
    let val = |k: &str| {
        b.get(k)
            .filter(|x| !x.is_null())
            .cloned()
            .unwrap_or_else(|| rec[k].clone())
    };
    let name = val("name");
    let expires = val("expires_at");
    let quota = val("quota");
    if (name != rec["name"] && text(&name).chars().count() > NAME_LIMIT)
        || num(&quota) < 0.
        || (!quota.is_null() && !quota.is_number())
        || (!expires.is_null() && !expires.is_i64())
    {
        return Err(Error::bad("请检查名称、额度和有效期"));
    }
    let models = api_fields::list_values(&val("allowed_models"))?;
    let ips = api_fields::list_values(&val("allowed_ips"))?;
    for ip in &ips {
        network(ip)?;
    }
    Ok(
        json!({"name":name,"expires_at":int(&expires),"quota":num(&quota),"allowed_ips":ips,"allowed_models":models}),
    )
}
pub(crate) fn priced_models(c: &Connection) -> Result<impl Fn(&Value) -> Result<Vec<String>> + '_> {
    let (channels, access) = crate::pool::ModelAccess::snapshot(c)?;
    let prices = crate::pricing::list(c)?;
    Ok(move |group: &Value| {
        let mut names = Vec::new();
        for name in available_in(&channels, &access, group)? {
            if !crate::pricing::rate(c, &prices, &name, int(&group["id"]))?.is_null() {
                names.push(name)
            }
        }
        Ok(names)
    })
}
pub(crate) fn team_payers(c: &Connection, uid: i64, team: i64, member: i64) -> Result<Vec<Value>> {
    rows(c,"SELECT m.team_id,u.id,u.group_id
        FROM team_members m JOIN teams t ON t.id=m.team_id
        JOIN users o ON o.id=t.owner_id AND o.status='active'
        JOIN users h ON h.id=m.user_id AND h.status='active'
        JOIN users u ON u.id=CASE WHEN EXISTS(
        SELECT 1 FROM team_seats x JOIN customer_subscriptions s ON x.subscription_id=s.id JOIN subscription_periods p ON p.id=s.current_period
        WHERE x.member_id=m.id AND p.starts_at<=?1 AND p.ends_at>?1) THEN h.id ELSE o.id END
        WHERE m.user_id=?2 AND m.ended IS NULL AND t.dissolved IS NULL
        AND (CAST(?3 AS BIGINT)=0 OR t.id=?3) AND (CAST(?4 AS BIGINT)=0 OR m.id=?4)",
        params![now(),uid,team,member])
}
// Pin the payer's authorized group at issuance. A member may neither choose a
// different route nor fall through to a different price after a grant changes.
fn require_team_group(c: &Connection, uid: i64, mid: i64) -> Result<i64> {
    let payers = team_payers(c, uid, 0, mid)?;
    let [payer] = payers.as_slice() else {
        return Err(Error::forbidden("团队不可用"));
    };
    effective_group(c, payer)?["id"]
        .as_i64()
        .ok_or_else(|| Error::forbidden("团队计费分组已停用或未授权，请联系管理员"))
}
fn masked(raw: &str, revoked: bool) -> String {
    if !raw.is_ascii() || raw.len() <= 14 {
        return "****".to_owned();
    }
    let prefix = if revoked { "****" } else { &raw[..10] };
    format!("{prefix}…{}", &raw[raw.len() - 4..])
}

fn list(c: &Connection, u: &Value, team_id: Option<i64>) -> Result<Value> {
    let uid = int(&u["id"]);
    let mut g = effective_group(c, u)?;
    let team = team_id.unwrap_or_default();
    let mut scopes = json!({});
    let models = priced_models(c)?;
    if site::published(c)?["features"]["teams"] == true {
        for payer in team_payers(c, uid, team, 0)? {
            let grp = effective_group(c, &payer)?;
            scopes[payer["team_id"].to_string()] =
                json!({"id":grp["id"],"name":grp["name"],"models":models(&grp)?});
            if team == int(&payer["team_id"]) {
                g = grp;
            }
        }
    }
    if team_id.is_some() && scopes.get(team.to_string()).is_none() {
        return Err(Error::forbidden("团队不可用"));
    }
    let mut choices = Vec::new();
    if team == 0 {
        for group in crate::catalog::groups(c)?
            .iter()
            .filter(|v| selectable(v, uid))
        {
            let mut item = crate::catalog::info(group);
            apply_user_rate(c, &mut item, uid)?;
            api_fields::preserve_large_ids(&mut item, &["id"]);
            item["key_access"] = group["key_access"].clone();
            item["models"] = json!(models(group)?);
            choices.push(item);
        }
    }
    let keys=rows(c,"SELECT k.*,t.name team,CASE WHEN m.ended IS NULL THEN t.id END team_id,b.subscription_id
       FROM api_keys k LEFT JOIN subscription_keys b ON b.key_id=k.id AND b.user_id=k.user_id
       LEFT JOIN team_keys x ON x.key_id=k.id LEFT JOIN team_members m ON m.id=x.member_id AND m.user_id=k.user_id
       LEFT JOIN teams t ON t.id=m.team_id WHERE k.user_id=?1 AND (CAST(?2 AS BIGINT)=0 OR (t.id=?2 AND m.ended IS NULL)) ORDER BY k.id DESC",params![uid,team])?;
    let mut usage = json!({});
    let mut today = json!({});
    let mut active = 0;
    let mut total = 0.;
    let mut cost_today = 0.;
    let start = crate::calendar::today();
    for (since, dest) in [(0, &mut usage), (start, &mut today)] {
        for v in rows(
            c,
            "SELECT api_key_id,sum(requests) requests,sum(input_tokens) input_tokens,sum(output_tokens) output_tokens,sum(actual_cost) cost,sum(raw_tokens) tokens FROM usage_daily WHERE api_key_id IN (SELECT id FROM api_keys WHERE user_id=?) AND first_at>=? AND reason<>'rejected' GROUP BY api_key_id",
            params![uid, since],
        )? {
            let id = v["api_key_id"].to_string();
            dest[id] = v;
        }
    }
    let empty = json!({"requests":0,"input_tokens":0,"output_tokens":0,"cost":0});
    let mut out = vec![];
    for mut k in keys {
        let key = k.as_object_mut().unwrap().remove("key").unwrap();
        let raw = text(&key);
        let revoked = k["status"] == "revoked";
        k["key_masked"] = json!(masked(raw, revoked));
        let id = k["id"].to_string();
        k["usage"] = usage.get(&id).unwrap_or(&empty).clone();
        k["usage_today"] = today.get(&id).unwrap_or(&empty).clone();
        total += num(&k["usage"]["cost"]);
        cost_today += num(&k["usage_today"]["cost"]);
        k["expired"] = json!(int(&k["expires_at"]) > 0 && int(&k["expires_at"]) <= now());
        k["quota_exhausted"] =
            json!(num(&k["quota"]) > 0. && num(&k["used_quota"]) >= num(&k["quota"]));
        k["group_revoked"] = json!(
            !revoked
                && if k["team"].is_null() {
                    !choices.iter().any(|v| v["id"] == k["route_group_id"])
                } else {
                    k["route_group_id"].is_null()
                        || scopes[k["team_id"].to_string()]["id"] != k["route_group_id"]
                }
        );
        if k["status"] == "active"
            && k["expired"] == false
            && k["quota_exhausted"] == false
            && k["group_revoked"] == false
        {
            active += 1;
        }
        for field in ["allowed_ips", "allowed_models"] {
            k[field] = decode(&k[field], json!([]));
        }
        api_fields::preserve_large_ids(&mut k, &["id", "route_group_id"]);
        out.push(k);
    }
    let available = models(&g)?;
    Ok(
        json!({"stats":{"total":out.len(),"active":active,"cost_today":cost_today,"cost_all":total},"keys":out,
      "available_models":available,"group":g["name"],"group_models":available,"owner":u["email"],
      "project":site::personal_project(uid),"team_scopes":scopes,"route_groups":choices}),
    )
}
pub fn create(c: &Connection, b: &Value, uid: i64, member: Option<i64>) -> Result<Value> {
    issue(c, b, uid, member, None)
}

fn issue(
    c: &Connection,
    b: &Value,
    uid: i64,
    member: Option<i64>,
    actor: Option<i64>,
) -> Result<Value> {
    let count = if b["count"].is_null() {
        1
    } else {
        int(&b["count"])
    };
    let v = fields(b, &Value::Null)?;
    let group = if let Some(mid) = member {
        if !b["route_group_id"].is_null() {
            return Err(Error::bad("团队密钥跟随团队计费分组"));
        }
        require_team_group(c, uid, mid)?
    } else {
        binding(c, uid, &b["route_group_id"])?
    };
    let expires = int(&v["expires_at"]);
    if !(1..=50).contains(&count) || expires != 0 && expires <= now() {
        return Err(Error::bad("数量或有效期不正确"));
    }
    let mut items = vec![];
    for i in 0..count {
        let base = text(&v["name"]).trim();
        let name = if i > 0 && !base.is_empty() {
            let suffix = format!("-{}", crate::identifiers::random_hex::<3>());
            let prefix: String = base.chars().take(NAME_LIMIT - suffix.len()).collect();
            prefix + &suffix
        } else {
            base.to_owned()
        };
        let prefix = if member.is_some() { "sk-team-" } else { "sk-" };
        let key = format!("{prefix}{}", crate::identifiers::random_hex::<32>());
        c.execute("INSERT INTO api_keys(user_id,key,name,quota,expires_at,allowed_models,allowed_ips,created_at,route_group_id) VALUES(?,?,?,?,?,?,?,?,?)",
            params![uid,key,name,num(&v["quota"]),expires,v["allowed_models"].to_string(),v["allowed_ips"].to_string(),now(),group])?;
        let id = c.last_insert_rowid();
        if let Some(mid) = member {
            c.execute(
                "INSERT INTO team_keys(key_id,member_id) VALUES(?,?)",
                params![id, mid],
            )?;
        }
        if let Some(actor) = actor {
            admin::record(c, uid, actor, "管理员创建密钥", &id.to_string())?;
        } else {
            event(c, uid, "创建密钥", &id.to_string())?;
        }
        let mut item = json!({"name":name,"key":key,"id":id});
        api_fields::preserve_large_ids(&mut item, &["id"]);
        items.push(item);
    }
    let mut result = json!({"ok":true,"count":count,"id":items[0]["id"],"key":items[0]["key"]});
    api_fields::preserve_large_ids(&mut result, &["id"]);
    result["keys"] = Value::Array(items);
    Ok(result)
}
// Log filters need every owned key, including disabled keys and prior team
// memberships. No credentials, model catalogs or usage aggregates are needed.
fn usage_labels(c: &Connection, uid: i64) -> Result<Value> {
    let mut keys = rows(
        c,
        "SELECT id,name FROM api_keys WHERE user_id=? ORDER BY id DESC",
        [uid],
    )?;
    for key in &mut keys {
        api_fields::preserve_large_ids(key, &["id"]);
    }
    Ok(json!({"keys":keys}))
}

pub(crate) fn handle(c: &Connection, cx: &Call, u: &Value, path: &[&str]) -> Result<Value> {
    let uid = int(&u["id"]);
    if path.is_empty() && cx.method == "GET" {
        let team = cx.q.contains_key("team_id").then(|| cx.n("team_id", 0));
        if team.is_none() && cx.query("view") == "usage" {
            return usage_labels(c, uid);
        }
        return read_snapshot(c, |tx| list(tx, u, team));
    }
    change(c, cx, uid, path, None)
}

fn change(c: &Connection, cx: &Call, uid: i64, path: &[&str], actor: Option<i64>) -> Result<Value> {
    write(c, |tx| {
        if let Some(actor) = actor {
            admin::check_owner(tx, cx, uid)?;
            if path == ["limits"] && cx.method == "PUT" {
                return admin::update_limits(tx, uid, actor, &cx.body);
            }
        }
        if path.is_empty() && cx.method == "POST" {
            let mut issued = issue(tx, &cx.body, uid, None, actor)?;
            if actor.is_some() {
                issued.as_object_mut().unwrap().remove("keys");
            }
            return Ok(issued);
        }
        let id = path
            .first()
            .and_then(|x| x.parse::<i64>().ok())
            .ok_or_else(Error::missing)?;
        let mut rec = one(
            tx,
            "SELECT * FROM api_keys WHERE id=? AND user_id=?",
            params![id, uid],
        )?;
        if rec.is_null() {
            return Err(Error::missing());
        }
        if actor.is_some()
            && (text(&rec["key"]).starts_with("sk-team-")
                || scalar(tx, "SELECT count(*) FROM team_keys WHERE key_id=?", [id])? > 0)
        {
            return Err(Error::forbidden("请通过团队管理操作团队密钥"));
        }
        match (cx.method.as_str(), path) {
            ("DELETE", [_]) => {
                if scalar(
                    tx,
                    "SELECT count(*) FROM wallet_holds WHERE key_id=? AND state IN ('held','pending')",
                    [id],
                )? > 0
                {
                    return Err(Error::conflict("密钥有待结算请求"));
                }
                tx.execute("DELETE FROM subscription_keys WHERE key_id=?", [id])?;
                tx.execute("DELETE FROM team_keys WHERE key_id=?", [id])?;
                tx.execute(
                    "DELETE FROM api_keys WHERE id=? AND user_id=?",
                    params![id, uid],
                )?;
                if let Some(actor) = actor {
                    admin::record_deletion(tx, uid, actor, &rec)?;
                } else {
                    event(tx, uid, "删除密钥", &id.to_string())?;
                }
            }
            _ if rec["status"] == "revoked" => {
                return Err(Error::conflict("旧密钥已吊销，请选择分组并重新创建密钥"));
            }
            _ if rec["status"] == "compromised" => return Err(Error::conflict("密钥已失效")),
            ("GET", [_, "reveal"]) if actor.is_none() => {
                event(tx, uid, "查看密钥", &id.to_string())?;
                return Ok(json!({"id":id,"key":rec["key"]}));
            }
            ("POST", [_, "rotate"]) => {
                return admin::rotate(tx, uid, actor.ok_or_else(Error::missing)?, &rec);
            }
            ("PATCH", [_]) => {
                for key in ["allowed_ips", "allowed_models"] {
                    rec[key] = decode(&rec[key], json!([]));
                }
                let v = fields(&cx.body, &rec)?;
                let status = cx.body.get("status").unwrap_or(&rec["status"]);
                if !matches!(text(status), "active" | "disabled") {
                    return Err(Error::bad("密钥状态无效"));
                }
                let team = text(&rec["key"]).starts_with("sk-team-");
                if team {
                    if !cx.body["route_group_id"].is_null() {
                        return Err(Error::bad("团队密钥不可切换分组"));
                    }
                    let member = one(
                        tx,
                        "SELECT m.id FROM team_keys x JOIN team_members m ON x.member_id=m.id WHERE x.key_id=? AND m.user_id=? AND m.ended IS NULL",
                        params![id, uid],
                    )?;
                    let mid = member["id"]
                        .as_i64()
                        .ok_or_else(|| Error::forbidden("团队成员资格已失效"))?;
                    if status == "active" {
                        if site::published(tx)?["features"]["teams"] != true {
                            return Err(Error::forbidden("团队功能已关闭"));
                        }
                        if rec["route_group_id"] != require_team_group(tx, uid, mid)? {
                            return Err(Error::forbidden("团队计费分组已变更，请重新创建团队密钥"));
                        }
                    }
                }
                // Losing a grant must never prevent the owner from disabling the
                // key before the grant is restored. Always validate route edits.
                let group = if team
                    || cx.body["status"] == "disabled" && cx.body.get("route_group_id").is_none()
                {
                    rec["route_group_id"].as_i64()
                } else {
                    Some(binding(
                        tx,
                        uid,
                        cx.body
                            .get("route_group_id")
                            .unwrap_or(&rec["route_group_id"]),
                    )?)
                };
                tx.execute("UPDATE api_keys SET name=?,status=?,expires_at=?,quota=?,allowed_models=?,allowed_ips=?,route_group_id=? WHERE id=? AND user_id=?",
                    params![text(&v["name"]),text(status),int(&v["expires_at"]),num(&v["quota"]),v["allowed_models"].to_string(),v["allowed_ips"].to_string(),group,id,uid])?;
                if let Some(actor) = actor {
                    admin::record(tx, uid, actor, "管理员修改密钥", &id.to_string())?;
                } else {
                    event(tx, uid, "修改密钥", &id.to_string())?;
                }
            }
            _ => return Err(Error::missing()),
        }
        Ok(json!({"ok":true}))
    })
}

#[cfg(test)]
#[test]
fn usage_labels_only_return_owned_names_including_former_team_and_revoked_keys() -> Result<()> {
    let c = Connection::open_in_memory()?;
    c.execute_batch(include_str!("schema.sql"))?;
    c.execute_batch(
        "INSERT INTO users(id,email,password_hash,aff_code) VALUES
            (1,'member','-','A'),(2,'other','-','B'),(3,'empty','-','C');
         INSERT INTO teams(id,name,owner_id,created) VALUES(1,'team',2,0);
         INSERT INTO team_members(id,team_id,user_id,joined,ended) VALUES(1,1,1,1,2);
         INSERT INTO api_keys(id,user_id,key,name,status) VALUES
            (1,1,'a',NULL,'disabled'),(2,2,'b','private','active'),
            (9007199254740992,1,'c','former','active'),
            (9007199254740993,1,'d','old','revoked');
         INSERT INTO team_keys(key_id,member_id) VALUES(9007199254740992,1);",
    )?;
    assert_eq!(
        usage_labels(&c, 1)?,
        json!({"keys":[
            {"id":9007199254740993_i64,"id_str":"9007199254740993","name":"old"},
            {"id":9007199254740992_i64,"id_str":"9007199254740992","name":"former"},
            {"id":1,"name":null}
        ]})
    );
    assert_eq!(usage_labels(&c, 3)?, json!({"keys":[]}));
    Ok(())
}

#[cfg(test)]
#[test]
fn batch_names_remain_editable_and_invalid_batches_create_nothing() -> Result<()> {
    let c = Connection::open_in_memory()?;
    c.execute_batch(include_str!("schema.sql"))?;
    c.execute("INSERT INTO users(email,password_hash,aff_code) VALUES('keys@example.org','fixture','test')", [])?;
    c.execute(
        "INSERT INTO groups(id,name,key_access) VALUES(1,'public','public')",
        [],
    )?;
    for invalid in [
        json!({}),
        json!({"route_group_id":null}),
        json!({"count":1.5,"route_group_id":1}),
        json!({"expires_at":now(),"route_group_id":1}),
    ] {
        assert!(create(&c, &invalid, 1, None).is_err());
    }
    let base = "密".repeat(NAME_LIMIT);
    let batch = create(
        &c,
        &json!({"count":2,"name":base,"route_group_id":1}),
        1,
        None,
    )?;
    assert_eq!(batch["keys"][0]["name"], base);
    let next = &batch["keys"][1]["name"];
    assert_eq!(text(next).chars().count(), NAME_LIMIT);
    assert!(fields(&json!({"name":next}), &Value::Null).is_ok());
    assert_eq!(scalar(&c, "SELECT count(*) FROM api_keys", [])?, 2);
    Ok(())
}
