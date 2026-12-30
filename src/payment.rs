//! Payment methods, checkout rules and quotes with frozen merchant and currency.
use crate::storage::Connection;
use crate::{db::*, *};
use rusqlite::params;
use rust_decimal::{Decimal, RoundingStrategy, prelude::ToPrimitive};
use std::str::FromStr;
pub(crate) mod wire;
pub(crate) fn methods() -> impl Iterator<Item = (&'static str, &'static str)> {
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
pub(crate) fn config(c: &Connection, app: Option<&App>) -> Result<Value> {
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
                let url = outbound::base(s)?;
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
fn method_list(v: &Value) -> Result<Vec<String>> {
    let names = api_fields::list_values(v)?;
    if *v != json!(names)
        || names
            .iter()
            .any(|n| !methods().any(|p| p.0 == n) || n == "mock" && !mock_enabled())
    {
        return Err(Error::bad("支付渠道无效"));
    }
    Ok(names)
}
pub(crate) fn ready(d: &Value, name: &str) -> bool {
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
    if site::published(c)?["features"][if recharge { "recharge" } else { "purchases" }] != true {
        return Ok(vec![]);
    }
    let mut all = vec![];
    if !recharge {
        all.push(json!({"value":"balance","label":"钱包余额 (USD)"}))
    }
    let d = config(c, None)?;
    if d["payment_enabled"] == true {
        let rule = rules(c)?;
        let allow = &rule[if recharge {
            "recharge_channels"
        } else {
            "subscription_channels"
        }];
        for n in api_fields::list_values(&d["payment_providers"])? {
            if (edition::payment(&n).is_none() || edition::plugin_enabled(c, &n)?)
                && (recharge || edition::payment(&n).is_none_or(|p| p.subscriptions()))
                && ready(&d, &n)
                && (allow.as_array().is_none_or(Vec::is_empty) || api_fields::has(allow, &n))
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
pub(crate) fn merchant(d: &Value, name: &str) -> String {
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

pub(crate) fn rules(c: &Connection) -> Result<Value> {
    let r = one(
        c,
        "SELECT id,spec FROM checkout_rules ORDER BY id DESC LIMIT 1",
        [],
    )?;
    if r.is_null() {
        return Ok(
            json!({"revision":0,"ttl":1800,"pending_limit":0,"cancel_limit":0,"title":"bit-api","recharge_channels":[],"subscription_channels":[]}),
        );
    }
    let mut spec = decode(&r["spec"], Value::Null);
    spec["revision"] = r["id"].clone();
    Ok(spec)
}

pub(crate) fn save_rules(c: &Connection, uid: i64, b: &Value) -> Result<Value> {
    write(c, |tx| {
        if api_fields::record_id(&b["revision"]) != rules(tx)?["revision"].as_i64() {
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
            if !p.subscriptions() && api_fields::has(&b["subscription_channels"], p.name()) {
                return Err(Error::bad(format!("{}仅支持钱包充值", p.label())));
            }
        }
        let spec = json!({"title":title,"ttl":b["ttl"],"pending_limit":b["pending_limit"],"cancel_limit":b["cancel_limit"],"subscription_channels":method_list(&b["subscription_channels"])?,"recharge_channels":method_list(&b["recharge_channels"])?});
        tx.execute(
            "INSERT INTO checkout_rules(spec,actor,created_at) VALUES(?,?,?)",
            params![spec.to_string(), uid, now()],
        )?;
        Ok(json!({"revision":tx.last_insert_rowid()}))
    })
}
