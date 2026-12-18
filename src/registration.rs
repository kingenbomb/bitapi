//! Verification proofs, invitations and registration defaults are consumed together.
use crate::storage::Connection;
use crate::{db::*, *};
use rand::{Rng, rngs::OsRng};
use rusqlite::params;
use sha2::{Digest, Sha256};

pub fn policy(c: &Connection) -> Result<Value> {
    let mut v = json!({"closed":setting(c,"registration_closed",json!(false))?,"require_invite":setting(c,"require_invite",json!(edition::current().login.is_none_or(|l|l.require_invite())))?,
        "email_domains":setting(c,"email_domains",json!(["qq.com","gmail.com"]))?});
    if let Some(login) = edition::current().login {
        login.policy(c, &mut v)?;
    }
    if verification::policy(c)?["sms_enabled"] == true {
        v["sms_required"] = json!(true);
    }
    Ok(v)
}
pub fn email(c: &Connection, b: &Value) -> Result<String> {
    let mail = required(b, "email")?.to_lowercase();
    mail::address(&mail)?;
    let p = policy(c)?;
    if p["closed"] != false {
        return Err(Error::forbidden("注册已关闭"));
    }

    let domains = p["email_domains"].as_array().ok_or_else(Error::internal)?;
    let (local, domain) = mail
        .rsplit_once('@')
        .ok_or_else(|| Error::bad("邮箱无效"))?;
    if !domains.is_empty() && !domains.iter().any(|v| v == domain) {
        return Err(Error::bad("此邮箱不在注册白名单内"));
    }
    if domain == "qq.com" && (local.starts_with('0') || !local.bytes().all(|x| x.is_ascii_digit()))
        || domain == "gmail.com" && !local.bytes().all(|x| x.is_ascii_alphanumeric())
    {
        return Err(Error::bad("仅支持数字 QQ 邮箱和 Gmail 主邮箱"));
    }
    if scalar(c, "SELECT count(*) FROM users WHERE email=?", [&mail])? != 0 {
        return Err(Error::conflict("该邮箱已注册"));
    }
    Ok(mail)
}
pub fn limit(
    app: &App,
    cx: &Call,
    scene: &str,
    mail: &str,
    ip_cap: usize,
    mail_cap: usize,
) -> Result<()> {
    let mut throttle = app.throttle.lock().map_err(|_| Error::internal())?;
    let at = now();
    let limits = [
        (format!("{scene}:ip:{}", cx.ip), ip_cap),
        (format!("{scene}:mail:{mail}"), mail_cap),
    ];
    for (k, n) in &limits {
        let log = throttle.entry(k.to_owned()).or_default();
        log.retain(|v| v + 3600 > at);
        if log.len() >= *n {
            return Err(Error::limited());
        }
    }
    for (k, _) in limits {
        throttle.get_mut(&k).unwrap().push(at);
    }
    Ok(())
}
fn mail_ready(c: &Connection) -> Result<Value> {
    let cfg = mail::config(c)?;
    if !mail::configured(&cfg) {
        return Err(Error::new(
            StatusCode::SERVICE_UNAVAILABLE,
            "站点未配置邮件服务".into(),
        ));
    }
    Ok(cfg)
}
fn send(app: &App, c: &Connection, cx: &Call) -> Result<Value> {
    let mail = email(c, &cx.body)?;
    mail_ready(c)?;
    limit(app, cx, "registration-code", &mail, 10, 3)?;
    let code = format!("{:06}", OsRng.gen_range(0..1000000));
    let digest = auth::hash(&code);
    let (ttl, cooldown) = write(c, |tx| {
        let at = now();
        let cfg = verification::policy(tx)?;
        let (ttl, cooldown) = (int(&cfg["code_minutes"]) * 60, int(&cfg["code_cooldown"]));
        if tx.execute("INSERT INTO registration_codes(email,code_hash,created_at,expires_at,attempts,sent) VALUES(?,?,?,?,0,0)
            ON CONFLICT(email) DO UPDATE SET code_hash=excluded.code_hash,created_at=excluded.created_at,expires_at=excluded.expires_at,
            attempts=0,sent=0 WHERE registration_codes.created_at<=?",params![mail,digest,at,at+ttl,at-cooldown])?!=1{return Err(Error::limited())}
        Ok((ttl, cooldown))
    })?;
    if let Err(err) = mail::deliver(c, &mail, "verify", &json!({"code":code,"minutes":ttl/60})) {
        c.execute(
            "DELETE FROM registration_codes WHERE email=? AND code_hash=?",
            params![mail, digest],
        )?;
        return Err(err);
    }
    c.execute(
        "UPDATE registration_codes SET sent=1 WHERE email=? AND code_hash=?",
        params![mail, digest],
    )?;
    Ok(json!({"ok":true,"sent":true,"expires_in":ttl,"retry_after":cooldown}))
}
pub fn inviter(c: &Connection, code: &str) -> Result<Option<i64>> {
    if code.is_empty() {
        return Ok(None);
    }
    let account = one(
        c,
        "SELECT id FROM users WHERE status='active' AND (aff_code=?1 OR id=(SELECT owner FROM referral_codes WHERE code=?1 AND active=1))",
        [code],
    )?;
    Ok(account["id"].as_i64())
}
fn register(app: &App, c: &Connection, cx: &Call) -> Result<Value> {
    let b = &cx.body;
    let mail = email(c, b)?;
    let password = text(&b["password"]);
    let code = required(b, "verification_code")?;
    if !(6..=128).contains(&password.chars().count())
        || code.len() != 6
        || !code.bytes().all(|x| x.is_ascii_digit())
    {
        return Err(Error::bad("请检查密码和验证码"));
    }
    let proof = one(
        c,
        "SELECT code_hash,expires_at,attempts FROM registration_codes WHERE email=? AND sent=1",
        [&mail],
    )?;
    if proof.is_null()
        || int(&proof["expires_at"]) <= now()
        || int(&proof["attempts"]) >= int(&verification::policy(c)?["code_attempts"])
    {
        return Err(Error::bad("请重新获取验证码"));
    }
    let digest = required(&proof, "code_hash")?;
    if !auth::verify(code, digest) {
        c.execute(
            "UPDATE registration_codes SET attempts=attempts+1 WHERE email=? AND code_hash=?",
            params![mail, digest],
        )?;
        return Err(Error::bad("邮件验证码不正确"));
    }
    let hashed = auth::hash(password);
    let invite = text(&b["invite_code"]).trim().to_uppercase();
    let promo = text(&b["referral_code"]).trim().to_uppercase();
    let user = write(c, |tx| {
        let at = now();
        email(tx, b)?;
        let verify = verification::policy(tx)?;
        if !sms::consume(app, tx, &verify, &mail, b)? {
            return Ok(Value::Null);
        }
        if tx.execute("DELETE FROM registration_codes WHERE email=? AND code_hash=? AND expires_at>? AND attempts<? AND sent=1",params![mail,digest,at,int(&verify["code_attempts"])])?!=1{return Err(Error::bad("验证码已失效"))}
        let require = policy(tx)?["require_invite"] == true;
        if require && invite.is_empty() {
            return Err(Error::bad("请输入注册邀请码"));
        }
        let mut owner = if require { None } else { inviter(tx, &invite)? };
        let claim = !invite.is_empty() && owner.is_none();
        if !promo.is_empty() {
            let other = inviter(tx, &promo)?;
            if other.is_none() || owner.is_some() && other != owner {
                return Err(Error::bad("返佣码失效或与邀请来源不一致"));
            }
            owner = other;
        }
        let terms = one(
            tx,
            "SELECT id FROM portal_terms WHERE active=1 ORDER BY id DESC LIMIT 1",
            [],
        )?;
        if !terms.is_null() && terms["id"] != b["terms_id"] {
            return Err(Error::conflict("请先同意当前版本的注册协议"));
        }
        let user = create(
            app,
            tx,
            &mail,
            &hashed,
            owner,
            claim.then_some(invite.as_str()),
            &terms,
        )?;
        limit(app, cx, "signup", &mail, 5, 5)?;
        Ok(user)
    })?;
    if user.is_null() {
        return Err(Error::bad("短信验证码不正确"));
    }
    let mut out = auth::issue(app, c, cx, &user, None)?;
    out["user_id"] = user["id"].clone();
    out["aff_code"] = user["aff_code"].clone();
    Ok(out)
}
fn forgot(app: &App, c: &Connection, cx: &Call) -> Result<Value> {
    let email = required(&cx.body, "email")?.to_lowercase();
    mail::address(&email)?;
    let cfg = mail_ready(c)?;
    limit(app, cx, "forgot", &email, 10, 3)?;
    let user = one(
        c,
        "SELECT id FROM users WHERE status='active' AND email=?",
        [&email],
    )?;
    let ttl = opt("PASSWORD_RESET_TTL", "1800")
        .parse::<i64>()
        .unwrap_or(1800)
        .clamp(60, 86400);
    if let Some(uid) = user["id"].as_i64() {
        let token = auth::random(32);
        let digest = hex::encode(Sha256::digest(token.as_bytes()));
        let link = format!(
            "{}/portal#/reset?token={token}",
            required(&cfg, "site_url")?.trim_end_matches('/')
        );
        write(c, |tx| {
            tx.execute(
                "UPDATE password_resets SET used_at=? WHERE user_id=? AND used_at=0",
                params![now(), uid],
            )?;
            tx.execute("INSERT INTO password_resets(user_id,token_hash,expires_at,created_at) VALUES(?,?,?,?)",params![uid,digest,now()+ttl,now()])?;
            Ok(())
        })?;
        if let Err(e) = mail::deliver(c, &email, "reset", &json!({"minutes":ttl/60,"link":link})) {
            c.execute(
                "UPDATE password_resets SET used_at=? WHERE token_hash=?",
                params![now(), digest],
            )?;
            return Err(e);
        }
    }
    Ok(json!({"ok":true,"sent":true,"ttl":ttl}))
}
fn reset(app: &App, c: &Connection, b: &Value) -> Result<Value> {
    let token = required(b, "token")?;
    let pw = text(&b["new_password"]);
    if !(16..=256).contains(&token.len()) || !(6..=128).contains(&pw.chars().count()) {
        return Err(Error::bad("请检查重置链接和密码"));
    }
    let digest = hex::encode(Sha256::digest(token.as_bytes()));
    let user = one(
        c,
        "SELECT u.email,u.id FROM password_resets p JOIN users u ON u.id=p.user_id WHERE p.token_hash=? AND p.used_at=0 AND p.expires_at>? AND u.status='active'",
        params![digest, now()],
    )?;
    if user.is_null() {
        return Err(Error::bad("重置链接已失效"));
    }
    let uid = int(&user["id"]);
    let hash = auth::hash(pw);
    write(c, |tx| {
        let at = now();
        if tx.execute("UPDATE password_resets SET used_at=?1 WHERE token_hash=?2 AND used_at=0 AND expires_at>?1",params![at,digest])?!=1{return Err(Error::bad("重置链接已失效"))}
        tx.execute(
            "UPDATE password_resets SET used_at=? WHERE user_id=? AND used_at=0",
            params![at, uid],
        )?;
        tx.execute(
            "UPDATE users SET password_hash=?,password_changed_at=? WHERE id=?",
            params![hash, at, uid],
        )?;
        tx.execute(
            "UPDATE personal_sessions SET revoked_at=? WHERE user_id=? AND revoked_at IS NULL",
            params![at, uid],
        )?;
        event(tx, uid, "重置密码", "邮箱")
    })?;
    if let Ok(mut limits) = app.throttle.lock() {
        limits.remove(&format!("account:{}", text(&user["email"])));
    }
    Ok(json!({"ok":true,"email":user["email"]}))
}
pub fn handle(app: &App, c: &Connection, cx: &Call) -> Result<Value> {
    match cx.path.as_str() {
        "/api/register/code" => send(app, c, cx),
        "/api/register" => register(app, c, cx),
        "/api/password/forgot" => forgot(app, c, cx),
        "/api/password/reset" => reset(app, c, &cx.body),
        _ => Err(Error::missing()),
    }
}

pub fn bind(app: &App, c: &Connection, cx: &Call, uid: i64) -> Result<Value> {
    let address = required(&cx.body, "email")?.to_lowercase();
    mail::address(&address)?;
    if scalar(
        c,
        "SELECT count(*) FROM users WHERE email=? AND id<>?",
        params![address, uid],
    )? > 0
    {
        return Err(Error::conflict("该邮箱已被其他账号绑定"));
    }
    mail_ready(c)?;
    limit(app, cx, "bind", &address, 10, 3)?;
    let code = format!("{:06}", OsRng.gen_range(0..1000000));
    let digest = hex::encode(Sha256::digest(code.as_bytes()));
    let at = now();
    let id = write(c, |tx| {
        if scalar(
            tx,
            "SELECT count(*) FROM email_verifications WHERE user_id=? AND created_at>?",
            params![uid, at - 3600],
        )? >= 5
        {
            return Err(Error::limited());
        }
        tx.execute(
            "UPDATE email_verifications SET verified_at=? WHERE user_id=? AND verified_at=0",
            params![at, uid],
        )?;
        tx.execute("INSERT INTO email_verifications(user_id,email,code,expires_at,created_at) VALUES(?,?,?,?,?)",params![uid,address,digest,at+900,at])?;
        Ok(tx.last_insert_rowid())
    })?;
    if let Err(e) = mail::deliver(c, &address, "verify", &json!({"code":code,"minutes":15})) {
        c.execute(
            "UPDATE email_verifications SET verified_at=? WHERE id=? AND verified_at=0",
            params![now(), id],
        )?;
        return Err(e);
    }
    Ok(json!({"ok":true,"sent":true}))
}
pub fn verify_binding(c: &Connection, b: &Value, uid: i64) -> Result<Value> {
    let digest = hex::encode(Sha256::digest(required(b, "code")?.as_bytes()));
    let accepted = write(c, |tx| {
        let at = now();
        let v = one(
            tx,
            "SELECT * FROM email_verifications WHERE user_id=? ORDER BY id DESC LIMIT 1",
            [uid],
        )?;
        let id = int(&v["id"]);
        if int(&v["expires_at"]) <= at || int(&v["attempts"]) >= 5 || int(&v["verified_at"]) != 0 {
            return Err(Error::bad("验证码无效或已过期，请重新获取"));
        }
        if !auth::equal(&digest, text(&v["code"])) {
            tx.execute(
                "UPDATE email_verifications SET attempts=attempts+1 WHERE id=?",
                [id],
            )?;
            return Ok(false);
        }
        let addr = required(&v, "email")?;
        if scalar(
            tx,
            "SELECT count(*) FROM users WHERE email=? AND id<>?",
            params![addr, uid],
        )? > 0
        {
            return Err(Error::bad("该邮箱已被其他账号绑定"));
        }
        if tx.execute(
            "UPDATE users SET email=?,email_verified_at=? WHERE id=? AND status='active'",
            params![addr, at, uid],
        )? != 1
        {
            return Err(Error::unauthorized());
        }
        tx.execute(
            "UPDATE email_verifications SET verified_at=? WHERE id=?",
            params![at, id],
        )?;
        event(tx, uid, "验证并绑定邮箱", "")?;
        Ok(true)
    })?;
    if !accepted {
        return Err(Error::bad("验证码不正确"));
    }
    Ok(json!({"ok":true}))
}

pub fn create(
    app: &App,
    tx: &Connection,
    mail: &str,
    hashed: &str,
    owner: Option<i64>,
    claim: Option<&str>,
    terms: &Value,
) -> Result<Value> {
    let at = now();
    let method = if hashed == "oauth-only" {
        edition::current()
            .login
            .ok_or_else(Error::missing)?
            .method()
    } else {
        "email"
    };
    let group_name = setting(tx, "default_group", json!(app.cfg.group))?;
    let mut group = one(
        tx,
        "SELECT id,concurrency_limit,daily_limit,weekly_limit,monthly_limit,limit_unit FROM groups WHERE name=? AND status='active' AND key_access<>'exclusive'",
        [text(&group_name)],
    )?;
    if group.is_null() {
        return Err(Error::conflict("默认分组不可用"));
    }
    let gid = int(&group["id"]);
    group.as_object_mut().unwrap().remove("id");
    let aff = auth::random_hex::<4>().to_uppercase();
    tx.execute("INSERT INTO users(email,password_hash,role,group_id,inviter_id,aff_code,created_at,email_verified_at) VALUES(?,?,'user',?,?,?,?,?)",
            params![mail,hashed,gid,owner,aff,at,at])?;
    let uid = tx.last_insert_rowid();
    if let Some(invite)=claim&&tx.execute("UPDATE redeem_codes SET status='used',used_by=?1,used_at=?2 WHERE code=?3 AND type='invitation' AND status='unused' AND (expires_at=0 OR expires_at>=?2)",
            params![uid,at,invite])?!=1{return Err(Error::bad("注册邀请码无效"))}
    let concurrent = int(&setting(tx, "signup_concurrency", json!(0))?);
    let rpm = int(&setting(tx, "signup_rpm", json!(0))?);
    if concurrent > 0 || rpm > 0 {
        tx.execute(
            "INSERT INTO signup_limits VALUES(?,?,?)",
            params![uid, concurrent, rpm],
        )?;
    }
    if !terms.is_null() {
        tx.execute(
            "INSERT INTO terms_consent VALUES(?,?,?,'email',?)",
            params![uid, int(&terms["id"]), at, gid],
        )?;
    }
    tx.execute(
        "INSERT INTO signup_defaults VALUES(?,?,?,?,?)",
        params![uid, gid, method, at, group.to_string()],
    )?;
    let bonus = num(&setting(
        tx,
        "signup_bonus",
        json!(edition::current().login.map_or(0., |l| l.bonus())),
    )?);
    if bonus > 0. {
        wallet::credit(
            tx,
            uid,
            bonus,
            "signup",
            &format!("signup:{uid}"),
            json!({"source":if method=="email"{"register"}else{method}}),
        )?;
    }
    if let Some(source) = owner {
        rewards::bind_invite(tx, source, uid)?;
    }
    one(tx, "SELECT * FROM users WHERE id=?", [uid])
}
