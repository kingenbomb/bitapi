use super::*;
use std::sync::atomic::Ordering;
pub(crate) fn active(c: &Connection) -> Result<bool> {
    Ok(setting(c, EXTENSIONS, json!({}))?
        .as_object()
        .into_iter()
        .flat_map(|v| v.values())
        .any(in_chain))
}
fn in_chain(v: &Value) -> bool {
    v["kind"] == "middleware" && v["enabled"] == true && v["gateway"] == true
}
pub(crate) type Chain = Vec<(Value, Value)>;
pub(super) async fn operate(app: &App, b: &Value) -> Result<Value> {
    let data = b.clone();
    let a = app.clone();
    let p = app
        .db
        .run(move |c| {
            let _guard = a.market.editing.lock().map_err(|_| Error::internal())?;
            let result = write(c, |tx| {
                let name = required(&data, "package")?;
                let action = required(&data, "action")?;
                let mut table = setting(tx, EXTENSIONS, json!({}))?;
                let item = &mut table[name];
                if !item["integrity"].is_string() || item["integrity"] != data["integrity"] {
                    return Err(Error::conflict("扩展版本已变化"));
                }
                if !text(&item["pending"]).is_empty() && !matches!(action, "uninstall" | "delete") {
                    return Err(Error::conflict("请先重新检查兼容性"));
                }
                match action {
                    "run" if item["enabled"] == true => return Ok(item.clone()),
                    "enable" => {
                        root(&a, item)?;
                        item["enabled"] = json!(true)
                    }
                    "disable" => {
                        item["enabled"] = json!(false);
                        item["gateway"] = json!(false)
                    }
                    "uninstall" | "delete" if action == "delete" || item["enabled"] != true => {
                        if action == "delete" {
                            lifecycle::confirm(&data, name)?;
                            lifecycle::delete(tx, &format!("package:{name}"))?;
                        }
                        table.as_object_mut().unwrap().remove(name);
                        updates::forget(tx, name)?;
                    }
                    "options" => {
                        if !data["data"].is_object()
                            || data["data"].to_string().len() > 65536
                            || data["gateway"] == true
                                && (item["kind"] != "middleware"
                                    || !api_fields::has(&item["details"]["hooks"], "onRequest"))
                        {
                            return Err(Error::bad("无效的设置或中间件类型"));
                        }
                        item["gateway"] = json!(data["gateway"] == true);
                        item["options"] = data["data"].clone();
                    }
                    _ => return Err(Error::conflict("请检查启用状态")),
                }
                put_setting(tx, EXTENSIONS, &table)?;
                describe_extension(&a, tx, table[name].clone())
            })?;
            if data["action"] != "run" {
                a.market.middleware.store(active(c)?, Ordering::Release);
            }
            Ok(result)
        })
        .await?;
    if b["action"] != "run" {
        if p["enabled"] != true {
            app.market.workers.lock().await.remove(text(&b["package"]));
        }
        return Ok(json!({"extension":p}));
    }
    let mut data = b.get("data").cloned().unwrap_or(json!({}));
    if !data.is_object() || data.to_string().len() > 1 << 20 {
        return Err(Error::bad("扩展输入无效"));
    }
    match text(&p["kind"]) {
        "page" => {
            let dark = data["dark"] == true;
            let a = app.clone();
            return app
                .db
                .run(move |c| Ok(json!({"result":{"document":pages::document(&a,c,&p,dark)?}})))
                .await;
        }
        "agent" => {
            let url = required(&data, "url")?
                .trim_end_matches('/')
                .trim_end_matches("/v1");
            outbound::base(url)?;
            let model = required(&data, "model")?;
            let model = json!({"id":model,"name":model});
            data = json!({"model":model,"models":[model],"gateway":{"url":url,"v1":format!("{url}/v1"),"key":concat!("$","{BITAPI_API_KEY}")}});
        }
        "tools" if !data["arguments"].is_null() && !data["arguments"].is_object() => {
            return Err(Error::bad("请填写 JSON 参数"));
        }
        "middleware" if !data["body"].is_object() => {
            return Err(Error::bad("中间件需要 JSON 对象"));
        }
        _ => (),
    }
    Ok(
        json!({"result":runtime::invoke(app,&p,json!({"operation":"run","input":data,"options":p["options"]}),25).await?}),
    )
}
pub(crate) async fn before(app: &App, cx: &mut Call) -> Result<Chain> {
    if !app.market.middleware.load(Ordering::Acquire) {
        return Ok(vec![]);
    }
    let a = app.clone();
    let call = cx.clone();
    let list = app
        .db
        .run(move |c| {
            let all = setting(c, EXTENSIONS, json!({}))?;
            let items = all
                .as_object()
                .into_iter()
                .flat_map(|m| m.values())
                .filter(|v| in_chain(v))
                .cloned()
                .collect::<Vec<_>>();
            if !items.is_empty() {
                wallet::Identity::load(c, &call, &a)?;
            }
            Ok(items)
        })
        .await?;
    let mut chain = vec![];
    for p in list {
        let mut body = cx.body.clone();
        let obj = body.as_object_mut().ok_or_else(|| Error::bad("无效请求"))?;
        let fixed = ["api_key_id", "subscription_id", "request_id", "project_id"];
        for k in fixed {
            obj.remove(k);
        }
        let mut r = runtime::invoke(
            app,
            &p,
            json!({"input":{"hook":"onRequest","body":body},"options":p["options"]}),
            3,
        )
        .await?;
        let reject = &r["rejection"];
        if !reject.is_null() {
            let status = StatusCode::from_u16(int(&reject["status"]) as u16)
                .ok()
                .filter(|s| s.is_client_error())
                .unwrap_or(StatusCode::FORBIDDEN);
            return Err(Error::new(status, text(&reject["message"]).to_string())
                .with_log_reason("请求被中间件拒绝"));
        }
        let mut next = r["body"].take();
        required(&next, "model")?;
        if (next["stream"] == true) != (cx.body["stream"] == true) {
            return Err(Error::upstream("中间件改变了流模式"));
        }
        for k in fixed {
            next.as_object_mut().unwrap().remove(k);
            if let Some(v) = cx.body.get(k) {
                next[k] = v.clone()
            }
        }
        cx.body = next;
        chain.push((p, r["state"].take()));
    }
    chain.reverse();
    Ok(chain)
}
pub(crate) async fn after(app: &App, chain: &mut Chain, body: &mut Value, hook: &str) -> bool {
    for (p, state) in chain {
        if api_fields::has(&p["details"]["hooks"], hook)
            && let Ok(mut out) = runtime::invoke(
                app,
                p,
                json!({"options":p["options"],"input":{"hook":hook,"body":body,"state":state}}),
                3,
            )
            .await
        {
            if out["state"].is_object() {
                *state = out["state"].take()
            }
            if out["body"].is_null() && hook == "onEvent" {
                return false;
            }
            if out["body"].is_object() {
                *body = out["body"].take()
            }
        }
    }
    true
}
