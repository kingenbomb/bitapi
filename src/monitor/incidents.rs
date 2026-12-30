//! Legacy operations APIs. Public status uses the visible catalog, staff traces use a field allowlist.
use super::*;
fn slow() -> i64 {
    opt("MODEL_STATUS_SLOW_MS", "10000")
        .parse()
        .unwrap_or(10000)
}
fn signal(v: &Value) -> &'static str {
    if v["ok"].is_null() {
        "unknown"
    } else if v["ok"] == -1 {
        "empty"
    } else if v["ok"] != 1 {
        "failed"
    } else if grade(v) == 2 {
        "slow"
    } else {
        "ok"
    }
}
fn event(
    c: &Connection,
    id: i64,
    action: &str,
    at: i64,
    actor: Option<i64>,
    note: &str,
) -> Result<i64> {
    c.execute(
        "INSERT INTO incident_events(incident_id,action,at,actor_id,note) VALUES(?,?,?,?,?)",
        params![id, action, at, actor, note],
    )?;
    Ok(c.last_insert_rowid())
}
pub(crate) fn observe(c: &Connection, probe: i64) -> Result<Option<i64>> {
    let sample = one(c, "SELECT * FROM model_status WHERE id=?", [probe])?;
    let (ch, model, at) = (
        text(&sample["channel"]),
        text(&sample["model"]),
        int(&sample["checked_at"]),
    );
    if sample.is_null()
        || scalar(
            c,
            "SELECT EXISTS(SELECT 1 FROM model_status WHERE channel=? AND model=? AND checked_at>?)",
            params![ch, model, at],
        )? == 1
    {
        return Ok(None);
    }
    let kind = signal(&sample);
    let old = one(
        c,
        "SELECT * FROM service_incidents WHERE channel=? AND model=? AND closed_at IS NULL",
        params![ch, model],
    )?;
    if old.is_null() {
        if kind == "ok" {
            return Ok(None);
        }
        c.execute("INSERT INTO service_incidents(channel,model,state,signal,started_at,last_at,last_probe,occurrences,revision) VALUES(?,?,'open',?,?,?,?,1,1)",params![ch,model,kind,at,at,probe])?;
        return Ok(Some(event(c, c.last_insert_rowid(), kind, at, None, "")?));
    }
    let id = int(&old["id"]);
    let state = if kind == "ok" {
        "verifying"
    } else if old["state"] == "verifying" {
        if old["owner"].is_null() {
            "open"
        } else {
            "ack"
        }
    } else {
        text(&old["state"])
    };
    let changed = old["signal"] != kind;
    c.execute("UPDATE service_incidents SET signal=?,state=?,last_at=?,last_probe=?,occurrences=occurrences+?,revision=revision+? WHERE id=?",params![kind,state,at,probe,kind!="ok",changed,id])?;
    if changed {
        Ok(Some(event(c, id, kind, at, None, "")?))
    } else {
        Ok(None)
    }
}
fn publication(c: &Connection, model: &str) -> Result<&'static str> {
    let data = rows(
        c,
        "SELECT signal FROM service_incidents WHERE model=? AND closed_at IS NULL",
        [model],
    )?;
    Ok(if data.is_empty() {
        "restored"
    } else if data
        .iter()
        .any(|r| matches!(text(&r["signal"]), "empty" | "failed"))
    {
        "disruption"
    } else if data.iter().any(|r| r["signal"] == "slow") {
        "degraded"
    } else {
        "verifying"
    })
}
fn responders(c: &Connection) -> Result<Vec<i64>> {
    let mut result = vec![];
    for u in rows(
        c,
        "SELECT id,role FROM users WHERE status='active' AND (role='admin' OR id IN (SELECT user_id FROM staff_access))",
        [],
    )? {
        let perms = staff::permissions(c, &u)?;
        if api_fields::has(&perms, "respond") && api_fields::has(&perms, "incidents") {
            result.push(int(&u["id"]))
        }
    }
    Ok(result)
}
fn change(c: &Connection, id: i64, u: &Value, b: &Value) -> Result<Value> {
    let action = required(b, "action")?;
    staff::require(
        c,
        u,
        &[
            "incidents",
            if action == "publish" {
                "publish"
            } else {
                "respond"
            },
        ],
    )?;
    let row = one(c, "SELECT * FROM service_incidents WHERE id=?", [id])?;
    if row.is_null() || row["revision"] != b["revision"] {
        return Err(Error::conflict("事件已变化，请刷新"));
    }
    let mut state = text(&row["state"]);
    let mut owner = row["owner"].as_i64();
    let mut closed = row["closed_at"].as_i64();
    let mut note = text(&b["note"]).trim().to_owned();
    let uid = int(&u["id"]);
    if note.chars().count() > 500 {
        return Err(Error::bad("处理记录过长"));
    }
    match action {
        "publish" => {
            let model = required(&row, "model")?;
            let p = publication(c, model)?;
            if b["expected"] != p {
                return Err(Error::conflict("公开状态已变化"));
            }
            c.execute("INSERT INTO status_publications(model,state,at,actor_id,incident_id) VALUES(?,?,?,?,?)",params![model,p,now(),uid,id])?;
            note = p.to_owned();
        }
        _ if closed.is_some() => return Err(Error::conflict("事件已关闭")),
        "ack" if state == "open" => {
            state = "ack";
            owner = Some(uid)
        }
        "assign" => {
            let assignee = int(&b["assignee"]);
            if !responders(c)?.contains(&assignee) {
                return Err(Error::bad("请选择在职处理人"));
            }
            owner = Some(assignee);
            if state == "open" {
                state = "ack"
            }
            note = format!("#{assignee} {note}");
        }
        "resolve" if state == "verifying" && !note.is_empty() => {
            if now() - int(&row["last_at"]) > 2 * interval_for(&config(c)?, text(&row["model"])) {
                return Err(Error::conflict("恢复检测已过期"));
            }
            state = "closed";
            closed = Some(now())
        }
        "note" if !note.is_empty() => (),
        _ => return Err(Error::conflict("请检查事件状态及处理说明")),
    }
    c.execute(
        "UPDATE service_incidents SET state=?,owner=?,closed_at=?,revision=revision+1 WHERE id=?",
        params![state, owner, closed, id],
    )?;
    event(c, id, action, now(), Some(uid), &note)?;
    Ok(json!({"ok":true}))
}
fn list(c: &Connection, cx: &Call, u: &Value) -> Result<Value> {
    let p = staff::permissions(c, u)?;
    let clause = match cx.query("view") {
        "" | "active" => "closed_at IS NULL",
        "closed" => "closed_at IS NOT NULL",
        "all" => "TRUE",
        _ => return Err(Error::bad("事件状态无效")),
    };
    let (model, channel) = (cx.query("model"), cx.query("channel"));
    let sql = format!(
        "FROM service_incidents WHERE {clause} AND (?1='' OR model=?1) AND (?2='' OR channel=?2)"
    );
    let tx = c.unchecked_transaction()?;
    let total = scalar(
        &tx,
        &format!("SELECT count(*) {sql}"),
        params![model, channel],
    )?;
    let mut items = rows(
        &tx,
        &format!("SELECT * {sql} ORDER BY last_at DESC,id DESC LIMIT 30 OFFSET ?3"),
        params![model, channel, cx.page().1],
    )?;
    let ids = items.iter().map(|r| int(&r["id"])).collect::<Vec<_>>();
    let mut timelines = HashMap::<i64, Vec<Value>>::new();
    for event in rows(
        &tx,
        "SELECT * FROM incident_events WHERE incident_id IN (SELECT value FROM json_each(?))
         ORDER BY incident_id,id DESC",
        [json!(ids).to_string()],
    )? {
        timelines
            .entry(int(&event["incident_id"]))
            .or_default()
            .push(event);
    }
    for v in &mut items {
        v["timeline"] = Value::Array(timelines.remove(&int(&v["id"])).unwrap_or_default());
        if api_fields::has(&p, "publish") {
            v["preview"] = json!(publication(&tx, text(&v["model"]))?)
        }
    }
    let people = if api_fields::has(&p, "respond") {
        responders(&tx)?
    } else {
        vec![]
    };
    Ok(json!({"total":total,"items":items,"responders":people}))
}
fn summary(raw: &Value) -> Value {
    let mut out = json!({});
    for k in ["requests", "tokens", "avg_ms", "frt_ms", "failed"] {
        out[k] = raw[k].clone()
    }
    out
}
fn traces(c: &Connection, cx: &Call, u: &Value) -> Result<Value> {
    let p = staff::permissions(c, u)?;
    let mut call = cx.clone();
    call.q.retain(|k, _| {
        matches!(
            k.as_str(),
            "request_id"
                | "channel"
                | "model"
                | "user_id"
                | "end_reason"
                | "since"
                | "until"
                | "offset"
        )
    });
    call.q.insert("limit".into(), "30".into());
    if matches!(cx.query("slow"), "1" | "true") {
        call.q.insert("slow_ms".into(), slow().to_string());
    }
    let data = reports::usage(c, &call, None)?;
    let mut sums = summary(&data["totals"]);
    let amounts = api_fields::has(&p, "amounts");
    if amounts {
        sums["amount"] = data["totals"]["actual_cost"].clone()
    }
    let mut items = vec![];
    for v in data["logs"].as_array().into_iter().flatten() {
        let mut row = json!({});
        let snap = &v["pricing_snapshot"];
        for k in [
            "id",
            "model",
            "channel",
            "input_tokens",
            "output_tokens",
            "duration_ms",
            "created_at",
            "user_id",
            "token_source",
        ] {
            row[k] = v[k].clone()
        }
        for k in [
            "request_id",
            "frt_ms",
            "end_reason",
            "cache_read_tokens",
            "cache_write_tokens",
            "project_id",
        ] {
            row[k] = snap[k].clone()
        }
        if api_fields::has(&p, "services") {
            row["account_id"] = v["upstream_account_id"].clone();
            if let Some(exact) = v.get("upstream_account_id_str") {
                row["account_id_str"] = exact.clone();
            }
            row["injected_account_id"] = v["injected_account_id"].clone();
            row["attempts"] = snap["attempts"].clone()
        }
        if amounts {
            row["amount"] = v["actual_cost"].clone();
            row["debit"] = v["ledger_amount"].clone();
            row["policy"] = snap["policy"].clone()
        }
        items.push(row)
    }
    Ok(json!({"summary":sums,"items":items,"total":data["total"],"slow_ms":slow()}))
}
fn overview(app: &App, c: &Connection, cx: &Call, u: &Value) -> Result<Value> {
    let cfg = config(c)?;
    let at = now();
    let pairs = selected(c, &cfg)?;
    let samples = latest_samples(c, &pairs, at)?;
    let pairs: BTreeSet<Pair> = pairs.into_iter().collect();
    let mut call = cx.clone();
    call.q = HashMap::from([
        ("limit".into(), "1".into()),
        ("since".into(), (at - 86400).to_string()),
    ]);
    let sums = summary(&reports::usage(c, &call, None)?["totals"]);
    // Take one snapshot of both permit namespaces. Injected IDs are local to
    // a channel and must not contribute to the count of stored accounts.
    let mut stored = HashMap::new();
    let mut injected = HashMap::<String, i64>::new();
    {
        let active = app.active.lock().map_err(|_| Error::internal())?;
        for (key, &count) in active.iter() {
            use crate::gateway::AccountBucket;
            match AccountBucket::from_active(key) {
                Some(AccountBucket::Injected(name, _)) => {
                    *injected.entry(name.to_owned()).or_default() += count
                }
                Some(AccountBucket::Inventory(id)) => {
                    stored.insert(id, count);
                }
                None => continue,
            }
        }
    }
    let mut items = vec![];
    for ch in channels::load(c)? {
        if ch["disabled"] == true {
            continue;
        }
        let name = text(&ch["name"]);
        let accounts = rows(c, "SELECT id,status FROM accounts WHERE channel=?", [name])?;
        let active = accounts.iter().filter(|v| v["status"] == "active").count();
        let inflight = injected.get(name).copied().unwrap_or_default()
            + accounts
                .iter()
                .filter_map(|v| stored.get(&int(&v["id"])))
                .sum::<i64>();
        for model in channel_models(&ch) {
            if api_fields::has(&ch["paused_models"], model) {
                continue;
            }
            let pair = (name.to_string(), model.to_string());
            let monitored = pairs.contains(&pair);
            let v = samples.get(&pair).unwrap_or(&Value::Null);
            let interval = interval_for(&cfg, model);
            let state = if v["checked_at"].is_i64() && at - int(&v["checked_at"]) > interval * 2 {
                "stale"
            } else {
                signal(v)
            };
            items.push(json!({"channel":name,"model":model,"monitored":monitored,"interval":interval,"state":state,"checked_at":v["checked_at"],"latency_ms":v["latency_ms"],"ttft_ms":v["ttft_ms"],"accounts":accounts.len(),"active":active,"inflight":inflight,"limit":int(&ch["key_concurrency"])}))
        }
    }
    let running = app
        .monitor
        .state
        .lock()
        .map_err(|_| Error::internal())?
        .progress
        .is_some();
    let mut out = json!({"items":items,"running":running,"interval":cfg["interval"],"max_bytes":audio::limit(),"timeout":opt("SEND_TIMEOUT","120").parse::<i64>().unwrap_or(120),"slow_ms":slow(),"summary":sums});
    if api_fields::has(&staff::permissions(c, u)?, "incidents") {
        out["open"] = json!(scalar(
            c,
            "SELECT count(*) FROM service_incidents WHERE closed_at IS NULL",
            []
        )?);
    }
    Ok(out)
}
pub(crate) fn public(app: &App, c: &Connection) -> Result<Value> {
    read_snapshot(c, |tx| public_in(app, tx))
}
fn public_in(app: &App, c: &Connection) -> Result<Value> {
    let cfg = config(c)?;
    if cfg["public"] != true || cfg["visible"] != true {
        return Err(Error::forbidden("公开状态已关闭"));
    }
    let data = catalog::public(app, c, &Value::Null, None, "")?;
    let as_of = now();
    let pairs = selected(c, &cfg)?;
    let mut ratings: BTreeMap<String, (i64, BTreeSet<&str>)> = BTreeMap::new();
    for ((_, model), v) in latest_samples(c, &pairs, as_of)? {
        let interval = interval_for(&cfg, &model);
        let r = ratings.entry(model).or_default();
        let at = int(&v["checked_at"]);
        r.0 = r.0.max(at);
        if as_of - at <= 2 * interval {
            r.1.insert(signal(&v));
        }
    }
    let mut items = vec![];
    for m in data["data"].as_array().into_iter().flatten() {
        let model = text(&m["model"]);
        let r = ratings.remove(model).unwrap_or_default();
        let kind = ["ok", "slow", "failed", "empty"]
            .into_iter()
            .find(|k| r.1.contains(k))
            .unwrap_or(if r.0 == 0 { "unknown" } else { "stale" });
        let notice = one(
            c,
            "SELECT state,at FROM status_publications WHERE model=? ORDER BY id DESC LIMIT 1",
            [model],
        )?;
        items.push(json!({"model":model,"status":kind,"checked_at":(r.0>0).then_some(r.0),"notice":notice["state"],"published_at":notice["at"]}));
    }
    Ok(json!({"items":items,"as_of":as_of}))
}
pub(crate) fn handle(
    app: &App,
    c: &Connection,
    cx: &Call,
    u: &Value,
    part: &str,
    tail: &[&str],
) -> Result<Value> {
    staff::require(c, u, &[part])?;
    match (cx.method.as_str(), part, tail) {
        ("GET", "traces", []) => traces(c, cx, u),
        ("GET", "services", []) => overview(app, c, cx, u),
        ("GET", "incidents", []) => list(c, cx, u),
        ("POST", "incidents", [id]) => write(c, |tx| {
            change(tx, id.parse().map_err(|_| Error::missing())?, u, &cx.body)
        }),
        _ => Err(Error::missing()),
    }
}

pub(crate) async fn notify(app: &App, id: i64, retry: Option<i64>) -> Result<bool> {
    let url = opt("ALERT_WEBHOOK_URL", "");
    if url.is_empty() {
        return Ok(false);
    }
    let target = url::Url::parse(&url).map_err(|_| Error::bad("通知地址无效"))?;
    if !matches!(target.scheme(), "https" | "http") {
        return Err(Error::bad("通知地址无效"));
    }
    let claim=app.db.run(move|c|write(c,|tx|{
       if tx.execute("UPDATE incident_events SET delivery='sending' WHERE id=? AND delivery IS ? AND action IN ('failed','empty','slow','ok')",params![id,retry.map(|_|"failed")])?!=1{return Ok(None)}
       let row=one(tx,"SELECT e.action,i.model,i.channel,i.id FROM incident_events e JOIN service_incidents i ON i.id=e.incident_id WHERE e.id=?",[id])?;
       let attempt=if let Some(uid)=retry{
          let log=event(tx,int(&row["id"]),"retry",now(),Some(uid),&format!("通知 #{id}"))?;
          tx.execute("UPDATE incident_events SET delivery='sending' WHERE id=?",[log])?;
          Some(log)
       }else{None};
       Ok(Some((row,attempt)))
    })).await?;
    let Some((row, attempt)) = claim else {
        return Ok(false);
    };
    let (kind, status) = match text(&row["action"]) {
        "slow" => ("model.slow", "响应缓慢"),
        "empty" => ("model.failed", "账号不可用"),
        "failed" => ("model.failed", "检测失败"),
        _ => ("model.recovered", "检测恢复，等待复核"),
    };
    let title = format!("{} · {status}", text(&row["model"]));
    let content = format!("事件 #{} · {} · {status}", row["id"], text(&row["channel"]));
    let body = crate::alerts::body(&target, &title, &content, kind, row);
    let a = app.clone();
    tokio::spawn(async move {
        let ok = a
            .client
            .post(target)
            .json(&body)
            .timeout(Duration::from_secs(5))
            .send()
            .await
            .is_ok_and(|r| r.status().is_success());
        if let Err(e)=a.db.run(move|c|{
            c.execute("UPDATE incident_events SET delivery=? WHERE id IN (?,?) AND delivery='sending'",params![if ok{"sent"}else{"failed"},id,attempt])?;
            Ok(())
        }).await{eprintln!("Cannot record alert delivery: {e}")}
    });
    Ok(true)
}
pub(crate) async fn trigger(app: &App, u: &Value, path: &str) -> Result<Value> {
    let probe = path == "/api/ops/probe";
    let user = u.clone();
    app.db
        .run(move |c| {
            staff::require(
                c,
                &user,
                if probe {
                    &["probe", "services"]
                } else {
                    &["incidents", "respond"]
                },
            )
        })
        .await?;
    if probe {
        let r = schedule(app, true).await?;
        if r["started"] != true {
            return Err(Error::conflict("巡检正在进行"));
        }
    } else {
        let id = path
            .trim_start_matches("/api/ops/alerts/")
            .trim_end_matches("/retry")
            .parse::<i64>()
            .map_err(|_| Error::missing())?;
        if !notify(app, id, Some(int(&u["id"]))).await? {
            return Err(Error::conflict("告警未启用或通知已处理"));
        }
    }
    Ok(json!({"started":true}))
}

#[cfg(test)]
#[test]
fn incident_recovery_uses_each_models_probe_interval() -> Result<()> {
    let c = Connection::open_in_memory()?;
    c.execute_batch(include_str!("../schema.sql"))?;
    put_setting(
        &c,
        "plaza_monitor",
        &json!({"interval":3600,"model_intervals":{"fast":300,"slow":7200}}),
    )?;
    let admin = json!({"id":1,"role":"admin"});
    let resolve = json!({"action":"resolve","revision":1,"note":"verified"});
    let at = now();
    for (id, model, age, fresh) in [
        (1, "fast", 700, false),
        (2, "slow", 8000, true),
        (3, "default", 8000, false),
    ] {
        c.execute(
            "INSERT INTO service_incidents(id,channel,model,state,signal,started_at,last_at,last_probe,occurrences,revision)
             VALUES(?,'east',?,'verifying','ok',1,?,1,1,1)",
            params![id, model, at - age],
        )?;
        let result = change(&c, id, &admin, &resolve);
        if fresh {
            assert_eq!(result?["ok"], true);
        } else {
            assert_eq!(result.unwrap_err().0, StatusCode::CONFLICT);
        }
    }
    Ok(())
}

#[cfg(test)]
#[tokio::test]
async fn all_incidents_keep_open_and_closed_timelines_separate() -> Result<()> {
    let c = match std::env::var("BITAPI_PG_TEST_URL") {
        Ok(url) => {
            let target = crate::test_postgres::test_database(&url).await;
            let c = Connection::postgres(target.as_str())?;
            crate::storage::schema::create(&c)?;
            c
        }
        Err(_) => {
            let c = Connection::open_in_memory()?;
            c.execute_batch(include_str!("../schema.sql"))?;
            c
        }
    };
    c.execute_batch(
        "INSERT INTO service_incidents(id,channel,model,state,signal,started_at,last_at,last_probe,occurrences,revision,closed_at)
         VALUES(1,'east','demo','closed','ok',1,2,1,1,1,2),
               (2,'east','demo','open','failed',3,3,2,1,1,NULL),
               (3,'west','demo','open','slow',4,4,3,1,1,NULL);
         INSERT INTO incident_events(id,incident_id,action,at)
         VALUES(1,1,'failed',1),(2,1,'ok',2),(3,2,'failed',3),(4,3,'slow',4);",
    )?;
    let cx = Call {
        method: "GET".into(),
        path: "/api/ops/incidents".into(),
        q: HashMap::from([
            ("view".into(), "all".into()),
            ("channel".into(), "east".into()),
        ]),
        headers: Default::default(),
        ip: [127, 0, 0, 1].into(),
        body: Value::Null,
        models: vec![],
        session_uid: None,
        audio: None,
        image_edit: None,
        upstream_ws: None,
    };
    let report = list(&c, &cx, &json!({"role":"admin"}))?;
    assert_eq!(report["total"], 2);
    let rows = &report["items"];
    assert_eq!(rows[0]["id"], 2);
    assert_eq!(rows[0]["timeline"].as_array().unwrap().len(), 1);
    assert_eq!(rows[0]["timeline"][0]["id"], 3);
    assert_eq!(rows[1]["id"], 1);
    assert_eq!(rows[1]["timeline"][0]["id"], 2);
    assert_eq!(rows[1]["timeline"][1]["id"], 1);
    Ok(())
}
