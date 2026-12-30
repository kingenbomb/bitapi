//! Personal low-balance notices use a separate, verified destination.
//! Only the settled account balance matters, never in-flight wallet holds.
use crate::storage::Connection;
use crate::{db::*, *};
use rand::{Rng, rngs::OsRng};
use rusqlite::params;

const DEFAULT_THRESHOLD: f64 = 20.;

fn available(c: &Connection) -> Result<bool> {
    Ok(
        mail::configured(&mail::config(c)?)
            && mail::preferences(c)?["reminders"]["balance"] == true,
    )
}

fn view(c: &Connection, uid: i64) -> Result<Value> {
    let p = one(
        c,
        "SELECT balance_enabled,balance_threshold,balance_email FROM user_preferences WHERE user_id=?",
        [uid],
    )?;
    Ok(json!({
        "enabled":p["balance_enabled"] == 1, "threshold":p["balance_threshold"],
        "default_threshold":DEFAULT_THRESHOLD, "email":text(&p["balance_email"]),
        "can_email":available(c)?
    }))
}

fn proof(app: &App, uid: i64, email: &str, code: &str, at: i64) -> String {
    hex::encode(auth::sign(
        &app.cfg.jwt,
        &format!("balance-notice:{uid}:{at}:{email}:{code}"),
    ))
}

fn challenge(c: &Connection, uid: i64) -> Result<Value> {
    let p = one(
        c,
        "SELECT balance_verification FROM user_preferences WHERE user_id=?",
        [uid],
    )?;
    Ok(decode(&p["balance_verification"], Value::Null))
}

fn send_code(app: &App, c: &Connection, cx: &Call, uid: i64) -> Result<Value> {
    let email = required(&cx.body, "email")?.to_lowercase();
    mail::address(&email)?;
    if !available(c)? {
        return Err(Error::bad("站点尚未启用余额提醒邮件"));
    }
    registration::limit(app, cx, "balance-notice", &email, 10, 3)?;
    let policy = verification::policy(c)?;
    let minutes = int(&policy["code_minutes"]);
    let cooldown = int(&policy["code_cooldown"]);
    let at = now();
    let code = format!("{:06}", OsRng.gen_range(0..1000000));
    let mut pending = json!({"issued":at,"expires":at+minutes*60,"attempts":0,
        "digest":proof(app,uid,&email,&code,at)});
    let ticket = pending.to_string();
    write(c, |tx| {
        if int(&challenge(tx, uid)?["issued"]) + cooldown > at {
            return Err(Error::limited());
        }
        if tx.execute(
            "INSERT INTO user_preferences(user_id,balance_verification)
             SELECT id,? FROM users WHERE id=? AND status='active'
             ON CONFLICT(user_id) DO UPDATE SET balance_verification=excluded.balance_verification",
            params![ticket, uid],
        )? != 1
        {
            return Err(Error::unauthorized());
        }
        Ok(())
    })?;
    // A concurrent removal or newer request must not be undone by a late SMTP reply.
    let result = mail::deliver(c, &email, "verify", &json!({"code":code,"minutes":minutes}));
    pending["sent"] = json!(true);
    let updated = c.execute(
        "UPDATE user_preferences SET balance_verification=? WHERE user_id=? AND balance_verification=?",
        params![result.is_ok().then(|| pending.to_string()), uid, ticket],
    )?;
    result?;
    if updated == 0 {
        return Err(Error::conflict("通知邮箱验证已取消，请重新获取验证码"));
    }
    Ok(json!({"sent":true,"cooldown":cooldown,"minutes":minutes}))
}

fn verify(app: &App, c: &Connection, uid: i64, b: &Value) -> Result<()> {
    let email = required(b, "email")?.to_lowercase();
    let code = required(b, "code")?;
    mail::address(&email)?;
    if code.len() != 6 || !code.bytes().all(|c| c.is_ascii_digit()) {
        return Err(Error::bad("请输入 6 位数字验证码"));
    }
    let accepted = write(c, |tx| {
        let mut p = challenge(tx, uid)?;
        let attempts = int(&p["attempts"]);
        if p["sent"] != true
            || int(&p["expires"]) <= now()
            || attempts >= int(&verification::policy(tx)?["code_attempts"])
        {
            return Err(Error::bad("验证码无效或已过期，请重新获取"));
        }
        let digest = proof(app, uid, &email, code, int(&p["issued"]));
        if !auth::equal(&digest, text(&p["digest"])) {
            p["attempts"] = json!(attempts + 1);
            tx.execute(
                "UPDATE user_preferences SET balance_verification=? WHERE user_id=?",
                params![p.to_string(), uid],
            )?;
            return Ok(false);
        }
        tx.execute(
            "UPDATE user_preferences SET balance_email=?,balance_verification=NULL,
                    balance_sent=0,balance_retry_at=0 WHERE user_id=?",
            params![email, uid],
        )?;
        event(tx, uid, "验证余额通知邮箱", "")?;
        Ok(true)
    })?;
    if !accepted {
        return Err(Error::bad("通知邮箱或验证码不正确"));
    }
    Ok(())
}

pub(crate) fn handle(
    app: &App,
    c: &Connection,
    cx: &Call,
    uid: i64,
    tail: &[&str],
) -> Result<Value> {
    match (cx.method.as_str(), tail) {
        ("GET", []) => (),
        ("PUT", []) => {
            let enabled = cx.body["enabled"]
                .as_bool()
                .ok_or_else(|| Error::bad("请选择是否启用提醒"))?;
            let threshold = match cx.body.get("threshold") {
                Some(Value::Null) => None,
                Some(v) if v.as_f64().is_some_and(|n| n >= 0. && n.is_finite()) => v.as_f64(),
                _ => return Err(Error::bad("余额提醒阈值无效")),
            };
            if c.execute(
                "INSERT INTO user_preferences(user_id,balance_enabled,balance_threshold)
                 SELECT id,?,? FROM users WHERE id=? AND status='active'
                 ON CONFLICT(user_id) DO UPDATE SET balance_enabled=excluded.balance_enabled,
                 balance_threshold=excluded.balance_threshold,
                 balance_sent=CASE WHEN excluded.balance_enabled=0 THEN 0 ELSE user_preferences.balance_sent END,
                 balance_retry_at=CASE WHEN excluded.balance_enabled=0 THEN 0 ELSE user_preferences.balance_retry_at END",
                params![enabled, threshold, uid],
            )? != 1 {
                return Err(Error::unauthorized());
            }
        }
        ("POST", ["send"]) => return send_code(app, c, cx, uid),
        ("POST", ["verify"]) => verify(app, c, uid, &cx.body)?,
        ("DELETE", ["email"]) => {
            write(c, |tx| {
                tx.execute(
                    "UPDATE user_preferences SET balance_email=NULL,balance_verification=NULL,
                            balance_sent=0,balance_retry_at=0 WHERE user_id=?",
                    [uid],
                )?;
                event(tx, uid, "移除余额通知邮箱", "")
            })?;
        }
        _ => return Err(Error::missing()),
    }
    view(c, uid)
}

// One alert per low-balance period. A successful delivery disarms the alert
// until a later check observes recovery. The durable claim also delays retries
// when SMTP fails or the process stops before the result is recorded.
fn process(c: &Connection, uid: i64) -> Result<()> {
    let retry_at = now() + 900;
    let target = write(c, |tx| {
        let p = one(tx, "SELECT u.balance,p.balance_threshold,p.balance_email,p.balance_sent,p.balance_retry_at
            FROM user_preferences p JOIN users u ON p.user_id=u.id
            WHERE p.user_id=? AND u.status='active' AND p.balance_enabled=1 AND p.balance_email IS NOT NULL", [uid])?;
        if p.is_null() {
            return Ok(None);
        }
        if num(&p["balance"]) >= p["balance_threshold"].as_f64().unwrap_or(DEFAULT_THRESHOLD) {
            tx.execute(
                "UPDATE user_preferences SET balance_sent=0,balance_retry_at=0 WHERE user_id=?",
                [uid],
            )?;
            return Ok(None);
        }
        if p["balance_sent"] == 1 || int(&p["balance_retry_at"]) > now() || !available(tx)? {
            return Ok(None);
        }
        tx.execute(
            "UPDATE user_preferences SET balance_retry_at=? WHERE user_id=?",
            params![retry_at, uid],
        )?;
        Ok(Some(text(&p["balance_email"]).to_owned()))
    })?;
    if let Some(to) = target {
        let cfg = mail::config(c)?;
        let link = format!(
            "{}/portal#/recharge",
            text(&cfg["site_url"]).trim_end_matches('/')
        );
        mail::deliver(c, &to, "balance", &json!({"link":link,"target_id":uid}))?;
        c.execute(
            "UPDATE user_preferences SET balance_sent=1,balance_retry_at=0
                   WHERE user_id=? AND balance_email=? AND balance_retry_at=?",
            params![uid, to, retry_at],
        )?;
    }
    Ok(())
}

pub async fn dispatch(app: &App) -> Result<()> {
    let candidates = app.db.run(|c| {
        if !available(c)? {
            return Ok(Vec::new());
        }
        rows(c, "SELECT p.user_id FROM user_preferences p JOIN users u ON u.id=p.user_id
              WHERE p.balance_enabled=1 AND p.balance_email IS NOT NULL AND u.status='active'
              AND ((u.balance<coalesce(p.balance_threshold,?1) AND p.balance_sent=0 AND p.balance_retry_at<=?2)
              OR (u.balance>=coalesce(p.balance_threshold,?1) AND (p.balance_sent=1 OR p.balance_retry_at>0)))
              ORDER BY p.user_id LIMIT 50", params![DEFAULT_THRESHOLD, now()])
    }).await?;
    for row in candidates {
        let uid = int(&row["user_id"]);
        if let Err(err) = app.db.run(move |c| process(c, uid)).await {
            eprintln!("Balance notification failed: {err}");
        }
    }
    Ok(())
}

pub(crate) async fn worker(app: App) {
    let mut tick = tokio::time::interval(Duration::from_secs(60));
    tick.set_missed_tick_behavior(tokio::time::MissedTickBehavior::Skip);
    loop {
        tick.tick().await;
        if !app.pending()
            && let Err(err) = dispatch(&app).await
        {
            eprintln!("Balance notification check failed: {err}");
        }
    }
}
