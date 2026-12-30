//! Self-service closure keeps the account ID for historical ledger and usage rows.
use crate::{
    App, Error, Result, auth, cases, db::*, edition, int, now, num, sharing, staff,
    storage::Connection, text, wallet,
};
use rusqlite::params;
use serde_json::{Value, json};

fn check_dependencies(c: &Connection, u: &Value, at: i64) -> Result<()> {
    let uid = int(&u["id"]);
    if u["role"] != "user" || staff::access(c, uid)?["profiles"] != json!([]) {
        return Err(Error::forbidden("管理员或员工账户不能自行删除"));
    }
    if let Some(login) = edition::current().login {
        let mut profile = json!({});
        login.profile(c, uid, &mut profile)?;
        if !profile[login.method()].is_null() {
            return Err(Error::conflict(
                "账户已绑定第三方登录，请联系管理员解除绑定",
            ));
        }
    }
    let funds = wallet::funds(c, uid)?;
    if funds["balance"].as_f64() != Some(0.)
        || num(&funds["frozen"]) != 0.
        || num(&funds["debt"]) != 0.
    {
        return Err(Error::conflict("账户仍有余额、欠款或冻结金额，请先结清"));
    }
    // Non-billable calls may have a zero reservation and still be in flight.
    if funds["meter_pending"] == true
        || scalar(
            c,
            "SELECT EXISTS(
                SELECT 1 FROM wallet_holds WHERE user_id=?1 AND state IN ('held','pending') AND released_at IS NULL
                UNION ALL SELECT 1 FROM wallet_changes WHERE user_id=?1 AND state='pending'
                UNION ALL SELECT 1 FROM orders WHERE user_id=?1 AND status IN ('pending','paid','recharging')
                UNION ALL SELECT 1 FROM order_rebates WHERE owner=?1 AND transferred_at IS NULL AND reversed_at IS NULL
                UNION ALL SELECT 1 FROM service_cases WHERE user_id=?1 AND state NOT IN (SELECT value FROM json_each(?2)))",
            params![uid, json!(cases::FINISHED).to_string()],
        )? != 0
    {
        return Err(Error::conflict("仍有待结算请求、订单、返利或售后记录，请先处理"));
    }
    let expires = int(&u["plan_expires_at"]);
    if (!u["plan_group_id"].is_null() && (expires == 0 || expires > at))
        || scalar(
            c,
            "SELECT EXISTS(SELECT 1 FROM customer_subscriptions s
             JOIN subscription_periods p ON p.id=s.current_period
             WHERE s.user_id=? AND (s.auto_renew=1 OR p.ends_at>?))",
            params![uid, at],
        )? != 0
    {
        return Err(Error::conflict("请先关闭自动续费并等待订阅到期"));
    }
    if scalar(
        c,
        "SELECT EXISTS(
            SELECT 1 FROM teams WHERE owner_id=?1 AND dissolved IS NULL
            UNION ALL SELECT 1 FROM team_members m JOIN teams t ON t.id=m.team_id
              WHERE m.user_id=?1 AND m.ended IS NULL AND t.dissolved IS NULL
            UNION ALL SELECT 1 FROM org_members WHERE user_id=?1 AND ended IS NULL)",
        [uid],
    )? != 0
    {
        return Err(Error::conflict("请先退出或移交所属团队和组织"));
    }
    if scalar(
        c,
        "SELECT EXISTS(SELECT 1 FROM users WHERE inviter_id=? AND status<>'deleted')",
        [uid],
    )? != 0
    {
        return Err(Error::conflict("账户仍关联邀请返利，请联系管理员处理"));
    }
    if sharing::has_live_contribution(c, uid)? {
        return Err(Error::conflict("仍有共享中的渠道凭据，请联系管理员处理"));
    }
    Ok(())
}

pub(crate) fn close(app: &App, c: &Connection, user: &Value, body: &Value) -> Result<Value> {
    if body["confirm"] != "删除账户" {
        return Err(Error::bad("请完整输入「删除账户」"));
    }
    if user["role"] != "user" {
        return Err(Error::forbidden("管理员账户不能自行删除"));
    }
    let uid = int(&user["id"]);
    edition::throttle(app, format!("close-account:{uid}"), 5)?;
    let hash = text(&user["password_hash"]);
    if matches!(hash, "" | "oauth-only") {
        return Err(Error::conflict("请先设置登录密码或联系管理员处理"));
    }
    if !auth::verify(text(&body["password"]), hash) {
        return Err(Error::bad("当前密码不正确"));
    }
    write(c, |tx| {
        let fresh = one(
            tx,
            "SELECT * FROM users WHERE id=? AND status='active'",
            [uid],
        )?;
        if fresh.is_null()
            || ["email", "password_hash", "totp_secret"]
                .iter()
                .any(|&k| fresh[k] != user[k])
        {
            return Err(Error::conflict("账户资料已变更，请重新登录"));
        }
        let secret = text(&fresh["totp_secret"]);
        if !secret.is_empty() {
            auth::verify_totp(secret, text(&body["code"]), int(&fresh["totp_last_step"]))
                .map_err(|_| Error::bad("双因素验证码无效或已使用"))?;
        }
        let at = now();
        check_dependencies(tx, &fresh, at)?;
        let identity = crate::identifiers::random_hex::<16>();
        if tx.execute(
            "UPDATE users SET status='deleted',email=?,email_verified_at=0,display_name=NULL,avatar=NULL,
             password_hash='',password_changed_at=?,totp_secret=NULL,totp_pending=NULL,totp_last_step=0,
             aff_code=? WHERE id=? AND status='active' AND role='user' AND balance=0",
            params![format!("deleted-{identity}@account.invalid"), at, identity, uid],
        )? != 1 {
            return Err(Error::conflict("账户状态已变更，请刷新"));
        }
        tx.execute(
            "UPDATE personal_sessions SET revoked_at=coalesce(revoked_at,?),device='',login_network=NULL WHERE user_id=?",
            params![at, uid],
        )?;
        tx.execute("DELETE FROM email_verifications WHERE user_id=?", [uid])?;
        tx.execute("DELETE FROM password_resets WHERE user_id=?", [uid])?;
        tx.execute("DELETE FROM user_preferences WHERE user_id=?", [uid])?;
        tx.execute("DELETE FROM wallet_preferences WHERE user_id=?", [uid])?;
        tx.execute("UPDATE referral_codes SET active=0 WHERE owner=?", [uid])?;
        tx.execute("DELETE FROM subscription_keys WHERE user_id=?", [uid])?;
        tx.execute(
            "DELETE FROM team_keys WHERE key_id IN (SELECT id FROM api_keys WHERE user_id=?)",
            [uid],
        )?;
        tx.execute("DELETE FROM api_keys WHERE user_id=?", [uid])?;
        event(tx, uid, "删除账户", "")?;
        Ok(json!({"ok":true}))
    })
}
