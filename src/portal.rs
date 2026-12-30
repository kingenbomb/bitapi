use crate::storage::Connection;
use crate::{db::*, *};
use rusqlite::params;

// 写接口继续接受 JSON 整数。只为超出浏览器安全范围的编号接受规范的十进制文本。
pub(crate) fn record_id(value: &Value) -> Option<i64> {
    value.as_i64().or_else(|| {
        let text = value.as_str()?;
        let id = text.parse::<i64>().ok()?;
        (id.unsigned_abs() >= 1 << 53 && id.to_string() == text).then_some(id)
    })
}

// 保留原数字字段。浏览器不能精确表示的 SQLite 整数另带十进制文本。
pub(crate) fn preserve_large_ids(row: &mut Value, fields: &[&str]) {
    for &field in fields {
        if let Some(id) = row[field].as_i64()
            && id.unsigned_abs() >= 1 << 53
        {
            row[format!("{field}_str")] = Value::String(id.to_string());
        } else if let Some(ids) = row[field].as_array()
            && ids
                .iter()
                .any(|v| v.as_i64().is_some_and(|id| id.unsigned_abs() >= 1 << 53))
        {
            row[format!("{field}_str")] =
                Value::Array(ids.iter().map(|v| Value::String(v.to_string())).collect());
        }
    }
}

pub fn project(uid: i64) -> Value {
    json!({"id":format!("personal-{uid}"),"name":"默认项目","workspace":"个人空间","owner_id":uid})
}
pub fn site(c: &Connection) -> Result<Value> {
    let stored = setting(c, "published_site", json!({}))?;
    let prior_defaults = edition::current().site_defaults;
    let mut s = json!({"intro":"","company":"","contact":"","mode":"standard","features":{
        "home":true,"company":false,"public_models":true,"model_prices":true,"prices_login":false,"public_status":true,
        "announcements":true,"leaderboard":true,"public_ranking":false,"probes":prior_defaults,"playground":true,"media":true,
        "teams":true,"checkin":true,"recharge":prior_defaults,"redeem":true,"invoices":prior_defaults,"purchases":true},
        "name":setting(c,"site_name",json!(opt("SITE_NAME","bit-api")))?,"revision":scalar(c,"SELECT coalesce(max(id),0) FROM site_versions WHERE domain='site'",[])?,"api_endpoints":setting(c,"api_endpoints",json!([]))?,"notices":[]});
    for k in ["intro", "company", "contact", "mode"] {
        if let Some(v) = stored.get(k) {
            s[k] = v.clone();
        }
    }
    for (k, v) in s["features"].as_object_mut().unwrap() {
        if let Some(b) = stored["features"][k].as_bool() {
            *v = json!(b);
        }
    }
    Ok(s)
}
fn me(c: &Connection, u: &Value) -> Result<Value> {
    let g = keys::effective_group(c, u)?;
    let uid = int(&u["id"]);
    let concurrency = keys::effective_concurrency(
        &g["concurrency_limit"],
        &keys::user_limits(c, uid)?["concurrent"],
    );
    let permissions = staff::permissions(c, u)?;
    let login_email = scalar(
        c,
        "SELECT EXISTS(SELECT 1 FROM user_preferences WHERE user_id=? AND login_email=1)",
        [uid],
    )? == 1;
    let code = one(
        c,
        "SELECT code FROM referral_codes WHERE owner=? AND active=1",
        [uid],
    )?;
    let mut profile = json!({"id":uid,"email":u["email"],"status":u["status"],"role":u["role"],"project":project(uid),
        "staff_permissions":permissions,"email_verified":int(&u["email_verified_at"])>0,"email_verified_at":u["email_verified_at"],
        "login_email":login_email,"can_email":mail::can_notify(c, u)?,
        "display_name":text(&u["display_name"]),"avatar":text(&u["avatar"]),"aff_code":code.get("code").unwrap_or(&u["aff_code"]),
        "created_at":u["created_at"],"balance":u["balance"],"total_spent":u["total_spent"],"group":g["name"],
        "concurrency_limit":concurrency,"has_password":!matches!(text(&u["password_hash"]),""|"oauth-only"),"totp_enabled":!text(&u["totp_secret"]).is_empty(),
        "share_enabled":sharing::enabled(c)?});
    if let Some(login) = edition::current().login {
        login.profile(c, uid, &mut profile)?;
    }
    Ok(profile)
}
pub(crate) fn handle(app: &App, c: &Connection, cx: &Call, u: &Value) -> Result<Value> {
    if cx.method == "POST" && cx.path == "/admin/import-keys" {
        app.admit_growth()?;
    }
    if cx.method == "POST"
        && matches!(
            cx.path.as_str(),
            "/admin/gpt/import" | "/api/admin/gpt/import"
        )
    {
        let preview = cx.body["dry_run"] == true;
        if !preview {
            app.admit_growth()?;
        }
        return pool::native::import(app, c, &cx.body, preview);
    }
    if cx.method == "POST" && cx.path == "/api/admin/pool/oauth/gpt/start" {
        return pool::native::start(app, c, &cx.body, int(&u["id"]));
    }
    if cx.path.starts_with("/admin/") {
        return pool::legacy::handle(app, c, cx);
    }
    let uid = int(&u["id"]);
    let path = cx
        .path
        .strip_prefix("/api/")
        .ok_or_else(Error::missing)?
        .split('/')
        .collect::<Vec<_>>();
    if cx.method == "POST"
        && matches!(
            path.as_slice(),
            ["admin", "pool" | "pricing", "import"] | ["admin", "channels", _, "keys"]
        )
    {
        app.admit_growth()?;
    }
    match (cx.method.as_str(), path.as_slice()) {
        (_, ["data", tail @ ..]) => privacy::handle(app, c, cx, uid, tail),
        (_, ["admin", "site", "prompt-audit", tail @ ..]) => guard::handle(app, c, cx, uid, tail),
        (_, ["admin", "site", "inspection", tail @ ..]) => {
            privacy::inspection::handle(app, c, cx, uid, tail)
        }
        ("POST", ["email", "bind"]) => registration::bind(app, c, cx, uid),
        ("POST", ["email", "verify"]) => registration::verify_binding(c, &cx.body, uid),
        ("PUT", ["me", "login-email"]) => mail::login_preference(c, u, &cx.body),
        (_, ["me", "balance-notice", tail @ ..]) => {
            crate::balance_notice::handle(app, c, cx, uid, tail)
        }
        ("POST", ["me", "close"]) => crate::close_account::close(app, c, u, &cx.body),
        ("GET", ["registration-policy"]) => registration::policy(c),
        ("POST", ["register"] | ["register", "code"] | ["password", "forgot" | "reset"]) => {
            registration::handle(app, c, cx)
        }
        ("GET", ["site"]) => settings::public(c),
        ("GET", ["status"]) => monitor::incidents::public(app, c),
        (_, ["ops", p @ ("services" | "incidents" | "traces"), tail @ ..]) => {
            monitor::incidents::handle(app, c, cx, u, p, tail)
        }
        ("GET", ["admin", "site"]) => {
            let mut groups = rows(c, "SELECT id,name FROM groups ORDER BY id", [])?;
            for group in &mut groups {
                preserve_large_ids(group, &["id"]);
            }
            Ok(json!({"current":settings::current(c)?,"groups":groups}))
        }
        ("PUT", ["admin", "site"]) => write(c, |tx| settings::publish(tx, &cx.body, uid)),
        (_, ["admin", "settings", tail @ ..]) => settings::handle(app, c, cx, uid, tail),
        (_, ["admin", "codes", tail @ ..]) => rewards::codes(c, cx, tail),
        (_, ["admin", "checkout", "referrals", tail @ ..]) => referrals::handle(c, cx, uid, tail),
        ("GET", ["payment", "providers"]) => payment::providers(c),
        ("GET", ["orders", number]) => payment::read(c, uid, number),
        ("POST", ["checkout", "orders", id, "cancel"]) => {
            payment::cancel(c, uid, id.parse().map_err(|_| Error::missing())?)
        }
        ("POST" | "PUT", ["admin", "checkout", tail @ ..]) => payment::manage(c, cx, uid, tail),
        ("GET", ["admin", "plugins"]) => market::plugins(app, c, uid),
        ("POST", ["admin", "plugins", "deployed"]) => market::lifecycle::change(app, c, &cx.body),
        ("POST", ["admin", "plugins", "shared-key"]) => sharing::update(c, &cx.body),
        ("GET", ["admin", "share", "contributions"]) => {
            sharing::contributions(c, cx.n("limit", 200))
        }
        ("GET", ["share", "keys"]) => read_snapshot(c, |tx| sharing::summary(tx, uid)),
        ("GET", ["invite"]) => read_snapshot(c, |tx| referrals::invite(tx, u)),
        ("GET", ["invitees"]) => read_snapshot(c, |tx| referrals::invitees(tx, uid, cx.page())),
        ("GET", ["referrals"]) => read_snapshot(c, |tx| referrals::account(tx, uid)),
        ("POST", ["referrals", id, "transfer"]) => {
            referrals::transfer(c, uid, id.parse().map_err(|_| Error::missing())?)
        }
        ("POST", ["checkin"]) => write(c, |tx| rewards::status(tx, uid, true)),
        ("POST", ["redeem"]) => rewards::redeem(app, c, cx, uid),
        ("GET", ["terms"]) => Ok(
            json!({"versions":rows(c,"SELECT id,title,content,language,active,created_at FROM portal_terms ORDER BY id DESC",[])?}),
        ),
        ("POST", ["ops", "terms"]) if u["role"] == "admin" => settings::terms(c, uid, &cx.body),
        ("GET", ["me"]) => me(c, u),
        ("GET", ["admin", "backup"]) => backup::status(app, c),
        ("GET", ["admin", "site", "mail"]) => mail::view(c, cx),
        ("POST", ["admin", "site", "mail", id, "retry"]) => {
            mail::retry(c, id.parse().map_err(|_| Error::missing())?)
        }
        ("PUT", ["admin", "site", "mail"]) => mail::save(c, &cx.body),
        ("POST", ["admin", "mail", "test"]) => mail::test(c, &cx.body),
        ("POST", ["admin", "backup"]) => backup::run(app, c, true),
        ("POST", ["ops", "funds", "retry", id]) if u["role"] == "admin" => {
            let mut result = wallet::retry(c, id.parse().map_err(|_| Error::missing())?, uid)?;
            preserve_large_ids(&mut result, &["usage_id"]);
            Ok(result)
        }
        ("POST", ["ops", "funds", "reconcile", id]) if u["role"] == "admin" => {
            let mut result = wallet::reconcile::resolve(
                c,
                id.parse().map_err(|_| Error::missing())?,
                uid,
                &cx.body,
            )?;
            preserve_large_ids(&mut result, &["usage_id"]);
            Ok(result)
        }
        ("GET", ["announcements"]) => read_snapshot(c, |tx| notices::members(tx, u, None)),
        ("POST", ["announcements", "read"]) => {
            write(c, |tx| notices::members(tx, u, Some(&cx.body)))
        }
        (_, ["admin", "announcements", tail @ ..]) => notices::manage(c, cx, u, tail),
        ("GET", ["admin", "site", "notices"]) => notices::history(c, cx.query("id")),
        (_, ["teams", tail @ ..]) => teams::handle(app, c, cx, u, tail),
        ("GET", ["subscriptions"]) => {
            subscriptions::customer(c, uid, matches!(cx.query("team_options"), "true" | "1"))
        }
        ("PUT", ["subscriptions", id, "preferences"]) => {
            subscriptions::preferences(c, uid, id.parse().map_err(|_| Error::missing())?, &cx.body)
        }
        ("PUT", ["keys", kid, "subscription"]) => {
            subscriptions::bind_key(c, uid, kid.parse().map_err(|_| Error::missing())?, &cx.body)
        }
        ("GET", ["admin", "catalog", "history"]) => catalog::admin::history(c, cx),
        (_, ["admin", "catalog", tail @ ..]) => checkout::manage(c, cx, uid, tail),
        (_, ["checkout", tail @ ..]) => checkout::handle(c, cx, uid, tail),
        (_, ["keys", tail @ ..]) => keys::handle(c, cx, u, tail),
        (_, ["admin", "channels", tail @ ..]) => channels::handle(c, cx, tail, uid),
        (_, ["admin", "pricing", tail @ ..]) => pricing::handle(c, cx, uid, tail),
        (_, ["admin", "groups", tail @ ..]) => admin::groups(c, cx, tail, uid),
        (_, ["admin", "users", user, "keys", tail @ ..]) => {
            keys::admin::handle(c, cx, uid, user, tail)
        }
        (_, ["admin", "users", tail @ ..]) => admin::users(c, cx, tail, uid),
        (_, ["admin", "proxy-pool", tail @ ..]) => proxies::handle(c, cx, tail),

        (_, ["admin", "pool", tail @ ..]) => pool::handle(app, c, cx, tail, uid),
        (_, ["service", tail @ ..] | ["ops", "desk", tail @ ..]) => {
            if cx.method == "POST"
                && (!cx.body["file"].is_null()
                    || cx.body["files"]
                        .as_array()
                        .is_some_and(|files| !files.is_empty()))
            {
                app.admit_growth()?;
            }
            cases::handle(c, cx, uid, cx.path.starts_with("/api/ops/"), tail)
        }
        ("GET", ["admin", "audit"]) => audit::list(c, cx, false),
        ("GET", ["ops", "audit"]) if u["role"] == "admin" => audit::list(c, cx, true),
        ("GET", ["model-status"]) if cx.query("view") == "channels" => {
            monitor::board::user(app, c, u)
        }
        ("GET", ["model-status"]) => monitor::user(app, c, u),
        (_, ["admin", "model-status", tail @ ..]) => monitor::handle(app, c, cx, uid, tail),
        ("GET", ["admin", "models"]) => catalog::inventory(c, cx.n("group_id", 0), true),
        ("POST", ["admin", "models", "options"]) => pricing::targets(c, &cx.body),
        ("GET", ["admin", "models", "bindings"]) => catalog::admin::bindings(c, cx.query("model")),
        ("PATCH", ["admin", "models", "key"]) => catalog::admin::change_key(c, &cx.body, uid),
        ("PATCH", ["admin", "models", "order"]) => catalog::reorder(c, &cx.body, uid),
        ("DELETE", ["admin", "models"]) => catalog::admin::remove(c, &cx.body, uid),
        ("POST" | "PUT", ["admin", "models"]) => catalog::admin::change(c, cx, uid),
        ("GET", ["models"]) => {
            let team = if cx.q.contains_key("team_key_id") || cx.q.contains_key("api_key_id") {
                if u.is_null() {
                    return Err(Error::unauthorized());
                }
                let kid = if cx.q.contains_key("team_key_id") {
                    let kid = cx.n("team_key_id", 0);
                    teams::context(c, kid, uid)?;
                    kid
                } else {
                    cx.n("api_key_id", 0)
                };
                let mut call = cx.clone();
                call.session_uid = Some(uid);
                call.body = json!({"api_key_id":kid});
                Some(wallet::Identity::load(c, &call, app)?)
            } else {
                None
            };
            if team.is_none() && cx.query("scope") == "public" {
                return catalog::plaza(app, c, u);
            }
            catalog::public(app, c, u, team.as_ref(), cx.query("previous_model"))
        }
        ("GET", ["media", "models"]) => Ok(json!({"items":catalog::media(c,u)?})),
        ("POST", ["models", "estimate"]) => catalog::estimate(app, c, u, &cx.body),
        ("GET", ["overview"]) => reports::overview(c, u),
        ("GET", ["plans"]) => subscriptions::plans(c, u),
        ("POST", ["plans", "purchase"]) => subscriptions::purchase(c, uid, &cx.body),
        ("GET", ["billing"]) => reports::billing(c, u),
        ("GET", ["wallet"]) => statements::read(c, cx, uid, None),
        ("GET", ["admin", "orders"]) => statements::orders(c, cx, None),
        ("GET", ["orders"]) => statements::orders(c, cx, Some(uid)),
        ("GET", ["admin", "ledger", "records"]) => statements::ledger_records(c, cx),
        ("PUT", ["wallet", "warning"]) => statements::warning(c, uid, &cx.body),
        (_, ["ops", path @ ..]) => staff::handle(c, cx, u, path),
        ("GET", ["usage"]) => reports::usage(c, cx, Some(uid)),
        ("GET", ["admin", "usage"]) | ("GET", ["admin", "usage", "cache", "upstreams"]) => {
            reports::usage(c, cx, None)
        }
        ("GET", ["admin", "stats"]) => reports::stats(c, cx.n("days", 14).clamp(1, 90)),
        ("GET", ["usage", "live"]) => reports::live(c, Some(uid)),
        ("GET", ["admin", "usage", "live"]) => reports::live(c, None),
        ("GET", ["admin", "usage", "metrics"]) => reports::metrics(c, cx),
        ("GET", ["usage", "cache"]) | ("GET", ["usage", "cache", "trend"]) => {
            reports::cache(c, cx, Some(uid))
        }
        ("GET", ["admin", "usage", "cache"]) | ("GET", ["admin", "usage", "cache", "trend"]) => {
            reports::cache(c, cx, None)
        }
        ("GET", ["site", "ranking"]) => reports::ranking(c, cx, None),
        ("GET", ["leaderboard"]) => reports::ranking(c, cx, Some(uid)),
        ("GET", ["ledger"]) | ("GET", ["admin", "ledger"]) => {
            let admin = path.len() > 1;
            let id = if admin {
                cx.query("user_id")
                    .parse::<i64>()
                    .map_err(|_| Error::bad("请指定用户"))?
            } else {
                uid
            };
            let reason = if admin { "" } else { cx.query("reason") };
            let limit = if admin {
                cx.n("limit", 100).clamp(1, 500)
            } else {
                cx.n("limit", 50).clamp(1, 200)
            };
            let filter = "FROM credit_ledger WHERE user_id=?1 AND (?2='' OR reason=?2)";
            let mut entries = rows(
                c,
                &format!(
                    "SELECT id,user_id,amount,reason,meta,balance_after,created_at {filter} ORDER BY id DESC LIMIT ?3 OFFSET ?4"
                ),
                params![id, reason, limit, cx.page().1],
            )?;
            for r in &mut entries {
                r["meta"] = decode(&r["meta"], json!({}));
            }
            if admin {
                return Ok(json!({"entries":entries}));
            }
            let mut result = one(c, "SELECT balance,total_spent FROM users WHERE id=?", [uid])?;
            result["entries"] = Value::Array(entries);
            result["total"] = json!(scalar(
                c,
                &format!("SELECT count(*) {filter}"),
                params![uid, reason]
            )?);
            Ok(result)
        }
        _ => auth::handle(app, c, cx, u),
    }
}
