use super::*;
use runtime::Worker;
pub(super) struct Login {
    pub(super) provider: Value,
    pub(super) expires: i64,
    owner: String,
    base: String,
    channel: String,
    mode: String,
    worker: Worker,
    auth: Value,
    prior: Value,
}
fn encoded_auth(auth: &Value) -> Result<String> {
    match text(&auth["type"]) {
        "api" => {
            required(auth, "key")?;
        }
        "oauth" => {
            required(auth, "access")?;
        }
        "none" => (),
        _ => return Err(Error::bad("供应商授权无效")),
    }
    let raw = auth.to_string();
    if raw.len() > 65536 {
        return Err(Error::bad("授权数据过大"));
    }
    Ok(raw)
}
fn seal(app: &App, id: &str, name: &str, auth: &Value) -> Result<String> {
    let raw = encoded_auth(auth)?;
    Ok(verification::cipher(app, &format!("plugin:{id}:{name}")).encrypt(raw.as_bytes()))
}
fn unseal(app: &App, id: &str, name: &str, token: &str) -> Result<Value> {
    let raw = verification::cipher(app, &format!("plugin:{id}:{name}"))
        .decrypt(token)
        .map_err(|_| Error::conflict("请重新连接账号"))?;
    serde_json::from_slice(&raw).map_err(|_| Error::conflict("授权不可用"))
}
fn bound(c: &Connection, id: &str, name: &str, base: &str) -> Result<Value> {
    let a = rows(
        c,
        "SELECT ch.*,a.id AS account_id,a.account_type,a.secret AS account_secret,a.group_ids AS account_groups,
                CASE WHEN json_type(a.secret,'$.magpie')='text' THEN json_extract(a.secret,'$.magpie') END token
         FROM accounts a JOIN channels ch ON ch.name=a.channel
         WHERE ch.type=? AND ch.name=? AND ch.base_url=? AND ch.model_map='{}' LIMIT 2",
        params![id, name, base],
    )?;
    if a.len() != 1
        || !a[0]["token"].is_string()
        || !channels::has(&setting(c, "disabled_channels", json!([]))?, name)
    {
        return Err(Error::conflict("只能重新连接当前插件的单账号下线渠道"));
    }
    // Match the destination used by Key imports as well as the credential
    // that would be replaced. Runtime counters and notes do not retarget it.
    let row = &a[0];
    let version = channels::import_version(row, &channels::key_groups(c)?[name]);
    Ok(json!({"id":row["account_id"],"type":row["account_type"],
              "secret":row["account_secret"],"groups":decode(&row["account_groups"],Value::Null),
              "version":version}))
}
fn save(app: &App, c: &Connection, s: Login, models: Vec<String>) -> Result<Value> {
    let id = required(&s.provider, "id")?;
    let p = provider(c, id)?;
    if p["enabled"] != true || p["integrity"] != s.provider["integrity"] || s.expires <= now() {
        return Err(Error::conflict("插件已变更或授权已失效"));
    }
    let channel = if s.channel.is_empty() {
        format!("mp-{}", auth::random_hex::<8>())
    } else {
        s.channel.clone()
    };
    let typ = match text(&s.auth["type"]) {
        "oauth" => "oauth",
        "api" => "apikey",
        _ => "token",
    };
    let secret = json!({"magpie":seal(app,id,&channel,&s.auth)?}).to_string();
    if !s.channel.is_empty() {
        if bound(c, id, &channel, &s.base)? != s.prior {
            return Err(Error::conflict("连接期间渠道配置或账号已变更，请重新连接"));
        }
        c.execute(
            "UPDATE accounts SET account_type=?,secret=?,updated_at=? WHERE id=?",
            params![typ, secret, now(), int(&s.prior["id"])],
        )?;
        c.execute(
            "UPDATE channels SET models=?,updated_at=? WHERE name=?",
            params![json!(models).to_string(), now(), channel],
        )?;
    } else {
        channels::save(
            c,
            &json!({"name":channel,"type":id,"base_url":s.base,"models":models}),
            None,
        )?;
        let mut disabled = keys::list_values(&setting(c, "disabled_channels", json!([]))?)?;
        disabled.push(channel.clone());
        put_setting(c, "disabled_channels", &json!(disabled))?;
        c.execute("INSERT INTO accounts(channel,identity,account_type,status,secret,meta,created_at,updated_at) VALUES(?1,?1,?2,'active',?3,'{\"magpie\":true}',?4,?4)",params![channel,typ,secret,now()])?;
    }
    Ok(json!({"mode":"connected","channel":channel,"models":models,"provider":describe(c,p)?}))
}
fn model_entries(list: &Value) -> Result<Vec<&str>> {
    if list.as_array().is_none_or(|a| a.len() > 1000) {
        return Err(Error::bad("请填写有效的模型列表"));
    }
    Ok(keys::list_entries(list)?
        .into_iter()
        .filter(|s| channels::valid_model(s))
        .collect())
}
fn connection_models(models: Vec<&str>) -> Result<Vec<String>> {
    channels::check_public_models(models.iter().copied())?;
    Ok(models.into_iter().map(str::to_owned).collect())
}
fn submitted_models(list: &Value) -> Result<Vec<String>> {
    // Upstream discovery can discard unsupported IDs. A manual submission
    // must be accepted as a whole or left available for correction.
    if !list.is_array() {
        return Err(Error::bad("请填写有效的模型列表"));
    }
    channels::submitted_models(list)
}
pub(super) async fn models(app: &App, id: &str, b: &Value) -> Result<Value> {
    let p = id.to_owned();
    let provider = app.db.run(move |c| provider(c, &p)).await?;
    let base = required(b, "base_url")?;
    accepts(&provider, base)?;
    let key = required(b, "api_key")?;
    if id == NATIVE {
        return crate::anthropic::models(app, base, key).await;
    }
    let items = runtime::invoke(
        app,
        &provider,
        json!({"operation":"models","base_url":base,"key":key}),
        15,
    )
    .await?;
    // Discovery returns upstream IDs. Only a connection using them as
    // public names must enforce case-insensitive uniqueness.
    let mut seen = std::collections::HashSet::new();
    let models = model_entries(&items)?
        .into_iter()
        .filter(|id| seen.insert(*id))
        .collect::<Vec<_>>();
    Ok(json!({"models":models}))
}
pub(super) async fn connect(app: &App, cx: &Call, uid: i64) -> Result<Value> {
    let b = &cx.body;
    let owner = hash(&format!(
        "{uid}:{}:{}",
        cx.bearer(),
        cx.cookie("bitapi_session")
    ));
    let first = cx.method == "POST" && cx.path.ends_with("/connect");
    let poll = cx.method == "GET" && cx.path.ends_with("/connect");
    let token = if first {
        auth::random(32)
    } else if poll {
        cx.header("x-magpie-login").to_owned()
    } else {
        required(b, "session")?.to_owned()
    };
    let mut submitted = None;
    let mut s = if first {
        let id = required(b, "provider")?.to_owned();
        let info = b.clone();
        let (provider, base, channel, prior) = app
            .db
            .run(move |c| {
                let p = provider(c, &id)?;
                if id == NATIVE
                    || p["integrity"] != info["integrity"]
                    || !info["method"].is_i64()
                    || !p["methods"]
                        .as_array()
                        .is_some_and(|a| a.iter().any(|x| x["id"] == info["method"]))
                {
                    return Err(Error::conflict("请重新选择登录方式"));
                }
                let base = info["inputs"]["baseURL"]
                    .as_str()
                    .filter(|s| !s.is_empty())
                    .unwrap_or_else(|| text(&p["base_url"]))
                    .trim_end_matches('/')
                    .to_owned();
                accepts(&p, &base)?;
                let name = text(&info["channel"]).to_owned();
                let prior = if name.is_empty() {
                    Value::Null
                } else {
                    bound(c, &id, &name, &base)?
                };
                Ok((p, base, name, prior))
            })
            .await?;
        if app.market.sessions.lock().await.len() >= 16 {
            return Err(Error::limited());
        }
        Login {
            worker: runtime::worker(app, &provider).await?,
            provider,
            base,
            channel,
            owner,
            expires: now() + 300,
            mode: String::new(),
            auth: Value::Null,
            prior,
        }
    } else {
        // Parse the user-supplied list outside the shared session lock.
        // Only the matching step may consume the result or report its error.
        let models = (!poll && b["cancel"] != true).then(|| submitted_models(&b["models"]));
        let mut sessions = app.market.sessions.lock().await;
        let session = sessions
            .get(&token)
            .filter(|s| s.owner == owner && s.expires > now())
            .ok_or_else(|| Error::conflict("授权已结束"))?;
        if let Some(models) = models
            && session.mode == "models"
        {
            // Leave the pending step and its original expiration intact on
            // a correctable validation error.
            submitted = Some(models.map_err(|e| e.with_code("provider_models_invalid"))?);
        }
        sessions.remove(&token).unwrap()
    };
    if b["cancel"] == true {
        return Ok(json!({"mode":"cancelled"}));
    }
    if poll {
        if s.mode != "auto" {
            return Err(Error::conflict("当前登录无需轮询"));
        }
        if s.auth.is_null() {
            s.auth = s.worker.invoke(json!({"operation":"finish"}), 5).await?["auth"].take()
        }
        let ready = s.auth.is_object();
        app.market.sessions.lock().await.insert(token, s);
        return Ok(json!({"ready":ready}));
    }
    let models = if let Some(models) = submitted {
        models
    } else {
        if s.auth.is_null() {
            if s.mode == "auto" {
                return Err(Error::conflict("请先完成登录"));
            }
            let req = if first {
                json!({"operation":"begin","method":b["method"],"inputs":b.get("inputs").cloned().unwrap_or(json!({})),"local":cx.ip.is_loopback()&&cx.header("x-forwarded-for").is_empty(),"key":b["key"]})
            } else {
                json!({"operation":"finish","code":b["code"]})
            };
            let reply = s.worker.invoke(req, 30).await?;
            if reply["auth"].is_null() {
                let url = url::Url::parse(required(&reply, "url")?)
                    .map_err(|_| Error::bad("登录地址无效"))?;
                if url.scheme() != "https"
                    || !url.username().is_empty()
                    || url.password().is_some()
                    || !matches!(text(&reply["mode"]), "auto" | "code" | "redirect")
                {
                    return Err(Error::bad("登录方式不支持"));
                }
                s.mode = text(&reply["mode"]).to_string();
                let out = json!({"session":token,"mode":s.mode,"remaining":s.expires-now(),"url":reply["url"],"instructions":reply["instructions"]});
                app.market.sessions.lock().await.insert(token, s);
                return Ok(out);
            }
            s.auth = reply["auth"].clone()
        }
        let result = s
            .worker
            .invoke(
                json!({"operation":"models","connect":true,"auth":s.auth,"base_url":s.base}),
                20,
            )
            .await?;
        s.auth = result["auth"].clone();
        connection_models(model_entries(&result["models"])?)?
    };
    if models.is_empty() {
        // Only offer the manual step for an authorization we can store.
        encoded_auth(&s.auth)?;
        s.mode = "models".into();
        let remaining = s.expires - now();
        app.market.sessions.lock().await.insert(token.clone(), s);
        return Ok(json!({"session":token,"mode":"models","remaining":remaining}));
    }
    let a = app.clone();
    app.db
        .run(move |c| write(c, |tx| save(&a, tx, s, models)))
        .await
}
// A diagnostic may persist a result only for the credential it actually
// used. Report this request's committed refreshes, including worker frames.
pub(crate) type Renewal = tokio::sync::watch::Sender<Option<String>>;
struct Credential {
    app: App,
    id: String,
    name: String,
    aid: i64,
    token: String,
    renewal: Option<Renewal>,
}
impl Credential {
    async fn update(&mut self, v: &Value) -> Result<()> {
        let next = seal(&self.app, &self.id, &self.name, v)?;
        let (old, n, aid, name) = (
            self.token.clone(),
            next.clone(),
            self.aid,
            self.name.clone(),
        );
        self.app.db.run(move |c| {
            if c.execute(
                "UPDATE accounts SET secret=json_set(secret,'$.magpie',?),updated_at=? WHERE id=? AND channel=? AND json_extract(secret,'$.magpie')=?",
                params![n,now(),aid,name,old],
            )? != 1 {
                return Err(Error::conflict("账号已更新，请重试"));
            }
            Ok(())
        }).await?;
        if let Some(renewal) = &self.renewal {
            renewal.send_replace(Some(next.clone()));
        }
        self.token = next;
        Ok(())
    }
}
pub(crate) struct Request<'a> {
    pub id: &'a str,
    pub channel: &'a str,
    pub base: &'a str,
    pub aid: i64,
    pub secret: &'a str,
    pub sealed: bool,
    pub renewal: Option<Renewal>,
    pub body: &'a Value,
    pub timeout: u64,
}
pub(crate) async fn send(app: &App, r: Request<'_>) -> Result<reqwest::Response> {
    let id = r.id.to_string();
    let p = app.db.run(move |c| provider(c, &id)).await?;
    accepts(&p, r.base)?;
    let mut w = runtime::worker(app, &p).await?;
    let mut cred = Credential {
        app: app.clone(),
        id: r.id.into(),
        name: r.channel.into(),
        aid: r.aid,
        token: r.secret.into(),
        renewal: r.renewal,
    };
    let stream = r.body["stream"] == true;
    let messages = p["messages"] == true;
    let body = if messages {
        anthropic::payload(r.body)?
    } else {
        r.body.clone()
    };
    let mut req = json!({"operation":"chat","base_url":r.base,"body":body,"upstream_model":r.body["model"],"model":r.body["model"],"stream":stream});
    if r.sealed {
        let mut a = unseal(app, r.id, r.channel, r.secret)?;
        if a["type"] == "oauth"
            && p["refresh_lead"].is_i64()
            && int(&a["expires"]) > 0
            && int(&a["expires"]) <= now() * 1000 + int(&p["refresh_lead"]).clamp(0, 3600000)
        {
            let next = w
                .invoke(json!({"operation":"refresh","auth":a}), 15)
                .await?;
            if next.is_object() {
                cred.update(&next).await?;
                a = next
            }
        }
        if a["type"] == "oauth" && int(&a["expires"]) > 0 && int(&a["expires"]) <= now() * 1000 {
            return Err(Error::unauthorized());
        }
        req["auth"] = a;
        req["persist"] = json!(true)
    } else {
        req["key"] = json!(r.secret)
    }
    let managed = r.sealed;
    let timeout = Duration::from_secs(r.timeout + 2);
    let deadline = tokio::time::Instant::now() + timeout;
    w.write(req, r.timeout).await?;
    let mut frames = Box::pin(async_stream::try_stream! {
      loop{
        let mut v=tokio::time::timeout_at(deadline,w.frame()).await.map_err(|_|Error::upstream("插件超时"))??;
        if managed&&v["auth"].is_object(){cred.update(&v["auth"]).await?;continue}
        if stream&&v["chunk"].is_object(){yield bytes::Bytes::from(format!("data: {}\n\n",v["chunk"]));continue}
        if v.get("result").is_none(){Err(Error::upstream("插件未返回结果"))?}
        if stream{yield bytes::Bytes::from_static(b"data: [DONE]\n\n")}else{yield bytes::Bytes::from(v["result"].take().to_string())}
        break
      }
    });
    use futures_util::StreamExt;
    let first: std::result::Result<bytes::Bytes, Error> =
        frames.next().await.ok_or_else(Error::internal)?;
    let chunks =
        futures_util::stream::once(std::future::ready(Ok::<_, Error>(first?))).chain(frames);
    let result = axum::http::Response::builder()
        .header(
            "content-type",
            if stream {
                "text/event-stream"
            } else {
                "application/json"
            },
        )
        .body(reqwest::Body::wrap_stream(chunks))
        .unwrap()
        .into();
    if messages {
        anthropic::convert(result, text(&r.body["model"]), stream).await
    } else {
        Ok(result)
    }
}
