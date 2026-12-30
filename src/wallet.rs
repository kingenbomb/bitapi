//! A reservation and its final debit each have one transaction owner.
use crate::storage::Connection;
use crate::{db::*, pricing::Usage, *};
use rusqlite::params;
use rust_decimal::{Decimal, prelude::ToPrimitive};
mod journal;
pub(crate) mod observation;
pub(crate) mod reconcile;
pub(crate) mod subsidy;
pub(crate) use journal::{Journal, Remote};

pub(crate) fn meter_unavailable() -> Error {
    Error::new(
        StatusCode::SERVICE_UNAVAILABLE,
        "计量存储暂不可写，请稍后重试".into(),
    )
    .with_code("meter_unavailable")
}

// Keep the existing floating-point representation, but add ledger deltas as decimal values.
// Binary tails such as 0.7 + 0.2 must not lose a unit when refunds round down.
fn money(value: f64) -> Result<Decimal> {
    value
        .to_string()
        .parse()
        .map_err(|_| Error::conflict("金额超出范围"))
}
fn real(n: Decimal) -> Result<f64> {
    n.to_f64().ok_or_else(Error::internal)
}

fn add_money(before: f64, delta: f64) -> Result<f64> {
    real(
        money(before)?
            .checked_add(money(delta)?)
            .ok_or_else(Error::internal)?,
    )
}

// Empty f64 sums otherwise serialize as -0.0 on the public JSON endpoints.
pub(crate) fn total(values: impl Iterator<Item = f64>) -> f64 {
    values.reduce(|a, b| a + b).unwrap_or_default()
}

// A failed settlement leaves its meter durable but the ledger unchanged.
// Protect the larger amount until commit, without changing the frozen hold.
// Keep json_type inside the validity check for malformed legacy payloads.
macro_rules! held_amount_sql {
    (balance) => {
        concat!(
            "CASE WHEN h.policy='balance' THEN ",
            $crate::wallet::held_amount_sql!("h.reserved"),
            " ELSE h.reserved END"
        )
    };
    ($base:literal) => {
        concat!(
            "max(0,",
            $base,
            ",CASE WHEN h.state='pending' AND json_valid(h.payload) THEN
                CASE WHEN json_type(h.payload,'$.actual_cost') IN ('integer','real')
                    THEN json_extract(h.payload,'$.actual_cost') ELSE 0 END
                ELSE 0 END)"
        )
    };
}
pub(crate) use held_amount_sql;

// Interrupted requests stay held until the original usage is verified.
// All views and admission use the same active-hold predicate.
macro_rules! missing_meter_sql {
    () => {
        "h.state='held' AND h.released_at IS NULL AND h.payload IS NULL AND
        CASE WHEN json_valid(h.quote) THEN CAST(json_extract(h.quote,'$.meter_missing') AS TEXT) END='1'"
    };
}
pub(crate) use missing_meter_sql;

// Do not allow a competing lookup or a manual write until the independent
// receipt store has ruled out a frozen final event for this reservation.
macro_rules! remote_wait_sql {
    () => {
        "CAST(json_extract(h.quote,'$.remote_meter') AS TEXT)='1'
         AND json_extract(h.quote,'$.remote_absent') IS NULL"
    };
}
pub(crate) use remote_wait_sql;

pub(crate) fn remote_wait(quote: &Value) -> bool {
    quote["remote_meter"] == 1 && quote["remote_absent"].is_null()
}

// List and dashboard projections of funds(). A restricted grant or a
// freeze can hide an outstanding cash debt behind a positive balance.
// Group each source first: joining individual grants to changes would
// multiply amounts. Reservations only affect available funds, not debt.
pub(crate) const ACCOUNT_BALANCES: &str = "
    SELECT u.id,u.email,u.display_name,u.status,u.balance,
        max(0,coalesce(g.gifts,0)+max(0,coalesce(m.manual,0))+coalesce(a.locked,0)-u.balance) debt
    FROM users u
    LEFT JOIN (SELECT user_id,sum(remaining) gifts FROM wallet_grants GROUP BY user_id) g ON g.user_id=u.id
    LEFT JOIN (SELECT user_id,sum(CASE action WHEN 'freeze' THEN amount ELSE -amount END) manual
        FROM wallet_changes WHERE state='approved' AND action IN ('freeze','unfreeze') GROUP BY user_id) m ON m.user_id=u.id
    LEFT JOIN (SELECT user_id,sum(locked) locked FROM service_locks WHERE state='locked' GROUP BY user_id) a ON a.user_id=u.id";

pub fn funds(c: &Connection, uid: i64) -> Result<Value> {
    let f=one(c,concat!("SELECT balance,total_spent,
        (SELECT coalesce(sum(remaining),0) FROM wallet_grants WHERE user_id=?1) gifts,
        (SELECT coalesce(sum(CASE action WHEN 'freeze' THEN amount ELSE -amount END),0) FROM wallet_changes
          WHERE user_id=?1 AND state='approved' AND action IN ('freeze','unfreeze')) manual,
        (SELECT coalesce(sum(locked),0) FROM service_locks WHERE user_id=?1 AND state='locked') after_sales
        ,active.amount AS held,active.gift AS gift_reserved,active.unbounded_active,active.meter_missing FROM users
        CROSS JOIN (SELECT sum(",held_amount_sql!(balance),") amount,sum(gift_reserved) gift,
            count(*) FILTER(WHERE ",missing_meter_sql!(),") meter_missing,
            max(CASE WHEN h.state='held' AND json_valid(h.quote) THEN
                CASE WHEN CAST(json_extract(h.quote,'$.unbounded_balance') AS TEXT)='1' THEN 1 ELSE 0 END
                ELSE 0 END) unbounded_active
            FROM wallet_holds h WHERE user_id=?1 AND state IN ('held','pending') AND released_at IS NULL) active
        WHERE id=?1"),[uid])?;
    if f.is_null() {
        return Err(Error::missing());
    }
    let gifts = num(&f["gifts"]);
    let cash = money(num(&f["balance"]))? - money(gifts)?;
    let manual = num(&f["manual"]).max(0.);
    let frozen = money(manual)? + money(num(&f["after_sales"]))?;
    let reserved = num(&f["held"]);
    let gift_reserved = num(&f["gift_reserved"]);
    let unbounded = f["unbounded_active"] == 1;
    // A pending overrun may still require unallocated grants on retry.
    // Never advertise those grants as spendable while the cash side is
    // short. This is an in-flight shortfall, not a second ledger debit.
    let held_cash = money(reserved)? - money(gift_reserved)?;
    let available = cash - frozen - held_cash;
    let shortfall = real((held_cash - (cash - frozen).max(Decimal::ZERO)).max(Decimal::ZERO))?;
    let debt = real((frozen - cash).max(Decimal::ZERO))?;
    let meter_pending =
        int(&f["meter_missing"]) > 0 || c.meters().is_some_and(|journal| journal.waiting_for(uid));
    let blocked = meter_pending || unbounded || shortfall > 1e-12 || debt > 1e-12;
    Ok(
        json!({"balance":f["balance"],"total_spent":f["total_spent"],"frozen":real(frozen)?,"manual_frozen":manual,
        "after_sales":f["after_sales"],"gifts":gifts,"debt":debt,"cash":real(cash)?,"reserved":reserved,
        "unbounded_active":unbounded,"meter_pending":meter_pending,"meter_missing":f["meter_missing"],"reservation_shortfall":shortfall,"gift_reserved":gift_reserved,
        "available":if blocked {0.} else {real(available.max(Decimal::ZERO))?},
        "gift_available":if blocked {0.} else {real((money(gifts)?-money(gift_reserved)?).max(Decimal::ZERO))?}}),
    )
}
pub fn credit(
    c: &Connection,
    uid: i64,
    amount: f64,
    reason: &str,
    idem: &str,
    meta: Value,
) -> Result<i64> {
    if c.is_autocommit() || !amount.is_finite() {
        return Err(Error::internal());
    }
    let (before, mut spent): (f64, Option<f64>) = c
        .prepare_cached("SELECT balance,total_spent FROM users WHERE id=?")?
        .query_row([uid], |r| Ok((r.get(0)?, r.get(1)?)))?;
    let after = add_money(before, amount)?;
    if reason == "usage" {
        spent = spent.map(|n| add_money(n, -amount)).transpose()?;
    }
    let changed = c.prepare_cached(
        "INSERT INTO credit_ledger(user_id,amount,reason,idem_key,meta,balance_after,created_at)
        VALUES(?,?,?,?,?,?,?)")?.execute(
        params![uid, amount, reason, idem, meta.to_string(), after, now()],
    )?;
    if changed != 1 {
        return Err(Error::conflict("无法写入流水"));
    }
    let id = c.last_insert_rowid();
    if c.prepare_cached("UPDATE users SET balance=?,total_spent=? WHERE id=? AND balance=?")?
        .execute(params![after, spent, uid, before])?
        != 1
    {
        return Err(Error::conflict("余额已变更"));
    }
    Ok(id)
}

fn grants(c: &Connection, uid: i64, model: &str, omit: i64) -> Result<Vec<Value>> {
    rows(c,"SELECT g.id,g.expires_at,g.remaining-coalesce((SELECT sum(a.reserved) FROM wallet_allocations a
        JOIN wallet_holds h ON h.id=a.hold_id WHERE a.grant_id=g.id AND h.state IN ('held','pending') AND h.released_at IS NULL AND h.id<>?1),0) avail,
        (SELECT reserved FROM wallet_allocations WHERE grant_id=g.id AND hold_id=?1) own
        FROM wallet_grants g WHERE g.user_id=?2 AND g.remaining>0 AND (g.model IS NULL OR g.model=?3) ORDER BY expires_at,id",params![omit,uid,model])
}
pub struct Identity {
    pub uid: i64,
    pub kid: i64,
    pub group: Value,
    pub key: Value,
    pub limit: i64,
    pub rpm: i64,
    pub(crate) team: Value,
    plan: Value,
}
// Authentication establishes who owns a request, even if access checks fail.
// The master key has no user account.
struct Principal {
    key: Value,
    team: Value,
    user: Value,
}
impl Principal {
    fn routing_group(&self, c: &Connection) -> Result<Value> {
        let group = if !self.team.is_null() {
            let group = keys::effective_group(c, &self.user)?;
            if self.key["route_group_id"] != group["id"] {
                return Err(Error::forbidden("团队计费分组已变更，请重新创建团队密钥"));
            }
            group
        } else if int(&self.key["id"]) != 0 {
            let gid = self.key["route_group_id"]
                .as_i64()
                .ok_or_else(|| Error::forbidden("密钥未选择分组，请重新创建密钥"))?;
            keys::selected_group(c, int(&self.user["id"]), gid)?
        } else {
            keys::effective_group(c, &self.user)?
        };
        if group.is_null() {
            return Err(Error::forbidden("没有可用分组，请联系管理员授权"));
        }
        Ok(group)
    }

    fn authenticate(c: &Connection, cx: &Call, app: &App) -> Result<Option<Self>> {
        const KEY: &str = "SELECT k.*, t.key_id AS team_key, s.subscription_id AS selected_plan
            FROM api_keys k LEFT JOIN team_keys t ON t.key_id=k.id
            LEFT JOIN subscription_keys s ON s.key_id=k.id AND s.user_id=k.user_id";
        let raw = cx.bearer();
        let key = if let Some(uid) = cx.session_uid {
            if !cx.body["subscription_id"].is_null()
                && (!cx.body["subscription_id"].is_i64() || !cx.body["api_key_id"].is_null())
            {
                return Err(Error::bad("请单独选择订阅或密钥"));
            }
            if !cx.body["project_id"].is_null()
                && cx.body["project_id"] != site::personal_project(uid)["id"]
            {
                return Err(Error::forbidden("无权使用此项目"));
            }
            if let Some(id) = cx.body.get("api_key_id").filter(|v| !v.is_null()) {
                let id = api_fields::record_id(id).ok_or_else(|| Error::forbidden("密钥不可用"))?;
                let k = one(
                    c,
                    &format!(
                        "{KEY} WHERE k.id=? AND k.user_id=? AND k.status='active' AND (k.expires_at=0 OR k.expires_at>?)"
                    ),
                    params![id, uid, now()],
                )?;
                if k.is_null() {
                    return Err(Error::forbidden("密钥不可用"));
                }
                k
            } else {
                json!({"id":0,"user_id":uid})
            }
        } else if auth::equal(raw, &app.cfg.api_key) {
            return Ok(None);
        } else {
            if raw.is_empty() {
                return Err(Error::unauthorized());
            }
            one(
                c,
                &format!(
                    "{KEY} WHERE k.key=? AND k.status='active' AND (k.expires_at=0 OR k.expires_at>?)"
                ),
                params![raw, now()],
            )?
        };
        Self::resolve(c, key).map(Some)
    }
    fn resolve(c: &Connection, key: Value) -> Result<Self> {
        if key.is_null() {
            return Err(Error::unauthorized());
        }
        let kid = int(&key["id"]);
        let holder = int(&key["user_id"]);
        let team = if kid > 0 && !key["team_key"].is_null() {
            teams::context(c, kid, holder)?
        } else {
            Value::Null
        };
        if team.is_null() && text(&key["key"]).starts_with("sk-team-") {
            return Err(Error::forbidden("团队密钥已失效"));
        }
        let uid = if team["seat_id"].is_null() {
            team["owner_id"].as_i64().unwrap_or(holder)
        } else {
            holder
        };
        let user = one(
            c,
            "SELECT u.id,u.group_id,u.plan_group_id,u.plan_expires_at,s.concurrent,s.rpm FROM users u LEFT JOIN signup_limits s ON u.id=s.user_id WHERE u.id=? AND u.status='active'",
            [uid],
        )?;
        if user.is_null() {
            return Err(Error::unauthorized());
        }
        Ok(Self { key, team, user })
    }
}
// Subscription and explicitly authorized overage calls share a frozen source
// in the usage snapshot. Skip JSON decoding for accounts without subscriptions
// and continue counting legacy logs with no recorded source.
pub(crate) fn quota_usage(c: &Connection, uid: i64, start: i64, unit: &str) -> Result<i64> {
    let aggregate = if unit == "tokens" {
        "coalesce(sum(input_tokens+output_tokens),0)"
    } else {
        "count(*)"
    };
    scalar(
        c,
        &format!(
            "SELECT {aggregate} FROM usage_logs WHERE user_id=?1 AND created_at>=?2
             AND coalesce(billing_mode,'')<>'unmetered'
             AND (NOT EXISTS(SELECT 1 FROM customer_subscriptions WHERE user_id=?1)
               OR coalesce(CASE WHEN json_valid(pricing_snapshot) THEN
                 json_extract(pricing_snapshot,'$.subscription.source') END,'')
                 NOT IN ('subscription','overage'))"
        ),
        params![uid, start],
    )
}

impl Identity {
    pub fn load(c: &Connection, cx: &Call, app: &App) -> Result<Self> {
        let Some(principal) = Principal::authenticate(c, cx, app)? else {
            return Ok(Self {
                uid: 0,
                kid: 0,
                group: json!({"id":0,"supported_models":["*"],"status":"active"}),
                key: json!({"allowed_models":[]}),
                limit: 0,
                rpm: 0,
                team: Value::Null,
                plan: Value::Null,
            });
        };
        let group = principal.routing_group(c)?;
        let Principal {
            mut key,
            team,
            user,
        } = principal;
        let uid = int(&user["id"]);
        let kid = int(&key["id"]);
        let selected = if !team.is_null() {
            team["seat_id"].as_i64()
        } else if kid != 0 {
            key["selected_plan"].as_i64()
        } else {
            cx.body["subscription_id"].as_i64()
        };
        if let Some(key) = key.as_object_mut() {
            key.remove("team_key");
            key.remove("selected_plan");
        }
        let plan = if let Some(sid) = selected {
            subscriptions::current(c, uid, sid, now())?
        } else {
            Value::Null
        };
        for field in ["allowed_models", "allowed_ips"] {
            let v = &key[field];
            let list = if v.is_null() || v == "" {
                json!([])
            } else {
                decode(v, Value::Null)
            };
            if !list.is_array() {
                return Err(Error::forbidden("密钥限制配置无效"));
            }
            key[field] = list;
        }
        let ips = key["allowed_ips"].as_array().unwrap();
        if !ips.is_empty()
            && !ips
                .iter()
                .any(|s| keys::network(text(s)).is_ok_and(|cidr| cidr.contains(&cx.ip)))
        {
            return Err(Error::forbidden("IP 不在允许范围"));
        }
        let limit = keys::effective_concurrency(&group["concurrency_limit"], &user["concurrent"]);
        Ok(Self {
            uid,
            kid,
            key,
            group,
            limit,
            rpm: int(&user["rpm"]),
            team,
            plan,
        })
    }
    pub fn allows(&self, model: &str) -> bool {
        let list = &self.key["allowed_models"];
        list.as_array().is_some_and(Vec::is_empty) || keys::matches_name(list, model)
    }
    pub(crate) fn renew_bound(&self, c: &Connection) -> Result<()> {
        if self.kid > 0 && self.team.is_null() && self.plan["auto_renew"] == 1 {
            subscriptions::renew_bound(c, self.uid, self.kid, &self.plan, now())?;
        }
        Ok(())
    }
    fn check_quota(&self, c: &Connection, usage: &Usage) -> Result<()> {
        let g = &self.group;
        if !self.plan.is_null() || g["billing_policy"] != "quota" {
            return Ok(());
        }
        let unit = text(&g["limit_unit"]);
        let requested = if unit == "tokens" {
            i128::from(usage.input) + i128::from(usage.output)
        } else {
            1
        };
        let limits = calendar::periods(now()).map(|(k, start)| (int(&g[k]), start));
        if limits.iter().all(|(limit, _)| *limit <= 0) {
            return Ok(());
        }
        // Group usage is dated at settlement. An unfinished request from
        // the previous period can still settle in every current window.
        let held = scalar(
            c,
            "SELECT coalesce(sum(CASE WHEN ?='tokens' THEN max(0,
                 coalesce(input_estimate,0)+coalesce(output_limit,0),
                 CASE WHEN h.state='pending' AND json_valid(h.payload) THEN
                     CASE WHEN json_type(h.payload,'$.input_tokens')='integer'
                          AND json_type(h.payload,'$.output_tokens')='integer'
                          THEN json_extract(h.payload,'$.input_tokens')+json_extract(h.payload,'$.output_tokens')
                          ELSE 0 END
                     ELSE 0 END)
                 ELSE 1 END),0)
             FROM wallet_holds h WHERE user_id=? AND state IN ('held','pending') AND released_at IS NULL
             AND NOT EXISTS(SELECT 1 FROM subscription_usage s WHERE s.hold_id=h.id)",
            params![unit, self.uid],
        )?;
        for (limit, start) in limits.into_iter().filter(|(limit, _)| *limit > 0) {
            let used = quota_usage(c, self.uid, start, unit)?;
            let remaining = i128::from(limit) - i128::from(used) - i128::from(held);
            if remaining <= 0 {
                return Err(Error::limited().with_log_reason("分组周期额度已用尽"));
            }
            if requested > remaining {
                return Err(Error::limited().with_log_reason("分组周期剩余额度不足以预占本次用量"));
            }
        }
        Ok(())
    }
}

pub(crate) fn request_exists(c: &Connection, uid: i64, rid: &str) -> Result<bool> {
    Ok(scalar(
        c,
        usage_id_sql!(
            "SELECT EXISTS(SELECT 1 FROM wallet_holds WHERE user_id=?1 AND request_id=?2) OR EXISTS(SELECT 1 FROM usage_logs WHERE user_id=?1 AND (",
            ")=?2)"
        ),
        params![uid, rid],
    )? != 0)
}

pub(crate) enum Rejection {
    Skipped,
    Recorded,
    Duplicate,
}

// A rejection has no ticket. Serialize with reservations for the same payer
// and leave pending settlements, ledger, key usage and last_used_at untouched.
pub(crate) fn record_rejection(
    c: &Connection,
    app: &App,
    cx: &Call,
    rid: &str,
    error: &Error,
    elapsed: i64,
) -> Result<Rejection> {
    let principal = match Principal::authenticate(c, cx, app) {
        Ok(Some(p)) => p,
        Ok(None) => return Ok(Rejection::Skipped),
        Err(e) if e.0 == StatusCode::UNAUTHORIZED => return Ok(Rejection::Skipped),
        Err(e) if matches!(e.0, StatusCode::FORBIDDEN | StatusCode::BAD_REQUEST) => {
            // A signed-in playground user may have selected an unavailable
            // key. Attribute the attempt to the session, never to the supplied ID.
            let Some(uid) = cx.session_uid else {
                return Ok(Rejection::Skipped);
            };
            Principal::resolve(c, json!({"id":0,"user_id":uid}))?
        }
        Err(e) => return Err(e),
    };
    let uid = int(&principal.user["id"]);
    let kid = int(&principal.key["id"]);
    let team = &principal.team;
    let model = text(&cx.body["model"]).trim();
    let mut snap = json!({
        "request_id":rid, "end_reason":"rejected", "http_status":error.0.as_u16(),
        "failure_reason":error.log_reason(), "endpoint":cx.path, "client_ip":cx.ip,
        "user_agent":logging::field(cx.header("user-agent")),
    });
    if team.is_null() {
        snap["project_id"] = site::personal_project(uid)["id"].clone();
    } else {
        for k in ["team_id", "member_id", "holder_id", "seat_id"] {
            snap[k] = team[k].clone();
        }
    }
    if let Ok(g) = principal.routing_group(c) {
        snap["group_id"] = g["id"].clone();
        snap["group_name"] = g["name"].clone();
    }
    wallet_write(c, if team.is_null() { uid } else { 0 }, |tx| {
        if request_exists(tx, uid, rid)? {
            // A queue timeout can precede the first authenticated booking
            // check. Only identify a replay for an eligible caller.
            if error.0 == StatusCode::TOO_MANY_REQUESTS
                && Identity::load(tx, cx, app).is_ok_and(|who| who.uid == uid && who.allows(model))
            {
                return Ok(Rejection::Duplicate);
            }
            return Ok(Rejection::Skipped);
        }
        let values = params![
            uid,
            (kid > 0).then_some(kid),
            channels::valid_model(model).then_some(model),
            snap.to_string(),
            cx.body["stream"] == true,
            elapsed,
            now()
        ];
        let (sql, extra) = if cfg!(feature = "indexed-usage") {
            ("INSERT INTO usage_logs(user_id,api_key_id,model,pricing_snapshot,stream,duration_ms,created_at,billing_mode,token_source,request_id)
              VALUES(?,?,?,?,?,?,?,'unmetered','none',?)", Some(&rid as &dyn rusqlite::ToSql))
        } else {
            ("INSERT INTO usage_logs(user_id,api_key_id,model,pricing_snapshot,stream,duration_ms,created_at,billing_mode,token_source)
              VALUES(?,?,?,?,?,?,?,'unmetered','none')", None)
        };
        tx.prepare_cached(sql)?
            .execute(crate::storage::params_from_iter(
                values.iter().copied().chain(extra),
            ))?;
        Ok(Rejection::Recorded)
    })
}

#[derive(Clone)]
pub struct Ticket {
    pub id: i64,
    pub(crate) meter_id: String,
    pub uid: i64,
    pub kid: i64,
    pub rid: String,
    pub price: Value,
    pub group: Value,
    pub model: String,
    pub input: i64,
    pub units: i64,
    pub stream: bool,
    pub ip: IpAddr,
    pub(crate) team: Value,
    subscription: Value,
}
pub(crate) const DEFAULT_OUTPUT_TOKENS: i64 = 8192;

fn output_limit(body: &Value) -> Result<Option<i64>> {
    let mut max: Option<i64> = None;
    for k in crate::channels::TOKEN_CAPS {
        if !body[k].is_null() {
            let n = body[k]
                .as_i64()
                .filter(|v| *v >= 0)
                .ok_or_else(|| Error::bad("输出上限必须为非负整数"))?;
            max = Some(max.unwrap_or(0).max(n));
        }
    }
    Ok(max)
}

// Only an in-flight, unbounded native generation needs exclusive access.
// Pending requests already have a durable meter, so their known amounts
// can share a budget again. Run this inside the same transaction as INSERT.
enum Budget {
    Balance,
    Subscription,
    GroupTokens { limited: bool },
}
fn budget_busy() -> Error {
    Error::new(
        StatusCode::TOO_MANY_REQUESTS,
        "无输出上限的原生请求需要独占同一计费额度，请等待在途请求结算后重试".into(),
    )
}
fn check_inflight(c: &Connection, budget: Budget, id: i64, unbounded: bool) -> Result<()> {
    let scope = match budget {
        Budget::Balance => "h.user_id=? AND h.policy='balance'",
        Budget::Subscription => {
            "EXISTS(SELECT 1 FROM subscription_usage s WHERE s.hold_id=h.id AND s.subscription_id=? AND s.source='subscription')"
        }
        Budget::GroupTokens { .. } => {
            "h.user_id=? AND NOT EXISTS(SELECT 1 FROM subscription_usage s WHERE s.hold_id=h.id)"
        }
    };
    // quota_usage is per payer, including keys routed through another
    // group. At least one side must have a token window to need this lock.
    let window = if matches!(budget, Budget::GroupTokens { limited: false }) {
        " AND CASE WHEN json_valid(h.quote) THEN json_extract(h.quote,'$.group_token_limit')=1 ELSE FALSE END"
    } else {
        ""
    };
    let token_price = if matches!(budget, Budget::GroupTokens { .. }) {
        ""
    } else {
        " AND json_extract(h.quote,'$.price.billing_mode')='token'"
    };
    // Keep the partial-index predicate intact. A subscription may belong to
    // multiple payers, so its open holds cannot be found by user_id alone.
    let check = format!(
        "SELECT EXISTS(SELECT 1 FROM wallet_holds h WHERE {scope}
         AND h.state IN ('held','pending') AND h.released_at IS NULL
         AND h.state='held'{window} AND (?=1 OR CASE WHEN json_valid(h.quote) THEN
             json_extract(h.quote,'$.unbounded_native')=1{token_price} ELSE FALSE END))"
    );
    if scalar(c, &check, params![id, i64::from(unbounded)])? != 0 {
        return Err(budget_busy());
    }
    Ok(())
}

pub(crate) struct BillableRequest<'a> {
    pub final_body: &'a Value,
    pub input: i64,
    pub kind: &'a str,
    pub unbounded_native: bool,
}

impl Ticket {
    pub fn reserve(
        c: &Connection,
        cx: &Call,
        owner: &Identity,
        request: BillableRequest<'_>,
        rid: String,
    ) -> Result<Self> {
        if c.is_autocommit() {
            return Err(Error::internal());
        }
        let b = &cx.body;
        let BillableRequest {
            final_body,
            input,
            kind,
            unbounded_native,
        } = request;
        let name = required(b, "model")?;
        if !owner.allows(name) {
            return Err(Error::forbidden("无权访问该模型"));
        }
        let (uid, kid, g, key) = (owner.uid, owner.kid, &owner.group, &owner.key);
        if uid == 0 {
            return Ok(Self {
                id: 0,
                meter_id: String::new(),
                uid,
                kid,
                rid,
                price: Value::Null,
                group: g.clone(),
                model: name.to_owned(),
                input,
                units: 1,
                stream: b["stream"] == true,
                ip: cx.ip,
                team: Value::Null,
                subscription: Value::Null,
            });
        }
        let journal = c.meters().ok_or_else(Error::internal)?;
        journal.ensure_ready(uid)?;
        if scalar(
            c,
            concat!(
                "SELECT EXISTS(SELECT 1 FROM wallet_holds h WHERE h.user_id=? AND ",
                missing_meter_sql!(),
                ")"
            ),
            [uid],
        )? != 0
        {
            return Err(Error::new(
                StatusCode::SERVICE_UNAVAILABLE,
                "有中断的调用需要管理员核对用量".into(),
            ));
        }
        let mut policy = text(&g["billing_policy"]);
        if !matches!(policy, "quota" | "free" | "balance") {
            return Err(Error::forbidden("未识别的计费策略"));
        }
        let mut frozen_group = g.clone();
        let mut subscription = Value::Null;

        let at = now();

        let units = match b.get("n") {
            None => 1,
            Some(n) => n
                .as_i64()
                .filter(|n| (1..=1_000_000).contains(n))
                .ok_or_else(|| Error::bad("份数必须为正整数"))?,
        };
        // The estimate is per choice, after channel overrides. Keep it out of
        // the request and of the actual meter. Existing holds keep their value
        // even if the operator changes the default while a call is in flight.
        let limit = output_limit(final_body)?;
        let default_output =
            if unbounded_native || matches!(kind, "chat" | "compact") && limit.unwrap_or(0) == 0 {
                Some(
                    setting(c, "default_output_tokens", json!(DEFAULT_OUTPUT_TOKENS))?
                        .as_i64()
                        .filter(|n| (1..=128_000).contains(n))
                        .ok_or_else(|| Error::bad("网关默认输出预估配置无效"))?,
                )
            } else {
                None
            };
        let copies = if kind == "chat" { units } else { 1 };
        // A cap discarded by the transport can raise the estimate, never
        // lower it below the configured fallback or masquerade as a wire cap.
        let max = default_output
            .max(limit)
            .map(|tokens| {
                tokens
                    .checked_mul(copies)
                    .filter(|total| total.checked_add(input).is_some())
                    .ok_or_else(|| Error::bad("请求预估 Token 总量过大"))
            })
            .transpose()?;
        let usage = Usage {
            input,
            output: max.unwrap_or(0),
            units,
            ..Default::default()
        };
        let group_token_limit = owner.plan.is_null()
            && policy == "quota"
            && g["limit_unit"] == "tokens"
            && calendar::periods(now())
                .iter()
                .any(|(k, _)| int(&g[*k]) > 0);
        if owner.plan.is_null() {
            check_inflight(
                c,
                Budget::GroupTokens {
                    limited: group_token_limit,
                },
                uid,
                unbounded_native,
            )?;
        }
        owner.check_quota(c, &usage)?;
        let mut rate = num(&g["rate_multiplier"]);
        let mut price = Value::Null;
        if !owner.plan.is_null() {
            let rate_card = &owner.plan["spec"]["rates"][name];
            if rate_card.is_null() {
                return Err(Error::conflict("当前订阅不包含此模型"));
            }
            let frozen = pricing::freeze(rate_card.clone(), final_body, at, &cx.path);
            let charge = pricing::estimate(&frozen, usage, 1.)?;
            if frozen["billing_mode"] != "free" {
                check_inflight(
                    c,
                    Budget::Subscription,
                    int(&owner.plan["id"]),
                    unbounded_native && frozen["billing_mode"] == "token",
                )?;
            }
            subscription = subscriptions::admit(
                c,
                &owner.plan,
                !owner.team.is_null(),
                charge,
                frozen["billing_mode"] == "free",
                at,
            )?;
            if subscription["source"] == "subscription" {
                price = frozen;
                policy = "subscription";
                rate = 1.;
            } else {
                policy = "balance";
            }
            frozen_group["rate_multiplier"] = json!(rate);
            frozen_group["billing_policy"] = json!(policy);
        }
        if price.is_null() {
            let p = pricing::rate(c, &pricing::list(c)?, name, int(&g["id"]))?;
            if p.is_null() {
                return Err(Error::forbidden("模型未定价"));
            }
            price = pricing::freeze(p, final_body, at, &cx.path);
        }
        if price["price_rules"]["image_tokens"].is_object() && !cx.path.contains("/images/") {
            return Err(Error::bad("图片 Token 定价仅适用于图片生成和编辑接口"));
        }
        let estimate = pricing::estimate(&price, usage, rate)?;
        let unbounded_cost = unbounded_native && price["billing_mode"] == "token";
        let quota = num(&key["quota"]);
        if quota > 0. {
            // Compute exclusivity and the outstanding amount in one lookup
            // on ix_key_pending. Filtering by 'held' alone scans old bills.
            let active = one(
                c,
                concat!(
                    "SELECT sum(",
                    held_amount_sql!("h.key_reserved"),
                    ") amount,max(CASE WHEN state='held' THEN
                        CASE WHEN ?=1 THEN 1 WHEN json_valid(h.quote) THEN
                            CASE WHEN json_extract(h.quote,'$.unbounded_native')=1
                                AND json_extract(h.quote,'$.price.billing_mode')='token'
                                THEN 1 ELSE 0 END ELSE 0 END
                        ELSE 0 END) busy FROM wallet_holds h
                    WHERE key_id=? AND state IN ('held','pending') AND released_at IS NULL"
                ),
                [i64::from(unbounded_cost), kid],
            )?;
            if price["billing_mode"] != "free" && active["busy"] == 1 {
                return Err(budget_busy());
            }
            let used = add_money(num(&key["used_quota"]), num(&active["amount"]))?;
            if used >= quota || used + estimate > quota + 1e-12 {
                return Err(Error::payment(
                    "KEY_QUOTA_EXHAUSTED",
                    "密钥可用额度不足".into(),
                    json!({"used":used, "quota":quota}),
                ));
            }
        }
        let reserved = if policy == "balance" { estimate } else { 0. };
        let team = teams::admit(c, &owner.team, reserved)?;
        let mut left = reserved;
        let mut gifts = vec![];
        if policy == "balance" {
            let f = funds(c, uid)?;
            let insufficient = |message: String, details: Value| {
                // An ordinary team member can see their own allocation,
                // but the balance and debt belong to the wallet owner.
                if team["holder_id"].as_i64().is_some_and(|id| id != uid) {
                    Error::payment(
                        "INSUFFICIENT_BALANCE",
                        "团队可用余额不足，请联系团队负责人".into(),
                        json!({}),
                    )
                } else {
                    Error::payment("INSUFFICIENT_BALANCE", message, details)
                }
            };
            if num(&f["debt"]) > 1e-12 {
                return Err(insufficient(
                    "可用余额不足，请先补足欠费并预留本次调用费用".into(),
                    json!({"balance":f["available"],"debt":f["debt"],"estimate":reserved}),
                ));
            }
            if f["unbounded_active"] == true {
                return Err(budget_busy());
            }
            if num(&f["reservation_shortfall"]) > 1e-12 {
                return Err(Error::new(
                    StatusCode::TOO_MANY_REQUESTS,
                    "在途费用超出可用现金，请等待结算或补足余额后重试".into(),
                ));
            }
            if unbounded_cost {
                check_inflight(c, Budget::Balance, uid, true)?;
            }
            let mut eligible = false;
            if num(&f["gifts"]) > 0. {
                for grant in grants(c, uid, name, 0)? {
                    if int(&grant["expires_at"]) <= at || num(&grant["avail"]) <= 0. {
                        continue;
                    }
                    eligible = true;
                    if left <= 0. {
                        break;
                    }
                    let take = left.min(num(&grant["avail"]));
                    left -= take;
                    gifts.push((int(&grant["id"]), take));
                }
            }
            let cash = num(&f["available"]);
            if left > cash + 1e-12 || (reserved == 0. && cash <= 0. && !eligible) {
                return Err(insufficient(
                    format!("可用余额不足，本次预计需要 {reserved:.8} USD"),
                    json!({"balance":cash}),
                ));
            }
        }
        let meter_id = crate::identifiers::random_hex::<16>();
        let mut quote = json!({"group_id":g["id"],"multiplier":rate,"price":price,"subscription":subscription,"team":team,
            "meter_id":meter_id,"journal_id":journal.id,"rescue_id":journal.rescue_id,
            "stream":b["stream"]==true,"group_name":frozen_group["name"],"limit_unit":frozen_group["limit_unit"]});
        if journal.remote_enabled() {
            quote["remote_meter"] = json!(1);
        }
        if group_token_limit {
            quote["group_token_limit"] = json!(1);
        }
        if let Some(tokens) = default_output {
            quote["default_output_tokens"] = json!(tokens);
        }
        if unbounded_native {
            quote["unbounded_native"] = json!(1);
            if let Some(tokens) = limit {
                quote["ignored_output_limit"] = json!(tokens);
            }
            if unbounded_cost && policy == "balance" {
                quote["unbounded_balance"] = json!(1);
            }
        }
        let inserted = c.prepare_cached("INSERT INTO wallet_holds(user_id,request_id,key_id,model,policy,quote,created_at,input_estimate,output_limit,units,estimate,reserved,gift_reserved,key_reserved,state)
            VALUES(?,?,?,?,?,?,?,?,?,?,?,?,?,?,'held')")?.execute(params![uid,rid,(kid>0).then_some(kid),name,policy,quote.to_string(),at,input,max,units,estimate,reserved,reserved-left,if kid>0{estimate}else{0.}]);
        // The other stores can preserve actual usage but cannot reserve funds.
        if !matches!(inserted, Ok(1)) {
            if request_exists(c, uid, &rid).unwrap_or(false) {
                return Err(Error::duplicate_request());
            }
            return Err(meter_unavailable());
        }
        let id = c.last_insert_rowid();
        // Each allocation below is a required part of this hold. Other
        // bookings count these rows to decide how much remains available.
        if !subscription.is_null()
            && c.execute(
                "INSERT INTO subscription_usage(hold_id,subscription_id,period_id,version_id,source) VALUES(?,?,?,?,?)",
                params![id, int(&subscription["subscription_id"]), int(&subscription["period_id"]),
                    int(&subscription["version_id"]), text(&subscription["source"])],
            )? != 1
        {
            return Err(meter_unavailable());
        }
        if !team.is_null()
            && c.execute(
                "INSERT INTO team_calls(hold_id,member_id,seat_id,at) VALUES(?,?,?,?)",
                params![id, int(&team["member_id"]), team["seat_id"].as_i64(), at],
            )? != 1
        {
            return Err(meter_unavailable());
        }
        for (grant, amount) in gifts {
            if c.execute(
                "INSERT INTO wallet_allocations(hold_id,grant_id,reserved) VALUES(?,?,?)",
                params![id, grant, amount],
            )? != 1
            {
                return Err(meter_unavailable());
            }
        }
        Ok(Self {
            id,
            meter_id,
            uid,
            kid,
            rid,
            price,
            group: frozen_group,
            model: name.to_owned(),
            input,
            units,
            stream: b["stream"] == true,
            ip: cx.ip,
            team,
            subscription,
        })
    }
    // Only the selected attempt can be looked up. Persist the binding (or
    // discard a rejected attempt's binding) before its dispatch lease commits.
    pub(crate) fn bind_lookup(&self, tx: &Connection, proof: Option<Value>) -> Result<()> {
        if tx.is_autocommit() || self.meter_id.is_empty() {
            return Err(Error::internal());
        }
        let h = one(
            tx,
            "SELECT quote FROM wallet_holds WHERE id=? AND user_id=? AND request_id=?
            AND state='held' AND released_at IS NULL AND payload IS NULL",
            params![self.id, self.uid, self.rid],
        )?;
        let mut quote = decode(&h["quote"], Value::Null);
        if quote["meter_id"] != self.meter_id || !quote["meter_missing"].is_null() {
            return Err(Error::conflict("预占已改变，不能绑定查回凭据"));
        }
        if let Some(mut proof) = proof {
            proof["meter_id"] = json!(self.meter_id);
            quote["lookup"] = proof;
        } else {
            quote
                .as_object_mut()
                .ok_or_else(Error::internal)?
                .remove("lookup");
        }
        if tx.execute(
            "UPDATE wallet_holds SET quote=? WHERE id=? AND quote=? AND state='held'
            AND released_at IS NULL AND payload IS NULL",
            params![quote.to_string(), self.id, text(&h["quote"])],
        )? != 1
        {
            return Err(Error::conflict("预占已改变，不能绑定查回凭据"));
        }
        Ok(())
    }
    fn apply_gifts(&self, c: &Connection, amount: f64) -> Result<f64> {
        let mut left = amount;
        for g in grants(c, self.uid, &self.model, self.id)? {
            if left <= 0. {
                break;
            }
            let mut take = left.min(num(&g["avail"]));
            if int(&g["expires_at"]) <= now() {
                take = take.min(num(&g["own"]));
            }
            if take <= 0. {
                continue;
            }
            if c.execute(
                "UPDATE wallet_grants SET remaining=remaining-? WHERE id=?",
                params![take, int(&g["id"])],
            )? != 1 || c.execute(
                "INSERT INTO wallet_allocations(hold_id,grant_id,reserved,spent) VALUES(?,?,0,?)
                ON CONFLICT(hold_id,grant_id) DO UPDATE SET spent=excluded.spent",
                params![self.id, int(&g["id"]), take],
            )? != 1
            {
                return Err(Error::conflict("无法写入赠款抵扣记录"));
            }
            left -= take;
        }
        Ok(amount - left)
    }
}

pub struct Outcome {
    pub attempts: Vec<Value>,
    // Stream choices accepted by the response channel before disconnect.
    pub partial_units: i64,
    pub reason: &'static str,
    pub failure_reason: Option<String>,
    pub http_status: Option<u16>,
    pub upstream_http_status: Option<u16>,
    pub user_agent: String,
    pub upstream_endpoint: Option<String>,
    pub upstream_request_id: Option<String>,
    pub channel: String,
    pub account: i64,
    pub injected: bool,
    pub multiplier: Option<f64>,
    pub elapsed: i64,
    pub first: Option<i64>,
    pub usage: Value,
    pub output: String,
}
impl Ticket {
    // A disconnect can race the booking commit. No upstream attempt means
    // no meter, key usage or group quota entry. Keep the original request ID.
    pub(crate) async fn release_before_dispatch(&self, db: &Db) -> Result<()> {
        if self.uid == 0 {
            return Ok(());
        }
        let t = self.clone();
        db.settle(move |c| {
            let payer = if t.team.is_null() { t.uid } else { 0 };
            wallet_write(c, payer, |tx| {
                let journal = tx.meters().ok_or_else(Error::internal)?;
                let h = one(
                    tx,
                    "SELECT id,user_id,quote,state,reserved,released,released_at,release_reason,payload
                     FROM wallet_holds WHERE id=? AND user_id=? AND request_id=? AND key_id IS ?
                     AND model=? AND payload IS NULL AND usage_id IS NULL AND settled_at IS NULL
                     AND paid IS NULL",
                    params![t.id, t.uid, t.rid, (t.kid > 0).then_some(t.kid), t.model],
                )?;
                let quote = decode(&h["quote"], Value::Null);
                if t.meter_id.is_empty()
                    || quote["meter_id"] != t.meter_id
                    || !journal.matches(&quote)
                    || !quote["meter_missing"].is_null()
                {
                    return Err(Error::conflict("预占凭据不匹配"));
                }
                journal.check_pending(&h, &quote)?;
                if h["state"] == "released"
                    && h["release_reason"] == "no_usage"
                    && h["released_at"].is_i64()
                    && h["released"] == h["reserved"]
                {
                    return Ok(());
                }
                if tx.execute(
                    "UPDATE wallet_holds SET state='released',released=reserved,released_at=?,release_reason='no_usage'
                     WHERE id=? AND quote=? AND state='held' AND released_at IS NULL
                     AND release_reason IS NULL AND released=0 AND payload IS NULL",
                    params![now(), t.id, text(&h["quote"])],
                )? != 1
                {
                    return Err(Error::conflict("预占状态已改变"));
                }
                Ok(())
            })
        })
        .await
    }

    pub(crate) fn image_usage(&self, usage: &Value) -> Option<Usage> {
        Usage::image(
            usage,
            self.units,
            text(&self.price["_dimensions"]["endpoint"]).ends_with("/images/edits"),
        )
    }

    pub(crate) async fn settle(
        &self,
        db: &Db,
        journal: &Arc<Journal>,
        out: Outcome,
        switched: Option<subsidy::Switch>,
    ) -> Result<f64> {
        if self.uid == 0 {
            return Ok(0.);
        }
        // Freeze and durably stage before even requesting a primary
        // connection. A failed checkout must not discard the only meter.
        let (usage, delivery) = journal
            .stage_final(self.clone(), move |t| {
                let known = out.multiplier.is_some_and(|m| m > 0. && m <= 10000.);
                let mut usage = t.meter(out)?;
                if known && let Some(switch) = switched {
                    subsidy::quote(&mut usage, switch)?;
                }
                // A stream can already be minutes old when metering finishes.
                usage["pending_at"] = json!(now());
                Ok(usage)
            })
            .await?;
        let t = self.clone();
        let first = db
            .settle(move |c| match t.persist_pending(c, delivery.payload()) {
                Ok(1) => {
                    let paid = t.finish_pending(c, usage);
                    let accepted = delivery.accepted(c, paid.is_ok());
                    Ok(Ok((paid, accepted)))
                }
                Ok(_) => Err(Error::conflict("预占状态已改变")),
                Err(_) => {
                    delivery.retrying();
                    Ok(Err((usage, delivery)))
                }
            })
            .await?;
        let (usage, delivery) = match first {
            Ok((paid, accepted)) => {
                journal::Delivery::acknowledge(accepted).await;
                return paid;
            }
            Err(retry) => retry,
        };
        // Retry only the durable handoff, once. Release the booking slot
        // during backoff and let the pool replace a disconnected session.
        tokio::time::sleep(std::time::Duration::from_millis(50)).await;
        let t = self.clone();
        let (paid, accepted) = db.settle(move |c| {
            let payload = delivery.payload();
            if t.persist_pending(c, payload).map_err(|_| Error::internal())? != 1 {
                // The first write may have committed before its reply was lost.
                // Never replace a different meter or resurrect a released hold.
                if scalar(
                    c,
                    "SELECT EXISTS(SELECT 1 FROM wallet_holds WHERE id=? AND user_id=? AND request_id=?
                     AND key_id IS ? AND json_extract(quote,'$.meter_id')=?
                     AND ((state='pending' AND released_at IS NULL AND payload=?)
                         OR (state='settled' AND usage_id IS NOT NULL)))",
                    params![t.id, t.uid, t.rid, (t.kid > 0).then_some(t.kid), t.meter_id, payload],
                )? == 0
                {
                    return Err(Error::conflict("预占状态已改变"));
                }
            }
            let paid = t.finish_pending(c, usage);
            let accepted = delivery.accepted(c, paid.is_ok());
            Ok((paid, accepted))
        })
        .await?;
        journal::Delivery::acknowledge(accepted).await;
        paid
    }
    // Exercise the same guarded UPDATE as final settlement, never commit a
    // synthetic receipt. The surrounding booking is rolled back on any error.
    pub(crate) fn probe_pending(&self, tx: &Connection) -> Result<()> {
        if self.uid == 0 {
            return Ok(());
        }
        if tx.is_autocommit() {
            return Err(Error::internal());
        }
        tx.execute_batch("SAVEPOINT meter_probe")?;
        let marker = format!(r#"{{"probe":"{}"}}"#, self.meter_id);
        if self.persist_pending(tx, &marker)? != 1 {
            return Err(meter_unavailable());
        }
        if tx.is_postgres() {
            // A deferred constraint trigger must not remain untested until
            // the first real bill. ROLLBACK TO also restores constraint mode.
            tx.execute_batch("SET CONSTRAINTS ALL IMMEDIATE")?;
        }
        if scalar(
            tx,
            "SELECT EXISTS(SELECT 1 FROM wallet_holds WHERE id=? AND state='pending'
            AND payload=? AND released_at IS NULL AND usage_id IS NULL)",
            params![self.id, marker],
        )? != 1
        {
            return Err(meter_unavailable());
        }
        tx.execute_batch("ROLLBACK TO meter_probe; RELEASE meter_probe")
    }

    pub(crate) async fn recheck_meter(&self, app: &App) -> Result<()> {
        app.admit_growth()?;
        if self.uid == 0 {
            return Ok(());
        }
        let t = self.clone();
        let payer = if self.team.is_null() { self.uid } else { 0 };
        if app
            .db
            .run(move |c| wallet_write(c, payer, |tx| t.probe_pending(tx)))
            .await
            .is_err()
        {
            app.meters.probe_fallback().await?;
        }
        Ok(())
    }

    fn persist_pending(&self, c: &Connection, payload: &str) -> Result<usize> {
        c.prepare_cached(
            "UPDATE wallet_holds SET state='pending',payload=?
             WHERE id=? AND user_id=? AND request_id=? AND key_id IS ?
             AND state='held' AND released_at IS NULL AND payload IS NULL AND json_extract(quote,'$.meter_id')=?",
        )?
        .execute(params![
            payload,
            self.id,
            self.uid,
            self.rid,
            (self.kid > 0).then_some(self.kid),
            self.meter_id
        ])
    }
    fn finish_pending(&self, c: &Connection, usage: Value) -> Result<f64> {
        let payer = if self.team.is_null() { self.uid } else { 0 };
        wallet_write(c, payer, |tx| self.finish(tx, usage))
    }
    fn meter(&self, out: Outcome) -> Result<Value> {
        let usage = &out.usage;
        let reported = [
            "prompt_tokens",
            "completion_tokens",
            "input_tokens",
            "output_tokens",
            "total_tokens",
            "cache_read_input_tokens",
            "cache_creation_input_tokens",
        ]
        .iter()
        .any(|k| int(&usage[*k]) > 0);
        let mut meter = Usage {
            units: self.units,
            ..Default::default()
        };
        let text_call = matches!(
            text(&self.price["_dimensions"]["endpoint"]),
            "/v1/chat/completions"
                | "/v1/messages"
                | "/v1/responses"
                | "/v1/responses/compact"
                | "/backend-api/codex/responses"
                | "/backend-api/codex/responses/compact"
        );
        let partial = out.reason == "client_gone" && out.partial_units > 0;
        let quota_text = text_call
            && out.reason == "done"
            && self.group["billing_policy"] == "quota"
            && self.group["limit_unit"] == "tokens";
        let source = if self.price["price_rules"]["image_tokens"].is_object() {
            if let Some(measured) = self.image_usage(usage) {
                meter = measured;
                "upstream"
            } else {
                // Invalid image responses follow the gateway's failure path.
                // Do not estimate tokens from the prompt or encoded image.
                "none"
            }
        } else if text_call
            && (partial
                || reported
                    && Usage::input_count(usage).is_some()
                    && Usage::output_count(usage).is_some()
                || out.reason == "done"
                    && (reported || quota_text || self.price["billing_mode"] != "per_request"))
        {
            let (measured, estimated) =
                Usage::text_meter(usage, self.units, self.input, || tokens(&out.output));
            meter = measured;
            if estimated { "estimate" } else { "upstream" }
        } else if reported {
            meter = Usage::upstream(usage, self.units);
            if !text_call
                && meter.input == 0
                && meter.output == 0
                && meter.read == 0
                && meter.write == 0
            {
                meter.output = int(&usage["total_tokens"]).max(0);
            }
            "upstream"
        } else if self.price["billing_mode"] == "per_request" && !quota_text {
            "per_request"
        } else {
            meter.input = self.input;
            meter.output = tokens(&out.output);
            "estimate"
        };
        let (mut base, mut actual, mut snap) =
            pricing::cost(&self.price, meter, num(&self.group["rate_multiplier"]))?;
        if out.reason != "done" && !(partial && meter.output > 0) {
            base = 0.;
            actual = 0.;
        }
        snap["request_id"] = json!(self.rid);
        snap["policy"] = self.group["billing_policy"].clone();
        snap["group_id"] = self.group["id"].clone();
        snap["group_name"] = self.group["name"].clone();
        snap["end_reason"] = json!(out.reason);
        if text_call
            && source == "upstream"
            && let Some(visible) = Usage::output_count(usage)
            && meter.output > visible
        {
            snap["separate_reasoning_tokens"] = json!(meter.output - visible);
        }
        if !out.attempts.is_empty() {
            let mut attempts = out.attempts;
            let mut last = json!({
                "channel":out.channel, "result":out.reason,
                "id":out.account.to_string(), "injected":out.injected
            });
            if let Some(status) = out.upstream_http_status {
                last["status"] = json!(status);
            }
            attempts.push(last);
            snap["attempts"] = Value::Array(attempts);
        }
        if let Some(reason) = out.failure_reason {
            snap["failure_reason"] = json!(reason);
        }
        if let Some(status) = out.http_status {
            snap["http_status"] = json!(status);
        }
        if let Some(status) = out.upstream_http_status {
            snap["upstream_http_status"] = json!(status);
        }
        snap["client_ip"] = json!(self.ip.to_string());
        if !out.user_agent.is_empty() {
            snap["user_agent"] = json!(out.user_agent);
        }
        if let Some(path) = out.upstream_endpoint {
            snap["upstream_endpoint"] = json!(path);
        }
        if let Some(id) = out.upstream_request_id {
            snap["upstream_request_id"] = json!(id);
        }
        if let Some(team) = self.team.as_object() {
            snap.as_object_mut().unwrap().extend(team.clone());
        } else {
            snap["project_id"] = site::personal_project(self.uid)["id"].clone();
        }
        if !self.subscription.is_null() {
            snap["subscription"] = self.subscription.clone();
        }
        snap["cache_usage_version"] = json!(4);
        snap["cache_read_tokens"] = json!(meter.reported_read);
        if let Some(field) = meter.read_field {
            snap["cache_read_field"] = json!(field);
        }
        snap["cache_write_tokens"] = json!(meter.reported_write);
        if !self.price["id"].is_null() {
            snap["pricing_id"] = self.price["id"].clone();
            snap["model_pattern"] = self.price["model_pattern"].clone();
        }
        if let Some(ms) = out.first {
            snap["frt_ms"] = json!(ms);
        }
        if snap["policy"] == "balance" && actual > 0. {
            snap["ledger_key"] = json!(format!("usage-v2:{}:{}", self.uid, self.rid));
        }
        // Keep the extension's ID exact in the pending event and final log.
        // Only inventory IDs may participate in account joins or updates.
        let account = if out.injected {
            snap["injected_account_id"] = json!(out.account.to_string());
            None
        } else {
            Some(out.account)
        };
        Ok(
            json!({"user_id":self.uid,"api_key_id":(self.kid>0).then_some(self.kid),"channel":out.channel,"model":self.model,
            "input_tokens":meter.input,"output_tokens":meter.output,
            "cost":base,"actual_cost":actual,"billing_mode":self.price["billing_mode"],"pricing_snapshot":snap,
            "token_source":source,"stream":self.stream,"duration_ms":out.elapsed,"upstream_account_id":account,"account_cost":base*out.multiplier.unwrap_or(1.)}),
        )
    }
    fn finish(&self, c: &Connection, mut log: Value) -> Result<f64> {
        let at = now();
        let mut amount = if log["pricing_snapshot"]["policy"] == "balance" {
            num(&log["actual_cost"])
        } else {
            0.
        };
        // Recovery can commit after the pending event is durable but before
        // the original worker obtains the wallet lock. Return its receipt,
        // including any subsidy, before attempting any financial writes.
        let member = int(&self.team["member_id"]);
        let hold = one(
            c,
            "SELECT h.state,h.paid,h.usage_id,h.released_at,
                (SELECT k.used_quota FROM api_keys k WHERE k.id=?) key_spent,
                (SELECT m.spent FROM team_members m WHERE m.id=?) member_spent,
                CASE WHEN ?=1 THEN EXISTS(SELECT 1 FROM credit_ledger l
                    WHERE l.user_id=h.user_id AND l.idem_key=? AND l.reason='usage')
                ELSE FALSE END legacy_debit
             FROM wallet_holds h WHERE h.id=? AND h.user_id=? AND h.request_id=?",
            params![
                self.kid,
                member,
                i64::from(amount > 0.),
                format!("usage:{}", self.rid),
                self.id,
                self.uid,
                self.rid
            ],
        )?;
        if hold["state"] == "settled" && !hold["usage_id"].is_null() {
            return hold["paid"].as_f64().ok_or_else(Error::internal);
        }
        if hold["state"] != "pending" || !hold["released_at"].is_null() {
            return Err(Error::conflict("结算状态已改变"));
        }
        let mut gift = 0.;
        let mut debt = 0.;
        let mut referral = None;
        if amount > 0. {
            // Once the upstream has performed the work, settle actual usage even
            // when it exceeds the hold. Existing debt blocks the next admission.
            if hold["legacy_debit"] == 1 {
                return Err(Error::conflict("已有扣款记录"));
            }
            // Grants are spent first. Protection can reduce only the cash
            // portion, so the same allocation is valid after the discount.
            gift = self.apply_gifts(c, amount)?;
            referral = referrals::consumption_terms(c, self.uid)?;
            let fee = referral.as_ref().map_or(0., |r| r.amount(amount));
            subsidy::apply(c, &mut log, at, gift, fee)?;
            amount = num(&log["actual_cost"]);
            credit(
                c,
                self.uid,
                -amount,
                "usage",
                required(&log["pricing_snapshot"], "ledger_key")?,
                json!({"request_id":self.rid,"model":self.model,"channel":log["channel"],"gift":gift}),
            )?;
            // Only the cash portion can create debt. Another admitted call
            // may have settled first, so do not attribute its debt again.
            debt = num(&funds(c, self.uid)?["debt"]);
            let cash_paid = (money(amount)? - money(gift)?).max(Decimal::ZERO);
            log["pricing_snapshot"]["debt_increase"] = json!(real(money(debt)?.min(cash_paid))?);
        }
        let actual = num(&log["actual_cost"]);
        let snap = &log["pricing_snapshot"];
        // A pending injected event may still contain the old placeholder 0.
        // An unmarked numeric ID, including 0, belongs to inventory.
        let account = log["upstream_account_id"].as_i64().filter(|_| {
            !crate::storage::account_ids::has_injected_id(text(&snap["injected_account_id"]))
        });
        let values = params![
            self.uid,
            (self.kid > 0).then_some(self.kid),
            text(&log["channel"]),
            self.model,
            int(&log["input_tokens"]),
            int(&log["output_tokens"]),
            num(&log["cost"]),
            actual,
            text(&log["billing_mode"]),
            snap.to_string(),
            text(&log["token_source"]),
            if snap["manual_reconciliation"] == true {
                log["stream"].as_bool()
            } else {
                Some(self.stream)
            },
            (snap["manual_reconciliation"] != true && snap["upstream_reconciliation"] != true)
                .then(|| int(&log["duration_ms"])),
            at,
            account,
            log["account_cost"].as_f64()
        ];
        let request_id = (!self.rid.is_empty()).then_some(&self.rid);
        let (sql, extra) = if cfg!(feature = "indexed-usage") {
            ("INSERT INTO usage_logs(user_id,api_key_id,channel,model,input_tokens,output_tokens,cost,actual_cost,billing_mode,
             pricing_snapshot,token_source,stream,duration_ms,created_at,upstream_account_id,account_cost,request_id) VALUES(?,?,?,?,?,?,?,?,?,?,?,?,?,?,?,?,?)",Some(&request_id as &dyn rusqlite::ToSql))
        } else {
            ("INSERT INTO usage_logs(user_id,api_key_id,channel,model,input_tokens,output_tokens,cost,actual_cost,billing_mode,
             pricing_snapshot,token_source,stream,duration_ms,created_at,upstream_account_id,account_cost) VALUES(?,?,?,?,?,?,?,?,?,?,?,?,?,?,?,?)",None)
        };
        // An ignored INSERT leaves the connection's previous row ID intact.
        // Never link a hold to it or commit a debit without the usage row.
        let inserted = c
            .prepare_cached(sql)?
            .execute(crate::storage::params_from_iter(
                values.iter().copied().chain(extra),
            ))?;
        if inserted != 1 {
            return Err(Error::new(
                StatusCode::INTERNAL_SERVER_ERROR,
                "调用记录未写入，结算待重试".into(),
            ));
        }
        let log_id = c.last_insert_rowid();
        if let Some(rule) = referral {
            rule.reward(c, self.uid, log_id, amount)?;
        }
        if snap["end_reason"] == "done" {
            rewards::award(c, self.uid, Some(log_id))?;
        }
        if !self.subscription.is_null()
            && c.execute(
                "UPDATE subscription_usage SET charge=? WHERE hold_id=?",
                params![actual, self.id],
            )? != 1
        {
            return Err(Error::conflict("套餐预占缺失"));
        }
        let holder = self.team["holder_id"].as_i64().unwrap_or(self.uid);
        // Compare the old counters in the same transaction. A conflicting
        // update must roll back the usage log and debit together.
        if self.kid > 0 {
            let before = hold["key_spent"]
                .as_f64()
                .ok_or_else(|| Error::conflict("密钥已变更"))?;
            if c.execute(
                "UPDATE api_keys SET used_quota=?,last_used_at=? WHERE id=? AND user_id=? AND used_quota=?",
                params![add_money(before, actual)?, at, self.kid, holder, before],
            )? != 1 {
                return Err(Error::conflict("密钥已变更"));
            }
        }
        if amount > 0.
            && !self.team.is_null()
            && c.execute(
                "UPDATE team_members SET spent=? WHERE id=? AND team_id=? AND spent=?",
                params![
                    add_money(num(&hold["member_spent"]), amount)?,
                    member,
                    int(&self.team["team_id"]),
                    num(&hold["member_spent"])
                ],
            )? != 1
        {
            return Err(Error::conflict("团队成员记录不存在"));
        }
        if let Some(id) = account {
            c.prepare_cached("UPDATE accounts SET last_used_at=? WHERE id=?")?
                .execute(params![at, id])?;
        }
        if c.prepare_cached("UPDATE wallet_holds SET state='settled',usage_id=?,paid=?,gift_used=?,debt=?,settled_at=?,released=max(0,reserved-?),released_at=?,
            release_reason=?,payload=NULL WHERE id=? AND state='pending'")?.execute(params![log_id,amount,gift,debt,at,amount,at,if amount>0.{"settlement"}else{"no_charge"},self.id])?!=1{return Err(Error::conflict("结算状态已改变"))}
        Ok(amount)
    }
}
pub fn tokens(s: &str) -> i64 {
    if s.is_empty() {
        return 0;
    }
    tiktoken_rs::cl100k_base_singleton()
        .encode_ordinary(s)
        .len() as i64
}

// Keep the existing JSON estimate for text, tool arguments and remote URLs.
// Inline media bytes are a transport encoding, not prompt text. Only trim
// declared media fields on the estimation copy, never the forwarded request.
fn responses_input_for_estimate(input: &Value) -> String {
    let mut shortened = None;
    for (i, item) in input.as_array().into_iter().flatten().enumerate() {
        for field in ["content", "output"] {
            let Some(parts) = item[field].as_array() else {
                continue;
            };
            for (j, part) in parts.iter().enumerate() {
                let (path, raw_base64) = match text(&part["type"]) {
                    "input_image" => ("/image_url", false),
                    "image_url" if part["image_url"].is_object() => ("/image_url/url", false),
                    "image_url" => ("/image_url", false),
                    "image" if part["source"]["type"] == "base64" => ("/source/data", true),
                    "input_file" => ("/file_data", true),
                    "input_audio" => ("/input_audio/data", true),
                    _ => continue,
                };
                let Some(data) = part.pointer(path).and_then(Value::as_str) else {
                    continue;
                };
                let header = match data.trim_start().split_once(',') {
                    Some((prefix, _))
                        if prefix
                            .get(..5)
                            .is_some_and(|s| s.eq_ignore_ascii_case("data:")) =>
                    {
                        prefix
                    }
                    _ if raw_base64 => "",
                    _ => continue,
                };
                let copy = shortened.get_or_insert_with(|| input.clone());
                if let Some(payload) = copy[i][field][j].pointer_mut(path) {
                    *payload = json!(header);
                }
            }
        }
    }
    shortened.as_ref().unwrap_or(input).to_string()
}

pub(crate) const INPUT_FIELDS: [&str; 8] = [
    "messages",
    "input",
    "instructions",
    "system",
    "tools",
    "functions",
    "function_call",
    "prompt",
];

pub fn estimate_input(body: &Value) -> i64 {
    let mut parts = vec![];
    let mut ids = 0;
    for k in INPUT_FIELDS {
        let v = &body[k];
        if v.is_null() {
            continue;
        }
        if let Some(s) = v.as_str() {
            parts.push(s.to_owned());
            continue;
        }
        if k == "messages" {
            let mut messages = vec![];
            let mut calls = vec![];
            for m in v.as_array().into_iter().flatten() {
                if let Some(s) = m["content"].as_str() {
                    messages.push(s)
                }
                for item in m["content"].as_array().into_iter().flatten() {
                    if let Some(s) = item.as_str().or_else(|| item["text"].as_str()) {
                        messages.push(s)
                    }
                }
                if m["tool_calls"].is_array() {
                    calls.push(m["tool_calls"].to_string());
                }
                if m["function_call"].is_object() {
                    calls.push(m["function_call"].to_string());
                }
            }
            parts.push(messages.join("\n"));
            parts.extend(calls);
        } else if k == "input" && v.as_array().is_some_and(|a| a.iter().all(Value::is_i64)) {
            ids += v.as_array().unwrap().len() as i64;
        } else if k == "input"
            && v.as_array().is_some_and(|a| {
                a.iter()
                    .all(|row| row.as_array().is_some_and(|r| r.iter().all(Value::is_i64)))
            })
        {
            ids += v
                .as_array()
                .unwrap()
                .iter()
                .map(|row| row.as_array().unwrap().len() as i64)
                .sum::<i64>();
        } else if k == "input" && v.is_array() {
            parts.push(responses_input_for_estimate(v));
        } else {
            parts.push(v.to_string());
        }
    }
    ids + tokens(&parts.join("\n"))
}

fn validate_meter(h: &Value, quote: &Value, log: &Value) -> Result<()> {
    let snap = &log["pricing_snapshot"];
    let tagged = quote["meter_id"].is_string();
    let wrong_assignment = ["team_id", "member_id", "holder_id", "seat_id"]
        .iter()
        .any(|k| snap[*k] != quote["team"][*k]);
    let wrong_ledger_key = h["policy"] == "balance"
        && num(&log["actual_cost"]) > 0.
        && snap["ledger_key"]
            != format!("usage-v2:{}:{}", int(&h["user_id"]), text(&h["request_id"]));
    if !log["actual_cost"].is_number()
        || tagged && (wrong_assignment || wrong_ledger_key)
        || num(&log["actual_cost"]) < 0.
        || log["model"] != h["model"]
        || log["user_id"] != h["user_id"]
        || snap["request_id"] != h["request_id"]
        || snap["policy"] != h["policy"]
        || snap["subscription"] != quote["subscription"]
        || log["api_key_id"].as_i64() != h["key_id"].as_i64()
    {
        return Err(Error::conflict("计量事件与原预占不匹配，请人工核对"));
    }
    Ok(())
}

pub fn retry(c: &Connection, id: i64, actor: i64) -> Result<Value> {
    write(c, |tx| {
        let h = one(tx, "SELECT * FROM wallet_holds WHERE id=?", [id])?;
        if h["state"] == "settled" {
            return Ok(json!({"usage_id":h["usage_id"]}));
        }
        if h["state"] != "pending" || !h["released_at"].is_null() {
            return Err(Error::conflict("没有可恢复的结算记录"));
        }
        let quote = decode(&h["quote"], Value::Null);
        if let Some(journal) = c.meters() {
            journal.check_pending(&h, &quote)?;
        }
        let log = decode(&h["payload"], Value::Null);
        validate_meter(&h, &quote, &log)?;
        let t = Ticket {
            id,
            meter_id: text(&quote["meter_id"]).to_owned(),
            uid: int(&h["user_id"]),
            kid: int(&h["key_id"]),
            rid: text(&h["request_id"]).to_owned(),
            model: text(&h["model"]).to_owned(),
            input: int(&h["input_estimate"]),
            units: int(&h["units"]),
            stream: log["stream"] == true || log["stream"] == 1,
            team: quote["team"].clone(),
            subscription: quote["subscription"].clone(),
            price: quote["price"].clone(),
            group: Value::Null,
            ip: text(&log["pricing_snapshot"]["client_ip"])
                .parse()
                .unwrap_or(std::net::Ipv4Addr::UNSPECIFIED.into()),
        };
        t.finish(tx, log)?;
        tx.execute(
            "UPDATE wallet_holds SET recovered_by=? WHERE id=?",
            params![actor, id],
        )?;
        one(tx, "SELECT usage_id FROM wallet_holds WHERE id=?", [id])
    })
}

// Each App has its own database and hold IDs. The cursor advances past failed
// records too, so a broken first page cannot starve later settlements.
#[derive(Default)]
pub(crate) struct PendingRecovery {
    cursor: i64,
    failures: HashMap<i64, (i64, i64)>, // next attempt, last warning
}
impl PendingRecovery {
    pub(crate) fn run(&mut self, c: &Connection, at: i64) -> Result<()> {
        const BATCH: usize = 32;
        let cutoff = at - 60;
        self.failures
            .retain(|_, (next, logged)| *next > at || *logged + 3600 > at);
        let batch = rows(
            c,
            "SELECT id,payload FROM wallet_holds WHERE state='pending' AND released_at IS NULL
             AND id>? AND created_at<=? ORDER BY id LIMIT ?",
            params![self.cursor, cutoff, BATCH as i64],
        )?;
        self.cursor = if batch.len() == BATCH {
            int(&batch[BATCH - 1]["id"])
        } else {
            0
        };
        for row in batch {
            let id = int(&row["id"]);
            let failure = self.failures.get(&id).copied();
            if failure.is_some_and(|(next, _)| next > at) {
                continue;
            }
            // Pre-upgrade events only have the hold creation time.
            let event = decode(&row["payload"], Value::Null);
            if event["pending_at"].as_i64().is_some_and(|ts| ts > cutoff) {
                continue;
            }
            // retry rechecks state and validates the frozen event inside its own
            // write transaction. Actor 0 identifies maintenance, never a user.
            match retry(c, id, 0) {
                Ok(_) => {
                    self.failures.remove(&id);
                }
                Err(e) => {
                    let logged = match failure {
                        Some((_, last)) if last + 3600 > at => last,
                        _ => {
                            eprintln!("bit-api: could not auto-recover pending hold {id}: {e}");
                            at
                        }
                    };
                    self.failures.insert(id, (at + 300, logged));
                }
            }
        }
        Ok(())
    }
}
pub fn expire(c: &Connection, owner: Option<i64>) -> Result<()> {
    let at = now();
    // A personal statement should seek that owner's grants via ix_grant_user.
    // Only the maintenance sweep needs to read grants for every account.
    let expired = if let Some(uid) = owner {
        rows(
            c,
            "SELECT DISTINCT user_id FROM wallet_grants WHERE user_id=? AND expires_at<=? AND remaining>0",
            params![uid, at],
        )?
    } else {
        rows(
            c,
            "SELECT DISTINCT user_id FROM wallet_grants WHERE expires_at<=? AND remaining>0",
            [at],
        )?
    };
    for row in expired {
        let uid = int(&row["user_id"]);
        write(c, |tx| {
            for g in rows(tx,"SELECT g.id,g.remaining,coalesce((SELECT sum(a.reserved) FROM wallet_allocations a
                JOIN wallet_holds h ON h.id=a.hold_id WHERE a.grant_id=g.id AND h.state IN ('held','pending') AND h.released_at IS NULL),0) locked
                FROM wallet_grants g WHERE g.user_id=? AND g.remaining>0 AND g.expires_at<=?",params![uid,at])?{
                let left=num(&g["remaining"]);let amount=left-num(&g["locked"]);let id=int(&g["id"]);
                if amount<=0.{continue}
                credit(tx,uid,-amount,"grant_expiry",&format!("grant-expire:{id}:{:x}",left.to_bits()),json!({"grant_id":id}))?;
                if tx.execute("UPDATE wallet_grants SET remaining=? WHERE id=?",params![num(&g["locked"]),id])? != 1 {
                    return Err(Error::conflict("无法更新到期赠款"));
                }
            }
            Ok(())
        })?;
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn explicit_keys_and_team_payers_do_not_fall_back_to_another_route() -> Result<()> {
        let c = Connection::open_in_memory()?;
        c.execute_batch(include_str!("schema.sql"))?;
        c.execute_batch(
            "INSERT INTO groups(id,name,key_access,key_user_ids,status) VALUES
                (1,'private','exclusive','[2]','active'),
                (2,'old','public','[]','disabled'),
                (3,'open','public','[]','active'),
                (4,'permitted','exclusive','[1]','active');",
        )?;
        let mut principal = Principal {
            user: json!({"id":1,"group_id":2,"plan_group_id":1}),
            key: json!({"id":12,"route_group_id":4}),
            team: Value::Null,
        };
        let selected = principal.routing_group(&c)?;
        assert_eq!(selected["id"], 4);
        assert!(selected.get("key_user_ids").is_none());
        for gid in [json!(1), json!(2), Value::Null] {
            principal.key["route_group_id"] = gid;
            assert_eq!(
                principal.routing_group(&c).unwrap_err().0,
                StatusCode::FORBIDDEN
            );
        }
        principal.team = json!({"owner_id":1});
        assert_eq!(
            principal.routing_group(&c).unwrap_err().0,
            StatusCode::FORBIDDEN
        );
        principal.key["route_group_id"] = json!(3);
        assert_eq!(principal.routing_group(&c)?["id"], 3);
        principal.user["plan_group_id"] = Value::Null;
        principal.user["group_id"] = Value::Null;
        assert_eq!(principal.routing_group(&c)?["id"], 3);
        principal.user["group_id"] = json!(4);
        assert_eq!(
            principal.routing_group(&c).unwrap_err().0,
            StatusCode::FORBIDDEN
        );
        principal.team = Value::Null;
        principal.key = json!({"id":0});
        principal.user["group_id"] = json!(4);
        assert_eq!(principal.routing_group(&c)?["id"], 4);
        principal.user["group_id"] = json!(1);
        assert_eq!(principal.routing_group(&c)?["id"], 3);
        c.execute("UPDATE groups SET status='disabled' WHERE id=3", [])?;
        assert_eq!(principal.routing_group(&c)?["id"], 4);
        c.execute("UPDATE groups SET key_user_ids='[]' WHERE id=4", [])?;
        assert_eq!(
            principal.routing_group(&c).unwrap_err().0,
            StatusCode::FORBIDDEN
        );
        Ok(())
    }

    #[test]
    fn outstanding_holds_protect_cash_gifts_and_current_quota_windows() -> Result<()> {
        let c = Connection::open_in_memory()?;
        c.execute_batch(include_str!("schema.sql"))?;
        c.execute_batch(
            "INSERT INTO users(id,email,password_hash,aff_code) VALUES(1,'test@example.org','mock','test');",
        )?;
        write(&c, |tx| {
            credit(tx, 1, 10., "admin", "deposit", json!({}))?;
            let ledger = credit(tx, 1, 5., "grant", "demo", json!({}))?;
            tx.execute(
                "INSERT INTO wallet_grants(user_id,amount,remaining,expires_at,reason,ledger_id)
                 VALUES(1,5,5,?,'demo',?)",
                params![now() + 3600, ledger],
            )?;
            Ok(())
        })?;
        c.execute_batch(
            r#"INSERT INTO wallet_holds(id,user_id,request_id,model,policy,quote,created_at,input_estimate,
                output_limit,units,estimate,reserved,gift_reserved,key_reserved,state,payload)
               VALUES(1,1,'open','m','balance','{"unbounded_balance":1}',1,1,1,1,2,2,1,0,'held',NULL),
                     (2,1,'due','m','balance','{}',1,1,1,1,1,1,0,0,'pending',
                        '{"actual_cost":3.5,"input_tokens":5,"output_tokens":3}'),
                     (3,1,'broken','m','balance','{',1,1,1,1,1,1,0,0,'pending','{'),
                     (4,1,'bad-types','m','balance','{}',1,1,1,1,1,1,0,0,'pending',
                        '{"actual_cost":"99","input_tokens":"99","output_tokens":1}'),
                     (5,1,'free','m','free','{}',1,1,1,1,2,0,0,0,'pending',
                        '{"actual_cost":9,"input_tokens":1,"output_tokens":0}');"#,
        )?;
        let active = funds(&c, 1)?;
        assert_eq!(active["unbounded_active"], true);
        assert_eq!(num(&active["reserved"]), 7.5);
        assert_eq!(num(&active["gift_reserved"]), 1.);
        assert_eq!(num(&active["available"]), 0.);
        assert_eq!(num(&active["gift_available"]), 0.);

        let mut owner = Identity {
            uid: 1,
            kid: 0,
            group: json!({"billing_policy":"quota"}),
            key: Value::Null,
            limit: 0,
            rpm: 0,
            team: Value::Null,
            plan: Value::Null,
        };
        for (unit, held) in [("tokens", 16), ("requests", 5)] {
            let usage = Usage {
                input: 1,
                ..Default::default()
            };
            owner.group["limit_unit"] = json!(unit);
            for (key, _) in calendar::periods(now()) {
                owner.group[key] = json!(held);
                assert_eq!(
                    owner.check_quota(&c, &usage).unwrap_err().0,
                    StatusCode::TOO_MANY_REQUESTS
                );
                owner.group[key] = json!(held + 1);
                owner.check_quota(&c, &usage)?;
                owner.group[key] = json!(0);
            }
        }
        c.execute(
            "UPDATE wallet_holds SET state='pending',payload=? WHERE id=1",
            [json!({"actual_cost":1}).to_string()],
        )?;
        let pending = funds(&c, 1)?;
        assert_eq!(pending["unbounded_active"], false);
        assert_eq!(num(&pending["reserved"]), 7.5);
        assert_eq!(num(&pending["available"]), 3.5);
        assert_eq!(num(&pending["gift_available"]), 4.);
        c.execute(
            "UPDATE wallet_holds SET state='held',released_at=1 WHERE id=1",
            [],
        )?;
        let released = funds(&c, 1)?;
        assert_eq!(released["unbounded_active"], false);
        assert_eq!(num(&released["reserved"]), 5.5);
        assert_eq!(num(&released["gift_available"]), 5.);
        c.execute(
            "UPDATE wallet_holds SET payload=? WHERE id=2",
            [json!({"actual_cost":9.}).to_string()],
        )?;
        let short = funds(&c, 1)?;
        assert_eq!(num(&short["reservation_shortfall"]), 1.);
        assert_eq!(num(&short["gift_available"]), 0.);
        assert_eq!(num(&short["debt"]), 0.);
        c.execute("UPDATE wallet_holds SET state='settled',released_at=1", [])?;
        write(&c, |tx| {
            credit(tx, 1, -11., "usage", "overrun", json!({}))?;
            Ok(())
        })?;
        let owed = funds(&c, 1)?;
        assert_eq!(num(&owed["balance"]), 4.);
        assert_eq!(num(&owed["debt"]), 1.);
        assert_eq!(num(&owed["gift_available"]), 0.);
        let accounts = one(&c, ACCOUNT_BALANCES, [])?;
        assert_eq!(num(&accounts["debt"]), 1.);
        Ok(())
    }

    #[test]
    fn group_quota_excludes_subscription_holds_and_preserves_legacy_usage() -> Result<()> {
        let c = Connection::open_in_memory()?;
        c.execute_batch(include_str!("schema.sql"))?;
        c.execute_batch(
            "INSERT INTO customer_subscriptions(id,user_id,family) VALUES(1,1,'basic');
             INSERT INTO usage_logs(user_id,created_at,input_tokens,output_tokens,pricing_snapshot,billing_mode)
             VALUES(1,unixepoch(),2,3,NULL,'token'),(1,unixepoch(),1,2,'{','token'),
                   (1,unixepoch(),5,4,'{}','unmetered'),
                   (1,unixepoch(),7,6,'{\"subscription\":{\"source\":\"overage\"}}','token');
             INSERT INTO wallet_holds(id,user_id,request_id,model,policy,quote,created_at,input_estimate,
                 output_limit,units,estimate,reserved,gift_reserved,key_reserved,state)
             VALUES(1,1,'plan','m','subscription','{}',unixepoch(),1,1,1,0,0,0,0,'held'),
                   (2,1,'extra','m','balance','{}',unixepoch(),1,1,1,0,0,0,0,'pending'),
                   (3,1,'regular','m','quota','{}',unixepoch(),1,1,1,0,0,0,0,'held');
             INSERT INTO subscription_usage(hold_id,subscription_id,period_id,version_id,source)
             VALUES(1,1,1,1,'subscription'),(2,1,1,1,'overage');",
        )?;
        for (unit, used, held) in [("tokens", 8, 2), ("requests", 2, 1)] {
            assert_eq!(quota_usage(&c, 1, 0, unit)?, used);
            let mut owner = Identity {
                uid: 1,
                kid: 0,
                group: json!({"billing_policy":"quota","limit_unit":unit,"daily_limit":used+held+1}),
                key: Value::Null,
                limit: 0,
                rpm: 0,
                team: Value::Null,
                plan: Value::Null,
            };
            let usage = Usage {
                input: 1,
                output: 4,
                units: 2,
                ..Default::default()
            };
            if unit == "tokens" {
                assert_eq!(
                    owner.check_quota(&c, &usage).unwrap_err().0,
                    StatusCode::TOO_MANY_REQUESTS
                );
                owner.group["daily_limit"] = json!(used + held + 5);
            }
            owner.check_quota(&c, &usage)?;
            owner.group["daily_limit"] = json!(used + held);
            assert_eq!(
                owner.check_quota(&c, &Usage::default()).unwrap_err().0,
                StatusCode::TOO_MANY_REQUESTS
            );
        }
        Ok(())
    }

    fn injected_fixture(account: i64) -> (Ticket, Outcome) {
        let ticket = Ticket {
            id: 1,
            meter_id: "fixture".into(),
            uid: 1,
            kid: 1,
            rid: "injected".into(),
            price: json!({"billing_mode":"per_request","per_request_price":2}),
            group: json!({"billing_policy":"balance","rate_multiplier":1.5}),
            model: "model".into(),
            input: 0,
            units: 1,
            stream: false,
            ip: std::net::Ipv4Addr::LOCALHOST.into(),
            team: Value::Null,
            subscription: Value::Null,
        };
        let out = Outcome {
            attempts: Vec::new(),
            partial_units: 0,
            reason: "done",
            failure_reason: None,
            http_status: None,
            upstream_http_status: None,
            user_agent: String::new(),
            upstream_endpoint: None,
            upstream_request_id: None,
            channel: "demo".into(),
            account,
            injected: true,
            multiplier: Some(2.),
            elapsed: 10,
            first: None,
            usage: Value::Null,
            output: String::new(),
        };
        (ticket, out)
    }

    #[tokio::test]
    async fn release_before_dispatch_only_releases_the_unused_booking_once() -> Result<()> {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("site.db");
        let mut db = Db::open(&path, "free")?;
        let journal = Journal::open(&path)?;
        let (ticket, _) = injected_fixture(1);
        let quote = json!({"meter_id":ticket.meter_id,"journal_id":journal.id,
            "rescue_id":journal.rescue_id})
        .to_string();
        db.run(move |c| {
            c.execute_batch(
                "INSERT INTO users(email,password_hash,aff_code) VALUES('a@example.org','mock','test');
                 INSERT INTO api_keys(user_id,key) VALUES(1,'mock-key');",
            )?;
            c.execute(
                "INSERT INTO wallet_holds(user_id,key_id,request_id,model,policy,quote,created_at,
                 units,estimate,reserved,gift_reserved,key_reserved,state)
                 VALUES(1,1,'injected','model','balance',?,1,1,3,3,0,3,'held')",
                [quote],
            )?;
            Ok(())
        })
        .await?;
        let anonymous = Ticket {
            uid: 0,
            ..ticket.clone()
        };
        anonymous.release_before_dispatch(&db).await?;
        let other = dir.path().join("other.db");
        for (main, rescue) in [(&other, &path), (&path, &other)] {
            db.meters = Some(Journal::open_pair(main, rescue)?);
            assert_eq!(
                ticket.release_before_dispatch(&db).await.unwrap_err().0,
                StatusCode::CONFLICT
            );
        }
        db.meters = Some(journal.clone());
        for stale in [
            Ticket {
                meter_id: "other".into(),
                ..ticket.clone()
            },
            Ticket {
                rid: "other".into(),
                ..ticket.clone()
            },
            Ticket {
                kid: 0,
                ..ticket.clone()
            },
            Ticket {
                uid: 2,
                ..ticket.clone()
            },
        ] {
            assert_eq!(
                stale.release_before_dispatch(&db).await.unwrap_err().0,
                StatusCode::CONFLICT
            );
        }
        let staged = journal.stage(&ticket, "{}".into());
        staged.retrying();
        assert_eq!(
            ticket.release_before_dispatch(&db).await.unwrap_err().0,
            StatusCode::CONFLICT
        );
        staged.confirm();
        for change in [
            "UPDATE wallet_holds SET quote=json_set(quote,'$.meter_missing',1)",
            "UPDATE wallet_holds SET quote=json_remove(quote,'$.meter_missing'),payload='{}'",
            "UPDATE wallet_holds SET payload=NULL,released_at=1",
            "UPDATE wallet_holds SET released_at=NULL,state='pending'",
            "UPDATE wallet_holds SET state='released',released_at=1,released=reserved,release_reason='restart'",
        ] {
            db.run(move |c| c.execute(change, [])).await?;
            assert_eq!(
                ticket.release_before_dispatch(&db).await.unwrap_err().0,
                StatusCode::CONFLICT
            );
        }
        db.run(|c| {
            c.execute("UPDATE wallet_holds SET state='held',released_at=NULL,released=0,release_reason=NULL", [])?;
            assert_eq!(num(&funds(c, 1)?["reserved"]), 3.);
            Ok(())
        }).await?;
        let (a, b) = tokio::join!(
            ticket.release_before_dispatch(&db),
            ticket.release_before_dispatch(&db)
        );
        a?;
        b?;
        db.run(|c| {
            assert!(request_exists(c, 1, "injected")?);
            assert_eq!(num(&funds(c, 1)?["reserved"]), 0.);
            let h = one(c, "SELECT * FROM wallet_holds WHERE id=1", [])?;
            assert_eq!(h["state"], "released");
            assert_eq!(h["release_reason"], "no_usage");
            assert_eq!(h["released"], h["reserved"]);
            assert!(h["released_at"].is_i64() && h["settled_at"].is_null());
            assert_eq!(scalar(c, "SELECT count(*) FROM usage_logs", [])?, 0);
            assert_eq!(scalar(c, "SELECT count(*) FROM credit_ledger", [])?, 0);
            assert_eq!(
                scalar(
                    c,
                    "SELECT count(*) FROM api_keys WHERE used_quota=0 AND last_used_at=0",
                    []
                )?,
                1
            );
            Ok(())
        })
        .await
    }

    #[tokio::test]
    async fn meter_journal_reopens_before_release_and_deduplicates_a_lost_ack() -> Result<()> {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("site.db");
        let db = Db::open(&path, "free")?;
        let (ticket, out) = injected_fixture(1);
        let journal = Journal::open(&path)?;
        let quote = json!({"meter_id":ticket.meter_id,"journal_id":journal.id}).to_string();
        db.run(move |c| {
            c.execute_batch("INSERT INTO users(email,password_hash,aff_code) VALUES('a@example.org','mock','test');
                INSERT INTO api_keys(user_id,key) VALUES(1,'mock-key');")?;
            c.execute("INSERT INTO wallet_holds(user_id,key_id,request_id,model,policy,quote,created_at,
                units,estimate,reserved,gift_reserved,key_reserved,state)
                VALUES(1,1,'injected','model','balance',?,1,1,1,1,0,1,'held')",[quote])?;
            write(c,|tx|credit(tx,1,1.,"admin","fixture",json!({})))
        }).await?;
        let usage = ticket.meter(out)?;
        let delivery = journal.stage(&ticket, usage.to_string());
        delivery.retrying();
        let retrying = journal.clone();
        db.run(move |c| {
            assert!(retrying.ensure_ready(1).is_err());
            retrying.ensure_ready(2)?;
            retrying.recover(c)?;
            assert_eq!(
                scalar(
                    c,
                    "SELECT count(*) FROM wallet_holds WHERE state='held'",
                    []
                )?,
                1
            );
            Ok(())
        })
        .await?;
        // Simulate a process exiting before the primary callback could run.
        drop(delivery);
        drop(journal);
        let wrong = Journal::open(&dir.path().join("other.db"))?;
        db.run(move |c| {
            assert!(wrong.release_interrupted(c).is_err());
            assert_eq!(
                scalar(
                    c,
                    "SELECT count(*) FROM wallet_holds WHERE state='held'",
                    []
                )?,
                1
            );
            Ok(())
        })
        .await?;
        let first = Journal::open(&path)?;
        let original = ticket.clone();
        db.run(move |c| {
            assert!(first.waiting_for(1));
            // The primary committed, but the process died before local ACK.
            assert_eq!(original.persist_pending(c, &usage.to_string())?, 1);
            assert_eq!(original.finish_pending(c, usage)?, 3.);
            Ok(())
        })
        .await?;
        let reopened = Journal::open(&path)?;
        db.run(move |c| {
            reopened.release_interrupted(c)?;
            assert!(!reopened.needs_recovery());
            assert_eq!(scalar(c, "SELECT count(*) FROM usage_logs", [])?, 1);
            assert_eq!(
                scalar(
                    c,
                    "SELECT count(*) FROM credit_ledger WHERE reason='usage'",
                    []
                )?,
                1
            );
            assert_eq!(num(&funds(c, 1)?["debt"]), 2.);
            assert_eq!(
                scalar(
                    c,
                    "SELECT count(*) FROM api_keys WHERE id=1 AND used_quota=3",
                    []
                )?,
                1
            );
            Ok(())
        })
        .await?;
        assert!(!Journal::open(&path)?.needs_recovery());
        Ok(())
    }

    #[tokio::test]
    async fn meter_journal_repairs_an_unsaved_delivery_before_primary_returns() -> Result<()> {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("site.db");
        let journal = Journal::open(&path)?;
        let fault = rusqlite::Connection::open(dir.path().join("site.db.meter.sqlite3"))?;
        let rescue = rusqlite::Connection::open(dir.path().join("site.db.meter-rescue.sqlite3"))?;
        rescue.execute_batch(
            "CREATE TRIGGER unavailable BEFORE INSERT ON deliveries
            BEGIN SELECT RAISE(ABORT,'simulated emergency outage'); END;",
        )?;
        fault.execute_batch(
            "CREATE TRIGGER unavailable BEFORE INSERT ON deliveries
            BEGIN SELECT RAISE(ABORT,'simulated local outage'); END;",
        )?;
        let (ticket, out) = injected_fixture(1);
        let usage = ticket.meter(out)?.to_string();
        // An immediate primary success must not mask a persistent loss
        // of local durability.
        journal.stage(&ticket, usage.clone()).confirm();
        assert!(journal.repair().is_err());
        assert!(journal.ensure_ready(2).is_err());
        let delivery = journal.stage(&ticket, usage.clone());
        assert!(journal.ensure_ready(2).is_err());
        assert!(journal.repair().is_err());
        fault.execute_batch("DROP TRIGGER unavailable")?;
        journal.repair()?;
        assert_eq!(
            fault.query_row("SELECT payload FROM deliveries WHERE hold=1", [], |r| {
                r.get::<_, String>(0)
            })?,
            usage
        );
        drop(delivery);
        drop(journal);
        let recovered = Journal::open(&path)?;
        assert!(recovered.ensure_ready(1).is_err());
        recovered.ensure_ready(2)
    }

    #[tokio::test]
    async fn slow_meter_ack_does_not_block_a_new_booking() -> Result<()> {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("ack.db");
        let mut db = Db::open(&path, "free")?;
        let journal = Journal::open(&path)?;
        db.meters = Some(journal.clone());
        let (ticket, out) = injected_fixture(11);
        let primary = Connection::open(&path)?;
        primary.execute_batch(
            "INSERT INTO users(email,password_hash,aff_code) VALUES('ack@example.org','mock','test');
             INSERT INTO api_keys(user_id,key) VALUES(1,'mock-key');
             INSERT INTO wallet_holds(user_id,key_id,request_id,model,policy,quote,created_at,
                 units,estimate,reserved,gift_reserved,key_reserved,state)
             VALUES(1,1,'injected','model','balance','{}',1,1,3,3,0,3,'held');",
        )?;
        primary.execute(
            "UPDATE wallet_holds SET quote=json_object('meter_id','fixture','journal_id',?)",
            [&journal.id],
        )?;
        write(&primary, |tx| {
            credit(tx, 1, 20., "admin", "fixture", json!({}))
        })?;
        let local = Connection::open(dir.path().join("ack.db.meter.sqlite3"))?;
        // Stop the primary until the receipt is durable, then stall only
        // the local DELETE. The next primary reservation must still run.
        primary.execute_batch("BEGIN IMMEDIATE")?;
        let writer = db.clone();
        let job = tokio::spawn(async move { ticket.settle(&writer, &journal, out, None).await });
        async fn wait_for(c: &Connection, sql: &str) -> Result<()> {
            tokio::time::timeout(std::time::Duration::from_secs(4), async {
                while scalar(c, sql, [])? == 0 {
                    tokio::time::sleep(std::time::Duration::from_millis(5)).await;
                }
                Ok::<_, Error>(())
            })
            .await
            .unwrap()
        }
        wait_for(&local, "SELECT count(*) FROM deliveries").await?;
        local.execute_batch("BEGIN IMMEDIATE")?;
        primary.execute_batch("COMMIT")?;
        wait_for(
            &primary,
            "SELECT count(*) FROM wallet_holds WHERE state='settled'",
        )
        .await?;
        let next = db
            .reserve(|c| {
                scalar(
                    c,
                    "SELECT count(*) FROM credit_ledger WHERE reason='usage'",
                    [],
                )
            })
            .await;
        assert!(!job.is_finished());
        local.execute_batch("COMMIT")?;
        assert_eq!(job.await.unwrap()?, 3.);
        assert_eq!(next?, 1);
        assert_eq!(scalar(&local, "SELECT count(*) FROM deliveries", [])?, 0);
        Ok(())
    }

    #[tokio::test]
    async fn pending_write_retries_once_with_the_same_meter() -> Result<()> {
        let dir = tempfile::tempdir().unwrap();
        let mut db = Db::open(&dir.path().join("pending.db"), "free")?;
        let journal = Journal::open(&dir.path().join("pending.db"))?;
        db.meters = Some(journal.clone());
        db.run(|c| {
            // SQLite FAIL retains preceding trigger statements. Record each
            // attempt, fail the first write for hold 1 and every write for 2.
            // Holds 3 and 4 simulate a lost acknowledgement after persistence,
            // respectively with the original payload and a conflicting one.
            c.execute_batch(
                "INSERT INTO users(email,password_hash,aff_code) VALUES('test@example.org','mock','test');
                 INSERT INTO api_keys(user_id,key) VALUES(1,'mock-key');
                 INSERT INTO wallet_holds(user_id,key_id,request_id,model,policy,quote,created_at,
                     units,estimate,reserved,gift_reserved,key_reserved,state)
                 VALUES(1,1,'injected','model','balance','{}',1,1,3,3,0,3,'held'),
                       (1,1,'unavailable','model','balance','{}',1,1,3,3,0,3,'held'),
                       (1,1,'ack-lost','model','balance','{}',1,1,3,3,0,3,'held'),
                       (1,1,'conflict','model','balance','{}',1,1,3,3,0,3,'held');
                 UPDATE wallet_holds SET quote=json_object('meter_id','fixture-' || id);
                 CREATE TABLE attempted_meters(hold_id INTEGER, payload TEXT);
                 CREATE TRIGGER fail_meter BEFORE UPDATE OF state ON wallet_holds
                 WHEN NEW.state='pending' BEGIN
                     INSERT INTO attempted_meters VALUES(NEW.id,NEW.payload);
                     SELECT CASE WHEN NEW.id=2 OR (SELECT count(*) FROM attempted_meters)=1
                         THEN RAISE(FAIL,'simulated handoff failure') END;
                 END;
                 CREATE TRIGGER lose_ack AFTER UPDATE OF state ON wallet_holds
                 WHEN NEW.state='pending' AND NEW.id IN (3,4) BEGIN
                     UPDATE wallet_holds SET payload='{}' WHERE id=NEW.id AND NEW.id=4;
                     SELECT RAISE(FAIL,'simulated lost acknowledgement');
                 END;",
            )?;
            c.execute("UPDATE wallet_holds SET quote=json_set(quote,'$.journal_id',?)",
                [&c.meters().unwrap().id])?;
            write(c, |tx| credit(tx, 1, 20., "admin", "fixture", json!({})))
        })
        .await?;
        for (id, rid) in [
            (1, "injected"),
            (2, "unavailable"),
            (3, "ack-lost"),
            (4, "conflict"),
        ] {
            let (mut ticket, out) = injected_fixture(11);
            ticket.id = id;
            ticket.meter_id = format!("fixture-{id}");
            ticket.rid = rid.into();
            let result = ticket.settle(&db, &journal, out, None).await;
            if id == 1 {
                journal.ensure_ready(1)?;
            }
            if id == 1 || id == 3 {
                assert_eq!(result?, 3.);
            } else {
                assert!(result.is_err());
            }
        }
        db.run(|c| {
            for id in 1..=4 {
                let attempts = one(
                    c,
                    "SELECT count(*) attempts,count(DISTINCT payload) meters
                     FROM attempted_meters WHERE hold_id=?",
                    [id],
                )?;
                assert_eq!(attempts["attempts"], if id <= 2 { 2 } else { 1 });
                assert_eq!(attempts["meters"], 1);
            }
            assert_eq!(scalar(c, "SELECT count(*) FROM usage_logs", [])?, 2);
            assert_eq!(scalar(c, "SELECT count(*) FROM credit_ledger WHERE reason='usage'", [])?, 2);
            assert_eq!(scalar(c, "SELECT count(*) FROM api_keys WHERE used_quota=6", [])?, 1);
            assert_eq!(
                scalar(c, "SELECT count(*) FROM wallet_holds WHERE id IN (1,3) AND state='settled' AND paid=3", [])?,
                2
            );
            let failed = one(c, "SELECT state,payload FROM wallet_holds WHERE id=2", [])?;
            assert_eq!(failed["state"], "held");
            assert!(failed["payload"].is_null());
            let conflict = one(c, "SELECT state,payload FROM wallet_holds WHERE id=4", [])?;
            assert_eq!(conflict["state"], "pending");
            assert_eq!(conflict["payload"], "{}");
            // A plausible but conflicting amount must not bypass the
            // journal check via manual or scheduled primary recovery.
            c.execute("UPDATE wallet_holds SET payload=(
                SELECT json_set(payload,'$.actual_cost',0.03) FROM attempted_meters WHERE hold_id=4
            ) WHERE id=4", [])?;
            let h = one(c, "SELECT * FROM wallet_holds WHERE id=4", [])?;
            validate_meter(&h, &decode(&h["quote"], Value::Null), &decode(&h["payload"], Value::Null))?;
            for actor in [0,1] {
                assert_eq!(retry(c,4,actor).unwrap_err().0, StatusCode::CONFLICT);
            }
            assert_eq!(scalar(c, "SELECT count(*) FROM usage_logs", [])?, 2);
            Ok(())
        })
        .await
    }

    #[tokio::test]
    async fn recovering_injected_usage_bills_once_without_touching_inventory() -> Result<()> {
        const ID: i64 = (1 << 53) + 1;
        let c = match std::env::var("BITAPI_PG_TEST_URL") {
            Ok(url) => {
                let target = crate::test_postgres::test_database(&url).await;
                let c = Connection::postgres(target.as_str())?;
                crate::storage::schema::create(&c)?;
                c
            }
            Err(_) => {
                let c = Connection::open_in_memory()?;
                crate::storage::schema::create_sqlite_core(&c)?;
                c
            }
        };
        c.execute_batch(
            "INSERT INTO users(email,password_hash,aff_code) VALUES('test@example.org','mock','test');
             INSERT INTO api_keys(user_id,key) VALUES(1,'mock-key');",
        )?;
        write(&c, |tx| {
            credit(tx, 1, 10., "admin", "test-credit", json!({}))
        })?;
        for id in [0, ID] {
            c.execute(
                "INSERT INTO accounts(id,channel,identity,last_used_at) VALUES(?,'demo',?,77)",
                params![id, format!("stored-{id}")],
            )?;
        }
        let (ticket, out) = injected_fixture(ID);
        let log = ticket.meter(out)?;
        assert_eq!(log.get("upstream_account_id"), Some(&Value::Null));
        c.execute(
            "INSERT INTO wallet_holds(user_id,key_id,request_id,model,policy,quote,created_at,
                units,estimate,reserved,gift_reserved,key_reserved,state)
             VALUES(1,1,'injected','model','balance','{\"meter_id\":\"fixture\"}',1,1,3,3,0,3,'held')",
            [],
        )?;
        assert_eq!(ticket.persist_pending(&c, &log.to_string())?, 1);
        let settled = retry(&c, ticket.id, 1)?;
        // Force the winner to be recovery: the original worker resumes with
        // its in-memory meter only after the retry transaction has committed.
        let paid = ticket.finish_pending(&c, log.clone())?;
        assert_eq!(paid, 3.);
        assert_eq!(
            scalar(&c, "SELECT recovered_by FROM wallet_holds WHERE id=1", [])?,
            1
        );
        assert_eq!(retry(&c, ticket.id, 1)?, settled);
        assert_eq!(scalar(&c, "SELECT count(*) FROM usage_logs", [])?, 1);
        let row = one(&c, "SELECT * FROM usage_logs", [])?;
        assert_eq!(row["channel"], "demo");
        assert_eq!(row["upstream_account_id"], Value::Null);
        let snap = decode(&row["pricing_snapshot"], Value::Null);
        assert_eq!(snap["injected_account_id"], ID.to_string());
        assert_eq!(num(&row["actual_cost"]), 3.);
        assert_eq!(num(&row["account_cost"]), 4.);
        let accounts = [0, ID].map(|id| json!({"id":id,"quota_limit":4}));
        for account in &accounts {
            assert!(!pool::over_limit(&c, account)?);
        }
        assert_eq!(
            pool::injected_over_limits(&c, "demo", accounts.iter(), now())?,
            [1].into_iter().collect()
        );
        assert_eq!(
            scalar(
                &c,
                "SELECT count(*) FROM accounts WHERE last_used_at=77",
                []
            )?,
            2
        );
        assert_eq!(
            scalar(
                &c,
                "SELECT count(*) FROM credit_ledger WHERE reason='usage' AND amount=-3",
                []
            )?,
            1
        );
        assert_eq!(
            scalar(&c, "SELECT count(*) FROM api_keys WHERE used_quota=3", [])?,
            1
        );
        // A legacy placeholder, a real zero and a blank marker on inventory
        // must remain distinguishable when replaying pending events.
        for (rid, aid, marker, expected) in [
            ("placeholder", 0, Some(i64::MIN.to_string()), Value::Null),
            ("blank", ID, Some(" \u{feff}\u{3000}".to_owned()), json!(ID)),
            ("zero", 0, None, json!(0)),
        ] {
            let mut event = log.clone();
            event["upstream_account_id"] = json!(aid);
            let snap = &mut event["pricing_snapshot"];
            snap["request_id"] = json!(rid);
            snap["ledger_key"] = json!(format!("usage-v2:1:{rid}"));
            if let Some(value) = marker {
                snap["injected_account_id"] = json!(value);
            } else {
                snap.as_object_mut().unwrap().remove("injected_account_id");
            }
            c.execute(
                "INSERT INTO wallet_holds(user_id,key_id,request_id,model,policy,quote,created_at,
                    units,estimate,reserved,gift_reserved,key_reserved,state,payload)
                 VALUES(1,1,?,'model','balance','{}',1,1,3,3,0,3,'pending',?)",
                params![rid, event.to_string()],
            )?;
            let hold = c.last_insert_rowid();
            let receipt = retry(&c, hold, 1)?;
            assert_eq!(retry(&c, hold, 1)?, receipt);
            let usage = one(
                &c,
                "SELECT upstream_account_id FROM usage_logs WHERE id=?",
                [int(&receipt["usage_id"])],
            )?;
            assert_eq!(usage["upstream_account_id"], expected);
            assert_eq!(
                scalar(&c, "SELECT last_used_at FROM accounts WHERE id=?", [aid])? != 77,
                expected.is_number()
            );
        }
        assert_eq!(scalar(&c, "SELECT count(*) FROM usage_logs", [])?, 4);
        assert_eq!(
            scalar(
                &c,
                "SELECT count(*) FROM credit_ledger WHERE reason='usage' AND amount=-3",
                []
            )?,
            4
        );
        assert_eq!(
            scalar(&c, "SELECT count(*) FROM api_keys WHERE used_quota=12", [])?,
            1
        );
        Ok(())
    }

    #[test]
    fn recovery_moves_past_bad_events_and_backs_off_per_database() -> Result<()> {
        let c = Connection::open_in_memory()?;
        c.execute_batch(include_str!("schema.sql"))?;
        for id in 1..=33 {
            c.execute("INSERT INTO wallet_holds(user_id,request_id,model,policy,quote,created_at,units,estimate,reserved,gift_reserved,key_reserved,state,payload)
                VALUES(1,?,'demo','balance','{}',1,1,0,0,0,0,'pending','{}')", [format!("bad-{id}")])?;
        }
        let mut queue = PendingRecovery::default();
        queue.run(&c, 100)?;
        assert_eq!(queue.failures.len(), 32);
        assert_eq!(queue.failures[&1], (400, 100));
        queue.run(&c, 160)?;
        assert_eq!(queue.failures[&33], (460, 160));
        queue.run(&c, 220)?;
        assert_eq!(queue.failures[&1], (400, 100));
        queue.run(&c, 280)?;
        queue.run(&c, 400)?;
        assert_eq!(queue.failures[&1], (700, 100));
        assert_eq!(
            scalar(
                &c,
                "SELECT count(*) FROM wallet_holds WHERE state='pending'",
                []
            )?,
            33
        );
        assert_eq!(scalar(&c, "SELECT count(*) FROM credit_ledger", [])?, 0);
        Ok(())
    }

    #[test]
    fn responses_estimate_skips_only_inline_media_bytes() {
        let encoded = "YWFh".repeat(1024);
        let body = json!({"input":[
            {"role":"user","content":[
                {"type":"input_text","text":"data:image/png;base64,keep this"},
                {"type":"input_image","image_url":format!("data:image/png;base64,{encoded}")},
                {"type":"input_image","image_url":"https://test.invalid/a,b.png"},
                {"type":"input_file","filename":"doc.pdf","file_data":encoded}
            ]},
            {"type":"function_call","arguments":encoded},
            {"type":"function_call_output","output":[
                {"type":"input_file","file_data":format!("data:application/pdf;base64,{encoded}")},
                {"type":"input_audio","input_audio":{"format":"wav","data":encoded}}
            ]}
        ]});
        let mut expected = body["input"].clone();
        expected[0]["content"][1]["image_url"] = json!("data:image/png;base64");
        expected[0]["content"][3]["file_data"] = json!("");
        expected[2]["output"][0]["file_data"] = json!("data:application/pdf;base64");
        expected[2]["output"][1]["input_audio"]["data"] = json!("");
        assert_eq!(
            responses_input_for_estimate(&body["input"]),
            expected.to_string()
        );
        assert_eq!(estimate_input(&body), tokens(&expected.to_string()));
        assert_eq!(estimate_input(&json!({"input":[[1,2],[3]]})), 3);
    }

    #[test]
    fn mixed_message_parts_count_raw_strings_and_text_blocks_once() {
        let body = json!({"messages":[
            {"role":"system","content":"instructions"},
            {"role":"user","content":[
                "first part",
                {"type":"text","text":"second part"},
                {"type":"image_url","image_url":{"url":"data:image/png;base64,AA=="}},
                "last part"
            ]}
        ]});
        assert_eq!(
            estimate_input(&body),
            tokens("instructions\nfirst part\nsecond part\nlast part")
        );
    }

    #[test]
    fn legacy_function_schema_choice_and_history_are_estimated_once() {
        let functions = json!([{"name":"lookup","parameters":{"type":"object"}}]);
        let choice = json!({"name":"lookup"});
        let history = json!({"name":"lookup","arguments":r#"{"id":42}"#});
        let body = json!({
            "messages":[
                {"role":"user","content":"ask"},
                {"role":"assistant","content":null,"function_call":history},
                {"role":"function","name":"lookup","content":"ok"}
            ],
            "functions":functions,
            "function_call":choice
        });
        assert_eq!(
            estimate_input(&body),
            tokens(&format!("ask\nok\n{history}\n{functions}\n{choice}"))
        );
    }

    #[test]
    fn final_override_cap_is_reserved() {
        let mut body = json!({"model":"m","messages":[{"role":"user","content":"hi"}]});
        crate::channels::apply_param_override(&mut body, &json!({"max_output_tokens":2048}));
        assert_eq!(output_limit(&body).unwrap(), Some(2048));
        assert!(estimate_input(&body) >= 0);
    }

    #[test]
    fn output_limit_accepts_final_aliases() {
        assert_eq!(output_limit(&json!({"max_tokens":128})).unwrap(), Some(128));
        assert_eq!(output_limit(&json!({})).unwrap(), None);
    }
}
