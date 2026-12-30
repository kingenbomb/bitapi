//! SMTP runs on the blocking executor, outside DB write transactions.
use crate::storage::Connection;
use crate::{db::*, *};
use lettre::{
    Address, Message, SmtpTransport, Transport, message::Mailbox,
    transport::smtp::authentication::Credentials,
};
use rusqlite::params;
use sha2::{Digest, Sha256};

fn templates() -> Value {
    json!({
        "verify":["[{site}] 邮箱验证码 {code}","你的 {site} 验证码为 {code}，{minutes} 分钟内有效。请勿转发。"],
        "reset":["[{site}] 重置密码","请在 {minutes} 分钟内打开链接设置新密码，链接仅可用一次。\n{link}"],
        "test":["[{site}] SMTP 测试邮件","这是一封来自 {site} 的测试邮件。"],
        "login":["账号登录提醒","账号刚刚登录。如非本人操作，请及时修改密码，使旧会话失效。\n{link}"],
        "balance":["[{site}] 余额不足提醒","您的账户余额已低于提醒阈值，请及时查看钱包并充值。\n{link}"],
        "ticket":["你的工单有新回复","请登录控制台查看处理结果。\n{link}"],
        "alert":["模型服务状态变化","模型服务状态有变化，请进入后台核对。\n{link}"],
        "export":["个人资料包已生成","资料包已就绪，请在有效期内登录下载。\n{link}"]
    })
}
pub fn preferences(c: &Connection) -> Result<Value> {
    let saved = setting(c, "notification_settings", json!({}))?;
    let mut v = json!({"revision":int(&saved["revision"]),"recipients":saved.get("recipients").cloned().unwrap_or_else(||json!([])),
        "subjects":{},"bodies":{},"reminders":{}});
    for (k, parts) in templates().as_object().unwrap() {
        v["subjects"][k] = saved["subjects"].get(k).unwrap_or(&parts[0]).clone();
        v["bodies"][k] = saved["bodies"].get(k).unwrap_or(&parts[1]).clone();
        if matches!(
            k.as_str(),
            "login" | "balance" | "ticket" | "export" | "alert"
        ) {
            v["reminders"][k] = json!(saved["reminders"][k].as_bool().unwrap_or(true));
        }
    }
    Ok(v)
}
pub fn address(s: &str) -> Result<Address> {
    s.parse::<Address>()
        .map_err(|_| Error::bad("无效的邮箱地址"))
}
pub fn config(c: &Connection) -> Result<Value> {
    let mut data = json!({"mail_enabled":!matches!(opt("MAIL_ENABLED","true").to_lowercase().as_str(),"0"|"false"|"off"),
        "smtp_port":opt("SMTP_PORT","465").parse::<u16>().unwrap_or(465),"smtp_security":opt("SMTP_SECURITY","ssl"),
        "smtp_host":opt("SMTP_HOST",""),"smtp_user":opt("SMTP_USER",""),"smtp_pass":opt("SMTP_PASS",""),
        "smtp_from":opt("SMTP_FROM",""),"smtp_from_name":opt("SMTP_FROM_NAME",""),"site_url":opt("SITE_URL","http://127.0.0.1:8181")});
    for (key, val) in data.as_object_mut().unwrap() {
        *val = setting(c, key, val.clone())?;
    }
    Ok(data)
}
pub fn configured(cfg: &Value) -> bool {
    cfg["mail_enabled"] == true
        && !text(&cfg["smtp_host"]).is_empty()
        && address(text(&cfg["smtp_from"])).is_ok()
}
pub fn admin(c: &Connection, v: &mut Value) -> Result<()> {
    let mut cfg = config(c)?;
    v["smtp_pass_set"] = json!(!text(&cfg["smtp_pass"]).is_empty());
    v["smtp_configured"] = json!(configured(&cfg));
    v["mail_configured"] = v["smtp_configured"].clone();
    for k in cfg.as_object().unwrap().keys() {
        v["from_db"][k] = json!(!setting(c, k, Value::Null)?.is_null());
    }
    cfg.as_object_mut().unwrap().remove("smtp_pass");
    for (k, x) in cfg.as_object().unwrap() {
        v[k] = x.clone();
    }
    Ok(())
}
pub fn valid(key: &str, v: &Value) -> bool {
    let s = text(v);
    match key {
        "mail_enabled" => v.is_boolean(),
        "smtp_security" => matches!(s, "ssl" | "starttls" | "none"),
        "smtp_port" => (1..=65535).contains(&int(v)),
        "smtp_from" => v.is_string() && (s.is_empty() || address(s).is_ok()),
        "smtp_host" => {
            v.is_string()
                && (s.is_empty()
                    || s.len() <= 255
                        && s.bytes()
                            .all(|x| x.is_ascii_alphanumeric() || b".:-".contains(&x)))
        }
        "smtp_user" | "smtp_pass" | "smtp_from_name" => {
            v.is_string() && s.len() <= 2048 && !s.contains(['\r', '\n'])
        }
        "site_url" => {
            v.is_string()
                && (s.is_empty()
                    || url::Url::parse(s).is_ok_and(|u| {
                        matches!(u.scheme(), "http" | "https")
                            && u.has_host()
                            && u.username().is_empty()
                            && u.password().is_none()
                            && u.query().is_none()
                            && u.fragment().is_none()
                    }))
        }
        _ => false,
    }
}
pub fn view(c: &Connection, cx: &Call) -> Result<Value> {
    let kind = cx.query("kind");
    let cfg = config(c)?;
    let history=rows(c,"SELECT id,kind,substr(recipient,1,10) recipient,state,attempts,updated_at,target_id,(state='failed' AND kind IN ('ticket','alert')) retry FROM delivery_log
        WHERE ?1='' OR kind=?1 ORDER BY id DESC LIMIT 20 OFFSET ?2",params![kind,cx.page().1])?;
    Ok(
        json!({"current":preferences(c)?,"configured":configured(&cfg),"history":history,"templates":templates(),
        "names":{"verify":"邮箱验证","reset":"密码重置","test":"测试邮件","login":"登录提醒","balance":"余额不足提醒","ticket":"售后通知","alert":"服务告警","export":"资料导出"},
        "total":scalar(c,"SELECT count(*) FROM delivery_log WHERE ?1='' OR kind=?1",[kind])?,
        "failed":scalar(c,"SELECT count(*) FROM (SELECT state FROM delivery_log ORDER BY id DESC LIMIT 100) WHERE state='failed'",[])?}),
    )
}
fn validate_text(subject: &str, body: &str) -> Result<()> {
    if subject.trim().is_empty()
        || subject.contains(['\r', '\n'])
        || subject.chars().count() > 100
        || body.trim().is_empty()
        || body.chars().count() > 4000
    {
        return Err(Error::bad("请检查单行主题和正文长度"));
    }
    Ok(())
}
pub fn save(c: &Connection, b: &Value) -> Result<Value> {
    write(c, |tx| {
        let mut v = preferences(tx)?;
        if b["revision"] != v["revision"] {
            return Err(Error::conflict("通知设置已变化"));
        }
        let list = keys::list_values(&b["recipients"])?;
        if list.len() > 50 {
            return Err(Error::bad("收件人过多"));
        }
        for a in &list {
            address(a)?;
        }
        v["recipients"] = json!(list);
        for (k, t) in templates().as_object().unwrap() {
            let subject = required(&b["subjects"], k)?;
            let body = required(&b["bodies"], k)?;
            validate_text(subject, body)?;
            let mut check = format!("{subject}{body}").replace("{site}", "");
            if subject.contains("{link}") {
                return Err(Error::bad("请将链接放在正文中"));
            }
            for tag in ["{link}", "{code}", "{minutes}"] {
                if text(&t[1]).contains(tag) {
                    check = check.replace(tag, "");
                    if matches!(k.as_str(), "verify" | "reset") && !body.contains(tag) {
                        return Err(Error::bad("正文必须保留验证码或重置链接和有效期"));
                    }
                }
            }
            if check.contains(['{', '}']) {
                return Err(Error::bad("模板包含未知变量"));
            }
            v["subjects"][k] = json!(subject);
            v["bodies"][k] = json!(body);
            if v["reminders"].get(k).is_some() {
                v["reminders"][k] = json!(
                    b["reminders"][k]
                        .as_bool()
                        .ok_or_else(|| Error::bad("提醒设置无效"))?
                );
            }
        }
        v["revision"] = json!(int(&v["revision"]) + 1);
        put_setting(tx, "notification_settings", &v)?;
        Ok(v)
    })
}
fn send(cfg: &Value, to: &str, subject: &str, body: String) -> Result<()> {
    if !configured(cfg) {
        return Err(Error::new(
            StatusCode::SERVICE_UNAVAILABLE,
            "未配置邮件服务".into(),
        ));
    }
    let sender = Mailbox::new(
        cfg["smtp_from_name"]
            .as_str()
            .filter(|s| !s.is_empty())
            .map(str::to_owned),
        address(text(&cfg["smtp_from"]))?,
    );
    let mail = Message::builder()
        .from(sender)
        .to(Mailbox::new(None, address(to)?))
        .subject(subject)
        .body(body)
        .map_err(|_| Error::bad("邮件格式无效"))?;
    let host = required(cfg, "smtp_host")?;
    let mut builder = match text(&cfg["smtp_security"]) {
        "ssl" => SmtpTransport::relay(host).map_err(|_| Error::bad("SMTP TLS 配置错误"))?,
        "starttls" => {
            SmtpTransport::starttls_relay(host).map_err(|_| Error::bad("SMTP STARTTLS 配置错误"))?
        }
        "none" => SmtpTransport::builder_dangerous(host),
        _ => return Err(Error::bad("SMTP 安全模式无效")),
    }
    .port(u16::try_from(int(&cfg["smtp_port"])).map_err(|_| Error::bad("端口无效"))?)
    .timeout(Some(Duration::from_secs(12)));
    if let Some(user) = cfg["smtp_user"].as_str().filter(|s| !s.is_empty()) {
        builder = builder.credentials(Credentials::new(
            user.to_owned(),
            text(&cfg["smtp_pass"]).to_owned(),
        ));
    }
    builder.build().send(&mail).map_err(|e| {
        Error::upstream(if e.is_timeout() {
            "SMTP 连接超时"
        } else if e.is_permanent() {
            "SMTP 拒绝投递，请检查凭据及收件人"
        } else {
            "SMTP 发信失败，请检查连接与配置"
        })
    })?;
    Ok(())
}
pub fn deliver(c: &Connection, to: &str, kind: &str, vars: &Value) -> Result<()> {
    if !c.is_autocommit() {
        return Err(Error::internal());
    }
    let cfg = config(c)?;
    let pref = preferences(c)?;
    let site = setting(c, "site_name", json!("bit-api"))?;
    let render = |s: &str| {
        s.replace("{site}", text(&site))
            .replace("{code}", vars["code"].as_str().unwrap_or("123456"))
            .replace(
                "{link}",
                vars["link"].as_str().unwrap_or("https://example.org/reset"),
            )
            .replace(
                "{minutes}",
                &vars["minutes"].as_i64().unwrap_or(10).to_string(),
            )
    };
    let subject = match text(&vars["subject"]).trim() {
        "" => render(required(&pref["subjects"], kind)?),
        s => s.to_owned(),
    };
    let body = match text(&vars["body"]).trim() {
        "" => render(required(&pref["bodies"], kind)?),
        s => s.to_owned(),
    };
    let recipient = hex::encode(Sha256::digest(to.to_lowercase().as_bytes()));
    let id = if let Some(id) = vars["retry_id"].as_i64() {
        if c.execute("UPDATE delivery_log SET state='sending',attempts=attempts+1,updated_at=? WHERE id=? AND kind=? AND recipient=? AND state='failed'",params![now(),id,kind,recipient])?!=1{return Err(Error::conflict("此通知已经处理"))}
        id
    } else {
        c.execute("INSERT INTO delivery_log(kind,recipient,ref,state,attempts,updated_at,target_id) VALUES(?,?,?,'sending',1,?,?)",
           params![kind,recipient,auth::random(16),now(),vars["target_id"].as_i64()])?;
        c.last_insert_rowid()
    };
    let res = send(&cfg, to, &subject, body);
    c.execute(
        "UPDATE delivery_log SET state=?,updated_at=? WHERE id=?",
        params![if res.is_ok() { "sent" } else { "failed" }, now(), id],
    )?;
    res
}
pub fn test(c: &Connection, b: &Value) -> Result<Value> {
    let kind = b["template"].as_str().unwrap_or("test");
    if templates().get(kind).is_none() {
        return Err(Error::bad("模板不存在"));
    }
    let to = required(b, "to")?;
    address(to)?;
    let subject = text(&b["subject"]);
    let body = text(&b["body"]);
    if subject.contains(['\r', '\n'])
        || subject.chars().count() > 100
        || body.chars().count() > 4000
    {
        return Err(Error::bad("邮件格式无效"));
    }
    deliver(c, to, kind, b)?;
    Ok(json!({"ok":true,"sent":true}))
}

pub fn can_notify(c: &Connection, u: &Value) -> Result<bool> {
    Ok(int(&u["email_verified_at"]) > 0 && configured(&config(c)?))
}
pub fn login_preference(c: &Connection, u: &Value, b: &Value) -> Result<Value> {
    let enabled = b["enabled"]
        .as_bool()
        .ok_or_else(|| Error::bad("请设置是否发送登录邮件"))?;
    let uid = int(&u["id"]);
    write(c, |tx| {
        let current = one(
            tx,
            "SELECT email_verified_at FROM users WHERE id=? AND status='active'",
            [uid],
        )?;
        if current.is_null() {
            return Err(Error::unauthorized());
        }
        if enabled && !can_notify(tx, &current)? {
            return Err(Error::bad("需要已验证邮箱和已配置的邮件服务"));
        }
        tx.execute("INSERT INTO user_preferences(user_id,login_email) VALUES(?,?) ON CONFLICT(user_id) DO UPDATE SET login_email=excluded.login_email",params![uid,enabled])?;
        event(
            tx,
            uid,
            if enabled {
                "开启登录邮件"
            } else {
                "关闭登录邮件"
            },
            "",
        )?;
        Ok(json!({"ok":true}))
    })
}
pub fn notify_login(c: &Connection, uid: i64) -> Result<()> {
    let opted = one(
        c,
        "SELECT email FROM user_preferences p JOIN users u ON p.user_id=u.id WHERE p.user_id=? AND u.email_verified_at>0 AND p.login_email=1",
        [uid],
    )?;
    if let Some(email) = opted["email"].as_str()
        && preferences(c)?["reminders"]["login"] == true
    {
        let cfg = config(c)?;
        if configured(&cfg) {
            let link = format!(
                "{}/portal#/profile",
                text(&cfg["site_url"]).trim_end_matches('/')
            );
            deliver(c, email, "login", &json!({"link":link}))?;
        }
    }
    Ok(())
}

pub fn retry(c: &Connection, id: i64) -> Result<Value> {
    let r = one(
        c,
        "SELECT * FROM delivery_log WHERE id=? AND state='failed'",
        [id],
    )?;
    let kind = text(&r["kind"]);
    let target = int(&r["target_id"]);
    let pref = preferences(c)?;
    if !matches!(kind, "alert" | "ticket") || pref["reminders"][kind] != true {
        return Err(Error::conflict("仅可重试已启用但发送失败的告警或工单通知"));
    }
    let matches =
        |s: &str| hex::encode(Sha256::digest(s.to_lowercase().as_bytes())) == r["recipient"];
    let addr=if kind=="ticket"{
   let row=one(c,"SELECT u.email,n.address_hash FROM case_notices n JOIN service_cases s ON n.case_id=s.id JOIN users u ON s.user_id=u.id WHERE n.case_id=? AND u.email_verified_at>0 AND u.status='active'",[target])?;
   let s=text(&row["email"]);
   (matches(s)&&hex::encode(Sha256::digest(s.as_bytes()))==row["address_hash"]).then(||s.to_owned())
 }else{keys::list_values(&pref["recipients"])?.into_iter().find(|s|matches(s))}.ok_or_else(||Error::conflict("原收件人已变更或授权已撤销"))?;
    let url = format!(
        "{}/portal#/{}",
        text(&config(c)?["site_url"]).trim_end_matches('/'),
        if kind == "ticket" {
            format!("support?id={target}")
        } else {
            "admin?tab=model-status".to_string()
        }
    );
    deliver(c, &addr, kind, &json!({"link":url,"retry_id":id}))?;
    Ok(json!({"ok":true}))
}
