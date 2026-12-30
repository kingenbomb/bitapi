//! A quote freezes the merchant and currency. Notifications and queries share a single settlement path.
use crate::storage::Connection;
use crate::{db::*, *};
use rusqlite::params;
use rust_decimal::{Decimal, RoundingStrategy, prelude::ToPrimitive};
use std::str::FromStr;
pub(crate) mod wire;
fn methods() -> impl Iterator<Item = (&'static str, &'static str)> {
    METHODS.iter().map(|m| (m.0, m.1)).chain(
        edition::current()
            .payments
            .iter()
            .map(|p| (p.name(), p.label())),
    )
}
fn extension_setting(key: &str) -> Option<&'static dyn edition::Payment> {
    edition::current()
        .payments
        .iter()
        .copied()
        .find(|p| p.settings().contains(&key))
}
const ALI: &[&str] = &[
    "alipay_app_id",
    "alipay_seller_id",
    "alipay_private_key",
    "alipay_public_key",
];
const WX: &[&str] = &[
    "wechat_app_id",
    "wechat_merchant_id",
    "wechat_serial",
    "wechat_key_id",
    "wechat_private_key",
    "wechat_public_key",
    "wechat_api_key",
];
const EPAY: &[&str] = &["epay_api_url", "epay_pid", "epay_key"];
const METHODS: [(&str, &str, &[&str]); 4] = [
    ("alipay", "支付宝", ALI),
    ("wechat", "微信支付", WX),
    ("epay", "易支付(支付宝)", EPAY),
    ("mock", "模拟支付", &[]),
];

fn mock_enabled() -> bool {
    opt("PAYMENT_PROVIDERS", "")
        .split(',')
        .any(|v| v.trim() == "mock")
}
fn defaults() -> Value {
    let active: Vec<_> = opt("PAYMENT_PROVIDERS", "")
        .split(',')
        .map(str::trim)
        .filter(|s| methods().any(|v| v.0 == *s))
        .map(str::to_string)
        .collect();
    let mut out = json!({
        "payment_enabled": true,
        "min_topup": opt("MIN_TOPUP", "1").parse::<f64>().unwrap_or(1.),
        "epay_usd_rate": opt("EPAY_USD_RATE", "7.2").parse::<f64>().unwrap_or(7.2),
        "payment_providers": active,
        "site_url": crate::config::default_site_url()
    });
    for p in edition::current().payments {
        p.defaults(&mut out);
    }
    out
}
fn config(c: &Connection, app: Option<&App>) -> Result<Value> {
    let mut d = defaults();
    for key in defaults().as_object().unwrap().keys() {
        d[key] = setting(c, key, d[key].clone())?;
    }
    for key in ALI.iter().chain(WX).chain(EPAY).copied() {
        let fallback = match key {
            "epay_api_url" => opt("EPAY_URL", ""),
            "epay_pid" => opt("EPAY_PID", ""),
            _ => String::new(),
        };
        d[key] = setting(c, key, json!(fallback))?;
        if key.ends_with("_key")
            && let Some(app) = app
        {
            d[key] =
                json!(
                    verification::decrypt(app, &d, key).unwrap_or_else(|| if key == "epay_key" {
                        opt("EPAY_KEY", "")
                    } else {
                        String::new()
                    })
                )
        } else if key == "epay_key" && text(&d[key]).is_empty() && !opt("EPAY_KEY", "").is_empty() {
            d[key] = json!("configured")
        }
    }
    for p in edition::current().payments {
        p.config(c, app, &mut d)?;
    }
    Ok(d)
}
pub fn admin(app: &App, c: &Connection, out: &mut Value) -> Result<()> {
    for (k, v) in config(c, Some(app))?.as_object().unwrap() {
        if k.ends_with("_key") {
            out[format!("{k}_set")] = json!(!text(v).is_empty())
        } else {
            out[k] = v.clone();
            out["from_db"][k] = json!(!setting(c, k, Value::Null)?.is_null());
        }
    }
    out["defaults"]
        .as_object_mut()
        .unwrap()
        .extend(defaults().as_object().unwrap().clone());
    out["registered_providers"] = json!(
        methods()
            .map(|x| x.0)
            .filter(|x| *x != "mock" || mock_enabled())
            .collect::<Vec<_>>()
    );
    Ok(())
}
pub fn accepts(k: &str) -> bool {
    matches!(
        k,
        "payment_enabled" | "payment_providers" | "min_topup" | "epay_usd_rate" | "site_url"
    ) || ALI.contains(&k)
        || WX.contains(&k)
        || EPAY.contains(&k)
        || extension_setting(k).is_some()
}
pub fn set(app: &App, c: &Connection, k: &str, v: &Value) -> Result<()> {
    if let Some(p) = extension_setting(k) {
        return p.set(app, c, k, v);
    }
    let s = text(v).trim();
    match k {
        "payment_enabled" if v.is_boolean() => {}
        "epay_usd_rate" | "min_topup"
            if v.is_number() && (0.000001..=1_000_000.).contains(&num(v)) => {}
        "payment_providers" => {
            method_list(v)?;
        }
        "site_url" | "epay_api_url" if v.is_string() => {
            if !s.is_empty() {
                let url = channels::base(s)?;
                if url.scheme() != "https" && k != "site_url" {
                    return Err(Error::bad("支付地址需要 HTTPS"));
                }
            }
            return put_setting(c, k, &json!(s.trim_end_matches('/')));
        }
        _ if k.ends_with("_key") && v.is_string() => {
            if s.is_empty() {
                return Ok(());
            }
            wire::validate(k, s)?;
            return put_setting(
                c,
                k,
                &json!(verification::cipher(app, k).encrypt(s.as_bytes())),
            );
        }
        _ if v.is_string()
            && (ALI.contains(&k) || WX.contains(&k) || k == "epay_pid")
            && s.len() <= 96
            && s.bytes()
                .all(|x| x.is_ascii_alphanumeric() || b"-_".contains(&x)) =>
        {
            return put_setting(c, k, &json!(s));
        }
        _ => return Err(Error::bad("支付配置无效")),
    }
    put_setting(c, k, v)
}
pub fn method_list(v: &Value) -> Result<Vec<String>> {
    let names = keys::list_values(v)?;
    if *v != json!(names)
        || names
            .iter()
            .any(|n| !methods().any(|p| p.0 == n) || n == "mock" && !mock_enabled())
    {
        return Err(Error::bad("支付渠道无效"));
    }
    Ok(names)
}
fn ready(d: &Value, name: &str) -> bool {
    if let Some(p) = edition::payment(name) {
        return p.ready(d);
    }
    METHODS.iter().any(|(n, _, keys)| {
        *n == name
            && keys.iter().all(|k| !text(&d[*k]).is_empty())
            && match name {
                "mock" => mock_enabled(),
                "epay" => text(&d["epay_api_url"]).starts_with("https://"),
                _ => text(&d["site_url"]).starts_with("https://"),
            }
    })
}
pub fn validate(app: &App, c: &Connection) -> Result<()> {
    let d = config(c, Some(app))?;
    if d["payment_enabled"] == true
        && method_list(&d["payment_providers"])?
            .iter()
            .any(|n| !ready(&d, n))
    {
        return Err(Error::bad("请核对商户、密钥和 HTTPS 回调配置"));
    }
    Ok(())
}
pub fn channels(c: &Connection, kind: &str) -> Result<Vec<Value>> {
    let recharge = kind == "recharge";
    if portal::site(c)?["features"][if recharge { "recharge" } else { "purchases" }] != true {
        return Ok(vec![]);
    }
    let mut all = vec![];
    if !recharge {
        all.push(json!({"value":"balance","label":"钱包余额 (USD)"}))
    }
    let d = config(c, None)?;
    if d["payment_enabled"] == true {
        let rule = checkout::rules(c)?;
        let allow = &rule[if recharge {
            "recharge_channels"
        } else {
            "subscription_channels"
        }];
        for n in keys::list_values(&d["payment_providers"])? {
            if (edition::payment(&n).is_none() || edition::plugin_enabled(c, &n)?)
                && (recharge || edition::payment(&n).is_none_or(|p| p.subscriptions()))
                && ready(&d, &n)
                && (allow.as_array().is_none_or(Vec::is_empty) || channels::has(allow, &n))
            {
                let label = methods().find(|v| v.0 == n).unwrap().1;
                all.push(json!({"value":n,"label":label}));
            }
        }
    }
    Ok(all)
}
pub fn providers(c: &Connection) -> Result<Value> {
    let list = channels(c, "recharge")?;
    Ok(
        json!({"providers":list.iter().map(|x|json!({"name":x["value"],"display_name":x["label"]})).collect::<Vec<_>>(),"recharge":list,"min_topup":config(c,None)?["min_topup"]}),
    )
}
fn merchant(d: &Value, name: &str) -> String {
    if let Some(p) = edition::payment(name) {
        return p.merchant(d);
    }
    match name {
        "alipay" => format!(
            "{}/{}",
            text(&d["alipay_app_id"]),
            text(&d["alipay_seller_id"])
        ),
        "wechat" => format!(
            "{}/{}",
            text(&d["wechat_app_id"]),
            text(&d["wechat_merchant_id"])
        ),
        "epay" => text(&d["epay_pid"]).to_string(),
        _ => name.to_string(),
    }
}
pub fn decimal(v: &Value) -> Result<Decimal> {
    Decimal::from_str(&if v.is_string() {
        text(v).to_string()
    } else {
        v.to_string()
    })
    .map_err(|_| Error::bad("金额无效"))
}
pub fn quote(c: &Connection, b: &Value, amount: f64) -> Result<Value> {
    let name = required(b, "provider")?;
    if !channels(c, text(&b["kind"]))?
        .iter()
        .any(|p| p["value"] == name)
    {
        return Err(Error::conflict("所选支付方式不可用"));
    }
    if name == "balance" {
        return Ok(json!({"unit":"USD","pay":amount,"merchant":null}));
    }
    let d = config(c, None)?;
    if let Some(p) = edition::payment(name) {
        return p.quote(&d, amount);
    }
    if name == "mock" {
        return Ok(json!({"unit":"USD","pay":amount,"merchant":"mock"}));
    }
    let pay = decimal(&json!(amount))?
        .checked_mul(decimal(&d["epay_usd_rate"])?)
        .ok_or_else(Error::internal)?
        .round_dp_with_strategy(2, RoundingStrategy::MidpointAwayFromZero);
    if pay <= Decimal::ZERO {
        return Err(Error::bad("报价过低"));
    }
    Ok(json!({"unit":"CNY","pay":pay.to_f64(),"merchant":merchant(&d,name)}))
}
pub fn min_topup(c: &Connection) -> Result<f64> {
    Ok(num(&config(c, None)?["min_topup"]))
}

fn fulfil(c: &Connection, oid: i64) -> Result<Value> {
    write(c, |tx| {
        let o = one(tx, "SELECT * FROM orders WHERE id=?", [oid])?;
        let uid = int(&o["user_id"]);
        let number = required(&o, "out_trade_no")?;
        if o["status"] == "completed" {
            return checkout::details(tx, uid, oid);
        }
        if o["status"] != "paid"
            && !(o["status"] == "recharging" && int(&o["paid_at"]) < now() - 600)
        {
            return Err(Error::conflict("尚未核实收到款项，或正在入账"));
        }
        let q = one(tx, "SELECT * FROM checkout_quotes WHERE order_id=?", [oid])?;
        if q.is_null() || q["kind"] == "recharge" {
            let code = o["recharge_code"]
                .as_str()
                .map(str::to_owned)
                .unwrap_or_else(|| format!("PAY-{number}"));
            let amount = num(&o["amount"]);
            if amount <= 0. {
                return Err(Error::conflict("订单金额异常"));
            }
            tx.execute("INSERT INTO redeem_codes(code,type,value,status,used_by,used_at,notes,created_at) VALUES(?1,'balance',?2,'used',?3,?4,'recharge',?4) ON CONFLICT(code) DO NOTHING",params![code,amount,uid,now()])?;
            let claim = one(tx, "SELECT * FROM redeem_codes WHERE code=?", [&code])?;
            if claim["type"] != "balance"
                || num(&claim["value"]) != amount
                || !(claim["status"] == "unused"
                    || claim["status"] == "used" && claim["used_by"] == uid)
            {
                return Err(Error::conflict("订单兑换码异常"));
            }
            tx.execute("UPDATE redeem_codes SET status='used',used_by=?,used_at=? WHERE id=? AND status='unused'",params![uid,now(),int(&claim["id"])])?;
            let idem = format!("recharge:{number}");
            let prior = one(
                tx,
                "SELECT user_id,reason,amount FROM credit_ledger WHERE idem_key=?",
                [&idem],
            )?;
            if prior.is_null() {
                wallet::credit(
                    tx,
                    uid,
                    amount,
                    "recharge",
                    &idem,
                    json!({"order_id":oid,"code":code,"out_trade_no":number,"provider":o["provider"]}),
                )?;
            } else if prior["reason"] != "recharge"
                || prior["user_id"] != uid
                || num(&prior["amount"]) != amount
            {
                return Err(Error::conflict("入账流水不符"));
            }
            referrals::recharge(tx, uid, amount, referrals::Recharge::Order(oid))?;
        } else {
            checkout::fulfil(tx, &o, &q)?;
        }
        tx.execute("UPDATE orders SET status='completed',completed_at=?,lease_version=lease_version+1 WHERE id=?",params![now(),oid])?;
        checkout::details(tx, uid, oid)
    })
}
fn settle(
    c: &Connection,
    n: &str,
    receipt: &Value,
    expected: Option<i64>,
    origin: &str,
) -> Result<bool> {
    let number = required(receipt, "number")?;
    let trade = required(receipt, "trade")?;
    let amount = decimal(&receipt["amount"])?;
    let pid = required(receipt, "pid")?;
    let paid = write(c, |tx| {
        let o = one(tx, "SELECT * FROM orders WHERE out_trade_no=?", [number])?;
        let id = int(&o["id"]);
        let mock = n == "mock";
        let why = if o.is_null()
            || expected.is_some_and(|x| id != x)
            || o["provider"] != n
            || o["pay_merchant_id"] != pid
            || amount <= Decimal::ZERO
            || decimal(
                &o[if mock {
                    "amount"
                } else {
                    edition::payment(n).map_or("pay_amount_cny", |p| p.amount_key())
                }],
            )
            .ok()
                != Some(amount)
            || mock
                && (text(&receipt["payer"]) != int(&o["user_id"]).to_string()
                    || trade != format!("MOCK-{number}"))
        {
            "商户、单号或金额不匹配"
        } else if o["status"] == "cancelled" {
            "取消后收到付款"
        } else if (!o["payment_trade_no"].is_null() && o["payment_trade_no"] != trade)
            || scalar(
                tx,
                "SELECT count(*) FROM orders WHERE provider=? AND pay_merchant_id=? AND payment_trade_no=? AND id<>?",
                params![n, pid, trade, id],
            )? > 0
        {
            "渠道交易号与原单冲突"
        } else if matches!(text(&o["status"]), "paid" | "recharging" | "completed") {
            return Ok(Some(id));
        } else if int(&o["expires_at"]) > 0 && int(&o["expires_at"]) <= now() {
            "订单超时后收到付款"
        } else if o["status"] != "pending" {
            "订单状态不允许自动入账"
        } else {
            "matched"
        };
        tx.execute("INSERT INTO payment_checks(provider,trade_no,out_trade_no,unit,amount,reason,origin,created_at) VALUES(?,?,?,?,?,?,?,?)",params![n,trade,number,if mock{"USD"}else{edition::payment(n).map_or("CNY",|p|p.unit())},amount.to_string(),why,origin,now()])?;
        if why != "matched" {
            return Ok(None);
        }
        tx.execute(
            "UPDATE orders SET status='paid',paid_at=?,payment_trade_no=?,pay_amount=? WHERE id=?",
            params![now(), trade, amount.to_f64(), id],
        )?;
        Ok(Some(id))
    })?;
    if let Some(id) = paid {
        fulfil(c, id)?;
        Ok(true)
    } else {
        Ok(false)
    }
}
pub async fn callback(app: &App, cx: &Call, body: &[u8]) -> Result<Response> {
    let n = cx.path.trim_start_matches("/pay/notify/").to_owned();
    if !matches!(cx.method.as_str(), "GET" | "POST")
        || !methods().any(|m| m.0 == n)
        || body.len() > 128 * 1024
        || app.pending()
    {
        return Err(Error::missing());
    }
    let wx = n == "wechat";
    let (h, raw, a) = (cx.headers.clone(), body.to_vec(), app.clone());
    let accepted = app
        .db
        .run(move |c| {
            let d = config(c, Some(&a))?;
            if !ready(&d, &n) || !channels::has(&d["payment_providers"], &n) {
                return Ok(false);
            }
            match wire::notification(&d, &n, &h, &raw) {
                Ok(Some(v)) => settle(c, &n, &v, None, "notify"),
                Ok(None) => Ok(true),
                Err(_) => Ok(false),
            }
        })
        .await?;
    Ok(match (wx, accepted) {
        (true, true) => StatusCode::NO_CONTENT.into_response(),
        (true, false) => (
            StatusCode::BAD_REQUEST,
            Json(json!({"code":"FAIL","message":"回执未通过"})),
        )
            .into_response(),
        (_, true) => "success".into_response(),
        _ => (StatusCode::BAD_REQUEST, "fail").into_response(),
    })
}
pub fn cancel(c: &Connection, uid: i64, id: i64) -> Result<Value> {
    write(c, |tx| {
        let limit = int(&checkout::rules(tx)?["cancel_limit"]);
        if limit > 0
            && scalar(
                tx,
                "SELECT count(*) FROM payment_cancellations WHERE user_id=? AND at>?",
                params![uid, now() - 3600],
            )? >= limit
        {
            return Err(Error::conflict("已达到每小时取消上限"));
        }
        if tx.execute("UPDATE orders SET status='cancelled' WHERE id=? AND user_id=? AND status='pending' AND (expires_at=0 OR expires_at>?)",params![id,uid,now()])?!=1{return Err(Error::conflict("只可取消本人的待支付订单"))}
        tx.execute(
            "INSERT INTO payment_cancellations VALUES(?,?,?)",
            params![id, uid, now()],
        )?;
        tx.execute(
            "UPDATE checkout_quotes SET cancelled_at=? WHERE order_id=?",
            params![now(), id],
        )?;
        checkout::details(tx, uid, id)
    })
}
pub fn manage(c: &Connection, cx: &Call, uid: i64, tail: &[&str]) -> Result<Value> {
    let b = &cx.body;
    match (cx.method.as_str(), tail) {
        ("PUT", ["rules"]) => write(c, |tx| {
            if portal::record_id(&b["revision"]) != checkout::rules(tx)?["revision"].as_i64() {
                return Err(Error::conflict("收银设置已变化"));
            }
            let title = required(b, "title")?;
            if title.chars().count() > 36
                || title.contains(['&', '=', '\r', '\n'])
                || !b["ttl"].as_i64().is_some_and(|n| (60..=86400).contains(&n))
                || ["pending_limit", "cancel_limit"]
                    .iter()
                    .any(|k| !b[*k].as_i64().is_some_and(|n| (0..=10000).contains(&n)))
            {
                return Err(Error::bad("收银规则无效"));
            }

            for p in edition::current().payments {
                if !p.subscriptions() && channels::has(&b["subscription_channels"], p.name()) {
                    return Err(Error::bad(format!("{}仅支持钱包充值", p.label())));
                }
            }
            let spec = json!({"title":title,"ttl":b["ttl"],"pending_limit":b["pending_limit"],"cancel_limit":b["cancel_limit"],"subscription_channels":method_list(&b["subscription_channels"])?,"recharge_channels":method_list(&b["recharge_channels"])?});
            tx.execute(
                "INSERT INTO checkout_rules(spec,actor,created_at) VALUES(?,?,?)",
                params![spec.to_string(), uid, now()],
            )?;
            Ok(json!({"revision":tx.last_insert_rowid()}))
        }),
        ("POST", ["orders", id, "retry"]) => fulfil(c, id.parse().map_err(|_| Error::missing())?),
        ("POST", ["checks", id]) => {
            let note = required(b, "note")?;
            if note.chars().count()>360||c.execute("UPDATE payment_checks SET reviewer=?,reviewed_at=?,note=? WHERE id=? AND reason<>'matched' AND reviewer IS NULL",params![uid,now(),note,id])?!=1{return Err(Error::conflict("记录不存在、备注过长或已核对"))}
            Ok(json!({"ok":true}))
        }
        _ => Err(Error::missing()),
    }
}
pub fn read(c: &Connection, uid: i64, number: &str) -> Result<Value> {
    let mut order = one(
        c,
        &format!(
            "SELECT o.*, {} display_status FROM orders o WHERE o.out_trade_no=? AND o.user_id=?",
            checkout::ORDER_STATUS
        ),
        params![number, uid],
    )?;
    let status = order
        .as_object_mut()
        .and_then(|row| row.remove("display_status"))
        .ok_or_else(Error::missing)?;
    order["status"] = status;
    Ok(json!({"order":order}))
}
enum OrderAction {
    Create,
    Resume,
    Query,
}

async fn process(app: &App, uid: i64, oid: i64, action: OrderAction) -> Result<Value> {
    let query = matches!(action, OrderAction::Query);
    let a = app.clone();
    let (item,d,q)=app.db.run(move|c|{
   let item=checkout::details(c,uid,oid)?;
   let q=one(c,"SELECT q.pay_url,q.terms,o.pay_merchant_id FROM orders o LEFT JOIN checkout_quotes q ON q.order_id=o.id WHERE o.id=?",[oid])?;
   Ok((item,config(c,Some(&a))?,q))
 }).await?;
    if item["status"] != "pending"
        && (!query || !matches!(text(&item["status"]), "expired" | "failed"))
    {
        return Ok(item);
    }
    if matches!(action, OrderAction::Resume) && text(&q["pay_url"]).trim().is_empty() {
        return Err(Error::conflict("订单没有原支付地址，请查单确认付款状态"));
    }
    let n = required(&item, "provider")?.to_owned();
    if !ready(&d, &n)
        || !channels::has(&d["payment_providers"], &n)
        || !query && d["payment_enabled"] != true
        || q["pay_merchant_id"] != merchant(&d, &n)
    {
        return Err(Error::conflict("原收银渠道已变更或停用"));
    }
    if query {
        if let Some(receipt) = wire::call(app, &d, &item, "", false).await? {
            return app
                .db
                .run(move |c| {
                    if !settle(c, &n, &receipt, Some(oid), "query")? {
                        return Err(Error::conflict("回执与订单不符"));
                    }
                    checkout::details(c, uid, oid)
                })
                .await;
        }
        // A notification, cancellation or timeout can land during the query.
        return app.db.run(move |c| checkout::details(c, uid, oid)).await;
    }
    let spec = decode(&q["terms"], json!({}));
    let title = format!(
        "{}-{}",
        spec["title"].as_str().unwrap_or("bit-api"),
        text(&item["out_trade_no"])
    );
    let native = matches!(n.as_str(), "alipay" | "wechat");
    let link = if q["pay_url"].is_string() {
        q["pay_url"].clone()
    } else if native {
        wire::call(app, &d, &item, &title, true)
            .await?
            .ok_or_else(Error::internal)?
    } else {
        json!(wire::link(&d, &n, &item, &title)?)
    };
    app.db
        .run(move |c| {
            write(c, |tx| {
                let mut item = checkout::details(tx, uid, oid)?;
                if item["status"] == "pending" {
                    tx.execute(
                        "UPDATE checkout_quotes SET pay_url=coalesce(pay_url,?) WHERE order_id=?",
                        params![text(&link), oid],
                    )?;
                    item[if native { "qr_code" } else { "pay_url" }] = one(
                        tx,
                        "SELECT pay_url FROM checkout_quotes WHERE order_id=?",
                        [oid],
                    )?["pay_url"]
                        .clone();
                    item["resumable"] = json!(!text(&link).trim().is_empty());
                }
                Ok(item)
            })
        })
        .await
}
pub async fn order(app: &App, cx: &Call, uid: i64) -> Result<Value> {
    let path = cx.path.split('/').skip(2).collect::<Vec<_>>();
    match path.as_slice() {
        ["orders"] => {
            let b = json!({"kind":"recharge","provider":cx.body["provider"],"amount":cx.body["amount"]});
            let id = app
                .db
                .run(move |c| {
                    write(c, |tx| {
                        let quote = checkout::preview(tx, uid, &b)?;
                        Ok(int(&checkout::confirm(
                            tx,
                            uid,
                            required(&quote, "quote_id")?,
                        )?["id"]))
                    })
                })
                .await?;
            let item = process(app, uid, id, OrderAction::Create).await?;
            let mut payment = json!({"pay_url":item["pay_url"],"qr_code":item["qr_code"],"amount_cny":item["pay_amount_cny"]});
            for p in edition::current().payments {
                payment[p.response_key()] = item[p.amount_key()].clone();
            }
            Ok(json!({"ok":true,"order":item,"payment":payment}))
        }
        ["checkout", "quotes", token, "confirm"] => {
            let token = token.to_string();
            let item = app
                .db
                .run(move |c| write(c, |tx| checkout::confirm(tx, uid, &token)))
                .await?;
            if item["status"] == "pending" {
                process(app, uid, int(&item["id"]), OrderAction::Create).await
            } else {
                Ok(item)
            }
        }
        ["checkout", "orders", id, action @ ("query" | "resume")] => {
            process(
                app,
                uid,
                id.parse().map_err(|_| Error::missing())?,
                if *action == "query" {
                    OrderAction::Query
                } else {
                    OrderAction::Resume
                },
            )
            .await
        }
        ["admin", "orders", number, "requery"] => {
            let number = number.to_string();
            let o = app
                .db
                .run(move |c| {
                    one(
                        c,
                        "SELECT id,user_id FROM orders WHERE out_trade_no=?",
                        [number],
                    )
                })
                .await?;
            if o.is_null() {
                return Err(Error::missing());
            }
            let item = process(app, int(&o["user_id"]), int(&o["id"]), OrderAction::Query).await?;
            Ok(json!({"ok":item["status"]=="completed","order":item}))
        }
        _ => Err(Error::missing()),
    }
}
// Inclusive next ID and end of the current pass. Continuous new arrivals must
// not indefinitely postpone a second attempt for an earlier payment.
pub(crate) type ReconcileRange = Option<(i64, i64)>;

fn reconciliation_batch(
    c: &Connection,
    range: ReconcileRange,
) -> Result<(Vec<Value>, ReconcileRange)> {
    let (start, end) = match range {
        Some(bounds) => bounds,
        None => (
            i64::MIN,
            scalar(c, "SELECT coalesce(max(id),0) FROM orders", [])?,
        ),
    };
    let providers = edition::current()
        .payments
        .iter()
        .map(|p| p.name())
        .collect::<Vec<_>>();
    let mut list = rows(
        c,
        "SELECT id,user_id,status FROM orders WHERE id BETWEEN ? AND ? AND (
            status='paid' OR (status='recharging' AND paid_at<unixepoch()-600)
            OR (status='pending' AND (provider IN ('alipay','wechat','epay')
                 OR provider IN (SELECT value FROM json_each(?))) AND expires_at>unixepoch()))
            ORDER BY id LIMIT 101",
        params![start, end, json!(providers).to_string()],
    )?;
    let next = if list.len() > 100 {
        list.pop().map(|row| (int(&row["id"]), end))
    } else {
        None
    };
    c.execute("UPDATE orders SET status='expired' WHERE status='pending' AND expires_at>0 AND expires_at<=unixepoch()",[])?;
    Ok((list, next))
}

pub async fn reconcile(app: &App) -> Result<()> {
    let mut cursor = app.order_cursor.lock().await;
    let range = *cursor;
    let (list, next) = app.db.run(move |c| reconciliation_batch(c, range)).await?;
    use futures_util::StreamExt;
    futures_util::stream::iter(list)
        .for_each_concurrent(4, |o| async move {
            let id = int(&o["id"]);
            if o["status"] == "pending" {
                let _ = process(app, int(&o["user_id"]), id, OrderAction::Query).await;
            } else {
                let _ = app.db.run(move |c| fulfil(c, id)).await;
            }
        })
        .await;
    *cursor = next;
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn reconciliation_visits_later_paid_orders_before_retrying_a_stalled_page() -> Result<()> {
        let c = Connection::open_in_memory()?;
        c.execute_batch(include_str!("schema.sql"))?;
        #[cfg(feature = "indexed-usage")]
        c.execute_batch(crate::db::INDEXED_USAGE)?;
        c.execute_batch(
            "WITH RECURSIVE n(i) AS (SELECT 1 UNION ALL SELECT i+1 FROM n WHERE i<100)
             INSERT INTO orders(user_id,out_trade_no,amount,provider,status,expires_at)
             SELECT 1,'pending-'||i,1,'epay','pending',unixepoch()+3600 FROM n;
             INSERT INTO orders(user_id,out_trade_no,amount,provider,status) VALUES(1,'last',1,'mock','paid');",
        )?;
        let (first, next) = reconciliation_batch(&c, None)?;
        assert_eq!(first.len(), 100);
        assert_eq!(next, Some((101, 101)));
        c.execute("INSERT INTO orders(user_id,out_trade_no,amount,provider,status) VALUES(1,'new',1,'mock','paid')", [])?;
        let (last, reset) = reconciliation_batch(&c, next)?;
        assert_eq!(last.len(), 1);
        assert_eq!(last[0]["id"], 101);
        assert_eq!(reset, None);
        let (again, next) = reconciliation_batch(&c, reset)?;
        assert_eq!(again, first);
        assert_eq!(next, Some((101, 102)));
        Ok(())
    }

    #[test]
    fn order_poll_and_lists_share_expiry_before_reconciliation() -> Result<()> {
        let c = Connection::open_in_memory()?;
        c.execute_batch(include_str!("schema.sql"))?;
        #[cfg(feature = "indexed-usage")]
        c.execute_batch(crate::db::INDEXED_USAGE)?;
        c.execute_batch(
            "INSERT INTO orders(user_id,out_trade_no,amount,provider,status,expires_at)
             VALUES(1,'due',1,'mock','pending',unixepoch()),(1,'paid',1,'mock','paid',1),
                   (1,'open',1,'mock','pending',0),(2,'other',1,'mock','pending',unixepoch()+3600);",
        )?;
        let mut call = Call {
            method: "GET".into(),
            path: "/api/orders".into(),
            q: Default::default(),
            headers: Default::default(),
            ip: [127, 0, 0, 1].into(),
            body: Value::Null,
            models: vec![],
            session_uid: None,
            audio: None,
            image_edit: None,
            upstream_ws: None,
        };
        let list = statements::orders(&c, &call, Some(1))?;
        let orders = list["orders"].as_array().unwrap();
        assert_eq!(orders.len(), 3);
        for (item, expected) in orders.iter().zip(["pending", "paid", "expired"]) {
            assert_eq!(item["status"], expected);
            let poll = read(&c, 1, text(&item["out_trade_no"]))?;
            assert_eq!(poll["order"]["status"], expected);
            assert!(poll["order"].get("display_status").is_none());
            assert_eq!(
                checkout::details(&c, 1, int(&item["id"]))?["status"],
                expected
            );
        }
        call.path = "/api/admin/orders".into();
        call.q.insert("status".into(), "expired".into());
        let filtered = statements::orders(&c, &call, None)?;
        assert_eq!(filtered["orders"].as_array().unwrap(), &orders[2..]);
        call.path = "/api/ops/commerce".into();
        call.q.clear();
        call.q.insert("number".into(), "due".into());
        let commerce = statements::commerce(&c, &call)?;
        assert_eq!(commerce["total"], 1);
        assert_eq!(commerce["items"][0]["out_trade_no"], "due");
        assert_eq!(commerce["items"][0]["display_status"], "expired");
        assert_eq!(
            scalar(&c, "SELECT count(*) FROM orders WHERE status='pending'", [])?,
            3
        );
        assert_eq!(checkout::details(&c, 1, 3)?["resumable"], false);
        c.execute_batch(
            "INSERT INTO users(id,email,password_hash,aff_code) VALUES(1,'test@example.org','mock','billing');
             INSERT INTO checkout_quotes(token,user_id,kind,terms,created_at,expires_at,order_id,pay_url)
             SELECT out_trade_no,user_id,'recharge','{}',1,2,id,'https://pay.invalid/mock'
             FROM orders WHERE user_id=1;",
        )?;
        call.path = "/api/wallet".into();
        call.q.clear();
        call.q.insert("view".into(), "orders".into());
        let wallet = statements::read(&c, &call, 1, None)?;
        assert_eq!(wallet["total"], 3);
        for item in wallet["items"].as_array().unwrap() {
            let expected = item["out_trade_no"] == "open";
            assert_eq!(item["resumable"], expected);
            assert_eq!(
                checkout::details(&c, 1, int(&item["id"]))?["resumable"],
                expected
            );
            assert!(item.get("pay_url").is_none());
        }
        Ok(())
    }
}
