//! Immutable catalog versions, short-lived quotes and idempotent wallet checkout.
use crate::storage::Connection;
use crate::{db::*, subscriptions as plans, *};
use rusqlite::params;
use std::collections::BTreeSet;

const VERSION:&str="SELECT v.id,v.name,v.code,v.kind,v.spec,v.created_at,l.version_id=v.id AS current,l.revision,l.enabled,l.position
    FROM sales_versions v JOIN sales_listings l ON l.kind=v.kind AND l.code=v.code";
fn catalog(c: &Connection, admin: bool) -> Result<Vec<Value>> {
    let filter = if admin {
        ""
    } else {
        " WHERE v.kind='product' AND l.enabled=1 AND v.id=l.version_id AND json_extract(v.spec,'$.service.effective_at')<=unixepoch()"
    };
    let mut versions = rows(
        c,
        &format!("{VERSION}{filter} ORDER BY l.position,v.id DESC"),
        [],
    )?;
    for item in &mut versions {
        item["spec"] = decode(&item["spec"], Value::Null);
        if admin {
            api_fields::preserve_large_ids(item, &["id", "revision"]);
            api_fields::preserve_large_ids(&mut item["spec"], &["service_id"]);
        }
    }
    Ok(versions)
}
pub(crate) fn version(c: &Connection, id: i64, kind: &str) -> Result<Value> {
    let mut v = one(
        c,
        &format!("{VERSION} WHERE v.id=? AND v.kind=? AND l.enabled=1 AND l.version_id=v.id"),
        params![id, kind],
    )?;
    if v.is_null() {
        return Err(Error::conflict("版本已替换或停售，请重新选择"));
    }
    v["spec"] = decode(&v["spec"], Value::Null);
    Ok(v)
}
fn models(c: &Connection) -> Result<BTreeSet<String>> {
    let mut names = BTreeSet::new();
    for ch in channels::load(c)? {
        if ch["disabled"] != true {
            for model in api_fields::list_values(&ch["models"])? {
                if !api_fields::has(&ch["paused_models"], &model) {
                    names.insert(model);
                }
            }
        }
    }
    Ok(names)
}
fn release(c: &Connection, b: &Value, kind: &str, actor: i64) -> Result<Value> {
    let code = required(b, "code")?;
    let name = required(b, "name")?;
    let rev =
        api_fields::record_id(&b["revision"]).ok_or_else(|| Error::bad("版本或商品信息无效"))?;
    let pos = int(&b["position"]);
    if code.len() > 48
        || !code
            .bytes()
            .all(|x| x.is_ascii_alphanumeric() || b"-_".contains(&x))
        || name.chars().count() > 96
        || !(0..i64::MAX).contains(&rev)
        || !b["position"].is_i64()
        || !(0..=100000).contains(&pos)
    {
        return Err(Error::bad("版本或商品信息无效"));
    }
    let prev = one(
        c,
        "SELECT l.revision,v.spec FROM sales_listings l JOIN sales_versions v ON v.id=l.version_id WHERE l.kind=? AND l.code=?",
        params![kind, code],
    )?;
    if rev != int(&prev["revision"]) {
        return Err(Error::conflict("目录已变更，请重新载入"));
    }
    let mut spec = json!({"name":name,"code":code});
    if kind == "service" {
        for (field, max) in [
            ("commitment", 600),
            ("delivery", 240),
            ("scenario", 240),
            ("exclusions", 400),
        ] {
            let value = required(b, field)?;
            if value.chars().count() > max {
                return Err(Error::bad("服务信息过长"));
            }
            spec[field] = json!(value);
        }
        spec["effective_at"] = json!(
            b["effective_at"]
                .as_i64()
                .filter(|n| (0..=253402300799).contains(n))
                .ok_or_else(|| Error::bad("生效时间无效"))?
        );
    } else {
        let family = required(b, "family")?;
        let service_id =
            api_fields::record_id(&b["service_id"]).ok_or_else(|| Error::bad("服务版本无效"))?;
        let service = version(c, service_id, "service")?;
        if !prev.is_null() && decode(&prev["spec"], Value::Null)["family"] != family {
            return Err(Error::conflict("原商品系列不可变更"));
        }
        let price = num(&b["price"]);
        if family.chars().count() > 64
            || !(1..=10000).contains(&int(&b["level"]))
            || !matches!(int(&b["months"]), 1 | 3 | 12)
            || (price * 100.).round() / 100. != price
            || ["price", "five_hour", "seven_day", "monthly"]
                .iter()
                .any(|k| num(&b[*k]) <= 0.)
        {
            return Err(Error::bad("请检查等级、周期、两位小数价格与套餐额度"));
        }
        let list = api_fields::list_values(&b["models"])?;
        if !(1..=200).contains(&list.len()) || b["models"] != json!(list) {
            return Err(Error::bad("请选择不重复的模型"));
        }
        let enabled = models(c)?;
        let prices = pricing::list(c)?;
        let mut rates = json!({});
        for m in list {
            let mut rate = pricing::rate(c, &prices, &m, 0)?;
            if !enabled.contains(&m) || rate.is_null() {
                return Err(Error::bad("请为启用的模型设置通用价"));
            }
            rate.as_object_mut().unwrap().retain(|k, _| {
                k.ends_with("_price")
                    || matches!(
                        k.as_str(),
                        "billing_mode"
                            | "price_rules"
                            | "long_threshold"
                            | "id"
                            | "source"
                            | "pricing_model"
                            | "model_pattern"
                    )
            });
            rates[m] = rate;
        }
        for k in [
            "level",
            "models",
            "months",
            "price",
            "five_hour",
            "seven_day",
            "monthly",
        ] {
            spec[k] = b[k].clone();
        }
        spec["family"] = json!(family);
        spec["service_id"] = service["id"].clone();
        spec["service"] = service["spec"].clone();
        spec["rates"] = rates;
    }
    c.execute(
        "INSERT INTO sales_versions(kind,code,name,spec,author,created_at) VALUES(?,?,?,?,?,?)",
        params![kind, code, name, spec.to_string(), actor, now()],
    )?;
    let id = c.last_insert_rowid();
    c.execute("INSERT INTO sales_listings(kind,code,version_id,revision,enabled,position) VALUES(?,?,?,?,1,?)
        ON CONFLICT(kind,code) DO UPDATE SET version_id=excluded.version_id,revision=excluded.revision,enabled=1,position=excluded.position",
        params![kind,code,id,rev+1,pos])?;
    Ok(json!({"id":id}))
}
pub fn manage(c: &Connection, cx: &Call, uid: i64, path: &[&str]) -> Result<Value> {
    let b = &cx.body;
    match (cx.method.as_str(), path) {
        ("GET", []) => {
            let mut policy = payment::rules(c)?;
            api_fields::preserve_large_ids(&mut policy, &["revision"]);
            Ok(
                json!({"versions":catalog(c,true)?,"models":models(c)?,"rules":policy,
                "referrals":rows(c,"SELECT * FROM referral_rules ORDER BY id DESC",[])?}),
            )
        }
        ("POST", ["services"]) => write(c, |tx| release(tx, b, "service", uid)),
        ("POST", ["products"]) => write(c, |tx| release(tx, b, "product", uid)),
        ("PUT", ["listings", id]) => {
            let enabled = b["enabled"]
                .as_bool()
                .ok_or_else(|| Error::bad("请选择上下架"))?;
            let pos = b["position"]
                .as_i64()
                .filter(|n| (0..=100000).contains(n))
                .ok_or_else(|| Error::bad("排序不正确"))?;
            let rev = api_fields::record_id(&b["revision"])
                .filter(|n| (0..i64::MAX).contains(n))
                .ok_or_else(|| Error::bad("商品版本无效"))?;
            if c.execute("UPDATE sales_listings SET enabled=?,position=?,revision=revision+1 WHERE version_id=? AND revision=?",
                params![enabled,pos,id,rev])?!=1{return Err(Error::conflict("已发布其他版本，请刷新"))}
            Ok(json!({"ok":true}))
        }
        _ => Err(Error::missing()),
    }
}
/// Read the customer's subscriptions, offers and checkout options in a single snapshot.
pub(crate) fn customer(c: &Connection, uid: i64, team: bool) -> Result<Value> {
    let tx = c.unchecked_transaction()?;
    let at = now();
    let items = plans::list(&tx, uid, at)?;
    let channels = payment::channels(&tx, "purchase")?;
    let mut data = json!({
        "items": items,
        "products": catalog(&tx, false)?,
        "channels": channels,
        "available": wallet::funds(&tx, uid)?["available"]
    });
    if team {
        data["recipients"] = json!(recipients(&tx, uid, at)?);
    }
    tx.commit()?;
    Ok(data)
}
fn recipients(c: &Connection, uid: i64, at: i64) -> Result<Vec<Value>> {
    if site::published(c)?["features"]["teams"] != true {
        return Ok(vec![]);
    }
    rows(c,"SELECT t.name team,m.id,m.user_id,coalesce(nullif(u.display_name,''),substr(u.email,1,1)||'***') name
        FROM teams t JOIN team_members m ON m.team_id=t.id JOIN users u ON u.id=m.user_id
        WHERE t.owner_id=?1 AND t.dissolved IS NULL AND m.user_id<>?1 AND m.ended IS NULL AND u.status='active'
        AND NOT EXISTS(SELECT 1 FROM team_seats x JOIN customer_subscriptions s ON x.subscription_id=s.id
            JOIN subscription_periods p ON p.id=s.current_period WHERE x.member_id=m.id AND p.starts_at<=?2 AND p.ends_at>?2)
        ORDER BY t.id DESC,m.id",params![uid,at])
}
fn stamp(c: &Connection) -> Result<String> {
    let settings=rows(c,"SELECT key,value FROM settings WHERE key IN ('payment_providers','site_url','min_topup','payment_enabled')
        OR key IN (SELECT value FROM json_each(?)) OR key LIKE 'epay_%' OR key LIKE 'alipay_%' OR key LIKE 'wechat_%' ORDER BY key",[json!(edition::current().payments.iter().flat_map(|p|p.settings()).collect::<Vec<_>>()).to_string()])?;
    let values = settings
        .iter()
        .map(|r| json!([r["key"], r["value"]]))
        .collect::<Vec<_>>();
    Ok(crate::sha256_hex(serde_json::to_vec(&values).unwrap()))
}
struct Terms {
    beneficiary: i64,
    seat: Option<i64>,
    product: Value,
    previous: Option<i64>,
    target: Option<i64>,
    ends: i64,
    expires: i64,
    policy: Value,
}
fn terms(c: &Connection, uid: i64, b: &Value, at: i64) -> Result<Terms> {
    let kind = required(b, "kind")?;
    if kind == "recharge" {
        let amount = num(&b["amount"]);
        if !b["amount"].is_number()
            || amount < payment::min_topup(c)?
            || amount <= 0.
            || amount > 1_000_000.
            || (amount * 100.).round() / 100. != amount
            || ["version_id", "subscription_id", "seat_member_id"]
                .iter()
                .any(|k| !b[*k].is_null())
        {
            return Err(Error::bad("请核对充值金额和最低充值额"));
        }
        let policy = payment::rules(c)?;
        return Ok(Terms {
            beneficiary: uid,
            seat: None,
            product: json!({"name":"充值余额","spec":{"price":amount}}),
            previous: None,
            target: None,
            ends: 0,
            expires: at + int(&policy["ttl"]).min(1800),
            policy,
        });
    }
    if !b["seat_member_id"].is_null() && b["provider"] != "balance" {
        return Err(Error::conflict("团队席位只支持负责人余额支付"));
    }
    let target = b["subscription_id"].as_i64();
    let seat = b["seat_member_id"].as_i64();
    if !matches!(kind, "purchase" | "upgrade")
        || (kind == "upgrade") != target.is_some()
        || !b["amount"].is_null()
        || (!b["subscription_id"].is_null() && target.is_none())
        || (!b["seat_member_id"].is_null() && seat.is_none())
        || seat.is_some() && target.is_some()
    {
        return Err(Error::bad("请核对订阅和使用成员"));
    }
    let beneficiary = if let Some(mid) = seat {
        recipients(c, uid, at)?
            .into_iter()
            .find(|m| m["id"] == mid)
            .map(|m| int(&m["user_id"]))
            .ok_or_else(|| Error::conflict("无法为该成员购买席位"))?
    } else {
        uid
    };
    let product = version(c, int(&b["version_id"]), "product")?;
    let spec = &product["spec"];
    if int(&spec["service"]["effective_at"]) > at || num(&spec["price"]) <= 0. {
        return Err(Error::conflict("服务尚未生效或价格无效"));
    }
    let policy = payment::rules(c)?;
    let mut expires = at + int(&policy["ttl"]).min(1800);
    let ends = plans::boundary(at, int(&spec["months"]))?;
    let previous = if let Some(id) = target {
        let old = plans::current(c, uid, id, at)?;
        let old_level = int(&old["spec"]["level"]);
        let new_level = int(&spec["level"]);
        if old["state"] != "active"
            || old["family"] != spec["family"]
            || new_level < old_level
            || new_level == old_level && old["spec"]["months"] == spec["months"]
        {
            return Err(Error::conflict("仅支持同系列有效订阅升级或切换周期"));
        }
        expires = expires.min(int(&old["ends_at"]));
        Some(int(&old["current_period"]))
    } else {
        None
    };
    plans::vacant(c, beneficiary, required(spec, "family")?, at, ends, target)?;
    Ok(Terms {
        beneficiary,
        seat,
        product,
        previous,
        target,
        ends,
        expires,
        policy,
    })
}

pub(crate) fn preview(c: &Connection, uid: i64, b: &Value) -> Result<Value> {
    let at = now();
    let t = terms(c, uid, b, at)?;
    let p = &t.product;
    let amount = num(&p["spec"]["price"]);
    let token = crate::identifiers::random(24);
    let pay = payment::quote(c, b, amount)?;
    let details = json!({"name":p["name"],"amount":amount,"provider":b["provider"],"number":format!("B{at}{}",crate::identifiers::random_hex::<8>()),
        "revision":p["revision"],"rules":t.policy["revision"],"stamp":stamp(c)?,"seat_member_id":t.seat,"seat_user_id":t.seat.map(|_|t.beneficiary),
        "unit":pay["unit"],"pay":pay["pay"],"merchant":pay["merchant"],"title":t.policy["title"]});
    c.execute("INSERT INTO checkout_quotes(token,user_id,kind,version_id,subscription_id,previous,terms,created_at,expires_at)
        VALUES(?,?,?,?,?,?,?,?,?)",params![token,uid,text(&b["kind"]),p["id"].as_i64(),t.target,t.previous,details.to_string(),at,t.expires])?;
    Ok(
        json!({"quote_id":token,"seat_member_id":t.seat,"seat_user_id":details["seat_user_id"],"kind":b["kind"],"user_id":uid,
        "version_id":p["id"],"subscription_id":t.target,"expires_at":t.expires,"amount":amount,"name":p["name"],"unit":pay["unit"],"pay":pay["pay"],"provider":b["provider"]}),
    )
}
// Read paths must agree even before the periodic reconciler persists expiry.
pub(crate) const ORDER_STATUS: &str = "CASE WHEN o.status='pending' AND o.expires_at>0 AND o.expires_at<=unixepoch() THEN 'expired' ELSE o.status END";

pub(crate) fn mark_resumable(row: &mut Value) {
    row["resumable"] = json!(row["status"] == "pending" && int(&row["resumable"]) > 0);
}

pub(crate) fn details(c: &Connection, uid: i64, id: i64) -> Result<Value> {
    let mut row=one(c,&format!("SELECT o.id,o.user_id,o.out_trade_no,o.amount,o.pay_amount,o.pay_amount_cny,o.pay_amount_mao,o.provider,o.created_at,o.expires_at,
        {ORDER_STATUS} status,length(trim(q.pay_url)) resumable,
        o.paid_at,o.completed_at,coalesce(q.kind,'recharge') kind,q.version_id,v.name,p.subscription_id,json_extract(q.terms,'$.seat_user_id') seat_user_id
        FROM orders o LEFT JOIN checkout_quotes q ON q.order_id=o.id LEFT JOIN sales_versions v ON v.id=q.version_id
        LEFT JOIN subscription_periods p ON p.business_key=o.out_trade_no WHERE o.id=? AND o.user_id=?"),params![id,uid])?;
    if row.is_null() {
        return Err(Error::missing());
    }
    mark_resumable(&mut row);
    Ok(row)
}
pub(crate) fn confirm(c: &Connection, uid: i64, token: &str) -> Result<Value> {
    let at = now();
    let mut q = one(
        c,
        "SELECT * FROM checkout_quotes WHERE token=? AND user_id=?",
        params![token, uid],
    )?;
    if q.is_null() {
        return Err(Error::conflict("报价不存在"));
    }
    if let Some(oid) = q["order_id"].as_i64() {
        return details(c, uid, oid);
    }
    let d = decode(&q["terms"], Value::Null);
    q["provider"] = d["provider"].clone();
    q["seat_member_id"] = d["seat_member_id"].clone();
    if q["kind"] == "recharge" {
        q["amount"] = d["amount"].clone()
    }
    let t = terms(c, uid, &q, at)?;
    let spec = &t.product["spec"];
    let amount = num(&spec["price"]);
    let number = required(&d, "number")?;
    let family = text(&spec["family"]);
    let pay = payment::quote(c, &q, amount)?;
    if int(&q["expires_at"]) <= at
        || d["rules"] != t.policy["revision"]
        || d["stamp"] != stamp(c)?
        || d["revision"] != t.product["revision"]
        || q["previous"] != json!(t.previous)
        || d["seat_user_id"] != json!(t.seat.map(|_| t.beneficiary))
        || d["unit"] != pay["unit"]
        || amount != num(&d["amount"])
        || d["pay"] != pay["pay"]
        || d["merchant"] != pay["merchant"]
    {
        return Err(Error::conflict("报价已过期或交易条件有变化，请重新选择"));
    }
    if scalar(c,"SELECT count(*) FROM checkout_quotes x JOIN orders o ON x.order_id=o.id JOIN sales_versions v ON v.id=x.version_id
        WHERE x.user_id=? AND ((o.status='pending' AND o.expires_at>?) OR o.status IN ('paid','recharging')) AND json_extract(v.spec,'$.family')=?",
        params![t.beneficiary,at,family])?>0{return Err(Error::conflict("同系列已有待处理订单"))}
    if d["provider"] != "balance" {
        let cap = int(&t.policy["pending_limit"]);
        if cap > 0
            && scalar(
                c,
                "SELECT count(*) FROM orders WHERE user_id=? AND status='pending' AND (coalesce(expires_at,0)=0 OR expires_at>?)",
                params![uid, at],
            )? >= cap
        {
            return Err(Error::conflict("待支付订单过多"));
        }
        c.execute("INSERT INTO orders(user_id,out_trade_no,amount,pay_amount_cny,pay_merchant_id,provider,status,created_at,expires_at,recharge_code)
            VALUES(?,?,?,?,?,?,'pending',?,?,?)",params![uid,number,amount,(d["unit"]=="CNY").then(||num(&d["pay"])),text(&d["merchant"]),text(&d["provider"]),at,at+int(&t.policy["ttl"]),(q["kind"]=="recharge").then(||format!("PAY-{number}"))])?;
        let oid = c.last_insert_rowid();
        if let Some(p) = edition::payment(text(&d["provider"])) {
            p.freeze(c, number, &d)?;
        }
        c.execute(
            "UPDATE checkout_quotes SET order_id=? WHERE token=?",
            params![oid, token],
        )?;
        return details(c, uid, oid);
    }
    if num(&wallet::funds(c, uid)?["available"]) + 1e-12 < amount {
        return Err(Error::conflict(
            "可用余额不足，冻结、预占和赠款不能购买订阅",
        ));
    }
    c.execute("INSERT INTO orders(user_id,out_trade_no,amount,pay_amount,provider,status,created_at,paid_at,completed_at,expires_at)
        VALUES(?1,?2,?3,?3,'balance','completed',?4,?4,?4,?5)",params![uid,number,amount,at,at+int(&t.policy["ttl"])])?;
    let oid = c.last_insert_rowid();
    c.execute(
        "UPDATE checkout_quotes SET order_id=? WHERE token=?",
        params![oid, token],
    )?;
    let mut meta = json!({"order_id":oid,"out_trade_no":number,"version_id":q["version_id"]});
    if let Some(mid) = t.seat {
        meta["seat_member_id"] = json!(mid);
        meta["seat_user_id"] = json!(t.beneficiary);
    }
    let ledger = wallet::credit(
        c,
        uid,
        -amount,
        "subscription",
        &format!("subscription:{number}"),
        meta,
    )?;
    activate(c, &t, &q, number, at, Some(ledger))?;
    details(c, uid, oid)
}
fn activate(
    c: &Connection,
    t: &Terms,
    q: &Value,
    number: &str,
    at: i64,
    ledger: Option<i64>,
) -> Result<()> {
    let family = required(&t.product["spec"], "family")?;
    let amount = num(&t.product["spec"]["price"]);
    let sid = if let Some(id) = t.target {
        c.execute(
            "UPDATE subscription_periods SET replaced_at=? WHERE id=?",
            params![at, t.previous],
        )?;
        id
    } else {
        c.execute(
            "INSERT INTO customer_subscriptions(user_id,family) VALUES(?,?)",
            params![t.beneficiary, family],
        )?;
        c.last_insert_rowid()
    };
    let origin = if t.seat.is_some() {
        "team_seat"
    } else {
        text(&q["kind"])
    };
    c.execute("INSERT INTO subscription_periods(subscription_id,version_id,anchor,starts_at,ends_at,origin,business_key,paid,ledger_id,created_at)
        VALUES(?1,?2,?3,?3,?4,?5,?6,?7,?8,?3)",params![sid,int(&q["version_id"]),at,t.ends,origin,number,amount,ledger])?;
    c.execute(
        "UPDATE customer_subscriptions SET current_period=?,auto_renew=0,overage=0 WHERE id=?",
        params![c.last_insert_rowid(), sid],
    )?;
    if let Some(mid) = t.seat {
        c.execute(
            "INSERT INTO team_seats(subscription_id,member_id) VALUES(?,?)",
            params![sid, mid],
        )?;
    }
    Ok(())
}

pub(crate) fn fulfil(c: &Connection, order: &Value, q: &Value) -> Result<()> {
    let uid = int(&order["user_id"]);
    let at = now();
    let mut product = one(
        c,
        "SELECT spec FROM sales_versions WHERE id=? AND kind='product'",
        [int(&q["version_id"])],
    )?;
    if product.is_null() {
        return Err(Error::conflict("未找到下单时的订阅版本"));
    }
    product["spec"] = decode(&product["spec"], Value::Null);
    let spec = &product["spec"];
    let ends = plans::boundary(at, int(&spec["months"]))?;
    let target = q["subscription_id"].as_i64();
    if num(&spec["price"]) != num(&order["amount"])
        || target.is_some()
            && plans::current(c, uid, target.unwrap(), at)?["current_period"] != q["previous"]
    {
        return Err(Error::conflict("原订阅已变更"));
    }
    plans::vacant(c, uid, required(spec, "family")?, at, ends, target)?;
    let t = Terms {
        beneficiary: uid,
        seat: None,
        product,
        previous: q["previous"].as_i64(),
        target,
        ends,
        expires: 0,
        policy: Value::Null,
    };
    activate(c, &t, q, required(order, "out_trade_no")?, at, None)
}
pub fn handle(c: &Connection, cx: &Call, uid: i64, path: &[&str]) -> Result<Value> {
    match (cx.method.as_str(), path) {
        ("POST", ["quotes"]) => write(c, |tx| preview(tx, uid, &cx.body)),
        _ => Err(Error::missing()),
    }
}
