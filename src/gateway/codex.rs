//! Native Responses transport. Preserve native events when the caller speaks
//! Responses. Translate only on the Chat / Messages side of the gateway.
use super::*;
mod tools;
pub(super) use tools::Namespaces;

fn invalid() -> Error {
    Error::upstream("原生响应缺少完整结果")
}
fn input(body: &Value) -> Result<Value> {
    let mut items = vec![];
    let mut instructions = vec![];
    for m in body["messages"]
        .as_array()
        .ok_or_else(|| Error::bad("缺少消息"))?
    {
        let role = required(m, "role")?;
        if role == "tool" {
            items.push(json!({"type":"function_call_output","call_id":required(m,"tool_call_id")?,"output":m["content"]}));
            continue;
        }
        if matches!(role, "system" | "developer") && m["content"].is_string() {
            instructions.push(text(&m["content"]));
            continue;
        }
        if !matches!(role, "user" | "assistant" | "developer" | "system") {
            return Err(Error::bad("原生渠道不支持此消息角色"));
        }
        let mut content = vec![];
        let kind = if role == "assistant" {
            "output_text"
        } else {
            "input_text"
        };
        if let Some(s) = m["content"].as_str() {
            content.push(json!({"type":kind,"text":s}));
        }
        for part in m["content"].as_array().into_iter().flatten() {
            match text(&part["type"]) {
                "text" => content.push(json!({"type":kind,"text":part["text"]})),
                "image_url" => {
                    let im = &part["image_url"];
                    let mut p =
                        json!({"type":"input_image","image_url":im.get("url").unwrap_or(im)});
                    if im["detail"].is_string() {
                        p["detail"] = im["detail"].clone()
                    }
                    content.push(p)
                }
                _ => return Err(Error::bad("原生渠道不支持此内容类型")),
            }
        }
        if !content.is_empty() {
            items.push(json!({"role":role,"content":content}));
        }
        for call in m["tool_calls"].as_array().into_iter().flatten() {
            items.push(json!({"type":"function_call","call_id":required(call,"id")?,"name":required(&call["function"],"name")?,"arguments":call["function"]["arguments"]}));
        }
    }
    let mut result = json!({"input":items,"instructions":instructions.join("\n\n")});
    if let Some(tools) = body["tools"].as_array() {
        let mut list = vec![];
        for tool in tools {
            if tool["type"] != "function" || !tool["function"].is_object() {
                return Err(Error::bad("原生工具请使用 Responses 接口"));
            }
            let mut f = tool["function"].clone();
            f["type"] = json!("function");
            list.push(f)
        }
        result["tools"] = json!(list);
    }
    for k in [
        "tool_choice",
        "parallel_tool_calls",
        "prompt_cache_key",
        "metadata",
        "temperature",
        "top_p",
    ] {
        if let Some(v) = body.get(k) {
            result[k] = v.clone()
        }
    }
    if result["tool_choice"]["type"] == "function" {
        result["tool_choice"] =
            json!({"type":"function","name":required(&body["tool_choice"]["function"],"name")?})
    }
    if let Some(e) = body.get("reasoning_effort") {
        result["reasoning"] = json!({"effort":e})
    }
    if let Some(n) = body
        .get("max_completion_tokens")
        .or_else(|| body.get("max_tokens"))
    {
        result["max_output_tokens"] = n.clone()
    }
    if let Some(f) = body.get("response_format") {
        let mut fmt = f.get("json_schema").unwrap_or(f).clone();
        if !fmt.is_object() {
            return Err(Error::bad("返回格式无效"));
        }
        fmt["type"] = f["type"].clone();
        result["text"] = json!({"format":fmt})
    }
    Ok(result)
}
fn usage(u: &Value) -> Value {
    if !u.is_object() {
        return Value::Null;
    }
    json!({"prompt_tokens":u["input_tokens"],"completion_tokens":u["output_tokens"],"total_tokens":u["total_tokens"],
        "prompt_tokens_details":u["input_tokens_details"],"completion_tokens_details":u["output_tokens_details"]})
}
fn finish(r: &Value) -> &'static str {
    if r["status"] == "incomplete" {
        "length"
    } else if r["output"]
        .as_array()
        .is_some_and(|a| a.iter().any(|i| i["type"] == "function_call"))
    {
        "tool_calls"
    } else {
        "stop"
    }
}
pub(super) fn completion(r: &Value) -> Result<Value> {
    let mut content = String::new();
    let mut reasoning = String::new();
    let mut calls = vec![];
    for item in r["output"].as_array().ok_or_else(invalid)? {
        match text(&item["type"]){
            "function_call"=>calls.push(json!({"id":item["call_id"],"type":"function","function":{"name":item["name"],"arguments":item["arguments"]}})),
            "message"=>for p in item["content"].as_array().into_iter().flatten(){content.push_str(text(p.get("text").unwrap_or(&p["refusal"])))},
            "reasoning"=>for p in item["summary"].as_array().into_iter().flatten(){reasoning.push_str(text(&p["text"]))},
            _=>()
        }
    }
    let mut msg = json!({"role":"assistant","content":content});
    if !reasoning.is_empty() {
        msg["reasoning_content"] = json!(reasoning);
    }
    if !calls.is_empty() {
        msg["tool_calls"] = json!(calls);
    }
    Ok(
        json!({"id":r["id"],"object":"chat.completion","model":r["model"],"created":r["created_at"],"choices":[{"index":0,"message":msg,"finish_reason":finish(r)}],"usage":usage(&r["usage"])}),
    )
}
pub(super) fn terminal(e: &Value) -> Result<bool> {
    match text(&e["type"]) {
        "error" | "response.failed" | "response.cancelled" => Err(invalid()),
        "response.completed" | "response.incomplete" => {
            let r = &e["response"];
            if !r["output"].is_array() || !r["error"].is_null() || r["status"] == "failed" {
                return Err(invalid());
            }
            Ok(true)
        }
        s if s.starts_with("response.")
            && s.bytes()
                .all(|b| b.is_ascii_alphanumeric() || matches!(b, b'_' | b'.')) =>
        {
            Ok(false)
        }
        _ => Err(invalid()),
    }
}
pub(super) fn frame(v: &Value) -> String {
    format!("event: {}\ndata: {v}\n\n", text(&v["type"]))
}

#[derive(Default)]
pub(super) struct Decoder {
    id: String,
    indexes: HashMap<i64, usize>,
    emitted: bool,
}
impl Decoder {
    pub(super) fn chat(&mut self, v: &Value, model: &str, done: bool) -> Result<Option<Value>> {
        let mut delta = json!({});
        let item = &v["item"];
        let key = int(&v["output_index"]);
        let r = &v["response"];
        if let Some(id) = r["id"].as_str() {
            self.id = id.to_string()
        }
        match text(&v["type"]) {
            "response.created" => delta["role"] = json!("assistant"),
            "response.output_text.delta" | "response.refusal.delta" => {
                delta["content"] = v["delta"].clone()
            }
            "response.reasoning_summary_text.delta" | "response.reasoning_text.delta" => {
                delta["reasoning_content"] = v["delta"].clone()
            }
            "response.output_item.added" if item["type"] == "function_call" => {
                let idx = self.indexes.len();
                self.indexes.insert(key, idx);
                delta["tool_calls"] = json!([{"index":idx,"id":item["call_id"],"type":"function","function":{"name":item["name"],"arguments":""}}]);
            }
            "response.function_call_arguments.delta" => {
                let idx = self.indexes.get(&key).ok_or_else(invalid)?;
                delta["tool_calls"] = json!([{"index":idx,"function":{"arguments":v["delta"]}}]);
            }
            _ if done => {
                if !self.emitted {
                    delta = completion(r)?["choices"][0]["message"].clone()
                }
            }
            _ => return Ok(None),
        }
        if v["type"] != "response.created" {
            self.emitted = true;
        }
        let mut data = json!({"object":"chat.completion.chunk","model":model,"id":self.id,"created":now(),"choices":[{"index":0,"delta":delta,"finish_reason":done.then(||finish(r))}]});
        if done {
            data["usage"] = usage(&r["usage"])
        }
        Ok(Some(data))
    }
}

pub(super) async fn start(
    app: &App,
    r: &Route,
    body: &Value,
    raw: Option<&Value>,
    compact: bool,
    ws: Option<&socket::Session>,
) -> Result<reqwest::Response> {
    let mut payload = if let Some(v) = raw {
        v.clone()
    } else {
        input(body)?
    };
    if !payload.is_object() {
        return Err(Error::bad("请核对请求体"));
    }
    for k in [
        "api_key_id",
        "subscription_id",
        "project_id",
        "request_id",
        "previous_response_id",
    ] {
        payload.as_object_mut().unwrap().remove(k);
    }
    payload["model"] = json!(r.mapped);
    if let Some(s) = payload["input"].as_str() {
        payload["input"] = json!([{"role":"user","content":[{"type":"input_text","text":s}]}])
    }
    let names = if raw.is_some() {
        if r.policy["passthrough"] == false {
            payload.as_object_mut().unwrap().retain(|k, _| {
                matches!(
                    k.as_str(),
                    "model"
                        | "input"
                        | "instructions"
                        | "tools"
                        | "tool_choice"
                        | "parallel_tool_calls"
                        | "reasoning"
                        | "text"
                        | "include"
                        | "prompt_cache_key"
                        | "prompt_cache_options"
                        | "prompt_cache_retention"
                        | "stream"
                        | "store"
                        | "truncation"
                )
            });
        }
        for k in [
            "temperature",
            "top_p",
            "max_output_tokens",
            "max_tokens",
            "background",
        ] {
            payload.as_object_mut().unwrap().remove(k);
        }
        tools::prepare(&mut payload, &r.policy, compact)?
    } else {
        None
    };
    payload["store"] = json!(false);
    if !compact {
        payload["stream"] = json!(true);
        if !payload["instructions"].is_string() {
            payload["instructions"] = json!("You are a helpful assistant.")
        }
    }
    let path = if compact {
        "responses/compact"
    } else {
        "responses"
    };
    let mut res = if let Some(session) = ws {
        session.create(app, r, payload).await?
    } else {
        let req = pool::native::request(app, r.aid, reqwest::Method::POST, path).await?;
        channels::with_headers(req, &r.policy["header_overrides"])?
            .timeout(Duration::from_secs(r.timeout))
            .json(&payload)
            .send()
            .await
            .map_err(|_| Error::upstream("原生渠道请求失败"))?
    };
    if !res.status().is_success() {
        return Err(Error::new(
            res.status(),
            format!("原生渠道返回 HTTP {}", res.status().as_u16()),
        ));
    }
    if compact || body["stream"] == true {
        if let Some(names) = names {
            res.extensions_mut().insert(names);
        }
        return Ok(res);
    }
    let mut result = collect(res).await?;
    if let Some(names) = names {
        names.restore(&mut result)
    }
    let v = if raw.is_some() {
        result
    } else {
        completion(&result)?
    };
    Ok(axum::http::Response::builder()
        .header("content-type", "application/json")
        .body(reqwest::Body::from(v.to_string()))
        .unwrap()
        .into())
}
pub(super) async fn collect(res: reqwest::Response) -> Result<Value> {
    if !res
        .headers()
        .get(header::CONTENT_TYPE)
        .and_then(|s| s.to_str().ok())
        .is_some_and(|s| s.starts_with("text/event-stream"))
    {
        let r: Value = serde_json::from_slice(&read_response(res).await?).map_err(|_| invalid())?;
        if !r["output"].is_array() || !r["error"].is_null() || r["status"] == "failed" {
            return Err(invalid());
        }
        return Ok(r);
    }
    let mut src = res.bytes_stream();
    let mut parser = Events::default();
    while let Some(chunk) = src.next().await {
        for &byte in chunk.map_err(|_| invalid())?.iter() {
            if let Some(data) = parser.push(byte)? {
                let event: Value = serde_json::from_str(&data).map_err(|_| invalid())?;
                if terminal(&event)? {
                    return Ok(event["response"].clone());
                }
            }
        }
    }
    Err(invalid())
}
