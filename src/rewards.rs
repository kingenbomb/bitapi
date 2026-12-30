use crate::storage::Connection;
use crate::{db::*, *};
use rand::{Rng, rngs::OsRng};
use rusqlite::params;
pub fn range(c: &Connection) -> Result<(i64, i64)> {
    let get = |k: &str, v: f64| -> Result<i64> {
        Ok((num(&setting(c, k, json!(v))?) * 10000.).round_ties_even() as i64)
    };
    let (min, max) = (get("checkin_min", 0.01)?, get("checkin_max", 0.1)?);
    if min < 1 || min > max || max > 1_000_000 {
        return Err(Error::bad("签到奖励范围无效"));
    }
    Ok((min, max))
}
pub fn status(c: &Connection, uid: i64, claim: bool) -> Result<Value> {
    if claim && site::published(c)?["features"]["checkin"] != true {
        return Err(Error::forbidden("站点已关闭签到"));
    }
    let date = calendar::date(now());
    let (lo, hi) = range(c)?;
    let range = json!({"min":lo as f64/10000.,"max":hi as f64/10000.});
    let idem = format!("checkin:{uid}:{date}");
    let mut entry = one(
        c,
        "SELECT amount FROM credit_ledger WHERE user_id=? AND idem_key=?",
        params![uid, idem],
    )?;
    let created = entry.is_null() && claim;
    if created {
        let amount = OsRng.gen_range(lo..=hi) as f64 / 10000.;
        wallet::credit(
            c,
            uid,
            amount,
            "checkin",
            &idem,
            json!({"date":date,"timezone":"UTC+8","range":range}),
        )?;
        entry = json!({"amount":amount});
    }
    let mut v =
        json!({"date":date,"checked_in":!entry.is_null(),"reward":entry["amount"],"range":range});
    if claim {
        v["ok"] = json!(true);
        v["claimed"] = json!(created);
        v["balance"] = wallet::funds(c, uid)?["balance"].clone();
    }
    Ok(v)
}
pub fn redeem(app: &App, c: &Connection, cx: &Call, uid: i64) -> Result<Value> {
    let code = required(&cx.body, "code")?.to_ascii_uppercase();
    let at = now();
    let limits = [
        (format!("redeem:{uid}"), 10),
        (format!("redeem-ip:{}", cx.ip), 30),
    ];
    {
        let mut throttles = app.throttle.lock().map_err(|_| Error::internal())?;
        for (key, max) in &limits {
            let entries = throttles.entry(key.clone()).or_default();
            entries.retain(|t| *t > at - 3600);
            if entries.len() >= *max {
                return Err(Error::limited());
            }
        }
        for (key, _) in &limits {
            throttles.get_mut(key).unwrap().push(at);
        }
    }
    let result = write(c, |tx| {
        if site::published(tx)?["features"]["redeem"] != true {
            return Err(Error::forbidden("站点已关闭兑换"));
        }
        let updated=tx.execute("UPDATE redeem_codes SET status='used',used_at=?1,used_by=?2 WHERE code=?3 AND type='balance'
            AND status='unused' AND (expires_at=0 OR expires_at>=?1) AND NOT EXISTS(SELECT 1 FROM orders WHERE recharge_code=?3)",params![at,uid,code])?;
        if updated != 1 {
            return Err(Error::bad("兑换码无效、过期或已使用"));
        }
        let rec = one(
            tx,
            "SELECT id,value FROM redeem_codes WHERE code=?",
            [&code],
        )?;
        let value = num(&rec["value"]);
        if value < 0. && num(&wallet::funds(tx, uid)?["available"]) + 1e-12 < -value {
            return Err(Error::new(
                StatusCode::PAYMENT_REQUIRED,
                "可用余额不足".into(),
            ));
        }
        wallet::credit(
            tx,
            uid,
            value,
            "redeem",
            &format!("redeem:{code}"),
            json!({"code":code}),
        )?;
        referrals::recharge(tx, uid, value, referrals::Recharge::Code(int(&rec["id"])))?;
        Ok(json!({"ok":true,"value":value,"balance":wallet::funds(tx,uid)?["balance"]}))
    });
    if !matches!(&result, Err(error) if error.0 == StatusCode::BAD_REQUEST)
        && let Ok(mut list) = app.throttle.lock()
    {
        for (key, _) in limits {
            if let Some(entries) = list.get_mut(&key)
                && let Some(n) = entries.iter().position(|t| *t == at)
            {
                entries.swap_remove(n);
            }
        }
    }
    result
}
fn issue(c: &Connection, b: &Value) -> Result<Value> {
    let count = int(&b["count"]);
    let kind = b["type"].as_str().unwrap_or("balance");
    let amount = if kind == "invitation" {
        0.
    } else {
        num(&b["value"])
    };
    if !(1..=1000).contains(&count)
        || !matches!(kind, "balance" | "invitation")
        || kind == "balance" && amount == 0.
        || int(&b["expires_at"]) < 0
    {
        return Err(Error::bad("数量、类型、金额或有效期错误"));
    }
    let mut codes = vec![];
    let alphabet = b"ABCDEFGHIJKLMNOPQRSTUVWXYZ0123456789";
    for _ in 0..count {
        let code = (0..4)
            .map(|_| {
                (0..4)
                    .map(|_| alphabet[OsRng.gen_range(0..alphabet.len())] as char)
                    .collect::<String>()
            })
            .collect::<Vec<_>>()
            .join("-");
        c.execute("INSERT INTO redeem_codes(code,type,value,expires_at,notes,created_at) VALUES(?,?,?,?,?,?)",
            params![code,kind,amount,int(&b["expires_at"]),b["notes"].as_str(),now()])?;
        codes.push(code);
    }
    Ok(json!({"ok":true,"codes":codes}))
}
fn records(c: &Connection, cx: &Call) -> Result<Value> {
    // A reused historical code is internal but has no unambiguous order.
    // Resolve the two display fields only for page rows or a trade search.
    let mut sql = String::from(
        " FROM (SELECT linked.*,
            CASE WHEN status='unused' AND expires_at<>0 AND expires_at<? THEN 'expired'
                 WHEN status='unused' AND internal THEN 'reserved'
                 WHEN status='unused' THEN 'usable' ELSE status END state
            FROM (SELECT r.*,u.email used_email,
                (SELECT CASE WHEN count(*)=1 THEN min(out_trade_no) END FROM orders WHERE recharge_code=r.code) out_trade_no,
                (SELECT CASE WHEN count(*)=1 THEN min(id) END FROM orders WHERE recharge_code=r.code) order_id,
                EXISTS(SELECT 1 FROM orders WHERE recharge_code=r.code) internal
                FROM redeem_codes r LEFT JOIN users u ON u.id=r.used_by) linked) x WHERE 1=1",
    );
    let mut args = vec![bind(&json!(now()))];
    for (k, op) in [
        ("type", "x.type="),
        ("status", "x.status="),
        ("state", "x.state="),
        ("user_id", "x.used_by="),
        ("code_id", "x.id="),
        ("since", "x.created_at>="),
        ("until", "x.created_at<"),
    ] {
        if !cx.query(k).is_empty() && (!matches!(k, "since" | "until") || cx.n(k, 0) > 0) {
            sql.push_str(&format!(" AND {op}?"));
            args.push(cx.query(k).to_owned().into());
        }
    }
    match cx.query("source") {
        "manual" => sql.push_str(" AND NOT internal"),
        "order" => sql.push_str(" AND internal"),
        "" => (),
        _ => return Err(Error::bad("无效的来源")),
    }
    let q = cx.query("q").trim();
    if !q.is_empty() {
        sql.push_str(" AND (instr(upper(x.code),upper(?))>0 OR instr(x.notes,?)>0 OR instr(lower(x.used_email),lower(?))>0 OR cast(x.id AS TEXT)=? OR x.out_trade_no=?)");
        for _ in 0..5 {
            args.push(q.to_owned().into());
        }
    }
    let tx = c.unchecked_transaction()?;
    let mut result=one(&tx,&format!("SELECT count(*) total,count(*) FILTER(WHERE state='usable') usable,count(*) FILTER(WHERE status='used') used,
      count(*) FILTER(WHERE state='expired') expired,count(*) FILTER(WHERE status='disabled') disabled,coalesce(sum(value) FILTER(WHERE status='used'),0) used_value{sql}"),
      crate::storage::params_from_iter(args.iter()))?;
    args.push(cx.n("limit", 100).clamp(1, 500).into());
    args.push(cx.page().1.into());
    let mut codes=rows(&tx,&format!("SELECT x.*,l.id ledger_id FROM (SELECT x.*{sql} ORDER BY x.id DESC LIMIT ? OFFSET ?) x
        LEFT JOIN credit_ledger l ON x.type='balance' AND x.status='used' AND l.user_id=x.used_by
        AND l.idem_key=CASE WHEN x.internal THEN 'recharge:'||x.out_trade_no ELSE 'redeem:'||x.code END
        AND l.reason=CASE WHEN x.internal THEN 'recharge' ELSE 'redeem' END
        ORDER BY x.id DESC"),crate::storage::params_from_iter(args.iter()))?;
    for code in &mut codes {
        api_fields::preserve_large_ids(code, &["id", "ledger_id", "used_by", "order_id"]);
    }
    result["codes"] = Value::Array(codes);
    tx.commit()?;
    Ok(result)
}
pub fn codes(c: &Connection, cx: &Call, path: &[&str]) -> Result<Value> {
    match (cx.method.as_str(), path) {
        ("POST", []) => write(c, |tx| issue(tx, &cx.body)),
        ("GET", []) => records(c, cx),
        ("DELETE", [code]) => {
            if c.execute(
                "UPDATE redeem_codes SET status='disabled' WHERE code=? AND status='unused'",
                [code.trim().to_uppercase()],
            )? != 1
            {
                return Err(Error::missing());
            }
            Ok(json!({"ok":true}))
        }
        _ => Err(Error::missing()),
    }
}

pub fn bind_invite(c: &Connection, owner: i64, uid: i64) -> Result<()> {
    let personal = referrals::terms(c, owner)?;
    let policy = referrals::fixed(c, &personal)?;
    if policy["enabled"] != true {
        return Ok(());
    }
    let rule = referrals::rule(c, owner, &personal)?;
    let rev = int(&rule["id"]);
    let trigger = text(&rule["trigger"]);
    c.execute("INSERT INTO referral_tasks(invitee,owner,revision,spec,trigger,created_at) VALUES(?,?,?,?,?,?)",
        params![uid,owner,rev,policy.to_string(),trigger,now()])?;
    if trigger == "registration" {
        award(c, uid, None)?;
    }
    Ok(())
}
pub fn award(c: &Connection, uid: i64, usage: Option<i64>) -> Result<()> {
    let trigger = if usage.is_some() {
        "first_call"
    } else {
        "registration"
    };
    let row = one(
        c,
        "SELECT t.owner,t.spec FROM referral_tasks t JOIN users u ON t.owner=u.id
        WHERE invitee=? AND t.result='waiting' AND t.trigger=? AND u.status='active'",
        params![uid, trigger],
    )?;
    if row.is_null() {
        return Ok(());
    }
    let owner = int(&row["owner"]);
    let spec = decode(&row["spec"], Value::Null);
    let max = int(&spec["max_invitees"]);
    let amount = num(&spec["amount"]);
    if amount <= 0. {
        return Err(Error::conflict("邀请奖励配置不可用"));
    }
    let count = scalar(
        c,
        "SELECT count(*) FROM credit_ledger WHERE user_id=? AND reason='affiliate' AND json_extract(meta,'$.kind')='fixed_invite'",
        [owner],
    )?;
    if max != 0 && count >= max {
        c.execute(
            "UPDATE referral_tasks SET result='capped',usage_id=? WHERE invitee=?",
            params![usage, uid],
        )?;
    } else {
        let ledger = wallet::credit(
            c,
            owner,
            amount,
            "affiliate",
            &format!("aff:invite:{uid}"),
            json!({"kind":"fixed_invite","source_user_id":uid}),
        )?;
        c.execute(
            "UPDATE referral_tasks SET result='credited',usage_id=?,ledger_id=? WHERE invitee=?",
            params![usage, ledger, uid],
        )?;
    }
    Ok(())
}

#[test]
fn code_pages_keep_ambiguous_recharge_codes_internal_without_linking_an_order() -> Result<()> {
    let c = Connection::open_in_memory()?;
    c.execute_batch(include_str!("schema.sql"))?;
    c.execute_batch(include_str!("report_indexes.sql"))?;
    c.execute_batch(
        "INSERT INTO redeem_codes(id,code,status,value,used_by,expires_at) VALUES
            (1,'MANUAL','used',2,7,0),(2,'SINGLE','used',3,7,0),
            (3,'REUSED','used',4,7,0),(4,'LOCKED','unused',5,NULL,0),
            (5,'EXPIRED','unused',6,NULL,1);
         INSERT INTO orders(id,user_id,out_trade_no,amount,provider,recharge_code) VALUES
            (1,7,'trade-1',3,'mock','SINGLE'),(2,7,'trade-2',4,'mock','REUSED'),
            (3,7,'trade-3',4,'mock','REUSED'),(4,7,'trade-4',5,'mock','LOCKED'),
            (5,7,'trade-5',5,'mock','LOCKED'),(6,7,'trade-6',6,'mock','EXPIRED');
         INSERT INTO credit_ledger(id,user_id,amount,reason,idem_key) VALUES
            (1,7,2,'redeem','redeem:MANUAL'),(2,7,3,'recharge','recharge:trade-1'),
            (3,7,4,'recharge','recharge:trade-2'),(4,7,4,'redeem','redeem:REUSED');",
    )?;
    let page = |params: &[(&str, &str)]| {
        records(
            &c,
            &Call {
                method: "GET".into(),
                path: "/api/admin/codes".into(),
                q: params.iter().map(|&(k, v)| (k.into(), v.into())).collect(),
                headers: Default::default(),
                ip: [127, 0, 0, 1].into(),
                body: Value::Null,
                models: vec![],
                session_uid: None,
                audio: None,
                image_edit: None,
                upstream_ws: None,
            },
        )
    };
    let orders = page(&[("source", "order"), ("limit", "3")])?;
    assert_eq!(orders["total"], 4);
    assert_eq!(orders["expired"], 1);
    assert_eq!(orders["used"], 2);
    assert_eq!(orders["used_value"], 7.);
    let items = &orders["codes"];
    assert_eq!(items.as_array().unwrap().len(), 3);
    assert_eq!(items[0]["state"], "expired");
    assert_eq!(items[1]["state"], "reserved");
    assert_eq!(items[2]["code"], "REUSED");
    for field in ["out_trade_no", "order_id", "ledger_id"] {
        assert_eq!(items[2][field], Value::Null);
    }
    let next = page(&[("source", "order"), ("state", "used"), ("offset", "1")])?;
    assert_eq!(next["total"], 2);
    assert_eq!(next["codes"][0]["order_id"], 1);
    assert_eq!(next["codes"][0]["ledger_id"], 2);
    assert_eq!(page(&[("source", "manual")])?["codes"][0]["ledger_id"], 1);
    assert_eq!(page(&[("q", "trade-2")])?["total"], 0);
    assert_eq!(page(&[("q", "trade-1"), ("user_id", "7")])?["total"], 1);
    Ok(())
}
