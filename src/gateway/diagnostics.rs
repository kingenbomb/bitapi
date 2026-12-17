//! Account probes share network and concurrency limits with gateway requests.
//! They do not create wallet reservations or bill users.
use super::*;
use futures_util::stream;

fn update_result(c: &Connection, r: &Route, error: &str, status: &str) -> Result<()> {
    // Native credentials rotate during a probe. Match their stable owner, while
    // a replaced API key must never inherit the previous key's probe result.
    c.execute(
        "UPDATE accounts SET last_check=?1,last_error=?2,status=coalesce(nullif(?3,''),status)
         WHERE id=?4 AND channel=?5 AND identity=?6 AND CASE
             WHEN ?7 THEN channel='gpt' OR json_type(secret,'$.native')='text' OR json_type(meta,'$.parent_account_id')='integer'
             WHEN ?8 THEN json_extract(secret,'$.magpie')=?9
             ELSE coalesce(nullif(json_extract(secret,'$.api_key'),''),token)=?9 END",
        params![now(),error,status,r.aid,r.name,r.identity,r.provider=="gpt",r.sealed,r.secret],
    )?;
    Ok(())
}

fn update_failure(c: &Connection, r: &Route, code: u16) -> Result<()> {
    let status = match code {
        401 | 403 => "cooldown",
        402 => "exhausted",
        _ => "",
    };
    update_result(c, r, &format!("HTTP {code}"), status)
}

pub(super) async fn rejected(app: &App, r: &Route, code: u16) {
    if !matches!(code, 401..=403 | 429) {
        return;
    }
    let route = r.clone();
    if let Err(e) = app.db.run(move |c| update_failure(c, &route, code)).await {
        eprintln!("Could not record upstream rejection: {e}");
    }
}

// A streamed probe must contain a reply and terminate cleanly. A 200 status or
// the first delta alone would also mark a broken connection as healthy.
const PROBE_LIMIT: usize = 256 * 1024;

async fn chat_events(res: reqwest::Response) -> Result<Value> {
    let invalid = || Error::upstream("流式响应中断或格式异常");
    let mut chunks = res.bytes_stream();
    let mut events = Events::default();
    let mut content = String::new();
    let mut reasoning = String::new();
    let mut usage = Value::Null;
    let mut finished = false;
    let mut bytes = 0;
    while let Some(chunk) = chunks.next().await {
        let chunk = chunk.map_err(|_| invalid())?;
        bytes += chunk.len();
        if bytes > PROBE_LIMIT {
            return Err(invalid());
        }
        for &byte in chunk.iter() {
            let Some(event) = events.push(byte)? else {
                continue;
            };
            if event.trim() == "[DONE]" {
                finished = true;
                break;
            }
            let mut frame: Value = serde_json::from_str(&event).map_err(|_| invalid())?;
            if !frame["error"].is_null() || !frame["choices"].is_array() {
                return Err(invalid());
            }
            let choice = &frame["choices"][0];
            if choice["finish_reason"] == "error" {
                return Err(invalid());
            }
            let delta = &choice["delta"];
            content.push_str(text(&delta["content"]));
            reasoning.push_str(text(&delta["reasoning_content"]));
            if frame["usage"].is_object() {
                usage = frame["usage"].take();
            }
        }
        if finished {
            return Ok(
                json!({"choices":[{"message":{"content":content,"reasoning_content":reasoning}}],"usage":usage}),
            );
        }
    }
    Err(invalid())
}

pub(super) async fn ping(app: &App, r: &Route, prompt: &str, max: i64) -> Result<Value> {
    probe(app, r, prompt, max, "auto", false).await
}

async fn probe(
    app: &App,
    r: &Route,
    prompt: &str,
    max: i64,
    endpoint: &str,
    stream: bool,
) -> Result<Value> {
    let responses = endpoint == "responses" || endpoint == "auto" && r.responses_upstream;
    let mut input = json!({"model":r.mapped,"messages":[{"role":"user","content":prompt}],"max_tokens":max,"stream":stream});
    channels::apply_param_override(&mut input, &r.param_override);
    // Account tests always send the fixed diagnostic prompt.
    input["messages"] = json!([{"role":"user","content":prompt}]);
    let response = if r.provider == "gpt" {
        let session_id = super::codex_cache_session(r, "admin-diagnostic");
        match super::codex::start(app, r, &input, None, false, &session_id, None).await {
            Ok(response) => response,
            Err(e) if matches!(e.0.as_u16(), 401..=403 | 429) => {
                return Ok(json!({"ok":false,"error_code":e.0.as_u16(),"error":e.1}));
            }
            Err(e) => return Err(e),
        }
    } else if r.provider.starts_with("site-") {
        edition::current()
            .channels
            .ok_or_else(Error::missing)?
            .send(app, r, &input)
            .await?
    } else if r.provider.starts_with("mp-") || r.provider == "anthropic-messages" {
        super::plugin(app, r, &input).await?
    } else {
        let base = r.base.trim_end_matches('/');
        let (url, payload) = match endpoint {
            "responses" => {
                let mut payload = super::codex::responses_request(&input)?;
                payload["input"] = json!(prompt);
                payload["stream"] = json!(stream);
                (format!("{base}/responses"), payload)
            }
            "chat" => (format!("{base}/chat/completions"), input),
            _ if responses => (r.url.clone(), super::codex::responses_request(&input)?),
            _ => (r.url.clone(), input),
        };
        compatible_request(app, r, &url, payload, None, !responses, PROBE_LIMIT).await?
    };
    if !response.status().is_success() {
        let code = response.status().as_u16();
        return Ok(json!({"ok":false,"error_code":code,"error":format!("上游返回 HTTP {code}")}));
    }
    let data = if responses || (stream && r.provider == "gpt") {
        if stream
            && !response
                .headers()
                .get(header::CONTENT_TYPE)
                .and_then(|v| v.to_str().ok())
                .is_some_and(|v| v.starts_with("text/event-stream"))
        {
            return Ok(json!({"ok":false,"error":"上游未返回流式响应"}));
        }
        super::codex::completion(&super::codex::collect_limit(response, PROBE_LIMIT).await?)?
    } else if stream {
        chat_events(response).await?
    } else {
        serde_json::from_slice::<Value>(&read_response_limit(response, PROBE_LIMIT).await?)
            .unwrap_or_default()
    };
    let msg = &data["choices"][0]["message"];
    let mut reply = if let Some(parts) = msg["content"].as_array() {
        parts
            .iter()
            .filter_map(|v| v["text"].as_str())
            .collect::<Vec<_>>()
            .join("\n")
    } else {
        text(&msg["content"]).to_string()
    };
    if reply.trim().is_empty() {
        reply = text(&msg["reasoning_content"]).to_owned();
        if reply.trim().is_empty() {
            reply = text(&msg["reasoning"]).to_owned();
        }
    }
    if reply.trim().is_empty() || !data["error"].is_null() {
        return Ok(json!({"ok":false,"error":"上游响应无有效内容"}));
    }
    if !r.secret.is_empty() {
        reply = reply.replace(&r.secret, "***");
    }
    let reply: String = reply.chars().take(200).collect();
    let mut usage = Value::Null;
    for key in ["prompt_tokens", "completion_tokens", "total_tokens"] {
        if let Some(n) = data["usage"][key].as_u64() {
            usage[key] = json!(n);
        }
    }
    Ok(json!({"ok":true,"reply":reply,"usage":usage}))
}

fn first_test_model(ch: &Value) -> Option<&str> {
    ch["models"]
        .as_array()?
        .iter()
        .filter_map(Value::as_str)
        .find(|m| channels::chat_model(ch, m) && !channels::has(&ch["paused_models"], m))
}

async fn select(
    app: &App,
    channel: Option<String>,
    aid: Option<i64>,
    b: &Value,
    requested: String,
) -> Result<(Route, String, Permit)> {
    let worker = app.clone();
    let online_only = b["online_only"] == true;
    let override_endpoint = !matches!(text(&b["endpoint"]), "" | "auto");
    let selection = json!({"versions":b["versions"],"pool_kind":b["pool_kind"]});
    app.db
        .run(move |c| {
            let snapshot = c.unchecked_transaction()?;
            let c = &*snapshot;
            let mut ch = if let Some(id) = aid {
                pool::test_channel(c, id, &selection)?
            } else {
                channels::load(c)?
                    .into_iter()
                    .find(|v| Some(text(&v["name"])) == channel.as_deref())
                    .ok_or_else(Error::missing)?
            };
            if override_endpoint
                && (aid.is_some()
                    || ch["type"] != "openai"
                    || ch["private"] == true
                    || int(&ch["shared_key"]) != 0)
            {
                return Err(Error::bad("此渠道仅支持自动检测"));
            }
            if ch["plugin_blocked"] == true {
                return Err(Error::bad("渠道插件未启用"));
            }
            if online_only && ch["disabled"] == true {
                return Err(Error::bad("渠道已下线"));
            }
            // Only an explicit admin test may probe an offline channel.
            ch["disabled"] = json!(false);
            let model = if requested.is_empty() {
                first_test_model(&ch)
                    .ok_or_else(|| Error::bad("该渠道没有对话模型"))?
                    .to_owned()
            } else {
                requested
            };
            if !channels::has(&ch["models"], &model) || !channels::chat_model(&ch, &model) {
                return Err(Error::bad("该渠道不支持此模型"));
            }
            if channels::has(&ch["paused_models"], &model) {
                return Err(Error::bad("该模型已暂停"));
            }
            let mut options =
                routes(c, RouteFor::AdminTest(aid), &model, "chat", [ch])?.into_iter();
            let (r, guard) = choose(&worker, &mut options)?;
            snapshot.commit()?;
            Ok((r, model, guard))
        })
        .await
}

pub(crate) async fn manual(
    app: &App,
    channel: Option<String>,
    aid: Option<i64>,
    b: &Value,
) -> Result<Value> {
    let stream = b["stream"] == true;
    if aid.is_some() && stream {
        return Err(Error::bad("账号测试只支持非流式"));
    }
    let endpoint = match b.get("endpoint") {
        None | Some(Value::Null) => "auto",
        Some(Value::String(v)) if matches!(v.as_str(), "auto" | "chat" | "responses") => v,
        _ => return Err(Error::bad("不支持的测试端点")),
    };
    let requested = text(&b["model"]).trim().to_owned();
    let prompt = if aid.is_some() {
        "hi"
    } else {
        b["prompt"]
            .as_str()
            .unwrap_or("Reply with the single word: pong")
    };
    if prompt.chars().count() > 500 {
        return Err(Error::bad("提示词过长"));
    }
    let (r, model, _guard) = select(app, channel, aid, b, requested).await?;
    let start = Instant::now();
    let max = if aid.is_some() { 256 } else { 32 };
    let mut report = match tokio::time::timeout(
        Duration::from_secs(30),
        probe(app, &r, prompt, max, endpoint, stream),
    )
    .await
    {
        Ok(Ok(v)) => v,
        Ok(Err(e)) if matches!(e.0.as_u16(), 401..=403 | 429) => {
            json!({"ok":false,"error_code":e.0.as_u16(),"error":format!("上游返回 HTTP {}",e.0.as_u16())})
        }
        Ok(Err(e)) => json!({"ok":false,"error":e.1}),
        Err(_) => json!({"ok":false,"error":"测试超时（30 秒）"}),
    };
    report["elapsed_ms"] = json!(start.elapsed().as_millis() as i64);
    report["model"] = json!(model);
    report["channel"] = json!(r.name);
    report["identity"] = json!(r.identity);
    app.db.run(move |c|write(c,|tx|{
        let at=now();
        if let Some(code)=report["error_code"].as_u64(){
            update_failure(tx,&r,code as u16)?;
        }else if aid.is_some(){
            let passed=report["ok"]==true;
            update_result(tx,&r,text(&report["error"]),if passed {"active"}else{""})?;
        }
        if let Some(id)=aid{
            report["account_id"]=json!(id);
            report["prompt"]=json!("hi");
            if report["ok"]!=true{report["status_after"]=one(tx,"SELECT status FROM accounts WHERE id=?",[id])?["status"].clone();}
            tx.execute("INSERT INTO pool_test_results(account_id,created_at,model,result) VALUES(?,?,?,?)",params![id,at,model,report.to_string()])?;
        }
        Ok(report)
    })).await
}

pub(crate) async fn due(app: &App) -> Result<()> {
    let plans=app.db.run(|c|write(c,|tx|{
        let at=now();
        let plans=rows(tx,"SELECT p.account_id,p.model,p.interval_seconds FROM pool_test_plans p JOIN accounts a ON a.id=p.account_id
            WHERE p.enabled=1 AND p.next_run<=?
            ORDER BY p.next_run LIMIT 20",[at])?;
        for p in &plans{
            tx.execute("UPDATE pool_test_plans SET next_run=? WHERE account_id=?",params![at+int(&p["interval_seconds"]).max(300),int(&p["account_id"])])?;
        }
        Ok(plans)
    })).await?;
    if plans.is_empty() {
        return Ok(());
    }
    let worker = app.clone();
    tokio::spawn(async move {
        stream::iter(plans).for_each_concurrent(3,|mut p|{
            let app=worker.clone();
            async move {
                let aid=int(&p["account_id"]);
                p["online_only"]=json!(true);
                let report=manual(&app,None,Some(aid),&p).await.unwrap_or_else(|e|json!({"ok":false,"error":e.1}));
                if let Err(e)=app.db.run(move|c|{
                    c.execute("UPDATE pool_test_plans SET last_run=?,last_result=? WHERE account_id=? AND model=? AND enabled=1",
                        params![now(),report.to_string(),aid,text(&p["model"])])?;
                    Ok(())
                }).await{eprintln!("Could not record scheduled probe: {e}");}
            }
        }).await;
    });
    Ok(())
}

async fn generate(app: &App, r: &Route, prompt: &str) -> Result<Vec<Value>> {
    use base64::{Engine, engine::general_purpose::STANDARD};
    let payload = json!({"input":prompt,"tools":[{"type":"image_generation","quality":"low","output_format":"png"}],"tool_choice":{"type":"image_generation"}});
    let session_id = super::codex_cache_session(r, "admin-image-diagnostic");
    let res = codex::start(app, r, &json!({}), Some(&payload), false, &session_id, None).await?;
    let result: Value = serde_json::from_slice(&read_response(res).await?)
        .map_err(|_| Error::upstream("生图响应无效"))?;
    let mut images = Vec::new();
    for item in result["output"]
        .as_array()
        .into_iter()
        .flatten()
        .filter(|i| i["type"] == "image_generation_call")
    {
        let encoded = text(&item["result"]);
        let pixels = STANDARD
            .decode(encoded)
            .map_err(|_| Error::upstream("上游图片编码无效"))?;
        let mime = if pixels.starts_with(b"\x89PNG\r\n\x1a\n") {
            "image/png"
        } else if pixels.starts_with(b"\xff\xd8\xff") {
            "image/jpeg"
        } else if pixels.starts_with(b"RIFF") && pixels.get(8..12) == Some(&b"WEBP"[..]) {
            "image/webp"
        } else {
            return Err(Error::upstream("上游返回的图片格式无效"));
        };
        images.push(json!({"b64_json":encoded,"mime_type":mime}));
    }
    if images.is_empty() {
        return Err(Error::upstream("上游未返回图片"));
    }
    Ok(images)
}
pub(crate) async fn image(app: &App, id: i64, b: &Value) -> Result<Response> {
    use axum::response::sse::{Event, KeepAlive, Sse};
    let prompt = required(b, "prompt")?.to_owned();
    if prompt.chars().count() > 2000 {
        return Err(Error::bad("提示词过长"));
    }
    let (route, model, permit) =
        select(app, None, Some(id), b, text(&b["model"]).to_owned()).await?;
    if route.provider != "gpt" || route.policy["image_tool"] == "disabled" {
        return Err(Error::bad("请使用支持图片工具的原生账号"));
    }
    let worker = app.clone();
    let events = async_stream::stream! {
        let _permit=permit;
        let start=Instant::now();
        yield Ok::<Event,std::convert::Infallible>(Event::default().event("progress").data(json!({"message":"正在准备生图"}).to_string()));
        let result=generate(&worker,&route,&prompt).await;
        let mut info=json!({"ok":result.is_ok(),"kind":"image","account_id":id,"model":model,"prompt":prompt,"elapsed_ms":start.elapsed().as_millis()});
        if let Err(ref e)=result{info["error"]=json!(e.1);}
        let stored=info.to_string();
        if worker.db.run(move|c|{
            c.execute("INSERT INTO pool_test_results(account_id,created_at,model,result) SELECT id,?,?,? FROM accounts WHERE id=? AND channel='gpt'",params![now(),model,stored,id])?;
            Ok(())
        }).await.is_err(){
            info["ok"]=json!(false);info["error"]=json!("保存测试结果失败");
        }else if let Ok(images)=result{info["images"]=Value::Array(images)}
        yield Ok(Event::default().event("result").data(info.to_string()));
    };
    Ok((
        [
            (header::CACHE_CONTROL, "no-store"),
            (header::HeaderName::from_static("x-accel-buffering"), "no"),
        ],
        Sse::new(events).keep_alive(KeepAlive::new().interval(Duration::from_secs(10))),
    )
        .into_response())
}

/// Batch health check: every channel's first eligible chat model, 4 concurrent,
/// 15s per channel. Results never echo keys or account identity; the reply
/// snippet is already secret-redacted by ping(). Disabled / non-chat
/// channels are reported as skipped instead of being probed. Circuit-open
/// channels ARE probed (explicit-channel routing bypasses the breaker),
/// but the result does not mutate breaker state — recovery is either the
/// half-open probe on real traffic or the manual reset button.
pub(crate) async fn health_check_all(app: &App) -> Result<Value> {
    let targets = app
        .db
        .run(|c| {
            let circuits = channels::circuits(c)?;
            Ok(channels::load(c)?
                .into_iter()
                .map(|ch| {
                    let name = text(&ch["name"]);
                    let model = first_test_model(&ch).unwrap_or_default();
                    (
                        name.to_owned(),
                        model.to_owned(),
                        ch["disabled"] == false,
                        channels::circuit_view(&circuits[name], now()),
                    )
                })
                .collect::<Vec<_>>())
        })
        .await?;
    let started = Instant::now();
    let mut results = stream::iter(targets)
        .map(|(name, model, eligible, circuit)| {
            let app = app.clone();
            async move {
                if !eligible || model.is_empty() {
                    return json!({"channel":name,"model":model,"ok":false,"skipped":true,
                        "error":if model.is_empty() {"无可测试的对话模型"} else {"渠道已下线或非对话渠道，跳过"},
                        "circuit":circuit});
                }
                let body = json!({"model":model,"online_only":true});
                let report = tokio::time::timeout(
                    Duration::from_secs(15),
                    manual(&app, Some(name.clone()), None, &body),
                )
                .await;
                let mut out = match report {
                    Ok(Ok(mut v)) => {
                        if let Some(obj) = v.as_object_mut() {
                            obj.remove("identity");
                        }
                        v
                    }
                    Ok(Err(e)) => json!({"ok":false,"error":e.1}),
                    Err(_) => json!({"ok":false,"error":"测活超时（15 秒）"}),
                };
                out["channel"] = json!(name);
                out["model"] = json!(model);
                out["circuit"] = circuit;
                out
            }
        })
        .buffer_unordered(4)
        .collect::<Vec<_>>()
        .await;
    results.sort_by(|a, b| text(&a["channel"]).cmp(text(&b["channel"])));
    let passed = results.iter().filter(|r| r["ok"] == true).count();
    let skipped = results.iter().filter(|r| r["skipped"] == true).count();
    Ok(json!({"ok":true,"total":results.len(),"passed":passed,
        "failed":results.len() - passed - skipped,"skipped":skipped,
        "elapsed_ms":started.elapsed().as_millis() as i64,
        "checked_at":now(),"results":results}))
}
