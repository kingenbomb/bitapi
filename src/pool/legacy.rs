//! Compatibility for existing admin scripts. All paths pass the shared admin guard and write audit.
use super::*;
use futures_util::{StreamExt, stream};

fn stats(app: &App, c: &Connection) -> Result<Value> {
    let mut channels = json!({});
    let mut pool = json!({});
    for ch in channels::load(c)? {
        let name = text(&ch["name"]);
        channels[name] = json!({"models":ch["models"],"capabilities":ch.get("capabilities").cloned().unwrap_or_else(||json!([ch["kind"]])),"columns":["identity","status","last_check"],"registerable":false});
    }
    for v in rows(
        c,
        "SELECT channel,status,count(*) n,coalesce(sum(balance),0) bal FROM accounts GROUP BY channel,status",
        [],
    )? {
        let entry = &mut pool[text(&v["channel"])];
        entry["by_status"][text(&v["status"])] = v["n"].clone();
        entry["total"] = json!(int(&entry["total"]) + int(&v["n"]));
        entry["balance"] = json!(num(&entry["balance"]) + num(&v["bal"]));
    }
    let mcp = app
        .mcp
        .lock()
        .map_err(|_| Error::internal())?
        .snapshot(false);
    Ok(json!({"channels":channels,"pool":pool,"mcp":mcp}))
}
fn channel(c: &Connection, name: &str) -> Result<()> {
    if name.is_empty() || scalar(c, "SELECT count(*) FROM channels WHERE name=?", [name])? != 1 {
        return Err(Error::bad("未知渠道"));
    }
    Ok(())
}
fn import(c: &Connection, b: &Value) -> Result<Value> {
    let name = required(b, "channel")?;
    channel(c, name)?;
    let mut keys = Vec::new();
    for v in std::iter::once(&b["key"]).chain(b["keys"].as_array().into_iter().flatten()) {
        keys.extend(
            text(v)
                .split([',', '\r', '\n'])
                .map(str::trim)
                .filter(|x| !x.is_empty()),
        );
    }
    if keys.is_empty() {
        return Err(Error::bad("请提供 API Key"));
    }
    let mut n = 0;
    for key in &keys {
        let id = channels::import_identity(c, name, key, false)?;
        if scalar(
            c,
            "SELECT count(*) FROM accounts WHERE channel=? AND identity=?",
            params![name, id],
        )? == 0
        {
            save(
                c,
                &json!({"identity":id,"channel":name,"credentials":{"api_key":key},"status":"active"}),
                None,
            )?;
            n += 1;
        }
    }
    Ok(json!({"ok":true,"channel":name,"total":keys.len(),"imported":n,"skipped":keys.len()-n}))
}
fn report(c: &Connection, b: &Value) -> Result<Value> {
    let name = required(b, "channel")?;
    channel(c, name)?;
    let id = required(b, "identity")?;
    let old = one(
        c,
        "SELECT id,meta FROM accounts WHERE channel=? AND identity=?",
        params![name, id],
    )?;
    let secret = b["secret"]
        .get("api_key")
        .or_else(|| b.get("token"))
        .ok_or_else(|| Error::bad("缺少 API Key"))?;
    let aid = save(
        c,
        &json!({"identity":id,"channel":name,"credentials":{"api_key":secret},"status":"active"}),
        old["id"].as_i64(),
    )?;
    if let Some(m) = b["meta"].as_object()
        && decode(&old["meta"], json!({}))["usage"].is_null()
    {
        let mut safe = m.clone();
        for k in [
            "shared_by",
            "shared_key",
            "model_routes",
            "magpie",
            "parent_account_id",
            "admin_paused",
        ] {
            safe.remove(k);
        }
        c.execute(
            "UPDATE accounts SET meta=json_patch(meta,?) WHERE id=?",
            params![json!(safe).to_string(), aid],
        )?;
    }
    Ok(json!({"ok":true,"id":aid}))
}
fn remove(c: &Connection, cx: &Call) -> Result<Value> {
    let name = cx.query("channel");
    let identity = cx.query("identity");
    let single = cx.path == "/admin/account/delete";
    let purge = cx.path == "/admin/purge";
    if !purge || !name.is_empty() {
        channel(c, name)?
    }
    if single && identity.is_empty() {
        return Err(Error::bad("请选择一个账号"));
    }
    let ids = rows(
        c,
        "SELECT id FROM accounts WHERE (?1='' OR channel=?1) AND (NOT ?2 OR identity=?3)
        AND (NOT ?4 OR status='dead' OR (?1!='' AND status='exhausted'))",
        params![name, single, identity, purge],
    )?;
    for row in &ids {
        batch::change(c, int(&row["id"]), "delete", &Value::Null)?;
    }
    Ok(
        json!({"ok":true,"channel":if name.is_empty(){"all"}else{name},"identity":identity,"deleted":ids.len()}),
    )
}
pub(crate) fn handle(app: &App, c: &Connection, cx: &Call) -> Result<Value> {
    match (cx.method.as_str(), cx.path.as_str()) {
        ("GET", "/admin/stats") => stats(app, c),
        ("GET", "/admin/accounts") => {
            let mut data = list(app, c, cx, None)?;
            data["count"] = json!(data["accounts"].as_array().map_or(0, Vec::len));
            let mut filter = cx.clone();
            filter.q.remove("status");
            let (sql, args) = query(c, &filter, None)?;
            data["by_status"] = json!({});
            for v in rows(
                c,
                &format!("SELECT status,count(*) n FROM ({sql}) GROUP BY status"),
                params_from_iter(args.iter().map(bind)),
            )? {
                data["by_status"][text(&v["status"])] = v["n"].clone();
            }
            Ok(data)
        }
        ("POST", "/admin/accounts") => write(c, |tx| report(tx, &cx.body)),
        ("POST", "/admin/import-keys") => write(c, |tx| import(tx, &cx.body)),
        ("POST", "/admin/purge" | "/admin/channel/delete" | "/admin/account/delete") => {
            write(c, |tx| remove(tx, cx))
        }
        ("GET", "/admin/produce") => {
            channel(c, cx.query("channel"))?;
            Ok(json!({"channel":cx.query("channel"),"running":false,"done":0,"failed":0,"tail":[]}))
        }
        ("POST", "/admin/produce") => Err(Error::bad("当前渠道没有注册脚本")),
        _ => Err(Error::missing()),
    }
}
async fn detect(app: &App, id: i64, preview: bool) -> Result<Value> {
    let row=app.db.run(move|c|{
       let row=one(c,"SELECT a.channel,a.identity,a.secret,a.updated_at,json_extract(a.meta,'$.model_routes') routes,ch.base_url,ch.headers,ch.models,ch.model_map,
       p.url AS proxy,a.proxy_id FROM accounts a JOIN channels ch ON a.channel=ch.name LEFT JOIN pool_proxies p ON p.id=a.proxy_id AND p.enabled=1
       WHERE a.id=? AND ch.type IN ('openai','image','speech','video') AND ch.shared_key=0
       AND coalesce(json_extract(a.meta,'$.shared_by'),0)=0 AND (? OR coalesce(json_extract(a.meta,'$.admin_paused'),0)=0)",params![id,preview])?;
       if row.is_null()||int(&row["proxy_id"])>0&&row["proxy"].is_null(){return Err(Error::conflict("账号或代理暂不可用"))}
       Ok(row)
    }).await?;
    let secret = decode(&row["secret"], json!({}));
    let key = required(&secret, "api_key")?;
    let client = proxies::client(app, text(&row["proxy"]))?;
    let result = channels::models(
        client,
        required(&row, "base_url")?,
        key,
        &decode(&row["headers"], json!({})),
        false,
    )
    .await?;
    if preview {
        return Ok(json!({"upstream_models":result["models"],"source":"upstream"}));
    }
    let ch = json!({"models":decode(&row["models"], json!([])),
        "model_map":decode(&row["model_map"], json!({}))});
    let configured = account_models(
        &ch,
        &json!({"model_routes":channels::key_routes(&row["routes"])}),
    );
    let available = configured
        .as_array()
        .into_iter()
        .flatten()
        .filter(|m| {
            channels::has(
                &result["models"],
                ch["model_map"][text(m)].as_str().unwrap_or(text(m)),
            )
        })
        .map(|m| json!({"id":m,"name":m,"description":"","origin":"upstream"}))
        .collect::<Vec<_>>();
    let value =
        json!({"models":available,"allow_custom":false,"source":"upstream","checked_at":now()});
    app.db.run(move|c|{
       if c.execute("UPDATE accounts SET last_check=?,last_error='',status=CASE WHEN status='unchecked' THEN 'active' ELSE status END,
       meta=json_set(meta,'$.detected_models',json(?)) WHERE id=? AND secret=? AND updated_at=? AND channel=?
       AND EXISTS(SELECT 1 FROM channels WHERE name=accounts.channel AND base_url=? AND models=? AND model_map IS ?)",
       params![now(),value.to_string(),id,text(&row["secret"]),int(&row["updated_at"]),text(&row["channel"]),text(&row["base_url"]),text(&row["models"]),row["model_map"].as_str()])?!=1{return Err(Error::conflict("检测期间账号或渠道已变化"))}
       Ok(value)
    }).await
}
pub(crate) async fn probe(app: &App, id: i64, action: &str, cx: &Call) -> Result<Value> {
    if matches!(action,"sync"|"models/detect"|"action/refresh"|"action/usage"|"action/privacy") && app.db.run(move|c| scalar(c,"SELECT count(*) FROM accounts WHERE id=? AND channel='gpt' AND (json_extract(secret,'$.native') IS NOT NULL OR json_extract(meta,'$.parent_account_id') IS NOT NULL)",[id])).await?>0{
        return native::sync(app,id,action.trim_start_matches("action/"),cx).await;
    }
    if !matches!(action, "sync" | "models/detect") {
        return Err(Error::missing());
    }
    let models = detect(
        app,
        id,
        action == "models/detect" && cx.body["preview"] == true,
    )
    .await?;
    if action == "models/detect" {
        return Ok(models);
    }
    let (a, call) = (app.clone(), cx.clone());
    app.db.run(move |c| list(&a, c, &call, Some(id))).await
}
pub(crate) async fn scan(app: &App, name: &str) -> Result<Value> {
    let name = name.to_string();
    let ids=app.db.run(move|c|{
        if !name.is_empty(){channel(c,&name)?}
        rows(c,"SELECT a.id FROM accounts a JOIN channels ch ON ch.name=a.channel
        WHERE (?1='' OR a.channel=?1) AND ch.shared_key=0 AND ch.type IN ('openai','image','speech','video')
        AND a.status IN ('active','unchecked') AND coalesce(json_extract(a.meta,'$.admin_paused'),0)=0
        AND a.temp_until<=?2 AND a.upstream_until<=?2 AND (a.auto_pause_on_expired=0 OR a.account_expires_at=0 OR a.account_expires_at>?2)",params![name,now()])
    }).await?;
    let total = ids.len();
    let ok = stream::iter(ids)
        .map(|row| detect(app, int(&row["id"]), false))
        .buffer_unordered(4)
        .filter(|r| std::future::ready(r.is_ok()))
        .count()
        .await;
    Ok(json!({"ok":true,"result":{"total":total,"ok":ok,"failed":total-ok}}))
}
