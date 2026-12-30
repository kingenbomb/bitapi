//! Reserve the challenge before delivery. Only the matching proof can be
//! marked sent, and registration consumes it in the account transaction.
use super::*;

fn normalize(raw: &str) -> Result<String> {
    let mut s = raw.trim().replace([' ', '(', ')', '-'], "");
    if s.len() == 11 && s.starts_with('1') && (b'3'..=b'9').contains(&s.as_bytes()[1]) {
        s.insert_str(0, "+86");
    }
    if !(9..=16).contains(&s.len())
        || !s.starts_with('+')
        || s.starts_with("+0")
        || !s[1..].bytes().all(|b| b.is_ascii_digit())
    {
        return Err(Error::bad("请输入大陆手机号或含国际区号的号码"));
    }
    Ok(s)
}

fn proof(app: &App, parts: &[&str]) -> String {
    hex::encode(auth::sign(
        &app.cfg.jwt,
        &format!("sms\0{}", parts.join("\0")),
    ))
}

pub(crate) async fn challenge(app: &App, cx: Arc<Call>) -> Result<Value> {
    let worker = app.clone();
    let (cfg, number, key, token, code) = app.db.run(move |c| {
        write(c, |tx| {
            let number = normalize(required(&cx.body, "phone")?)?;
            let email = super::email(tx, &cx.body)?;
            let cfg = verification::sms_config(&worker, tx, None)?;
            if cfg["sms_enabled"] != true {
                return Err(Error::forbidden("未开启注册短信验证"));
            }
            let key = proof(&worker, &[&number]);
            let code = format!("{:06}", OsRng.gen_range(0..1_000_000));
            let token = proof(&worker, &[&number, &email, &code]);
            let at = now();
            let cooldown = int(&cfg["code_cooldown"]);
            if scalar(
                tx,
                "SELECT count(*) FROM registration_sms WHERE phone_hash=? AND created_at>?",
                params![key, at - cooldown],
            )? > 0 {
                return Err(Error::limited());
            }
            super::limit(&worker, &cx, "sms", &key, 15, 5)?;
            tx.execute(
                "DELETE FROM registration_sms WHERE expires_at<=? AND created_at<=?",
                params![at, at - cooldown],
            )?;
            tx.execute(
                "INSERT INTO registration_sms(phone_hash,proof,created_at,expires_at) VALUES(?,?,?,?)
                 ON CONFLICT(phone_hash) DO UPDATE SET proof=excluded.proof,created_at=excluded.created_at,
                 expires_at=excluded.expires_at,attempts=0,sent=0",
                params![key, token, at, at + 60 * int(&cfg["sms_minutes"])],
            )?;
            Ok((cfg, number, key, token, code))
        })
    }).await?;
    let sent = sms::send(app.http(), &cfg, &number, &code)
        .await
        .unwrap_or(false);
    let updated = app
        .db
        .run(move |c| {
            let sql = if sent {
                "UPDATE registration_sms SET sent=1 WHERE phone_hash=? AND proof=?"
            } else {
                "DELETE FROM registration_sms WHERE phone_hash=? AND proof=?"
            };
            c.execute(sql, params![key, token])
        })
        .await?;
    if !sent || updated != 1 {
        return Err(Error::upstream("短信发送失败，请稍后重试或联系管理员"));
    }
    Ok(
        json!({"ok":true,"sent":true,"retry_after":cfg["code_cooldown"],"expires_in":60*int(&cfg["sms_minutes"])}),
    )
}

/// A wrong code must increment attempts even though no account is created.
pub(super) fn consume(
    app: &App,
    c: &Connection,
    cfg: &Value,
    email: &str,
    b: &Value,
) -> Result<bool> {
    if cfg["sms_enabled"] != true {
        return Ok(true);
    }
    let phone = normalize(text(&b["phone"]))?;
    let key = proof(app, &[&phone]);
    let row = one(
        c,
        "SELECT * FROM registration_sms WHERE phone_hash=? AND sent=1",
        [&key],
    )?;
    if int(&row["expires_at"]) <= now() || int(&row["attempts"]) >= int(&cfg["code_attempts"]) {
        return Err(Error::bad("请重新获取短信验证码"));
    }
    let token = proof(app, &[&phone, email, text(&b["sms_code"]).trim()]);
    if !auth::equal(text(&row["proof"]), &token) {
        c.execute(
            "UPDATE registration_sms SET attempts=attempts+1 WHERE phone_hash=?",
            [key],
        )?;
        return Ok(false);
    }
    c.execute("DELETE FROM registration_sms WHERE phone_hash=?", [key])?;
    Ok(true)
}
