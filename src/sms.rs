//! Registration challenge delivery. Previews construct a signed request locally
//! but never execute it or return the credential to the browser.
use crate::storage::Connection;
use crate::{db::*, *};
use hmac::{Hmac, Mac};
use rand::{Rng, rngs::OsRng};
use rusqlite::params;
use sha2::{Digest, Sha256};
use time::{OffsetDateTime, macros::format_description};

pub fn providers() -> Value {
    json!({"aliyun":"阿里云短信","aliyun_pnvs":"阿里云号码认证","tencent":"腾讯云短信","twilio":"Twilio","webhook":"通用 HTTPS 网关"})
}
pub fn phone(raw: &str) -> Result<String> {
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
pub fn validate(cfg: &Value, active: bool) -> Result<()> {
    let kind = text(&cfg["sms_provider"]);
    if providers()[kind].is_null() {
        return Err(Error::bad("暂不支持该短信服务商"));
    }
    let url = text(&cfg["sms_url"]);
    if !url.is_empty() {
        let endpoint = channels::base(url)?;
        if endpoint.scheme() != "https"
            || endpoint.port() == Some(0)
            || endpoint
                .host_str()
                .is_none_or(|h| h.trim_end_matches('.') == "localhost")
            || match endpoint.host() {
                Some(url::Host::Ipv4(a)) => !channels::public(a.into()),
                Some(url::Host::Ipv6(a)) => !channels::public(a.into()),
                _ => false,
            }
        {
            return Err(Error::bad("网关必须使用公网 HTTPS 地址"));
        }
    }
    if !active {
        return Ok(());
    }
    required(cfg, "sms_secret")?;
    if kind == "webhook" {
        required(cfg, "sms_url")?;
        return Ok(());
    }
    let id = required(cfg, "sms_access_id")?;
    required(cfg, "sms_sign")?;
    if kind == "twilio" {
        if id.len() != 34
            || !id.starts_with("AC")
            || !id[2..].bytes().all(|x| x.is_ascii_hexdigit())
        {
            return Err(Error::bad("Twilio Account SID 无效"));
        }
        if !text(&cfg["sms_text"]).contains("{code}") {
            return Err(Error::bad("短信正文必须包含 {code}"));
        }
    } else {
        required(cfg, "sms_template")?;
        if kind == "tencent" {
            required(cfg, "sms_app_id")?;
        }
    }
    Ok(())
}
fn digest(data: &str) -> String {
    hex::encode(Sha256::digest(data.as_bytes()))
}
fn mac(key: &[u8], data: &str) -> [u8; 32] {
    let mut h = Hmac::<Sha256>::new_from_slice(key).expect("HMAC");
    h.update(data.as_bytes());
    h.finalize().into_bytes().into()
}
fn build(
    client: &reqwest::Client,
    cfg: &Value,
    phone: &str,
    code: &str,
) -> Result<reqwest::Request> {
    validate(cfg, true)?;
    let kind = text(&cfg["sms_provider"]);
    let secret = text(&cfg["sms_secret"]);
    let minutes = int(&cfg["sms_minutes"]);
    let sign = text(&cfg["sms_sign"]);
    let tpl = text(&cfg["sms_template"]);
    let id = text(&cfg["sms_access_id"]);
    let include = cfg["sms_include_minutes"] == true;
    let time = OffsetDateTime::now_utc();
    let req = match kind {
        "aliyun" | "aliyun_pnvs" => {
            let pnvs = kind == "aliyun_pnvs";
            let host = if pnvs {
                "dypnsapi.aliyuncs.com"
            } else {
                "dysmsapi.aliyuncs.com"
            };
            let action = if pnvs { "SendSmsVerifyCode" } else { "SendSms" };
            let mut args = json!({"code":code});
            if include {
                args["min"] = json!(minutes.to_string());
            }
            let mut form = url::form_urlencoded::Serializer::new(String::new());
            form.append_pair(
                if pnvs { "PhoneNumber" } else { "PhoneNumbers" },
                phone.strip_prefix("+86").unwrap_or(phone),
            )
            .append_pair("SignName", sign)
            .append_pair("TemplateCode", tpl)
            .append_pair("TemplateParam", &args.to_string());
            if pnvs {
                form.append_pair("ValidTime", &(minutes * 60).to_string())
                    .append_pair("Interval", &int(&cfg["code_cooldown"]).to_string());
            }
            let body = form.finish();
            let sha = digest(&body);
            let date = time
                .format(format_description!(
                    "[year]-[month]-[day]T[hour]:[minute]:[second]Z"
                ))
                .map_err(|_| Error::internal())?;
            let nonce = auth::random_hex::<16>();
            let headers = [
                ("host", host),
                ("x-acs-action", action),
                ("x-acs-content-sha256", &sha),
                ("x-acs-date", &date),
                ("x-acs-signature-nonce", &nonce),
                ("x-acs-version", "2017-05-25"),
            ];
            let names = headers.map(|p| p.0).join(";");
            let mut canonical = String::new();
            let mut req = client
                .post(format!("https://{host}/"))
                .header(header::CONTENT_TYPE, "application/x-www-form-urlencoded")
                .body(body);
            for (k, v) in headers {
                canonical.push_str(&format!("{k}:{v}\n"));
                req = req.header(k, v);
            }
            let hash = digest(&format!("POST\n/\n\n{canonical}\n{names}\n{sha}"));
            let sig = hex::encode(mac(secret.as_bytes(), &format!("ACS3-HMAC-SHA256\n{hash}")));
            req.header(
                header::AUTHORIZATION,
                format!("ACS3-HMAC-SHA256 Credential={id},SignedHeaders={names},Signature={sig}"),
            )
        }
        "tencent" => {
            let stamp = time.unix_timestamp();
            let date = time.date().to_string();
            let mut args = vec![code.to_string()];
            if include {
                args.push(minutes.to_string());
            }
            let body=json!({"SmsSdkAppId":cfg["sms_app_id"],"PhoneNumberSet":[phone],"SignName":sign,"TemplateId":tpl,"TemplateParamSet":args}).to_string();
            let mime = "application/json; charset=utf-8";
            let host = "sms.tencentcloudapi.com";
            let hash = digest(&format!(
                "POST\n/\n\ncontent-type:{mime}\nhost:{host}\n\ncontent-type;host\n{}",
                digest(&body)
            ));
            let scope = format!("{date}/sms/tc3_request");
            let key = mac(format!("TC3{secret}").as_bytes(), &date);
            let key = mac(&mac(&key, "sms"), "tc3_request");
            let sig = hex::encode(mac(
                &key,
                &format!("TC3-HMAC-SHA256\n{stamp}\n{scope}\n{hash}"),
            ));
            client.post(format!("https://{host}/")).body(body).header(header::CONTENT_TYPE,mime)
                .header("x-tc-action","SendSms").header("x-tc-timestamp",stamp).header("x-tc-version","2021-01-11")
                .header("x-tc-region","ap-guangzhou").header(header::AUTHORIZATION,
                    format!("TC3-HMAC-SHA256 Credential={id}/{scope}, SignedHeaders=content-type;host, Signature={sig}"))
        }
        "twilio" => {
            let body = text(&cfg["sms_text"])
                .replace("{code}", code)
                .replace("{minutes}", &minutes.to_string());
            client
                .post(format!(
                    "https://api.twilio.com/2010-04-01/Accounts/{id}/Messages.json"
                ))
                .basic_auth(id, Some(secret))
                .form(&[("From", sign), ("To", phone), ("Body", body.as_str())])
        }
        "webhook" => client.post(text(&cfg["sms_url"])).bearer_auth(secret).json(
            &json!({"phone":phone,"code":code,"expires_in":minutes*60,"template":tpl,"sign":sign}),
        ),
        _ => return Err(Error::bad("短信配置无效")),
    };
    req.timeout(Duration::from_secs(12))
        .build()
        .map_err(|_| Error::bad("无法构造短信请求"))
}
fn decrypted(app: &App, mut cfg: Value) -> Value {
    cfg["sms_secret"] = json!(verification::decrypt(app, &cfg, "sms_secret").unwrap_or_default());
    cfg
}
pub fn preview(app: &App, c: &Connection, b: &Value) -> Result<Value> {
    let cfg = decrypted(app, verification::draft(app, c, b)?);
    build(&app.client, &cfg, "+8613800000000", "123456")?;
    Ok(json!({"ok":true,"simulated":true,"provider":providers()[text(&cfg["sms_provider"])]}))
}
fn accepted(kind: &str, r: &Value) -> bool {
    match kind {
        "aliyun" | "aliyun_pnvs" => r["Code"] == "OK",
        "tencent" => r["Response"]["SendStatusSet"]
            .as_array()
            .is_some_and(|arr| arr.len() == 1 && arr[0]["Code"] == "Ok"),
        "twilio" => {
            !text(&r["sid"]).is_empty() && !matches!(text(&r["status"]), "undelivered" | "failed")
        }
        "webhook" => r["success"] == true,
        _ => false,
    }
}
async fn send(app: &App, cfg: &Value, phone: &str, code: &str) -> Result<bool> {
    let req = build(&app.client, cfg, phone, code)?;
    let client = channels::public_client(req.url()).await?;
    let fail = || Error::upstream("短信网关请求失败");
    let mut res = client.execute(req).await.map_err(|_| fail())?;
    if !res.status().is_success() {
        return Ok(false);
    }
    let mut bytes = vec![];
    while let Some(p) = res.chunk().await.map_err(|_| fail())? {
        if bytes.len() + p.len() > 65536 {
            return Ok(false);
        }
        bytes.extend_from_slice(&p);
    }
    Ok(accepted(
        text(&cfg["sms_provider"]),
        &serde_json::from_slice(&bytes).map_err(|_| fail())?,
    ))
}
fn proof(app: &App, parts: &[&str]) -> String {
    hex::encode(auth::sign(
        &app.cfg.jwt,
        &format!("sms\0{}", parts.join("\0")),
    ))
}
pub async fn challenge(app: &App, cx: Arc<Call>) -> Result<Value> {
    let worker = app.clone();
    let (cfg,number,key,token,code)=app.db.run(move|c|write(c,|tx|{
        let number=phone(required(&cx.body,"phone")?)?;
        let email=registration::email(tx,&cx.body)?;
        let cfg=decrypted(&worker,verification::policy(tx)?);
        if cfg["sms_enabled"]!=true{return Err(Error::forbidden("未开启注册短信验证"));}
        let key=proof(&worker,&[&number]);
        let code=format!("{:06}",OsRng.gen_range(0..1_000_000));
        let token=proof(&worker,&[&number,&email,&code]);
        let at=now();
        let cooldown=int(&cfg["code_cooldown"]);
        if scalar(tx,"SELECT count(*) FROM registration_sms WHERE phone_hash=? AND created_at>?",params![key,at-cooldown])?>0{return Err(Error::limited());}
        registration::limit(&worker,&cx,"sms",&key,15,5)?;
        tx.execute("DELETE FROM registration_sms WHERE expires_at<=? AND created_at<=?",params![at,at-cooldown])?;
        tx.execute("INSERT INTO registration_sms(phone_hash,proof,created_at,expires_at) VALUES(?,?,?,?) ON CONFLICT(phone_hash) DO UPDATE SET proof=excluded.proof,created_at=excluded.created_at,expires_at=excluded.expires_at,attempts=0,sent=0",
            params![key,token,at,at+60*int(&cfg["sms_minutes"])])?;
        Ok((cfg,number,key,token,code))
    })).await?;
    let sent = send(app, &cfg, &number, &code).await.unwrap_or(false);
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
pub fn consume(app: &App, c: &Connection, cfg: &Value, email: &str, b: &Value) -> Result<bool> {
    if cfg["sms_enabled"] != true {
        return Ok(true);
    }
    let phone = phone(text(&b["phone"]))?;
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
