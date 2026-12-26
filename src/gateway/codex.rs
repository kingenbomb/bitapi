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
// Keep native Responses input items and tools intact when both ends use
// Responses. Only normalize the output cap and transport flags.
pub(super) fn raw_responses_request(mut body: Value) -> Value {
    let fields = body.as_object_mut().expect("validated Responses request");
    let mut cap = fields.get("max_output_tokens").and_then(Value::as_u64);
    for alias in ["max_tokens", "max_completion_tokens"] {
        if let Some(n) = fields.remove(alias).and_then(|v| v.as_u64()) {
            cap = Some(cap.map_or(n, |m| m.min(n)));
        }
    }
    if let Some(n) = cap {
        body["max_output_tokens"] = json!(n);
    }
    body["stream"] = json!(true);
    body["store"] = json!(false);
    body
}

/// Chat-shaped body (param_override already merged) -> Responses-shaped body
/// for a plain openai channel whose chat_path ends in /responses
/// (responses-only upstreams such as jarvisai). Reuses the native input()
/// translation; upstream streaming is forced because such upstreams commonly
/// reject stream:false, and the gateway collects the terminal event back
/// into JSON for non-streaming callers (collect() also accepts a plain JSON
/// response if the upstream answers that way anyway).
pub(super) fn responses_request(body: &Value) -> Result<Value> {
    // Accept the flat Responses spellings a param_override may carry for
    // tools/tool_choice; input() only understands the nested chat forms.
    let flat_tool = body["tools"].as_array().is_some_and(|a| {
        a.iter()
            .any(|t| t["type"] == "function" && !t["function"].is_object())
    });
    let flat_choice = body["tool_choice"]["type"] == "function"
        && body["tool_choice"]["name"].is_string()
        && !body["tool_choice"]["function"].is_object();
    let mut owned;
    let body = if flat_tool || flat_choice {
        owned = body.clone();
        for tool in owned["tools"].as_array_mut().into_iter().flatten() {
            if tool["type"] == "function" && !tool["function"].is_object() {
                let mut f = tool.clone();
                if let Some(o) = f.as_object_mut() {
                    o.remove("type");
                }
                *tool = json!({"type":"function","function":f});
            }
        }
        if flat_choice {
            let name = owned["tool_choice"]["name"].clone();
            owned["tool_choice"] = json!({"type":"function","function":{"name":name}});
        }
        &owned
    } else {
        body
    };
    let mut payload = input(body)?;
    payload["model"] = body["model"].clone();
    payload["stream"] = json!(true);
    payload["store"] = json!(false);
    // Responses-native fields with no chat spelling (typically from
    // param_override); they win over the translated equivalents.
    for k in [
        "reasoning",
        "text",
        "truncation",
        "service_tier",
        "include",
        "instructions",
    ] {
        if let Some(v) = body.get(k).filter(|v| !v.is_null()) {
            payload[k] = v.clone();
        }
    }
    if let Some(cap) = body
        .get("max_output_tokens")
        .and_then(Value::as_i64)
        .filter(|n| *n > 0)
    {
        let cur = payload["max_output_tokens"].as_i64();
        payload["max_output_tokens"] = json!(cur.map_or(cap, |n| n.min(cap)));
    }
    // Tool results in chat shape use text parts; Responses wants input_text.
    for item in payload["input"].as_array_mut().into_iter().flatten() {
        if item["type"] == "function_call_output" {
            for part in item["output"].as_array_mut().into_iter().flatten() {
                if part["type"] == "text" {
                    part["type"] = json!("input_text");
                }
            }
        }
    }
    if !payload["instructions"].is_string() || payload["instructions"] == "" {
        payload["instructions"] = json!("You are a helpful assistant.");
    }
    Ok(payload)
}
fn usage(u: &Value) -> Value {
    if !u.is_object() {
        return Value::Null;
    }
    let mut chat = json!({"prompt_tokens":u["input_tokens"],"completion_tokens":u["output_tokens"],"total_tokens":u["total_tokens"],
        "prompt_tokens_details":u["input_tokens_details"],"completion_tokens_details":u["output_tokens_details"]});
    for field in ["prompt_cache_hit_tokens", "prompt_cache_miss_tokens"] {
        if let Some(value) = u.get(field) {
            chat[field] = value.clone();
        }
    }
    chat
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
        "error" => Err(super::provider_error(
            invalid(),
            e.get("error").unwrap_or(e),
        )),
        "response.failed" => Err(super::provider_error(invalid(), &e["response"]["error"])),
        "response.cancelled" => Err(invalid().with_log_reason("上游取消了响应")),
        "response.completed" | "response.incomplete" => {
            let r = &e["response"];
            if !r["output"].is_array() || !r["error"].is_null() || r["status"] == "failed" {
                return Err(super::provider_error(invalid(), &r["error"]));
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
    session_id: &str,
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
    if payload["prompt_cache_key"].is_string() {
        payload["prompt_cache_key"] = json!(session_id);
    }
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
        session.create(app, r, payload, session_id).await?
    } else {
        let req = pool::native::request(app, r.aid, reqwest::Method::POST, path).await?;
        let req = pool::native::session_headers(req, &r.policy["header_overrides"], session_id)?
            .timeout(Duration::from_secs(r.timeout))
            .json(&payload);
        r.send_request(req)
            .await
            .map_err(|_| Error::upstream("原生渠道请求失败"))?
    };
    if !res.status().is_success() {
        let error = Error::new(
            res.status(),
            format!("原生渠道返回 HTTP {}", res.status().as_u16()),
        );
        return Err(super::http_failure(res, error).await);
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
// A provider can interleave choices and reuse a tool index across them.
// Append in place so long responses do not recopy the entire reply per token.
#[derive(Default)]
struct ChatChoice {
    message: Value,
    tools: std::collections::BTreeMap<u64, Value>,
    finish: Value,
}

fn append(field: &mut Value, part: &Value) -> Result<()> {
    if part.is_null() {
        return Ok(());
    }
    let s = part.as_str().ok_or_else(invalid)?;
    if let Value::String(buf) = field {
        buf.push_str(s);
    } else {
        *field = json!(s);
    }
    Ok(())
}

impl ChatChoice {
    fn feed(&mut self, choice: &Value) -> Result<()> {
        if !self.finish.is_null() || choice["finish_reason"] == "error" {
            return Err(invalid());
        }
        let delta = &choice["delta"];
        for key in ["content", "reasoning_content", "reasoning", "refusal"] {
            if !delta[key].is_null() {
                append(&mut self.message[key], &delta[key])?;
            }
        }
        for call in delta["tool_calls"].as_array().into_iter().flatten() {
            let index = call["index"].as_u64().ok_or_else(invalid)?;
            let tool = self
                .tools
                .entry(index)
                .or_insert_with(|| json!({"index":index,"type":"function"}));
            append(&mut tool["id"], &call["id"])?;
            for key in ["name", "arguments"] {
                append(&mut tool["function"][key], &call["function"][key])?;
            }
        }
        self.finish = choice["finish_reason"].clone();
        Ok(())
    }
    fn complete(mut self, index: u64) -> Result<Value> {
        if !self.finish.is_string() || self.message.is_null() && self.tools.is_empty() {
            return Err(invalid());
        }
        self.message["role"] = json!("assistant");
        if !self.tools.is_empty() {
            self.message["tool_calls"] = Value::Array(self.tools.into_values().collect());
        }
        Ok(json!({"index":index,"message":self.message,"finish_reason":self.finish}))
    }
}

// Some proxies omit Content-Type. Inspect only the start and replay the bytes
// so a split SSE field or JSON object is still parsed by the normal decoder.
pub(super) async fn identify(
    mut res: reqwest::Response,
    limit: usize,
) -> Result<reqwest::Response> {
    if res
        .headers()
        .get(header::CONTENT_TYPE)
        .is_some_and(|h| !h.is_empty())
    {
        return Ok(res);
    }
    let mut prefix = Vec::new();
    let mime = loop {
        let chunk = res
            .chunk()
            .await
            .map_err(|_| invalid())?
            .ok_or_else(invalid)?;
        if chunk.len() > limit.saturating_sub(prefix.len()) {
            return Err(invalid());
        }
        prefix.extend_from_slice(&chunk);
        let start = prefix.trim_ascii_start();
        if start.starts_with(b"{") {
            break "application/json";
        }
        if ["data:", "event:", ":", "id:", "retry:"]
            .iter()
            .any(|s| start.starts_with(s.as_bytes()))
        {
            break "text/event-stream";
        }
        if start.len() >= 6 || prefix.len() >= 4096 {
            return Err(invalid());
        }
    };
    let mut head = axum::http::Response::builder()
        .status(res.status())
        .version(res.version());
    *head.headers_mut().unwrap() = std::mem::take(res.headers_mut());
    head.headers_mut().unwrap().remove(header::CONTENT_TYPE);
    *head.extensions_mut().unwrap() = std::mem::take(res.extensions_mut());
    let stream = futures_util::stream::once(async move { Ok(Bytes::from(prefix)) })
        .chain(res.bytes_stream());
    Ok(head
        .header(header::CONTENT_TYPE, mime)
        .body(reqwest::Body::wrap_stream(stream))
        .unwrap()
        .into())
}

pub(super) async fn collect_chat(
    res: reqwest::Response,
    limit: usize,
    expected: u64,
) -> Result<Value> {
    let res = identify(res, limit).await?;
    if !res
        .headers()
        .get(header::CONTENT_TYPE)
        .and_then(|v| v.to_str().ok())
        .is_some_and(|v| v.starts_with("text/event-stream"))
    {
        return Err(invalid());
    }
    let mut output = json!({"object":"chat.completion"});
    let mut choices = std::collections::BTreeMap::<u64, ChatChoice>::new();
    let mut src = res.bytes_stream();
    let mut parser = Events::default();
    let mut total = 0usize;
    while let Some(chunk) = src.next().await {
        let chunk = chunk.map_err(|_| invalid())?;
        total = total.saturating_add(chunk.len());
        if total > limit {
            return Err(invalid());
        }
        for &byte in chunk.iter() {
            let Some(data) = parser.push(byte)? else {
                continue;
            };
            if data.trim() == "[DONE]" {
                if output["id"].is_null() || choices.is_empty() || choices.len() as u64 != expected
                {
                    return Err(invalid());
                }
                output["choices"] = Value::Array(
                    choices
                        .into_iter()
                        .map(|(i, c)| c.complete(i))
                        .collect::<Result<_>>()?,
                );
                return Ok(output);
            }
            let mut v: Value = serde_json::from_str(&data).map_err(|_| invalid())?;
            if !v["error"].is_null() {
                return Err(super::provider_error(invalid(), &v["error"]));
            }
            for key in [
                "id",
                "model",
                "created",
                "system_fingerprint",
                "service_tier",
                "usage",
            ] {
                if !v[key].is_null() {
                    output[key] = v[key].take();
                }
            }
            for choice in v["choices"].as_array().into_iter().flatten() {
                let index = match choice.get("index") {
                    None if expected == 1 => 0,
                    Some(i) => i.as_u64().filter(|i| *i < expected).ok_or_else(invalid)?,
                    _ => return Err(invalid()),
                };
                choices.entry(index).or_default().feed(choice)?;
            }
        }
    }
    Err(invalid())
}

pub(super) async fn collect(res: reqwest::Response) -> Result<Value> {
    collect_limit(res, 64 * 1024 * 1024).await
}
pub(super) async fn collect_limit(res: reqwest::Response, limit: usize) -> Result<Value> {
    let res = identify(res, limit).await?;
    if !res
        .headers()
        .get(header::CONTENT_TYPE)
        .and_then(|s| s.to_str().ok())
        .is_some_and(|s| s.starts_with("text/event-stream"))
    {
        let r: Value = serde_json::from_slice(&super::read_response_limit(res, limit).await?)
            .map_err(|_| invalid())?;
        if !r["output"].is_array() || !r["error"].is_null() || r["status"] == "failed" {
            return Err(super::provider_error(invalid(), &r["error"]));
        }
        return Ok(r);
    }
    let mut src = res.bytes_stream();
    let mut total = 0usize;
    let mut parser = Events::default();
    while let Some(chunk) = src.next().await {
        let chunk = chunk.map_err(|_| invalid())?;
        total = total.saturating_add(chunk.len());
        if total > limit {
            return Err(invalid());
        }
        for &byte in chunk.iter() {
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

#[cfg(test)]
mod tests {
    use super::*;

    #[tokio::test]
    async fn missing_content_type_preserves_json_and_split_sse_with_limits() {
        let untyped = |body| axum::http::Response::new(body).into();
        let reply = json!({"id":"ok","status":"completed","output":[]});
        let json = || untyped(reqwest::Body::from(format!("  {reply}")));
        assert_eq!(collect_limit(json(), 256).await.unwrap(), reply);
        assert!(collect_limit(json(), 8).await.is_err());
        let event = json!({"type":"response.completed","response":reply});
        let chunks = futures_util::stream::iter([
            Ok::<_, std::io::Error>(Bytes::from_static(b"da")),
            Ok(Bytes::from(format!("ta: {event}\n\n"))),
        ]);
        let sse = untyped(reqwest::Body::wrap_stream(chunks));
        assert_eq!(collect_limit(sse, 256).await.unwrap(), reply);
        assert!(
            collect_limit(untyped(reqwest::Body::from("invalid")), 256)
                .await
                .is_err()
        );
    }

    #[test]
    fn responses_request_translates_chat_shape() {
        let body = json!({
            "model":"gpt-6.1-sol","stream":false,"temperature":0.7,"max_tokens":256,
            "messages":[
                {"role":"system","content":"be terse"},
                {"role":"user","content":[{"type":"text","text":"hi"},
                    {"type":"image_url","image_url":{"url":"https://x/y.png","detail":"low"}}]},
                {"role":"assistant","content":null,"tool_calls":[
                    {"id":"call_1","type":"function","function":{"name":"f","arguments":"{}"}}]},
                {"role":"tool","tool_call_id":"call_1","content":[{"type":"text","text":"done"}]}
            ],
            "tools":[{"type":"function","function":{"name":"f","description":"d",
                "parameters":{"type":"object","properties":{}}}}],
            "tool_choice":{"type":"function","function":{"name":"f"}},
            "reasoning_effort":"high"
        });
        let p = responses_request(&body).unwrap();
        assert_eq!(p["model"], "gpt-6.1-sol");
        assert_eq!(p["stream"], true);
        assert_eq!(p["store"], false);
        assert_eq!(p["instructions"], "be terse");
        assert_eq!(p["temperature"], 0.7);
        assert_eq!(p["max_output_tokens"], 256);
        assert!(p.get("messages").is_none() && p.get("max_tokens").is_none());
        assert_eq!(p["reasoning"], json!({"effort":"high"}));
        assert_eq!(p["tools"][0]["name"], "f");
        assert!(p["tools"][0].get("function").is_none());
        assert_eq!(p["tool_choice"], json!({"type":"function","name":"f"}));
        let items = p["input"].as_array().unwrap();
        assert_eq!(items[0]["content"][0]["type"], "input_text");
        assert_eq!(items[0]["content"][1]["type"], "input_image");
        assert_eq!(items[1]["type"], "function_call");
        assert_eq!(items[1]["call_id"], "call_1");
        assert_eq!(items[2]["type"], "function_call_output");
        assert_eq!(items[2]["output"][0]["type"], "input_text");
    }

    #[test]
    fn responses_request_override_fields_and_cap_min() {
        // param_override merged before translation: temperature + a tighter
        // max_output_tokens cap + Responses-native reasoning object.
        let body = json!({"model":"m","temperature":0.2,"max_tokens":1024,
            "max_output_tokens":128,"reasoning":{"effort":"low"},
            "messages":[{"role":"user","content":"hi"}]});
        let p = responses_request(&body).unwrap();
        assert_eq!(p["max_output_tokens"], 128);
        assert_eq!(p["reasoning"], json!({"effort":"low"}));
        assert_eq!(p["instructions"], "You are a helpful assistant.");
        // Flat Responses tool/tool_choice spellings are accepted too.
        let body = json!({"model":"m","messages":[{"role":"user","content":"hi"}],
            "tools":[{"type":"function","name":"f","parameters":{"type":"object"}}],
            "tool_choice":{"type":"function","name":"f"}});
        let p = responses_request(&body).unwrap();
        assert_eq!(p["tools"][0]["name"], "f");
        assert_eq!(p["tool_choice"], json!({"type":"function","name":"f"}));
    }

    #[test]
    fn completion_and_decoder_map_usage_and_tools() {
        let r = json!({"id":"resp_1","model":"m","created_at":1,"status":"completed",
            "output":[{"type":"message","content":[{"type":"output_text","text":"yo"}]},
                      {"type":"function_call","call_id":"c1","name":"f","arguments":"{}"}],
            "usage":{"input_tokens":10,"output_tokens":3,"total_tokens":13,
                     "input_tokens_details":{"cached_tokens":4}}});
        let chat = completion(&r).unwrap();
        assert_eq!(chat["choices"][0]["message"]["content"], "yo");
        assert_eq!(chat["choices"][0]["finish_reason"], "tool_calls");
        assert_eq!(chat["usage"]["prompt_tokens"], 10);
        assert_eq!(chat["usage"]["prompt_tokens_details"]["cached_tokens"], 4);
        let mut dec = Decoder::default();
        let ev = json!({"type":"response.output_text.delta","delta":"yo"});
        let chunk = dec.chat(&ev, "m", false).unwrap().unwrap();
        assert_eq!(chunk["choices"][0]["delta"]["content"], "yo");
        let ev = json!({"type":"response.completed","response":r});
        let chunk = dec.chat(&ev, "m", true).unwrap().unwrap();
        assert_eq!(chunk["choices"][0]["finish_reason"], "tool_calls");
        assert_eq!(chunk["usage"]["completion_tokens"], 3);
    }
}
