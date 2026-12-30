use super::*;
use crate::wallet::Identity;
use tokio::task::JoinSet;

fn collect<'a>(v: &'a Value, out: &mut Vec<&'a str>) {
    match v {
        Value::String(s) if !s.trim().is_empty() => out.push(s),
        Value::Array(entries) => {
            for e in entries {
                collect(e, out)
            }
        }
        Value::Object(m) => {
            for key in [
                "content",
                "text",
                "input_text",
                "parts",
                "prompt",
                "input",
                "arguments",
                "output",
            ] {
                if let Some(e) = m.get(key) {
                    collect(e, out)
                }
            }
        }
        _ => (),
    }
}
fn extract(body: &Value, latest: bool) -> String {
    let mut out = vec![];
    for k in [
        "system",
        "instructions",
        "input",
        "messages",
        "prompt",
        "contents",
        "systemInstruction",
    ] {
        let v = &body[k];
        if latest
            && let Some(a) = v.as_array()
            && let Some(i) = a.iter().rposition(|m| m["role"] == "user")
        {
            if let Some(prev) = a[..i]
                .iter()
                .rev()
                .find(|m| matches!(text(&m["role"]), "assistant" | "model"))
            {
                collect(prev, &mut out);
            }
            collect(&a[i], &mut out);
        } else {
            collect(v, &mut out)
        }
    }
    out.join("\n")
}
pub struct Job {
    policy: Policy,
    item: Arc<Value>,
    legacy: Option<(i64, i64)>,
    reservation: Option<Arc<Runtime>>,
}

impl Drop for Job {
    fn drop(&mut self) {
        if let Some(runtime) = &self.reservation {
            runtime.pending.lock().unwrap().finish(&self.item);
        }
    }
}
pub fn prepare(
    app: &App,
    c: &Connection,
    who: &Identity,
    cx: &Call,
    rid: &str,
) -> Result<Option<Job>> {
    if who.uid < 1 || !who.team.is_null() {
        return Ok(None);
    }
    let Some(cfg) = active(c)? else {
        crate::privacy::inspection::record(app, c, who, cx, rid)?;
        return Ok(None);
    };
    if !cfg.all_groups && !cfg.groups.contains(&int(&who.group["id"])) {
        return Ok(None);
    }
    let prompt = extract(&cx.body, cfg.blocking && cfg.latest);
    if prompt.is_empty() {
        return Ok(None);
    }
    let account = one(
        c,
        "SELECT id,created_at,aff_code FROM users WHERE id=?",
        [who.uid],
    )?;
    let owner = identity(&account);
    let at = now();
    let expires = at + 3600 * cfg.hours;
    let mut item = json!({"owner":owner,"uid":who.uid,"gid":who.group["id"],"key_id":(who.kid>0).then_some(who.kid),
        "endpoint":cx.path,"rid":rid,"model":cx.body["model"],"at":at,"expires":expires});
    item["text"] = Value::String(prompt);
    let item = Arc::new(item);
    app.vault.run(|v| {
        if zero(v, &owner)? {
            return Ok(None);
        }
        if cfg.blocking {
            return Ok(Some(Job {
                policy: cfg,
                item,
                legacy: None,
                reservation: None,
            }));
        }
        let limit = disk::budget("GUARD_QUEUE", 256 << 20);
        if !app.guard.pending.lock().unwrap().push(item, &cfg, limit) {
            app.guard.count("dropped");
            return Ok(None);
        }
        app.guard.count("enqueued");
        app.guard.ready.notify_one();
        Ok(None)
    })
}
fn active(c: &Connection) -> Result<Option<Policy>> {
    let v = setting(c, KEY, Value::Null)?;
    if v["enabled"] != true {
        return Ok(None);
    }
    serde_json::from_value(v)
        .map(Some)
        .map_err(|_| Error::conflict("审计配置无法读取"))
}
fn store(app: &App, job: &Job, mut result: Value) -> Result<()> {
    let it = &job.item;
    let cfg = &job.policy;
    let owner = text(&it["owner"]);
    app.vault.accounted(|v,usage|write(v,|tx|{
        if job.reservation.is_some() && !app.guard.pending.lock().unwrap().active(it) {return Ok(())}
        if let Some((id,_))=job.legacy&&tx.execute("DELETE FROM guard_queue WHERE id=?",[id])?==0{return Ok(())}
        if zero(tx,owner)?||int(&it["expires"])<=now()||(result["decision"]=="pass"&&!cfg.store_pass){return Ok(())}
        let s=text(&it["text"]);
        let len=s.chars().count();
        result["revision"]=json!(cfg.revision);
        result["mode"]=json!(if cfg.blocking{"blocking"}else{"async_audit"});
        result["preview"]=json!(format!("{} · {len} 字符","•".repeat(len.min(14))));
        result["chars"]=json!(len);
        let meta = result.to_string();
        let bytes = meta.len() + text(&it["model"]).len() + text(&it["rid"]).len();
        if app.admit_growth().is_err() || !usage.reserve(tx, privacy::Bucket::GuardEvent, bytes)? {
            // The synchronous decision still applies even when its copy cannot be retained.
            app.guard.count("dropped");
            return Ok(())
        }
        tx.execute("INSERT INTO guard_events(owner,at,expires,uid,gid,key_id,endpoint,model,rid,digest,decision,risk,meta,prompt)
            VALUES(?,?,?,?,?,?,?,?,?,?,?,?,?,?)",params![owner,int(&it["at"]),int(&it["expires"]),int(&it["uid"]),it["gid"].as_i64(),it["key_id"].as_i64(),
            text(&it["endpoint"]),text(&it["model"]),text(&it["rid"]),privacy::digest(s),text(&result["decision"]),text(&result["risk"]),meta,&[] as &[u8]])?;
        Ok(())
    }))
}
pub async fn inspect(app: &App, job: Job) -> Result<()> {
    app.guard.count("total");
    let result = scan::run(app, &job.policy, text(&job.item["text"]), false)
        .await
        .map_err(|_| {
            app.guard.count("unavailable");
            Error::new(
                StatusCode::SERVICE_UNAVAILABLE,
                "提示词审计服务暂不可用".into(),
            )
        })?;
    let decision = match text(&result["decision"]) {
        "pass" => "pass",
        "critical" => "critical",
        _ => "flag",
    };
    app.guard.count(decision);
    let worker = app.clone();
    tokio::task::spawn_blocking(move || store(&worker, &job, result))
        .await
        .map_err(|_| Error::internal())??;
    if decision == "critical" {
        return Err(Error::forbidden("请求未通过提示词审计"));
    }
    Ok(())
}

fn take(app: &App, c: &Connection, running: usize) -> Result<Option<Job>> {
    let cfg = active(c)?;
    if let Some(cfg) = cfg.as_ref().filter(|cfg| !cfg.blocking)
        && running >= cfg.workers
    {
        return Ok(None);
    }
    // Drain existing encrypted jobs from older installations. No new scan
    // writes guard_queue, even when a node is unavailable.
    let legacy = app.vault.run(|v|write(v,|tx|{
        let Some(cfg)=cfg.as_ref().filter(|s|!s.blocking) else{
            tx.execute("DELETE FROM guard_queue WHERE state IN ('queued','retry')",[])?;
            return Ok(None)
        };
        loop{
            let r=one(tx,"SELECT id,owner,revision,expires,tries,CAST(payload AS TEXT) payload FROM guard_queue
            WHERE state IN ('queued','retry') AND after_at<=? ORDER BY id LIMIT 1",[now()])?;
            if r.is_null(){return Ok(None)}
            let id=int(&r["id"]);
            if int(&r["revision"])!=cfg.revision||int(&r["expires"])<=now()||zero(tx,text(&r["owner"]))?{
                tx.execute("DELETE FROM guard_queue WHERE id=?",[id])?;
                app.guard.count("dropped");
                continue
            }
            let Some(item)=verification::cipher(app,CIPHER).decrypt(text(&r["payload"])).ok()
                .and_then(|v|serde_json::from_slice::<Value>(&v).ok()).filter(|i|i["owner"]==r["owner"]) else{
                tx.execute("UPDATE guard_queue SET state='failed',payload=? WHERE id=?",params![&[] as &[u8],id])?;
                app.guard.count("failed");
                continue
            };
            tx.execute("UPDATE guard_queue SET state='processing' WHERE id=?",[id])?;
            return Ok(Some((item, id, int(&r["tries"]))))
        }
    }))?;
    let Some(cfg) = cfg.filter(|cfg| !cfg.blocking) else {
        return Ok(None);
    };
    if let Some((item, id, tries)) = legacy {
        return Ok(Some(Job {
            policy: cfg,
            item: Arc::new(item),
            legacy: Some((id, tries)),
            reservation: None,
        }));
    }
    app.vault.run(|v| {
        let mut pending = app.guard.pending.lock().unwrap();
        while let Some(item) = pending.take(cfg.revision, now()) {
            match zero(v, text(&item["owner"])) {
                Ok(false) => {
                    return Ok(Some(Job {
                        policy: cfg,
                        item,
                        legacy: None,
                        reservation: Some(app.guard.clone()),
                    }));
                }
                status => {
                    pending.finish(&item);
                    status?;
                }
            }
        }
        Ok(None)
    })
}
async fn process(app: App, mut job: Job) -> Result<()> {
    let result = scan::run(&app, &job.policy, text(&job.item["text"]), false).await;
    tokio::task::spawn_blocking(move||{
        if let Ok(data)=result{
            store(&app,&job,data)?;
            app.guard.count("processed");
        }else if let Some((id, tries)) = job.legacy {
            let failed=tries>=2;
            let state=if failed{"failed"}else{"retry"};
            app.vault.run(|v|{
                v.execute("UPDATE guard_queue SET state=?,tries=tries+1,after_at=?,payload=CASE WHEN ? THEN ? ELSE payload END WHERE id=?",
                    params![state,now()+3,failed,&[] as &[u8],id])?;
                Ok(())
            })?;
            if failed{app.guard.count("failed")}
        } else if app.guard.pending.lock().unwrap().retry(&job.item, now()) {
            // The retry retains the same slot and byte reservation.
            drop(job.reservation.take());
        } else {
            app.guard.count("failed");
        }
        Ok(())
    }).await.map_err(|_|Error::internal())?
}
pub async fn serve(app: App) {
    let mut tasks = JoinSet::new();
    loop {
        let worker = app.clone();
        let running = tasks.len();
        match app.db.run(move |c| take(&worker, c, running)).await {
            Ok(Some(job)) => {
                tasks.spawn(process(app.clone(), job));
                continue;
            }
            Err(e) => eprintln!("Prompt audit queue failed: {e}"),
            _ => (),
        }
        tokio::select! {
            _=app.guard.ready.notified()=>(),
            done=tasks.join_next(), if !tasks.is_empty()=>if !matches!(done,Some(Ok(Ok(())))){eprintln!("Prompt audit task failed")},
            _=tokio::time::sleep(Duration::from_secs(3))=>()
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn events_keep_only_metadata_even_for_large_or_legacy_jobs() -> Result<()> {
        let dir = tempfile::tempdir().unwrap();
        let app = App::open(Config {
            bind: "127.0.0.1:0".into(),
            path: dir.path().join("guard.db"),
            assets: env!("CARGO_MANIFEST_DIR").into(),
            auto_setup: false,
            email: String::new(),
            password: String::new(),
            group: "free".into(),
            jwt: String::new(),
            admin_key: String::new(),
            api_key: String::new(),
            secure: false,
            ttl: 3600,
        })
        .unwrap();
        let c = Connection::open_in_memory()?;
        c.execute_batch("CREATE TABLE settings(key TEXT PRIMARY KEY,value TEXT)")?;
        let mut cfg = Policy::load(&c)?;
        cfg.enabled = true;
        put_setting(&c, KEY, &json!(cfg))?;
        let prompt = "private-审计文本".repeat(32_768);
        let item = Arc::new(
            json!({"uid":1,"owner":"test","model":"m","rid":"test","endpoint":"chat",
            "at":now(),"expires":now()+3600,"text":prompt}),
        );
        let verdict = json!({"decision":"flag","risk":"high","categories":["pii"]});
        let enqueue = || {
            assert!(
                app.guard
                    .pending
                    .lock()
                    .unwrap()
                    .push(item.clone(), &cfg, 1 << 24)
            )
        };
        enqueue();
        {
            let job = take(&app, &c, 0)?.unwrap();
            store(&app, &job, verdict.clone())?;
        }
        enqueue();
        {
            let job = take(&app, &c, 0)?.unwrap();
            store(&app, &job, json!({"decision":"pass","risk":"low"}))?;
        }
        enqueue();
        {
            let job = take(&app, &c, 0)?.unwrap();
            app.guard.forget("test");
            store(&app, &job, verdict.clone())?;
        }
        assert_eq!(app.guard.state(&app, 0)?["queue"], json!({}));
        let encrypted = verification::cipher(&app, CIPHER).encrypt(item.to_string().as_bytes());
        app.vault.run(|v| {
            assert_eq!(scalar(v,"SELECT count(*) FROM guard_events",[])?,1);
            v.execute("INSERT INTO guard_queue(owner,revision,expires,state,payload) VALUES('test',0,?,'queued',?)",
                params![now()+3600,encrypted.as_bytes()])?;
            Ok(())
        })?;
        let legacy = take(&app, &c, 0)?.unwrap();
        assert!(legacy.legacy.is_some());
        store(&app, &legacy, verdict.clone())?;
        let blocking = Job {
            policy: Policy {
                blocking: true,
                ..cfg
            },
            item,
            legacy: None,
            reservation: None,
        };
        store(&app, &blocking, verdict)?;
        app.vault.run(|v| {
            assert_eq!(scalar(v, "SELECT count(*) FROM guard_queue", [])?, 0);
            let events = rows(
                v,
                "SELECT octet_length(prompt) bytes,meta,digest FROM guard_events",
                [],
            )?;
            assert_eq!(events.len(), 3);
            for row in events {
                assert_eq!(row["bytes"], 0);
                assert_eq!(row["digest"], privacy::digest(&prompt));
                assert!(text(&row["meta"]).len() < 512);
                assert!(!text(&row["meta"]).contains("private"));
                let meta = decode(&row["meta"], Value::Null);
                assert_eq!(meta["chars"], prompt.chars().count());
                assert_eq!(meta["categories"], json!(["pii"]));
            }
            Ok(())
        })
    }

    #[test]
    fn latest_turn_includes_instructions_and_previous_reply() {
        let body = json!({"instructions":"one","messages":[{"role":"user","content":"two"},{"role":"assistant","content":"three"},{"role":"user","content":[{"type":"text","text":"four"}]}]});
        assert_eq!(extract(&body, false), "one\ntwo\nthree\nfour");
        assert_eq!(extract(&body, true), "one\nthree\nfour");
    }
}
