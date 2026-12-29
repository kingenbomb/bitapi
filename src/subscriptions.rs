//! Subscription coverage is decided inside the same write transaction as the wallet hold.
use crate::storage::Connection;
use crate::{db::*, *};
use rusqlite::params;
use time::{Date, Month, OffsetDateTime, UtcOffset};

pub(super) const CURRENT:&str="SELECT s.id,s.user_id,s.family,s.auto_renew,s.overage,s.current_period,
    p.starts_at,p.ends_at,p.origin,p.paid,p.anchor,p.version_id,v.spec,v.name,v.code
    FROM customer_subscriptions s JOIN subscription_periods p ON p.id=s.current_period AND p.subscription_id=s.id
    JOIN sales_versions v ON v.id=p.version_id";

fn local(t: i64) -> Result<OffsetDateTime> {
    OffsetDateTime::from_unix_timestamp(t)
        .ok()
        .and_then(|dt| dt.checked_to_offset(UtcOffset::from_hms(8, 0, 0).unwrap()))
        .ok_or_else(|| Error::conflict("订阅日期超出范围"))
}
pub(super) fn boundary(anchor: i64, months: i64) -> Result<i64> {
    let dt = local(anchor)?;
    let idx = i64::from(dt.year()) * 12 + i64::from(dt.month() as u8) - 1 + months;
    if !(0..120000).contains(&idx) {
        return Err(Error::conflict("订阅日期超出范围"));
    }
    let year = (idx / 12) as i32;
    let month = Month::try_from((idx % 12 + 1) as u8).unwrap();
    let day = dt.day().min(month.length(year));
    let date = Date::from_calendar_date(year, month, day).map_err(|_| Error::bad("无效的日期"))?;
    Ok(dt.replace_date(date).unix_timestamp())
}
fn months(anchor: i64, at: i64) -> Result<i64> {
    let (a, b) = (local(anchor)?, local(at)?);
    let n = i64::from(b.year() - a.year()) * 12 + i64::from(b.month() as u8)
        - i64::from(a.month() as u8);
    Ok(n - i64::from(boundary(anchor, n)? > at))
}
fn decode_sub(mut sub: Value, at: i64) -> Result<Value> {
    if sub.is_null() {
        return Err(Error::conflict("未找到本人订阅"));
    }
    sub["spec"] = decode(&sub["spec"], Value::Null);
    if !sub["spec"]["rates"].is_object() {
        return Err(Error::conflict("套餐计价版本不可用"));
    }
    sub["state"] = json!(if at < int(&sub["starts_at"]) {
        "scheduled"
    } else if at < int(&sub["ends_at"]) {
        "active"
    } else {
        "expired"
    });
    Ok(sub)
}
pub(super) fn current(c: &Connection, uid: i64, id: i64, at: i64) -> Result<Value> {
    decode_sub(
        one(
            c,
            &format!("{CURRENT} WHERE s.id=? AND s.user_id=?"),
            params![id, uid],
        )?,
        at,
    )
}
pub(super) fn vacant(
    c: &Connection,
    uid: i64,
    family: &str,
    start: i64,
    end: i64,
    except: Option<i64>,
) -> Result<()> {
    if scalar(c,"SELECT EXISTS(SELECT 1 FROM customer_subscriptions s JOIN subscription_periods p ON s.current_period=p.id
        WHERE s.user_id=? AND s.family=? AND s.id IS NOT ? AND p.starts_at<? AND p.ends_at>?)",params![uid,family,except,end,start])?!=0{
        return Err(Error::conflict("同系列订阅的有效期重叠"))
    }
    Ok(())
}
fn windows(c: &Connection, sub: &Value, at: i64) -> Result<Vec<Value>> {
    let anchor = int(&sub["anchor"]);
    let t = at.min(int(&sub["ends_at"]) - 1).max(anchor);
    let month = months(anchor, t)?;
    let week = anchor + (t - anchor) / 604800 * 604800;
    let month_start = boundary(anchor, month)?;
    let totals=one(c,concat!("WITH items AS (
        SELECT h.state,h.created_at,",wallet::held_amount_sql!("h.estimate")," estimate,h.released_at,max(0,u.charge-coalesce(a.amount,0)) charge
        FROM subscription_usage u JOIN wallet_holds h ON h.id=u.hold_id
        LEFT JOIN usage_adjustments a ON a.hold_id=u.hold_id JOIN subscription_periods p ON p.id=u.period_id
        WHERE u.subscription_id=?1 AND u.source='subscription' AND p.anchor=?2 AND p.version_id=?3 AND
            (h.state IN ('held','pending') OR (h.state='settled' AND h.created_at>=?4)))
        SELECT sum(estimate) FILTER (WHERE state IN ('held','pending') AND released_at IS NULL) held,
            sum(charge) FILTER (WHERE state='settled' AND created_at>?5) five_hour,
            sum(charge) FILTER (WHERE state='settled' AND created_at>=?6) seven_day,
            sum(charge) FILTER (WHERE state='settled' AND created_at>=?7) monthly,
            min(created_at+18000) FILTER (WHERE state='settled' AND created_at>?5 AND charge>0) next_reset FROM items"),
        params![int(&sub["id"]),anchor,int(&sub["version_id"]),month_start.min(week).min(t-18000),t-18000,week,month_start])?;
    let held = num(&totals["held"]);
    let mut out = Vec::new();
    for (k, reset) in [
        ("five_hour", totals["next_reset"].clone()),
        ("seven_day", json!(week + 604800)),
        ("monthly", json!(boundary(anchor, month + 1)?)),
    ] {
        let used = num(&totals[k]);
        let limit = num(&sub["spec"][k]);
        out.push(json!({"key":k,"limit":limit,"used":used,"held":held,"remaining":(limit-held-used).max(0.),"resets_at":reset}));
    }
    Ok(out)
}
pub fn admit(
    c: &Connection,
    sub: &Value,
    team: bool,
    estimate: f64,
    free: bool,
    at: i64,
) -> Result<Value> {
    if sub["state"] != "active" || int(&sub["ends_at"]) <= at {
        return Err(Error::new(
            StatusCode::PAYMENT_REQUIRED,
            "套餐已到期或尚未生效".into(),
        ));
    }
    let enough = free
        || windows(c, sub, at)?
            .iter()
            .all(|w| num(&w["remaining"]) > 0. && num(&w["remaining"]) + 1e-12 >= estimate);
    if !enough && (team || sub["overage"] != 1) {
        return Err(Error::new(
            StatusCode::PAYMENT_REQUIRED,
            "套餐额度不足，未授权超额按量计费".into(),
        ));
    }
    Ok(
        json!({"subscription_id":sub["id"],"period_id":sub["current_period"],"version_id":sub["version_id"],
        "source":if enough{"subscription"}else{"overage"}}),
    )
}
pub fn describe(tx: &Connection, row: Value, at: i64) -> Result<Value> {
    let mut sub = decode_sub(row, at)?;
    let id = int(&sub["id"]);
    sub["windows"] = json!(windows(tx, &sub, at)?);
    sub["periods"]=json!(rows(tx,"SELECT p.*,r.result renewal_result,r.attempted_at,v.name FROM subscription_periods p
            JOIN sales_versions v ON v.id=p.version_id LEFT JOIN subscription_renewals r ON r.period_id=p.id
            WHERE p.subscription_id=? ORDER BY p.id DESC",[id])?);
    sub["records"]=json!(rows(tx,"SELECT u.period_id,u.source,u.charge,a.amount correction,h.request_id,h.model,h.state,h.estimate,h.created_at,h.paid,h.released
            FROM subscription_usage u JOIN wallet_holds h ON u.hold_id=h.id LEFT JOIN usage_adjustments a ON a.hold_id=u.hold_id
            WHERE u.subscription_id=? ORDER BY h.id DESC LIMIT 50",[id])?);
    Ok(sub)
}
pub fn customer(c: &Connection, uid: i64, team: bool) -> Result<Value> {
    let tx = c.unchecked_transaction()?;
    let at = now();
    let mut items = vec![];
    for row in rows(
        &tx,
        &format!("{CURRENT} WHERE s.user_id=? ORDER BY s.id DESC"),
        [uid],
    )? {
        items.push(describe(&tx, row, at)?);
    }
    let channels = payment::channels(&tx, "purchase")?;
    let mut data = json!({"items":items,"products":checkout::catalog(&tx,false)?,"channels":channels,"available":wallet::funds(&tx,uid)?["available"]});
    if team {
        data["recipients"] = json!(checkout::recipients(&tx, uid, at)?);
    }
    tx.commit()?;
    Ok(data)
}
pub fn bind_key(c: &Connection, uid: i64, kid: i64, b: &Value) -> Result<Value> {
    write(c, |tx| {
        let k = one(
            tx,
            "SELECT status,expires_at FROM api_keys WHERE id=? AND user_id=?",
            params![kid, uid],
        )?;
        if k.is_null() {
            return Err(Error::missing());
        }
        if scalar(tx, "SELECT count(*) FROM team_keys WHERE key_id=?", [kid])? > 0 {
            return Err(Error::conflict("团队密钥不能另绑个人套餐"));
        }
        let sid = b
            .get("subscription_id")
            .ok_or_else(|| Error::bad("请指定订阅，解除绑定需明确传入 null"))?;
        if !sid.is_null() {
            let at = now();
            let sub = current(tx, uid, int(sid), at)?;
            if sub["state"] != "active"
                || k["status"] != "active"
                || k["expires_at"] != 0 && int(&k["expires_at"]) <= at
            {
                return Err(Error::conflict("仅可绑定生效中的密钥和订阅"));
            }
            tx.execute("INSERT INTO subscription_keys(key_id,user_id,subscription_id) VALUES(?,?,?) ON CONFLICT(key_id) DO UPDATE SET subscription_id=excluded.subscription_id,user_id=excluded.user_id",params![kid,uid,int(sid)])?;
        } else {
            tx.execute(
                "DELETE FROM subscription_keys WHERE key_id=? AND user_id=?",
                params![kid, uid],
            )?;
        }
        event(tx, uid, "变更密钥计费", &format!("密钥 #{kid}"))?;
        Ok(json!({"subscription_id":sid}))
    })
}
pub fn preferences(c: &Connection, uid: i64, id: i64, b: &Value) -> Result<Value> {
    let auto = b["auto_renew"]
        .as_bool()
        .ok_or_else(|| Error::bad("请选择是否自动续费"))?;
    let over = b["overage"]
        .as_bool()
        .ok_or_else(|| Error::bad("请选择是否按量计费"))?;
    write(c, |tx| {
        let sub = current(tx, uid, id, now())?;
        if sub["state"] == "expired"
            || sub["current_period"] != b["period_id"]
            || auto && b["authorized_price"].as_f64() != sub["spec"]["price"].as_f64()
        {
            return Err(Error::conflict("订阅或授权金额已变化，请刷新后确认"));
        }
        if auto && sub["auto_renew"] != 1 && portal::site(tx)?["features"]["purchases"] != true {
            return Err(Error::conflict("站点暂停续费授权"));
        }
        tx.execute(
            "UPDATE customer_subscriptions SET auto_renew=?,overage=? WHERE id=?",
            params![auto, over, id],
        )?;
        tx.execute("INSERT INTO subscription_preferences(subscription_id,period_id,changed_at,auto_renew,overage,authorized_price) VALUES(?,?,?,?,?,?)",
            params![id,int(&sub["current_period"]),now(),auto,over,auto.then(||num(&b["authorized_price"]))])?;
        Ok(json!({"ok":true}))
    })
}

fn renew(c: &Connection, id: i64, at: i64) -> Result<()> {
    let row = one(
        c,
        &format!(
            "{CURRENT} WHERE s.id=? AND s.auto_renew=1 AND p.ends_at<=? AND NOT EXISTS(
        SELECT 1 FROM subscription_renewals WHERE period_id=p.id)"
        ),
        params![id, at],
    )?;
    if row.is_null() {
        return Ok(());
    }
    let sub = decode_sub(row, at)?;
    let uid = int(&sub["user_id"]);
    let pid = int(&sub["current_period"]);
    let start = int(&sub["ends_at"]);
    let anchor = int(&sub["anchor"]);
    let end = boundary(anchor, months(anchor, start)? + int(&sub["spec"]["months"]))?;
    let price = num(&sub["spec"]["price"]);
    let reason = if portal::site(c)?["features"]["purchases"] != true {
        Some("站点暂停购买和续费")
    } else if scalar(
        c,
        "SELECT count(*) FROM users WHERE id=? AND status='active'",
        [uid],
    )? != 1
    {
        Some("账户不可用")
    } else if at >= end {
        Some("已错过整个续费周期")
    } else if price <= 0. || num(&wallet::funds(c, uid)?["available"]) + 1e-12 < price {
        Some("可用余额不足")
    } else {
        match vacant(c, uid, text(&sub["family"]), start, end, Some(id)) {
            Ok(()) => None,
            Err(Error(StatusCode::CONFLICT, _, _)) => Some("同系列订阅的有效期重叠"),
            Err(e) => return Err(e),
        }
    };
    if let Some(reason) = reason {
        c.execute(
            "INSERT INTO subscription_renewals VALUES(?,?,?,NULL)",
            params![pid, at, reason],
        )?;
        c.execute(
            "UPDATE customer_subscriptions SET auto_renew=0 WHERE id=?",
            [id],
        )?;
        return Ok(());
    }
    let key = format!("subscription-renew:{id}:{pid}");
    let ledger = wallet::credit(
        c,
        uid,
        -price,
        "subscription",
        &key,
        json!({"period_id":pid,"subscription_id":id,"version_id":sub["version_id"]}),
    )?;
    c.execute("INSERT INTO subscription_periods(subscription_id,version_id,anchor,starts_at,ends_at,origin,business_key,paid,ledger_id,created_at)
        VALUES(?,?,?,?,?,'renew',?,?,?,?)",params![id,int(&sub["version_id"]),anchor,start,end,key,price,ledger,at])?;
    let next = c.last_insert_rowid();
    c.execute(
        "UPDATE customer_subscriptions SET current_period=? WHERE id=?",
        params![next, id],
    )?;
    c.execute(
        "INSERT INTO subscription_renewals VALUES(?,?,'completed',?)",
        params![pid, at, next],
    )?;
    Ok(())
}
// Renewal is a separate authorized purchase. A rejected reservation must not
// roll back its result, including a failed renewal that disables auto-renew.
pub(super) fn renew_bound(c: &Connection, uid: i64, kid: i64, plan: &Value, at: i64) -> Result<()> {
    if int(&plan["ends_at"]) > at {
        return Ok(());
    }
    let id = int(&plan["id"]);
    write(c, |tx| {
        // A request can wait for a guard check while the key is rebound or
        // maintenance renews this period. Recheck the original binding first.
        let bound = scalar(
            tx,
            "SELECT EXISTS(SELECT 1 FROM subscription_keys b
                JOIN api_keys k ON k.id=b.key_id AND k.user_id=b.user_id
                JOIN customer_subscriptions s ON s.id=b.subscription_id AND s.user_id=b.user_id
                WHERE b.user_id=? AND b.key_id=? AND b.subscription_id=? AND s.current_period=?
                AND k.status='active' AND (k.expires_at=0 OR k.expires_at>?))",
            params![uid, kid, id, int(&plan["current_period"]), at],
        )?;
        if bound != 0 {
            renew(tx, id, at)?;
        }
        Ok(())
    })
}

pub fn due(c: &Connection) -> Result<()> {
    let at = now();
    for row in rows(
        c,
        "SELECT s.id FROM customer_subscriptions s JOIN subscription_periods p ON p.id=s.current_period WHERE s.user_id>0 AND s.auto_renew=1 AND p.ends_at<=?",
        [at],
    )? {
        if let Err(e) = write(c, |tx| renew(tx, int(&row["id"]), at)) {
            eprintln!("Renewal #{} failed: {}", row["id"], e.0);
        }
    }
    Ok(())
}

// Legacy duration cards change the user's effective group. They are separate from
// the opt-in subscriptions bound to an individual key.
pub fn plans(c: &Connection, u: &Value) -> Result<Value> {
    let mut v = wallet::funds(c, int(&u["id"]))?;
    let mut plans=rows(c,"SELECT id,name,price,duration_hours,notes,billing_policy,rate_multiplier,concurrency_limit,daily_limit,
        weekly_limit,monthly_limit,limit_unit,status FROM groups WHERE listed=1 AND status='active' ORDER BY price,id",[])?;
    let models = keys::priced_models(c)?;
    for plan in &mut plans {
        apply_user_rate(c, plan, int(&u["id"]))?;
        plan["supported_models"] = json!(models(plan)?);
        portal::preserve_large_ids(plan, &["id"]);
    }
    v["plans"] = Value::Array(plans);
    v["base_group"] = one(
        c,
        "SELECT name FROM groups WHERE id=?",
        [u["group_id"].as_i64()],
    )?["name"]
        .clone();
    let plan = one(
        c,
        "SELECT name,id group_id FROM groups WHERE id=?",
        [u["plan_group_id"].as_i64()],
    )?;
    v["current"] = if plan.is_null() {
        Value::Null
    } else {
        let exp = int(&u["plan_expires_at"]);
        json!({"name":plan["name"],"group_id":plan["group_id"],"expires_at":exp,"active":exp==0||exp>now()})
    };
    portal::preserve_large_ids(&mut v["current"], &["group_id"]);
    Ok(v)
}
pub fn purchase(c: &Connection, uid: i64, b: &Value) -> Result<Value> {
    write(c, |tx| {
        if portal::site(tx)?["features"]["purchases"] != true {
            return Err(Error::forbidden("套餐购买已关闭"));
        }
        let gid = portal::record_id(&b["group_id"]).ok_or_else(Error::missing)?;
        let plan = one(
            tx,
            "SELECT name,price,duration_hours FROM groups WHERE id=? AND listed=1 AND status='active'",
            [gid],
        )?;
        if plan.is_null() {
            return Err(Error::missing());
        }
        let u = one(
            tx,
            "SELECT balance,plan_group_id,plan_expires_at FROM users WHERE id=?",
            [uid],
        )?;
        let at = now();
        let price = num(&plan["price"]);
        let hours = int(&plan["duration_hours"]);
        let current = int(&u["plan_expires_at"]);
        let same = u["plan_group_id"] == gid;
        if same && current == 0 {
            return Err(Error::conflict("当前已是永久套餐，无需重复购买"));
        }
        let start = if same { at.max(current) } else { at };
        let mut expiry = if hours <= 0 {
            0
        } else {
            hours
                .checked_mul(3600)
                .and_then(|s| start.checked_add(s))
                .ok_or_else(|| Error::bad("套餐时长无效"))?
        };
        if price > 0. {
            let key = format!("plan:{uid}:{gid}:{at}");
            let paid = scalar(
                tx,
                "SELECT count(*) FROM credit_ledger WHERE user_id=? AND idem_key=?",
                params![uid, key],
            )? > 0;
            if paid && (!same || current <= at) {
                return Err(Error::conflict("原购买已处理，当前套餐已变更，请刷新"));
            }
            if paid {
                expiry = current;
            } else {
                if num(&wallet::funds(tx, uid)?["available"]) + 1e-10 < price {
                    return Err(Error::new(
                        StatusCode::PAYMENT_REQUIRED,
                        "可用余额不足".into(),
                    ));
                }
                wallet::credit(
                    tx,
                    uid,
                    -price,
                    "plan",
                    &key,
                    json!({"group":plan["name"],"hours":hours}),
                )?;
            }
        }
        tx.execute(
            "UPDATE users SET plan_group_id=?,plan_expires_at=? WHERE id=?",
            params![gid, expiry, uid],
        )?;
        let after = one(tx, "SELECT balance FROM users WHERE id=?", [uid])?;
        Ok(json!({"ok":true,"plan":plan["name"],"expires_at":expiry,"balance":after["balance"]}))
    })
}
#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn pending_meter_protects_all_subscription_windows() -> Result<()> {
        let c = Connection::open_in_memory()?;
        c.execute_batch(include_str!("schema.sql"))?;
        let anchor = 1_706_702_400;
        let end = boundary(anchor, 1)?;
        let sub = json!({"id":42,"anchor":anchor,"state":"active","ends_at":end,"version_id":7,
            "current_period":1,"spec":{"five_hour":5,"seven_day":5,"monthly":5}});
        c.execute(
            "INSERT INTO subscription_periods(id,subscription_id,version_id,anchor,starts_at,ends_at,
             origin,business_key,paid,created_at) VALUES(1,42,7,?1,?1,?2,'gift','sample',0,?1)",
            params![anchor, end],
        )?;
        c.execute_batch(
            r#"INSERT INTO wallet_holds(id,user_id,request_id,model,policy,quote,created_at,units,
                 estimate,reserved,gift_reserved,key_reserved,state,payload)
               VALUES(1,1,'plan','m','subscription','{}',1706702400,1,1,0,0,1,'pending','{"actual_cost":4}'),
                     (2,1,'extra','m','balance','{}',1706702400,1,1,1,0,1,'pending','{"actual_cost":2}');
               INSERT INTO subscription_usage(hold_id,subscription_id,period_id,version_id,source)
               VALUES(1,42,1,7,'subscription'),(2,42,1,7,'overage');"#,
        )?;
        let at = anchor + 60;
        let periods = windows(&c, &sub, at)?;
        assert_eq!(periods.len(), 3);
        for period in periods {
            assert_eq!(num(&period["held"]), 4.);
            assert_eq!(num(&period["remaining"]), 1.);
        }
        admit(&c, &sub, false, 1., false, at)?;
        assert_eq!(
            admit(&c, &sub, false, 2., false, at).unwrap_err().0,
            StatusCode::PAYMENT_REQUIRED
        );
        Ok(())
    }

    #[test]
    fn duration_cards_keep_adjacent_large_group_ids_distinct() -> Result<()> {
        let c = Connection::open_in_memory()?;
        c.execute_batch(include_str!("schema.sql"))?;
        #[cfg(feature = "indexed-usage")]
        c.execute_batch(crate::db::INDEXED_USAGE)?;
        c.execute_batch(
            "INSERT INTO groups(id,name,listed,duration_hours) VALUES
                (9007199254740992,'first',1,24),(9007199254740993,'second',1,24);
             INSERT INTO users(id,email,password_hash,aff_code) VALUES(1,'demo@example.org','mock','demo');",
        )?;
        let choices = plans(&c, &json!({"id":1}))?;
        assert_eq!(choices["plans"][0]["id_str"], "9007199254740992");
        assert_eq!(choices["plans"][1]["id_str"], "9007199254740993");
        let chosen = purchase(&c, 1, &json!({"group_id":choices["plans"][1]["id_str"]}))?;
        assert_eq!(chosen["plan"], "second");
        let account = one(&c, "SELECT * FROM users WHERE id=1", [])?;
        assert_eq!(account["plan_group_id"], 9_007_199_254_740_993_i64);
        assert_eq!(
            plans(&c, &account)?["current"]["group_id_str"],
            "9007199254740993"
        );
        Ok(())
    }

    #[test]
    fn bound_renewal_rechecks_authorization_and_records_one_outcome_per_period() -> Result<()> {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("renew.db");
        let c = Connection::open(&path)?;
        c.execute_batch(include_str!("schema.sql"))?;
        #[cfg(feature = "indexed-usage")]
        c.execute_batch(crate::db::INDEXED_USAGE)?;
        c.execute_batch(
            "INSERT INTO users(id,email,password_hash,aff_code) VALUES(1,'demo@example.org','mock','demo');
             INSERT INTO api_keys(id,user_id,key) VALUES(1,1,'demo');
             INSERT INTO subscription_keys(key_id,user_id,subscription_id) VALUES(1,1,42);
             INSERT INTO customer_subscriptions(id,user_id,family,current_period,auto_renew) VALUES(42,1,'text',1,1);
             INSERT INTO sales_versions(id,kind,code,name,spec,author,created_at)
             VALUES(7,'product','p','P','{\"price\":1,\"months\":1,\"rates\":{}}',1,1);",
        )?;
        let jan = 1_706_702_400;
        let feb = boundary(jan, 1)?;
        let mar = boundary(jan, 2)?;
        c.execute("INSERT INTO subscription_periods(id,subscription_id,version_id,anchor,starts_at,ends_at,origin,business_key,paid,created_at)
                   VALUES(1,42,7,?1,?1,?2,'gift','sample',0,?1)", params![jan, feb])?;
        write(&c, |tx| {
            wallet::credit(tx, 1, 1., "admin", "demo", json!({}))
        })?;
        let plan = current(&c, 1, 42, feb)?;
        renew_bound(&c, 1, 1, &plan, feb - 1)?;
        c.execute("UPDATE customer_subscriptions SET auto_renew=0", [])?;
        renew_bound(&c, 1, 1, &plan, feb)?;
        c.execute("UPDATE customer_subscriptions SET auto_renew=1", [])?;
        c.execute("UPDATE subscription_keys SET subscription_id=43", [])?;
        renew_bound(&c, 1, 1, &plan, feb)?;
        assert_eq!(
            scalar(&c, "SELECT count(*) FROM subscription_renewals", [])?,
            0
        );
        c.execute("UPDATE subscription_keys SET subscription_id=42", [])?;
        let ready = std::sync::Barrier::new(2);
        std::thread::scope(|scope| {
            for _ in 0..2 {
                scope.spawn(|| {
                    let conn = Connection::open(&path).unwrap();
                    ready.wait();
                    renew_bound(&conn, 1, 1, &plan, feb).unwrap();
                });
            }
        });
        let renewed = current(&c, 1, 42, feb)?;
        assert_eq!(renewed["ends_at"], mar);
        assert_eq!(
            scalar(
                &c,
                "SELECT count(*) FROM credit_ledger WHERE reason='subscription'",
                []
            )?,
            1
        );
        assert_eq!(num(&wallet::funds(&c, 1)?["balance"]), 0.);
        renew_bound(&c, 1, 1, &plan, mar)?;
        assert_eq!(current(&c, 1, 42, mar)?["auto_renew"], 1);
        renew_bound(&c, 1, 1, &renewed, mar)?;
        assert_eq!(current(&c, 1, 42, mar)?["auto_renew"], 0);
        assert_eq!(
            one(
                &c,
                "SELECT result FROM subscription_renewals WHERE period_id=?",
                [int(&renewed["current_period"])]
            )?["result"],
            "可用余额不足"
        );
        assert_eq!(
            scalar(&c, "SELECT count(*) FROM subscription_renewals", [])?,
            2
        );
        Ok(())
    }

    #[test]
    fn missing_subscription_selection_does_not_unbind_a_key() -> Result<()> {
        let c = Connection::open_in_memory()?;
        c.execute_batch(include_str!("schema.sql"))?;
        #[cfg(feature = "indexed-usage")]
        c.execute_batch(crate::db::INDEXED_USAGE)?;
        c.execute_batch(
            "INSERT INTO users(id,email,password_hash,aff_code) VALUES(1,'demo@example.org','mock','demo');
             INSERT INTO api_keys(id,user_id,key) VALUES(1,1,'demo');
             INSERT INTO subscription_keys(key_id,user_id,subscription_id) VALUES(1,1,42);",
        )?;
        assert_eq!(
            bind_key(&c, 1, 1, &json!({})).unwrap_err().0,
            StatusCode::BAD_REQUEST
        );
        assert_eq!(
            scalar(
                &c,
                "SELECT subscription_id FROM subscription_keys WHERE key_id=1",
                []
            )?,
            42
        );
        assert_eq!(scalar(&c, "SELECT count(*) FROM personal_events", [])?, 0);
        bind_key(&c, 1, 1, &json!({"subscription_id":null}))?;
        assert_eq!(scalar(&c, "SELECT count(*) FROM subscription_keys", [])?, 0);
        Ok(())
    }

    #[test]
    fn month_end_preserves_the_original_anniversary() {
        let jan31 = 1_706_702_400;
        let feb = boundary(jan31, 1).unwrap();
        let march = boundary(jan31, 2).unwrap();
        assert_eq!(local(jan31).unwrap().day(), 31);
        assert_eq!(local(feb).unwrap().day(), 29);
        assert_eq!(local(march).unwrap().day(), 31);
        assert_eq!(months(jan31, feb - 1).unwrap(), 0);
        assert_eq!(months(jan31, march).unwrap(), 2);
    }
}
