//! A switch reduces the rated balance charge only. The usage, upstream cost,
//! group multiplier and cache counters remain the measurements used to price it.
use super::*;

const KEY: &str = "cache_switch_subsidy";
const SCALE: i64 = 100_000_000;
const FULL: i64 = 10_000;
const DEFAULT_MARGIN: i64 = 1500;
const DEFAULT_SHARE: i64 = 3000;

#[derive(Clone, Copy)]
pub(crate) struct Policy {
    cap: i64,
    margin: i64,
    share: i64,
}

impl Policy {
    fn read(s: &Value) -> Self {
        Self {
            cap: int(&s["cap"]),
            margin: s["margin_bps"].as_i64().unwrap_or(DEFAULT_MARGIN),
            share: s["share_bps"].as_i64().unwrap_or(DEFAULT_SHARE),
        }
    }

    fn active(&self, s: &Value) -> bool {
        self.cap > 0 && int(&s["daily"]) > 0 && self.margin < FULL && self.share > 0
    }
}

pub(crate) struct Switch {
    pub previous_read: i64,
    pub policy: Policy,
}

fn basis_points(v: &Value) -> Result<i64> {
    let invalid = || Error::bad("利润保护比例须在 0 到 100 之间，最多 2 位小数");
    let n = v
        .as_f64()
        .filter(|x| (0.0..=100.0).contains(x))
        .ok_or_else(invalid)?;
    let bps = money(n).map_err(|_| invalid())? * Decimal::from(100);
    if !bps.fract().is_zero() {
        return Err(invalid());
    }
    bps.to_i64().ok_or_else(invalid)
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
    let day = calendar::day_start(at);
    let used = spent(s, day);
    let daily = int(&s["daily"]);
    let p = Policy::read(s);
    Ok(json!({
        "revision":int(&s["revision"]), "enabled":p.active(s),
        "per_request_usd":real(dollars(p.cap))?, "daily_budget_usd":real(dollars(daily))?,
        "min_margin_percent":p.margin as f64 / 100., "max_profit_share_percent":p.share as f64 / 100.,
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
            // Older clients can still change the budget without resetting the guards.
            for (key, field) in [
                ("min_margin_percent", "margin_bps"),
                ("max_profit_share_percent", "share_bps"),
            ] {
                if let Some(v) = cx.body.get(key) {
                    s[field] = json!(basis_points(v)?);
                }
            }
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

pub(crate) fn policy(c: &Connection) -> Result<Option<Policy>> {
    let s = state(c, false)?;
    let p = Policy::read(&s);
    Ok(p.active(&s).then_some(p))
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
        || num(&log["account_cost"]) <= 0.
        || switch.policy.cap <= 0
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
        .min(Decimal::from(switch.policy.cap))
        .min(
            money(num(&log["actual_cost"]))?
                .checked_mul(Decimal::from(SCALE))
                .ok_or_else(Error::internal)?,
        )
        .to_i64()
        .ok_or_else(Error::internal)?;
    if limit > 0 {
        log["switch_quote"] = json!({"tokens":tokens,"limit":limit,
            "margin_bps":switch.policy.margin,"share_bps":switch.policy.share});
    }
    Ok(())
}

// Cash after the discount must still cover cost and the requested percentage
// of that same cash. Gifts never count as revenue. Use the pre-discount
// referral payout conservatively, since the final payout can only decrease.
fn profit_limit(cash: Decimal, cost: Decimal, margin: i64, share: i64) -> Option<i64> {
    if cost <= Decimal::ZERO
        || cash <= cost
        || !(0..FULL).contains(&margin)
        || !(1..=FULL).contains(&share)
    {
        return None;
    }
    let gross = cash - cost;
    let by_share = gross
        .checked_mul(Decimal::from(share))?
        .checked_div(Decimal::from(FULL))?;
    let by_margin = cash.checked_sub(
        cost.checked_mul(Decimal::from(FULL))?
            .checked_div(Decimal::from(FULL - margin))?,
    )?;
    let limit = by_share.min(by_margin);
    if limit <= Decimal::ZERO {
        return None;
    }
    limit.checked_mul(Decimal::from(SCALE))?.trunc().to_i64()
}

// Called inside the same transaction as the debit, API key quota and usage
// insert. A rollback leaves both the daily budget and the pending quote intact.
pub(super) fn apply(
    c: &Connection,
    log: &mut Value,
    at: i64,
    gift: f64,
    referral: f64,
) -> Result<()> {
    let Some(quote) = log.get("switch_quote") else {
        return Ok(());
    };
    // Earlier pending records may contain a statistical 1x fallback with no
    // cost provenance. Only new quotes carry the verified cost policy.
    let (Some(initial_margin), Some(initial_share), Some(account_cost)) = (
        quote["margin_bps"].as_i64(),
        quote["share_bps"].as_i64(),
        log["account_cost"].as_f64().filter(|v| *v > 0.),
    ) else {
        return Ok(());
    };
    let Ok(account_cost) = money(account_cost) else {
        return Ok(());
    };
    if account_cost <= Decimal::ZERO {
        return Ok(());
    }
    let Some(cost) = account_cost.checked_add(money(referral)?) else {
        return Ok(());
    };
    let before = money(num(&log["actual_cost"]))?;
    let cash = before - money(gift)?;
    let mut s = state(c, true)?;
    let policy = Policy::read(&s);
    let margin = policy.margin.max(initial_margin);
    let share = policy.share.min(initial_share);
    let Some(protected) = profit_limit(cash, cost, margin, share) else {
        return Ok(());
    };
    let day = calendar::day_start(at);
    let used = spent(&s, day);
    let amount = int(&quote["limit"])
        .min(policy.cap)
        .min(protected)
        .min(int(&s["daily"]) - used);
    if amount <= 0 {
        return Ok(());
    }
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

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn pending_switch_requires_verified_cost_and_keeps_the_stricter_limits() -> Result<()> {
        let c = Connection::open_in_memory()?;
        c.execute_batch(include_str!("../schema.sql"))?;
        let at = now();
        write(&c, |tx| {
            let mut settings = json!({"cap":SCALE, "daily":SCALE});
            put_setting(tx, KEY, &settings)?;
            let mut log = json!({"pricing_snapshot":{}, "actual_cost":1., "account_cost":0.6,
                "switch_quote":{"tokens":100,"limit":SCALE}});
            // Pre-upgrade pending events lack cost provenance.
            apply(tx, &mut log, at, 0., 0.)?;
            assert_eq!(log["actual_cost"], 1.);
            assert_eq!(view(&state(tx, false)?, at)?["spent_usd"], 0.);
            log["switch_quote"]["margin_bps"] = json!(0);
            log["switch_quote"]["share_bps"] = json!(1000);
            tx.execute_batch(
                "CREATE TEMP TRIGGER ignore_budget BEFORE UPDATE ON settings
                 BEGIN SELECT RAISE(IGNORE); END;",
            )?;
            assert!(apply(tx, &mut log, at, 0., 0.).is_err());
            assert_eq!(log["actual_cost"], 1.);
            assert_eq!(view(&state(tx, false)?, at)?["spent_usd"], 0.);
            tx.execute_batch("DROP TRIGGER ignore_budget")?;
            let mut pending = log.clone();
            apply(tx, &mut pending, at, 0., 0.)?;
            assert_eq!(pending["actual_cost"], 0.96);
            // The new 37.5% margin is tighter than the old 100% share.
            settings = state(tx, false)?;
            settings["margin_bps"] = json!(3750);
            put_setting(tx, KEY, &settings)?;
            log["switch_quote"]["share_bps"] = json!(FULL);
            apply(tx, &mut log, at, 0., 0.)?;
            assert_eq!(log["actual_cost"], 0.96);
            assert_eq!(view(&state(tx, false)?, at)?["spent_usd"], 0.08);
            Ok(())
        })
    }
}
