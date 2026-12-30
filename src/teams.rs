//! Team membership is distinct from a platform staff assignment. Team API keys
//! belong to the caller, but the billing principal can be the owner.
use crate::storage::Connection;
use crate::{db::*, *};
use rusqlite::params;
use sha2::{Digest, Sha256};
use std::collections::BTreeMap;

fn name(b: &Value) -> Result<&str> {
    let s = required(b, "name")?;
    if s.chars().count() > 64 {
        return Err(Error::bad("团队名称不能超过 64 个字符"));
    }
    Ok(s)
}
fn numeric(s: &str) -> Result<i64> {
    s.parse::<i64>()
        .ok()
        .filter(|v| *v > 0)
        .ok_or_else(Error::missing)
}
fn member(c: &Connection, tid: i64, uid: i64) -> Result<Value> {
    let m=one(c,"SELECT t.id team_id,t.name,t.owner_id,t.created,m.id member_id,m.user_id,m.joined,m.allocation,m.spent
        FROM teams t JOIN team_members m ON t.id=m.team_id WHERE t.id=? AND m.user_id=? AND m.ended IS NULL AND t.dissolved IS NULL",params![tid,uid])?;
    if m.is_null() {
        return Err(Error::forbidden("无权访问此团队"));
    }
    Ok(m)
}
fn roster(c: &Connection, mut info: Value, u: &Value) -> Result<Value> {
    let uid = int(&u["id"]);
    let tid = int(&info["team_id"]);
    let mid = int(&info["member_id"]);
    let owner = info["owner_id"] == uid;
    // Calls without seats reserve the owner's wallet, including when a member
    // views their own allocation. Limit the aggregate to that wallet's open holds.
    let mut people=rows(c,concat!("WITH holds AS (SELECT a.member_id,sum(",wallet::held_amount_sql!(balance),") n FROM team_calls a JOIN wallet_holds h ON a.hold_id=h.id
        WHERE h.user_id=?5 AND h.state IN ('held','pending') AND h.released_at IS NULL AND a.seat_id IS NULL GROUP BY a.member_id)
        SELECT m.id,m.user_id,m.joined,m.allocation,m.spent,u.status,coalesce(nullif(u.display_name,''),substr(u.email,1,1)||'***') name,
        coalesce(holds.n,0) reserved,(SELECT json_object('id',s.id,'name',v.name,'ends_at',p.ends_at) FROM team_seats x
        JOIN customer_subscriptions s ON s.id=x.subscription_id JOIN subscription_periods p ON p.id=s.current_period
        JOIN sales_versions v ON v.id=p.version_id WHERE x.member_id=m.id AND p.starts_at<=?1 AND p.ends_at>?1 ORDER BY s.id DESC LIMIT 1) seat
        FROM team_members m JOIN users u ON m.user_id=u.id LEFT JOIN holds ON m.id=holds.member_id WHERE m.team_id=?2 AND m.ended IS NULL AND (?3 OR m.id=?4) ORDER BY m.id"),params![now(),tid,owner,mid,int(&info["owner_id"])])?;
    for p in &mut people {
        p["seat"] = decode(&p["seat"], Value::Null);
    }
    info["keys"]=json!(rows(c,"SELECT k.id,k.name,k.status,k.expires_at,k.last_used_at,k.quota,k.used_quota,CASE WHEN k.status='revoked' THEN '****' ELSE substr(k.key,1,10) END||'…'||substr(k.key,-4) masked
            FROM team_keys x JOIN api_keys k ON k.id=x.key_id WHERE x.member_id=? ORDER BY k.id DESC",[mid])?);
    info["owner"] = json!(owner);
    info["has_totp"] = json!(!text(&u["totp_secret"]).is_empty());
    info["count"] = json!(scalar(
        c,
        "SELECT count(*) FROM team_members WHERE team_id=? AND ended IS NULL",
        [tid]
    )?);
    if owner {
        info["balance"] = wallet::funds(c, uid)?["balance"].clone();
        info["unspent"] = json!(wallet::total(people.iter().map(|v| {
            (num(&v["allocation"]) - num(&v["spent"]) - num(&v["reserved"])).max(0.)
        })));
        info["invites"]=json!(rows(c,"SELECT id,recipient,created,expires,accepted_by,CASE WHEN accepted IS NOT NULL THEN '已接受' WHEN revoked IS NOT NULL THEN '已撤销'
            WHEN expires<=? THEN '已过期' ELSE '待接受' END status FROM team_invitations WHERE team_id=? ORDER BY id DESC",params![now(),tid])?);
    }
    info["members"] = Value::Array(people);
    Ok(info)
}
fn pending(c: &Connection, mid: i64, owner: i64) -> Result<f64> {
    Ok(num(&one(c,concat!("SELECT sum(",wallet::held_amount_sql!(balance),") n FROM team_calls a JOIN wallet_holds h ON a.hold_id=h.id
        WHERE a.member_id=? AND a.seat_id IS NULL AND h.user_id=? AND h.state IN ('held','pending') AND h.released_at IS NULL"),[mid,owner])?["n"]))
}
pub fn context(c: &Connection, kid: i64, holder: i64) -> Result<Value> {
    let ctx=one(c,"SELECT m.id member_id,m.team_id,m.user_id holder_id,t.owner_id,m.allocation,m.spent,
        (SELECT s.id FROM team_seats seat JOIN customer_subscriptions s ON s.id=seat.subscription_id JOIN subscription_periods p ON p.id=s.current_period
            WHERE seat.member_id=m.id AND p.starts_at<=?1 AND p.ends_at>?1 ORDER BY s.id DESC LIMIT 1) seat_id
        FROM team_keys x JOIN team_members m ON x.member_id=m.id JOIN teams t ON m.team_id=t.id
        JOIN users u ON u.id=m.user_id JOIN users o ON o.id=t.owner_id JOIN api_keys k ON k.id=x.key_id AND k.user_id=m.user_id
        WHERE x.key_id=?2 AND m.user_id=?3 AND k.status='active' AND (k.expires_at=0 OR k.expires_at>?1)
        AND m.ended IS NULL AND t.dissolved IS NULL AND u.status='active' AND o.status='active'",params![now(),kid,holder])?;
    if ctx.is_null() || portal::site(c)?["features"]["teams"] != true {
        return Err(Error::forbidden("团队密钥已停用或成员资格已结束"));
    }
    Ok(ctx)
}
pub fn admit(c: &Connection, ctx: &Value, estimate: f64) -> Result<Value> {
    if ctx.is_null() {
        return Ok(Value::Null);
    }
    if ctx["holder_id"] != ctx["owner_id"] && ctx["seat_id"].is_null() {
        let left = num(&ctx["allocation"])
            - num(&ctx["spent"])
            - pending(c, int(&ctx["member_id"]), int(&ctx["owner_id"]))?;
        if left <= 0. || estimate > left + 1e-12 {
            return Err(Error::new(
                StatusCode::PAYMENT_REQUIRED,
                "成员可用额度不足，请联系团队负责人".into(),
            ));
        }
    }
    Ok(
        json!({"team_id":ctx["team_id"],"member_id":ctx["member_id"],"holder_id":ctx["holder_id"],"seat_id":ctx["seat_id"]}),
    )
}
fn invite(c: &Connection, b: &Value, tid: i64, uid: i64) -> Result<Value> {
    let mail = text(&b["email"]).trim();
    let username = text(&b["username"]).trim();
    let days = b.get("days").map_or(1, int);
    if !(1..=30).contains(&days) {
        return Err(Error::bad("有效天数须为 1 至 30"));
    }
    let (recipient, floor) = match required(b, "kind")? {
        "register" if mail.is_empty() && username.is_empty() => (
            None,
            Some(scalar(c, "SELECT coalesce(max(id),0) FROM users", [])?),
        ),
        "existing" if !mail.is_empty() || !username.is_empty() => {
            let matches = rows(
                c,
                "SELECT id FROM users WHERE status='active' AND (?1='' OR email=?1 COLLATE NOCASE) AND (?2='' OR display_name=?2 COLLATE NOCASE) LIMIT 2",
                params![mail, username],
            )?;
            if matches.len() != 1 {
                return Err(Error::bad("无法唯一匹配用户，请核对邮箱"));
            }
            let target = int(&matches[0]["id"]);
            if scalar(
                c,
                "SELECT count(*) FROM team_members WHERE team_id=? AND user_id=? AND ended IS NULL",
                params![tid, target],
            )? > 0
            {
                return Err(Error::conflict("该用户已加入团队"));
            }
            (Some(target), None)
        }
        _ => return Err(Error::bad("请检查邀请类型和收件人")),
    };
    let token = auth::random(32);
    let expires = now() + days * 86400;
    let digest = hex::encode(Sha256::digest(token.as_bytes()));
    c.execute("INSERT INTO team_invitations(team_id,digest,recipient,registration_floor,created,expires) VALUES(?,?,?,?,?,?)",params![tid,digest,recipient,floor,now(),expires])?;
    let id = c.last_insert_rowid();
    event(c, uid, "创建团队邀请", &id.to_string())?;
    Ok(json!({"id":id,"invite_token":token,"expires":expires}))
}
fn join(c: &Connection, b: &Value, uid: i64, preview: bool) -> Result<Value> {
    let token = required(b, "token")?;
    let digest = hex::encode(Sha256::digest(token.as_bytes()));
    let row=one(c,"SELECT i.id,t.id team_id,t.name,i.expires FROM team_invitations i JOIN teams t ON i.team_id=t.id JOIN users o ON o.id=t.owner_id
        WHERE i.digest=?1 AND i.expires>?2 AND i.accepted IS NULL AND i.revoked IS NULL AND t.dissolved IS NULL AND o.status='active'
        AND (i.recipient=?3 OR i.registration_floor<?3)",params![digest,now(),uid])?;
    if row.is_null() {
        return Err(Error::bad("邀请已失效或当前账号不符合条件"));
    }
    let tid = int(&row["team_id"]);
    if scalar(
        c,
        "SELECT count(*) FROM team_members WHERE team_id=? AND user_id=? AND ended IS NULL",
        params![tid, uid],
    )? > 0
    {
        return Err(Error::conflict("已加入团队"));
    }
    if preview {
        return Ok(row);
    }
    c.execute(
        "INSERT INTO team_members(team_id,user_id,joined) VALUES(?,?,?)",
        params![tid, uid, now()],
    )?;
    c.execute(
        "UPDATE team_invitations SET accepted=?,accepted_by=? WHERE id=?",
        params![now(), uid, int(&row["id"])],
    )?;
    event(c, uid, "加入团队", &tid.to_string())?;
    Ok(json!({"id":tid}))
}
fn usage(c: &Connection, cx: &Call, m: &Value) -> Result<Value> {
    let since = reports::today() - (cx.n("days", 7).clamp(1, 90) - 1) * 86400;
    let exclude = matches!(cx.query("exclude_owner"), "1" | "true");
    let member = (m["owner_id"] != m["user_id"]).then_some(int(&m["member_id"]));
    let data=rows(c,"SELECT date(a.at,'unixepoch','+8 hours') AS day,l.model,m.id,count(*) requests,sum(l.input_tokens) input_tokens,sum(l.output_tokens) output_tokens,sum(l.actual_cost) cost
        FROM team_members m JOIN team_calls a ON a.member_id=m.id JOIN wallet_holds h ON a.hold_id=h.id JOIN usage_logs l ON h.usage_id=l.id JOIN teams t ON t.id=m.team_id
        WHERE m.team_id=?1 AND a.at BETWEEN ?2 AND ?3 AND (?4=0 OR m.user_id<>t.owner_id) AND (?5 IS NULL OR m.id=?5)
        GROUP BY day,l.model,m.id ORDER BY day",params![int(&m["team_id"]),since,now(),exclude,member])?;
    let mut total = json!({"requests":0,"input_tokens":0,"output_tokens":0,"cost":0});
    let mut members = json!({});
    let mut days = BTreeMap::new();
    let mut models = BTreeMap::new();
    for row in data {
        let d = text(&row["day"]);
        let n = text(&row["model"]);
        for out in [
            &mut total,
            &mut members[row["id"].to_string()],
            days.entry(d.to_string())
                .or_insert_with(|| json!({"name":d})),
            models
                .entry(n.to_string())
                .or_insert_with(|| json!({"name":n})),
        ] {
            for k in ["requests", "input_tokens", "output_tokens"] {
                out[k] = json!(int(&out[k]).saturating_add(int(&row[k])));
            }
            out["cost"] = json!(num(&out["cost"]) + num(&row["cost"]));
        }
    }
    let mut models: Vec<_> = models.into_values().collect();
    models.sort_by_key(|v| std::cmp::Reverse(int(&v["requests"])));
    Ok(
        json!({"total":total,"days":days.into_values().collect::<Vec<_>>(),"models":models,"members":members}),
    )
}

fn end(c: &Connection, tid: i64, mid: Option<i64>) -> Result<()> {
    let at = now();
    c.execute("UPDATE api_keys SET status='disabled' WHERE status='active' AND id IN (
        SELECT key_id FROM team_keys x JOIN team_members m ON x.member_id=m.id WHERE m.team_id=?1 AND m.ended IS NULL AND (?2 IS NULL OR m.id=?2))",params![tid,mid])?;
    c.execute("UPDATE team_members SET ended=?1 WHERE team_id=?2 AND ended IS NULL AND (?3 IS NULL OR id=?3)",params![at,tid,mid])?;
    if mid.is_none() {
        c.execute("UPDATE teams SET dissolved=? WHERE id=?", params![at, tid])?;
        c.execute("UPDATE team_invitations SET revoked=?1 WHERE team_id=?2 AND accepted IS NULL AND revoked IS NULL AND expires>?1",params![at,tid])?;
    }
    Ok(())
}
pub(crate) fn handle(
    app: &App,
    c: &Connection,
    cx: &Call,
    u: &Value,
    path: &[&str],
) -> Result<Value> {
    if portal::site(c)?["features"]["teams"] != true {
        return Err(Error::forbidden("团队功能已关闭"));
    }
    let uid = int(&u["id"]);
    let b = &cx.body;
    let method = cx.method.as_str();
    if method == "GET" {
        let tx = c.unchecked_transaction()?;
        let value = match path {
            [] => {
                json!({"items":rows(&tx,"SELECT t.id,t.name,t.owner_id,m.id member_id FROM team_members m JOIN teams t ON t.id=m.team_id
                WHERE m.user_id=? AND m.ended IS NULL AND t.dissolved IS NULL ORDER BY t.id DESC",[uid])?})
            }
            [id] => roster(&tx, member(&tx, numeric(id)?, uid)?, u)?,
            [id, "usage"] => usage(&tx, cx, &member(&tx, numeric(id)?, uid)?)?,
            _ => return Err(Error::missing()),
        };
        tx.commit()?;
        return Ok(value);
    }
    if method == "POST" && matches!(path, [_, "dissolve"]) {
        let at = now();
        let k = format!("team-verify:{uid}");
        {
            let mut map = app.throttle.lock().map_err(|_| Error::internal())?;
            let hits = map.entry(k).or_default();
            hits.retain(|v| *v > at - 600);
            if hits.len() >= 8 {
                return Err(Error::limited());
            }
            hits.push(at);
        }
        if !auth::verify(text(&b["password"]), text(&u["password_hash"])) {
            return Err(Error::forbidden("密码或动态验证码不正确"));
        }
    }
    write(c, |tx| {
        if method == "POST" {
            match path {
                [] => {
                    tx.execute(
                        "INSERT INTO teams(name,owner_id,created) VALUES(?,?,?)",
                        params![name(b)?, uid, now()],
                    )?;
                    let tid = tx.last_insert_rowid();
                    tx.execute(
                        "INSERT INTO team_members(team_id,user_id,joined) VALUES(?,?,?)",
                        params![tid, uid, now()],
                    )?;
                    event(tx, uid, "创建团队", &tid.to_string())?;
                    return Ok(json!({"id":tid}));
                }
                ["invitation"] | ["join"] => return join(tx, b, uid, path[0] == "invitation"),
                _ => (),
            }
        }
        let tid = numeric(path.first().ok_or_else(Error::missing)?)?;
        let info = member(tx, tid, uid)?;
        if method == "POST" && matches!(path, [_, "keys"]) {
            name(b)?;
            return keys::create(tx, b, uid, Some(int(&info["member_id"])));
        }
        if info["owner_id"] != uid {
            return Err(Error::forbidden("仅团队负责人可以操作"));
        }
        let action = match (method, path) {
            ("PUT", [_, "name"]) => {
                tx.execute("UPDATE teams SET name=? WHERE id=?", params![name(b)?, tid])?;
                "重命名团队"
            }
            ("POST", [_, "invites"]) => return invite(tx, b, tid, uid),
            ("POST", [_, "invites", id, "revoke"]) => {
                if tx.execute("UPDATE team_invitations SET revoked=?1 WHERE id=?2 AND team_id=?3 AND accepted IS NULL AND revoked IS NULL AND expires>?1",params![now(),numeric(id)?,tid])?!=1{return Err(Error::conflict("邀请已失效"))}
                "撤销团队邀请"
            }
            ("PUT", [_, "members", id, "allocation"]) | ("POST", [_, "members", id, "remove"]) => {
                let mid = numeric(id)?;
                let row = one(
                    tx,
                    "SELECT spent FROM team_members WHERE id=? AND team_id=? AND user_id<>? AND ended IS NULL",
                    params![mid, tid, uid],
                )?;
                if row.is_null() {
                    return Err(Error::forbidden("只能管理本团队的普通成员"));
                }
                if method == "PUT" {
                    let amount = b["amount"]
                        .as_f64()
                        .filter(|n| (0.0..=1e9).contains(n))
                        .ok_or_else(|| Error::bad("额度无效"))?;
                    if amount != 0. && amount + 1e-12 < num(&row["spent"]) + pending(tx, mid, uid)?
                    {
                        return Err(Error::bad("累计额度低于已用与预占之和"));
                    }
                    tx.execute(
                        "UPDATE team_members SET allocation=? WHERE id=?",
                        params![amount, mid],
                    )?;
                    "设置成员累计额度"
                } else {
                    end(tx, tid, Some(mid))?;
                    "移除团队成员"
                }
            }
            ("POST", [_, "dissolve"]) => {
                if info["name"] != name(b)? {
                    return Err(Error::bad("请输入当前团队名称"));
                }
                let account = one(
                    tx,
                    "SELECT password_hash,totp_secret,totp_last_step FROM users WHERE id=?",
                    [uid],
                )?;
                if account["password_hash"] != u["password_hash"] {
                    return Err(Error::forbidden("密码已更改"));
                }
                if let Some(secret) = account["totp_secret"].as_str().filter(|s| !s.is_empty()) {
                    let step = auth::verify_totp(
                        secret,
                        required(b, "code")?,
                        int(&account["totp_last_step"]),
                    )?;
                    tx.execute(
                        "UPDATE users SET totp_last_step=? WHERE id=?",
                        params![step, uid],
                    )?;
                }
                end(tx, tid, None)?;
                "解散团队"
            }
            _ => return Err(Error::missing()),
        };
        event(tx, uid, action, &tid.to_string())?;
        Ok(json!({"ok":true}))
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn pending_meter_protects_member_allocation_and_roster() -> Result<()> {
        let c = Connection::open_in_memory()?;
        c.execute_batch(include_str!("schema.sql"))?;
        c.execute_batch(
            r#"INSERT INTO users(id,email,password_hash,aff_code) VALUES
                 (1,'owner@example.org','mock','owner'),(2,'member@example.org','mock','member');
               INSERT INTO teams(id,name,owner_id,created) VALUES(1,'Team',1,1);
               INSERT INTO team_members(id,team_id,user_id,joined,allocation) VALUES(2,1,2,1,5);
               INSERT INTO wallet_holds(id,user_id,request_id,model,policy,quote,created_at,units,
                 estimate,reserved,gift_reserved,key_reserved,state,payload)
               VALUES(1,1,'due','m','balance','{}',1,1,1,1,0,1,'pending','{"actual_cost":4}'),
                     (2,1,'seat','m','subscription','{}',1,1,1,0,0,1,'pending','{"actual_cost":2}');
               INSERT INTO team_calls(hold_id,member_id,seat_id,at) VALUES(1,2,NULL,1),(2,2,42,1);"#,
        )?;
        let mut ctx = member(&c, 1, 2)?;
        let info = roster(&c, ctx.clone(), &json!({"id":2}))?;
        assert_eq!(num(&info["members"][0]["reserved"]), 4.);
        ctx["holder_id"] = json!(2);
        admit(&c, &ctx, 1.)?;
        assert_eq!(
            admit(&c, &ctx, 2.).unwrap_err().0,
            StatusCode::PAYMENT_REQUIRED
        );
        Ok(())
    }

    #[test]
    fn invitation_preview_rechecks_membership_without_consuming_the_invite() -> Result<()> {
        let c = Connection::open_in_memory()?;
        c.execute_batch(include_str!("schema.sql"))?;
        #[cfg(feature = "indexed-usage")]
        c.execute_batch(crate::db::INDEXED_USAGE)?;
        c.execute_batch(
            "INSERT INTO users(id,email,password_hash,aff_code) VALUES
               (1,'owner@example.org','mock','owner'),(2,'member@example.org','mock','member');
             INSERT INTO teams(id,name,owner_id,created) VALUES(1,'Team',1,1);",
        )?;
        let mut b = json!({"kind":"existing","email":"member@example.org","days":1.5});
        assert_eq!(invite(&c, &b, 1, 1).unwrap_err().0, StatusCode::BAD_REQUEST);
        b["days"] = json!(1);
        let first = invite(&c, &b, 1, 1)?;
        let second = invite(&c, &b, 1, 1)?;
        let pending = json!({"token":second["invite_token"]});
        assert_eq!(join(&c, &pending, 2, true)?["team_id"], 1);
        join(&c, &json!({"token":first["invite_token"]}), 2, false)?;
        for preview in [true, false] {
            assert_eq!(
                join(&c, &pending, 2, preview).unwrap_err().0,
                StatusCode::CONFLICT
            );
        }
        assert_eq!(
            scalar(
                &c,
                "SELECT count(*) FROM team_invitations WHERE accepted IS NOT NULL",
                []
            )?,
            1
        );
        Ok(())
    }
}
