//! A switch reduces the rated balance charge only. The usage, upstream cost,
//! group multiplier and cache counters remain the measurements used to price it.
use super::*;

const KEY: &str = "cache_switch_subsidy";
const SCALE: i64 = 100_000_000;

pub(crate) struct Switch {
    pub previous_read: i64,
    pub cap: i64,
}

// Counters use integer 10^-8 USD units, including across a pending retry.
fn units(v: &Value) -> Result<i64> {
    let invalid = || Error::bad("补贴金额须为非负美元数，最多 8 位小数");
    let n = money(v.as_f64().ok_or_else(invalid)?)?
        .checked_mul(Decimal::from(SCALE))
        .ok_or_else(invalid)?;
    if n < Decimal::ZERO || !n.fract().is_zero() {
        return Err(invalid());
    }
    n.to_i64().ok_or_else(invalid)
}

fn dollars(n: i64) -> Decimal {
    Decimal::new(n, 8)
}

fn state(c: &Connection, lock: bool) -> Result<Value> {
    if lock && c.is_postgres() {
        // Different payers can hold independent wallet locks.
        let row = one(
            c,
            "SELECT value FROM settings WHERE key=? FOR UPDATE",
            [KEY],
        )?;
        return serde_json::from_str(row["value"].as_str().unwrap_or("{}"))
            .map_err(|_| Error::internal());
    }
    setting(c, KEY, json!({}))
}

fn spent(s: &Value, day: i64) -> i64 {
    if s["day"] == day { int(&s["spent"]) } else { 0 }
}

fn view(s: &Value, at: i64) -> Result<Value> {
    let day = reports::day_start(at);
    let used = spent(s, day);
    let daily = int(&s["daily"]);
    let cap = int(&s["cap"]);
    Ok(json!({
        "revision":int(&s["revision"]), "enabled":cap>0 && daily>0,
        "per_request_usd":real(dollars(cap))?, "daily_budget_usd":real(dollars(daily))?,
        "spent_usd":real(dollars(used))?, "remaining_usd":real(dollars((daily-used).max(0)))?,
        "reset_at":day+86400
    }))
}

pub(crate) fn admin(c: &Connection, cx: &Call, uid: i64) -> Result<Value> {
    match cx.method.as_str() {
        "GET" => view(&state(c, false)?, now()),
        "PUT" => write(c, |tx| {
            let cap = units(&cx.body["per_request_usd"])?;
            let daily = units(&cx.body["daily_budget_usd"])?;
            let mut s = state(tx, true)?;
            let revision = int(&s["revision"]);
            if cx.body["revision"] != revision {
                return Err(Error::conflict("补贴设置已变更，请刷新后再保存"));
            }
            let at = now();
            let before = view(&s, at)?;
            s["cap"] = json!(cap);
            s["daily"] = json!(daily);
            s["revision"] = json!(revision + 1);
            // A pause, budget reduction or edit must never clear today's spend.
            put_setting(tx, KEY, &s)?;
            let after = view(&s, at)?;
            tx.execute("INSERT INTO catalog_changes(kind,target,actor_id,before_json,after_json,created_at)
                 VALUES('cache_switch_subsidy','global',?,?,?,?)",
                params![uid,before.to_string(),after.to_string(),at])?;
            Ok(after)
        }),
        _ => Err(Error::missing()),
    }
}

pub(crate) fn cap(c: &Connection) -> Result<i64> {
    let s = state(c, false)?;
    Ok(if int(&s["daily"]) > 0 {
        int(&s["cap"])
    } else {
        0
    })
}

// Use the tier and effective multiplier already frozen in this request's
// snapshot. Replacing ordinary input with reads leaves the context size fixed.
pub(super) fn quote(log: &mut Value, switch: Switch) -> Result<()> {
    let snap = &log["pricing_snapshot"];
    if log["token_source"] != "upstream"
        || log["billing_mode"] != "token"
        || snap["policy"] != "balance"
        || snap["end_reason"] != "done"
        || num(&log["actual_cost"]) <= 0.
        || switch.cap <= 0
    {
        return Ok(());
    }
    let Some(read) = snap["cache_read_tokens"].as_i64().filter(|n| *n >= 0) else {
        return Ok(());
    };
    let tokens = (switch.previous_read - read).min(int(&log["input_tokens"]));
    let delta = money(num(&snap["input_price"]))? - money(num(&snap["cache_read_price"]))?;
    if tokens <= 0 || delta <= Decimal::ZERO {
        return Ok(());
    }
    // Prices are per million tokens. Drop sub-unit fractions, never round up.
    let amount = delta
        .checked_mul(money(num(&snap["rate_multiplier"]))?)
        .and_then(|p| p.checked_mul(Decimal::from(tokens)))
        .and_then(|p| p.checked_mul(Decimal::from(SCALE / 1_000_000)))
        .ok_or_else(Error::internal)?;
    let limit = amount
        .min(Decimal::from(switch.cap))
        .min(
            money(num(&log["actual_cost"]))?
                .checked_mul(Decimal::from(SCALE))
                .ok_or_else(Error::internal)?,
        )
        .to_i64()
        .ok_or_else(Error::internal)?;
    if limit > 0 {
        log["switch_quote"] = json!({"tokens":tokens,"limit":limit});
    }
    Ok(())
}

// Called inside the same transaction as the debit, API key quota and usage
// insert. A rollback leaves both the daily budget and the pending quote intact.
pub(super) fn apply(c: &Connection, log: &mut Value, at: i64) -> Result<()> {
    let Some(quote) = log.get("switch_quote") else {
        return Ok(());
    };
    let mut s = state(c, true)?;
    let day = reports::day_start(at);
    let used = spent(&s, day);
    let amount = int(&quote["limit"])
        .min(int(&s["cap"]))
        .min(int(&s["daily"]) - used);
    if amount <= 0 {
        return Ok(());
    }
    let before = money(num(&log["actual_cost"]))?;
    let net = before - dollars(amount);
    if net < Decimal::ZERO || c.is_autocommit() {
        return Err(Error::internal());
    }
    s["day"] = json!(day);
    s["spent"] = json!(used + amount);
    put_setting(c, KEY, &s)?;
    let tokens = quote["tokens"].clone();
    log["pricing_snapshot"]["cache_switch_tokens"] = tokens;
    log["pricing_snapshot"]["before_subsidy_cost"] = log["actual_cost"].clone();
    log["pricing_snapshot"]["cache_switch_subsidy"] = json!(real(dollars(amount))?);
    log["actual_cost"] = json!(real(net)?);
    Ok(())
}
