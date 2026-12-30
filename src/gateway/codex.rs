//! Native Responses transport. Preserve native events when the caller speaks
//! Responses. Translate only on the Chat / Messages side of the gateway.
use super::*;
mod tools;
pub(super) use tools::Namespaces;

fn invalid() -> Error {
    Error::upstream("原生响应缺少完整结果")
}
fn input(body: &Value) -> Result<Value> {
    // Channel overrides run after route selection. A legacy call has no
    // call_id to carry into Responses, so it cannot be silently translated.
    if super::legacy_functions(body) {
        return Err(Error::bad("旧版函数调用请使用 Chat Completions 上游"));
    }
    let mut items = vec![];
    let mut instructions = vec![];
    for m in body["messages"]
        .as_array()
        .ok_or_else(|| Error::bad("缺少消息"))?
    {
        let role = required(m, "role")?;
        if role == "tool" {
            let mut item = json!({"type":"function_call_output","call_id":required(m,"tool_call_id")?,"output":m["content"]});
            // Both native and compatible Responses use input_text for tool results.
            for part in item["output"].as_array_mut().into_iter().flatten() {
                if part["type"] == "text" {
                    part["type"] = json!("input_text");
                }
            }
            items.push(item);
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
        "prompt_cache_options",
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
    if let Some(n) = crate::channels::output_cap(body) {
        result["max_output_tokens"] = json!(n)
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
    let cap = crate::channels::output_cap(&body);
    let fields = body.as_object_mut().expect("validated Responses request");
    for alias in crate::channels::TOKEN_CAPS {
        fields.remove(alias);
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
    if !payload["instructions"].is_string() || payload["instructions"] == "" {
        payload["instructions"] = json!("You are a helpful assistant.");
    }
    Ok(payload)
}
pub(super) fn usage(u: &Value) -> Value {
    if !u.is_object() {
        return Value::Null;
    }
    let counter = |key: &str, alias: &str| {
        [key, alias]
            .into_iter()
            .find_map(|k| u[k].as_i64().filter(|&n| n >= 0))
    };
    let details = |key: &str, alias: &str| pricing::merged_usage_details(u, key, alias);
    let mut chat = json!({"prompt_tokens":counter("input_tokens","prompt_tokens"),"completion_tokens":counter("output_tokens","completion_tokens"),"total_tokens":u["total_tokens"],
        "prompt_tokens_details":details("input_tokens_details","prompt_tokens_details"),"completion_tokens_details":details("output_tokens_details","completion_tokens_details")});
    for field in [
        "prompt_cache_hit_tokens",
        "prompt_cache_miss_tokens",
        "cache_read_input_tokens",
        "cache_creation_input_tokens",
        "cache_write_tokens",
        "cache_write_tokens_details",
        "cache_creation",
    ] {
        if let Some(value) = u.get(field) {
            chat[field] = value.clone();
        }
    }
    chat
}

// Responses providers can report cumulative usage on the event itself or
// inside response, sometimes only before the terminal event.
#[derive(Default)]
pub(super) struct StreamUsage {
    latest: Value,
    response_id: Option<String>,
    recorder: Option<progress::Recorder>,
}

// A terminal frame is also checked here by the WebSocket transport before
// the socket can be reused. Item IDs and event IDs live in different scopes.
pub(super) fn bind_response_id(stored: &mut Option<String>, event: &Value) -> bool {
    for id in [&event["response"]["id"], &event["response_id"]]
        .into_iter()
        .filter_map(Value::as_str)
        .filter(|s| !s.is_empty())
    {
        match stored {
            Some(old) if old != id => return false,
            None => *stored = Some(id.to_owned()),
            _ => (),
        }
    }
    true
}

impl StreamUsage {
    pub(super) async fn start(
        &mut self,
        app: &App,
        ticket: &Ticket,
        route: &Route,
        upstream_id: Option<&str>,
    ) {
        self.recorder = progress::Recorder::new(app, ticket, route, upstream_id);
        if upstream_id.is_some() {
            self.checkpoint("started").await;
        }
    }

    async fn checkpoint(&mut self, phase: &'static str) {
        if let Some(recorder) = &mut self.recorder {
            recorder
                .observe(self.response_id.as_deref(), &self.latest, phase)
                .await;
        }
    }

    pub(super) async fn observe_result(&mut self, r: &Value, valid: bool) {
        self.response_id = r["id"]
            .as_str()
            .filter(|id| valid_upstream_id(id))
            .map(str::to_owned);
        self.latest = r["usage"].clone();
        self.checkpoint(if valid { "terminal" } else { "failed" })
            .await;
    }

    pub(super) async fn observe(&mut self, event: &mut Value) -> Result<bool> {
        let unbound = self.response_id.is_none();
        if !bind_response_id(&mut self.response_id, event) {
            self.checkpoint("conflict").await;
            return Err(Error::upstream("上游响应标识不一致"));
        }
        let mut changed = unbound && self.response_id.is_some();
        for current in [&event["usage"], &event["response"]["usage"]] {
            if current.is_object() {
                let mut next = current.clone();
                super::usage::fill_responses(&mut next, &self.latest);
                self.latest = next;
                changed = true;
            }
        }
        // Incomplete counters stay incomplete. Only the settlement and
        // protocol conversion paths estimate the missing dimension.
        if matches!(
            text(&event["type"]),
            "response.completed" | "response.incomplete" | "response.done"
        ) && self.latest.is_object()
            && event["response"].is_object()
        {
            let target = &mut event["response"]["usage"];
            if target.is_object() {
                // This was the last object merged above. Never merge it a
                // second time against itself, especially on a correction.
                target.clone_from(&self.latest);
            } else {
                // A missing or malformed terminal cannot carry arbitrary
                // prior metadata into the reply or disconnect settlement.
                *target = Value::Null;
                super::usage::fill_responses(target, &self.latest);
                self.latest.clone_from(target);
            }
        }
        let status = terminal(event);
        match &status {
            Ok(true) => self.checkpoint("terminal").await,
            Err(_) => self.checkpoint("failed").await,
            Ok(false) if changed => self.checkpoint("partial").await,
            _ => (),
        }
        status
    }

    pub(super) fn interrupted(&self) -> Option<Value> {
        self.latest.is_object().then(|| usage(&self.latest))
    }
}

// A native stream may present the same text as deltas, a completed part,
// then a completed item. Track prefixes separately even when items interleave.
#[derive(Default)]
pub(super) struct DeliveredOutput {
    indices: HashMap<u64, usize>,
    ids: HashMap<String, usize>,
    fields: HashMap<(usize, &'static str, u64), String>,
}

impl DeliveredOutput {
    fn item_slot(&mut self, index: Option<u64>, id: Option<&str>) -> usize {
        let id = id.filter(|s| !s.is_empty());
        if index.is_none() && id.is_none() {
            // Single-item compatible streams may omit both identifiers.
            return 0;
        }
        let slot = index
            .and_then(|i| self.indices.get(&i))
            .or_else(|| id.and_then(|id| self.ids.get(id)))
            .copied()
            .unwrap_or(self.indices.len() + self.ids.len());
        if let Some(i) = index {
            self.indices.insert(i, slot);
        }
        if let Some(id) = id
            && !self.ids.contains_key(id)
        {
            self.ids.insert(id.to_owned(), slot);
        }
        slot
    }

    pub(super) fn observe(&mut self, event: &Value, output: &mut String) -> bool {
        self.observe_part(
            event,
            &event["item"],
            text(&event["type"]),
            event["output_index"].as_u64(),
            output,
        )
    }

    pub(super) fn complete(&mut self, result: &Value, output: &mut String) -> Result<()> {
        for (index, item) in result["output"]
            .as_array()
            .ok_or_else(invalid)?
            .iter()
            .enumerate()
        {
            self.observe_part(
                &Value::Null,
                item,
                "response.output_item.done",
                Some(index as u64),
                output,
            );
        }
        Ok(())
    }

    fn observe_part(
        &mut self,
        event: &Value,
        item: &Value,
        kind: &str,
        index: Option<u64>,
        output: &mut String,
    ) -> bool {
        if kind == "response.image_generation_call.partial_image" {
            return !text(&event["partial_image_b64"]).trim().is_empty();
        }
        let Some((field, phase @ ("added" | "delta" | "done"))) = kind.rsplit_once('.') else {
            return false;
        };
        if !item["error"].is_null()
            || matches!(text(&item["status"]), "failed" | "cancelled" | "canceled")
        {
            return false;
        }
        let slot = self.item_slot(
            index,
            event["item_id"].as_str().or_else(|| item["id"].as_str()),
        );
        let start = output.len();
        let mut append = |name: &'static str, index: u64, value: &str| {
            if value.is_empty() {
                return;
            }
            let sent = self.fields.entry((slot, name, index)).or_default();
            let extra = if phase == "delta" {
                value
            } else {
                value.strip_prefix(sent.as_str()).unwrap_or_default()
            };
            sent.push_str(extra);
            output.push_str(extra);
        };
        let part = event["content_index"].as_u64().unwrap_or(0);
        let summary = event["summary_index"].as_u64().unwrap_or(0);
        let data = |key: &str| text(&event[if phase == "delta" { "delta" } else { key }]);
        let mut native = false;
        match field {
            "response.output_text" => append("text", part, data("text")),
            "response.refusal" => append("refusal", part, data("refusal")),
            "response.reasoning_text" => append("reasoning", part, data("text")),
            "response.reasoning_summary_text" => append("summary", summary, data("text")),
            "response.reasoning_summary_part" => {
                append("summary", summary, text(&event["part"]["text"]))
            }
            "response.function_call_arguments" | "response.mcp_call_arguments" => {
                if phase == "done" {
                    append("name", 0, text(&event["name"]));
                }
                append("arguments", 0, data("arguments"));
            }
            "response.custom_tool_call_input" => append("input", 0, data("input")),
            "response.output_audio_transcript" | "response.audio_transcript" => {
                append("transcript", part, data("transcript"));
            }
            "response.output_audio" | "response.audio" => native = !data("audio").trim().is_empty(),
            "response.content_part" | "response.output_item" => {
                let mut content = |index, part: &Value| match text(&part["type"]) {
                    "text" | "" if item["type"] == "reasoning" => {
                        append("reasoning", index, text(&part["text"]));
                    }
                    "output_text" | "text" | "" => append("text", index, text(&part["text"])),
                    "refusal" => append("refusal", index, text(&part["refusal"])),
                    "reasoning_text" => append("reasoning", index, text(&part["text"])),
                    "output_audio" => {
                        append("transcript", index, text(&part["transcript"]));
                        native |= !text(&part["data"]).trim().is_empty();
                    }
                    _ => (),
                };
                if field == "response.content_part" {
                    content(part, &event["part"]);
                } else {
                    for (i, p) in item["content"].as_array().into_iter().flatten().enumerate() {
                        content(i as u64, p);
                    }
                    for (i, p) in item["summary"].as_array().into_iter().flatten().enumerate() {
                        append("summary", i as u64, text(&p["text"]));
                    }
                    match text(&item["type"]) {
                        "function_call" | "mcp_call" => {
                            append("name", 0, text(&item["name"]));
                            append("arguments", 0, text(&item["arguments"]));
                        }
                        "custom_tool_call" => {
                            append("name", 0, text(&item["name"]));
                            append("input", 0, text(&item["input"]));
                        }
                        _ if phase == "done" => native |= native_only_output(item),
                        _ => (),
                    }
                }
            }
            _ => return false,
        }
        native || !output[start..].trim().is_empty()
    }
}

fn finish(r: &Value) -> &'static str {
    if r["status"] == "incomplete" {
        if r["incomplete_details"]["reason"] == "content_filter" {
            "content_filter"
        } else {
            "length"
        }
    } else if r["output"]
        .as_array()
        .is_some_and(|a| a.iter().any(|i| i["type"] == "function_call"))
    {
        "tool_calls"
    } else {
        "stop"
    }
}
// A delta can span several terminal content parts. Emit only a matching
// prefix's remainder, never splice in an unrelated replacement.
fn append_remaining(out: &mut String, parts: Option<&Vec<Value>>, mut sent: &str) {
    for part in parts.into_iter().flatten() {
        let s = text(part.get("text").unwrap_or(&part["refusal"]));
        if let Some(tail) = s.strip_prefix(sent) {
            out.push_str(tail);
            sent = "";
        } else if let Some(rest) = sent.strip_prefix(s) {
            sent = rest;
        } else {
            break;
        }
    }
}

// Some providers stream text but supply tools or reasoning only at the end.
fn message(r: &Value, sent: Option<&Decoder>) -> Result<Value> {
    let mut content = String::new();
    let mut reasoning = String::new();
    let mut calls = vec![];
    let mut next = sent.map_or(0, |d| d.tools.len());
    for (key, item) in r["output"]
        .as_array()
        .ok_or_else(invalid)?
        .iter()
        .enumerate()
    {
        let prefix = |field| sent.and_then(|d| d.sent(key, field)).unwrap_or_default();
        match text(&item["type"]) {
            "function_call" => {
                if let Some(tool) = sent.and_then(|d| d.tools.get(&(key as i64))) {
                    if let Some(tail) =
                        text(&item["arguments"]).strip_prefix(tool.arguments.as_str())
                        && !tail.is_empty()
                    {
                        calls.push(json!({"index":tool.index,"function":{"arguments":tail}}));
                    }
                    continue;
                }
                let mut call = json!({"id":item["call_id"],"type":"function","function":{"name":item["name"],"arguments":item["arguments"]}});
                if sent.is_some() {
                    call["index"] = json!(next);
                    next += 1;
                }
                calls.push(call);
            }
            "message" => {
                append_remaining(&mut content, item["content"].as_array(), prefix("content"));
            }
            "reasoning" => {
                let parts = item["summary"]
                    .as_array()
                    .filter(|v| !v.is_empty())
                    .or_else(|| item["content"].as_array());
                append_remaining(&mut reasoning, parts, prefix("reasoning_content"));
            }
            _ => (),
        }
    }
    let mut msg = json!({});
    if sent.is_none_or(|d| d.fields.is_empty() && d.tools.is_empty()) {
        msg["role"] = json!("assistant");
        msg["content"] = Value::String(content);
    } else if !content.is_empty() {
        msg["content"] = Value::String(content);
    }
    if !reasoning.is_empty() {
        msg["reasoning_content"] = Value::String(reasoning);
    }
    if !calls.is_empty() {
        msg["tool_calls"] = Value::Array(calls);
    }
    Ok(msg)
}
pub(super) fn completion(r: &Value) -> Result<Value> {
    let msg = message(r, None)?;
    Ok(
        json!({"id":r["id"],"object":"chat.completion","model":r["model"],"created":r["created_at"],"choices":[{"index":0,"message":msg,"finish_reason":finish(r)}],"usage":usage(&r["usage"])}),
    )
}
pub(super) fn validate_result(r: &Value) -> Result<()> {
    // Compatible providers may omit status. An explicit nonterminal state
    // must never become a successful reply just because output exists.
    check_provider_error(r)?;
    if !r["output"].is_array()
        || !r["status"].is_null()
            && !matches!(r["status"].as_str(), Some("completed" | "incomplete"))
    {
        return Err(invalid());
    }
    Ok(())
}
pub(super) fn terminal(e: &Value) -> Result<bool> {
    check_provider_error(e)?;
    match text(&e["type"]) {
        "response.completed" | "response.incomplete" | "response.done" => {
            let r = &e["response"];
            validate_result(r)?;
            if e["type"] != "response.done"
                && (e["type"] == "response.incomplete") != (r["status"] == "incomplete")
            {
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

struct ToolDelta {
    index: usize,
    arguments: String,
}
#[derive(Default)]
pub(super) struct Decoder {
    id: String,
    tools: HashMap<i64, ToolDelta>,
    fields: HashMap<(Option<u64>, &'static str), String>,
}
impl Decoder {
    fn sent(&self, index: usize, field: &'static str) -> Option<&str> {
        // Older providers omit output_index on single-message streams.
        self.fields
            .get(&(Some(index as u64), field))
            .or_else(|| self.fields.get(&(None, field)))
            .map(String::as_str)
    }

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
            kind @ ("response.output_text.delta"
            | "response.refusal.delta"
            | "response.reasoning_summary_text.delta"
            | "response.reasoning_text.delta") => {
                let field = if kind.starts_with("response.reasoning") {
                    "reasoning_content"
                } else {
                    "content"
                };
                if !text(&v["delta"]).is_empty() {
                    self.fields
                        .entry((v["output_index"].as_u64(), field))
                        .or_default()
                        .push_str(text(&v["delta"]));
                }
                delta[field] = v["delta"].clone()
            }
            "response.output_item.added" if item["type"] == "function_call" => {
                let idx = self.tools.len();
                self.tools.insert(
                    key,
                    ToolDelta {
                        index: idx,
                        arguments: String::new(),
                    },
                );
                delta["tool_calls"] = json!([{"index":idx,"id":item["call_id"],"type":"function","function":{"name":item["name"],"arguments":""}}]);
            }
            "response.function_call_arguments.delta" => {
                let tool = self.tools.get_mut(&key).ok_or_else(invalid)?;
                tool.arguments.push_str(text(&v["delta"]));
                delta["tool_calls"] =
                    json!([{"index":tool.index,"function":{"arguments":v["delta"]}}]);
            }
            _ if done => delta = message(r, Some(self))?,
            _ => return Ok(None),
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
        // Normalize the effective cap *after* policy filtering. Never retry
        // an unsupported HTTP field by silently sending an uncapped request.
        let fields = payload.as_object_mut().unwrap();
        for k in ["temperature", "top_p", "background"]
            .into_iter()
            .chain(crate::channels::TOKEN_CAPS)
        {
            fields.remove(k);
        }
        if !compact
            && ws.is_none()
            && let Some(limit) = crate::channels::output_cap(body)
        {
            fields.insert("max_output_tokens".to_owned(), json!(limit));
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
        r.check_dispatch().await?;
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
    // Return the original transport even for buffered callers. The gateway
    // needs its request ID before the first byte and observes every frame.
    if let Some(names) = names {
        res.extensions_mut().insert(names);
    }
    Ok(res)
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

fn append_content(field: &mut Value, part: &Value) -> Result<()> {
    if !field.is_array() && !part.is_array() {
        return append(field, part);
    }
    if !field.is_array() {
        let previous = field.take();
        *field = Value::Array(Vec::new());
        if !text(&previous).is_empty() {
            field
                .as_array_mut()
                .unwrap()
                .push(json!({"type":"text","text":previous}));
        }
    }
    let parts = field.as_array_mut().ok_or_else(invalid)?;
    if let Some(items) = part.as_array() {
        parts.extend(items.iter().cloned());
    } else if !part.as_str().ok_or_else(invalid)?.is_empty() {
        parts.push(json!({"type":"text","text":part}));
    }
    Ok(())
}

impl ChatChoice {
    fn feed(&mut self, choice: &Value) -> Result<()> {
        check_choice(choice)?;
        if !self.finish.is_null() {
            return Err(invalid());
        }
        let delta = &choice["delta"];
        if !delta["content"].is_null() {
            append_content(&mut self.message["content"], &delta["content"])?;
        }
        for key in ["reasoning_content", "reasoning", "refusal"] {
            if !delta[key].is_null() {
                append(&mut self.message[key], &delta[key])?;
            }
        }
        if !delta["function_call"].is_null() {
            let call = &delta["function_call"];
            if !call.is_object() {
                return Err(invalid());
            }
            for key in ["name", "arguments"] {
                if !call[key].is_null() {
                    append(&mut self.message["function_call"][key], &call[key])?;
                }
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
        let start = prefix
            .strip_prefix(b"\xef\xbb\xbf")
            .unwrap_or(&prefix)
            .trim_ascii_start();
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

pub(super) fn is_event_stream(res: &reqwest::Response) -> bool {
    res.headers()
        .get(header::CONTENT_TYPE)
        .and_then(|v| v.to_str().ok())
        .and_then(|v| v.split(';').next())
        .is_some_and(|mime| mime.trim().eq_ignore_ascii_case("text/event-stream"))
}

pub(super) async fn collect_chat(
    res: reqwest::Response,
    limit: usize,
    expected: u64,
    trace: Option<&mut super::usage::Trace>,
) -> Result<Value> {
    let res = identify(res, limit).await?;
    if !is_event_stream(&res) {
        return Err(invalid());
    }
    let mut output = json!({"object":"chat.completion"});
    collect_chat_frames(res, limit, expected, trace, &mut output)
        .await
        .map_err(|mut error| {
            // A stream-required retry may fail after reporting usage. Keep
            // the measured counters, never the partial answer or raw metadata.
            let mut measured = Value::Null;
            super::usage::fill_missing(&mut measured, &output["usage"]);
            if measured.is_object() {
                error.2.get_or_insert_with(Default::default).upstream_usage = Some(measured);
            }
            error
        })?;
    Ok(output)
}

async fn collect_chat_frames(
    res: reqwest::Response,
    limit: usize,
    expected: u64,
    mut trace: Option<&mut super::usage::Trace>,
    output: &mut Value,
) -> Result<()> {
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
                return Ok(());
            }
            let mut v: Value = serde_json::from_str(&data).map_err(|_| invalid())?;
            if !v.is_object() {
                return Err(invalid().with_log_reason("上游事件不是有效的 JSON 对象"));
            }
            if v["usage"].is_object() {
                if let Some(trace) = trace.as_deref_mut() {
                    trace.observe(&v["usage"]);
                }
                super::usage::fill_missing(&mut v["usage"], &output["usage"]);
                output["usage"] = v["usage"].take();
            }
            check_provider_error(&v)?;
            for key in [
                "id",
                "model",
                "created",
                "system_fingerprint",
                "service_tier",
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
    collect_checked(res, limit, &mut StreamUsage::default()).await
}
pub(super) async fn collect_tracked(
    res: reqwest::Response,
    observed: &mut StreamUsage,
) -> Result<Value> {
    let limit = 64 * 1024 * 1024;
    collect_checked(identify(res, limit).await?, limit, observed).await
}
async fn collect_checked(
    res: reqwest::Response,
    limit: usize,
    observed: &mut StreamUsage,
) -> Result<Value> {
    collect_measured(res, limit, observed)
        .await
        .map_err(|mut error| {
            if let Some(measured) = observed.interrupted() {
                error.2.get_or_insert_with(Default::default).upstream_usage = Some(measured);
            }
            error
        })
}

async fn collect_measured(
    res: reqwest::Response,
    limit: usize,
    usage: &mut StreamUsage,
) -> Result<Value> {
    if !is_event_stream(&res) {
        let r: Value = serde_json::from_slice(&outbound::read_response_limit(res, limit).await?)
            .map_err(|_| invalid())?;
        let result = validate_result(&r);
        usage.observe_result(&r, result.is_ok()).await;
        result?;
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
        for (offset, &byte) in chunk.iter().enumerate() {
            if let Some(data) = parser.push(byte)? {
                let mut event: Value = serde_json::from_str(&data).map_err(|_| invalid())?;
                let done = usage.observe(&mut event).await;
                if event["type"] == "error" && event["response"].is_null() {
                    let remaining = chunk.slice(offset + 1..);
                    // total already includes this chunk's unread suffix.
                    let budget = super::usage::TailLimit::Failed(limit - total + remaining.len());
                    let _ = super::usage::Tail::Responses(usage)
                        .read(&mut parser, remaining, &mut src, budget)
                        .await;
                }
                if done? {
                    return Ok(event["response"].take());
                }
            }
        }
    }
    Err(invalid())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn delivered_output_deduplicates_snapshots_per_item_and_part() {
        let mut seen = DeliveredOutput::default();
        let mut out = String::new();
        for frame in [
            json!({"type":"response.output_text.delta","item_id":"a","output_index":0,"delta":"你"}),
            json!({"type":"response.output_text.done","item_id":"a","text":"你好"}),
            json!({"type":"response.content_part.done","output_index":0,"content_index":1,
                "part":{"type":"refusal","refusal":"no"}}),
            json!({"type":"response.output_item.done","item":{"id":"a","type":"message","content":[
                {"type":"output_text","text":"你好"},{"type":"refusal","refusal":"no"},
                {"type":"output_text","text":"!"}]}}),
            json!({"type":"response.output_text.done","item_id":"b","text":"你好"}),
            json!({"type":"response.reasoning_summary_text.delta","output_index":2,"delta":"why"}),
            json!({"type":"response.reasoning_summary_part.done","output_index":2,
                "part":{"type":"summary_text","text":"why?"}}),
        ] {
            assert!(seen.observe(&frame, &mut out), "{frame}");
        }
        assert!(!seen.observe(
            &json!({"type":"response.output_text.done","item_id":"b","text":"你好"}),
            &mut out
        ));
        assert_eq!(out, "你好no!你好why?");
    }

    #[test]
    fn delivered_output_counts_tool_fields_but_not_progress_or_usage() {
        let mut seen = DeliveredOutput::default();
        let mut out = String::new();
        for frame in [
            json!({"type":"response.in_progress","usage":{"output_tokens":5}}),
            json!({"type":"response.output_item.added","output_index":0,
                "item":{"id":"m","role":"assistant","type":"message","content":[]}}),
            json!({"type":"response.output_item.done","item":{"type":"function_call","status":"failed","name":"ignored"}}),
        ] {
            assert!(!seen.observe(&frame, &mut out), "{frame}");
        }
        for frame in [
            json!({"type":"response.output_item.added","output_index":1,
                "item":{"id":"f","type":"function_call","name":"lookup","arguments":""}}),
            json!({"type":"response.function_call_arguments.delta","item_id":"f","delta":"{"}),
            json!({"type":"response.function_call_arguments.done","output_index":1,"name":"lookup","arguments":"{}"}),
            json!({"type":"response.output_item.done","output_index":2,"usage":{"output_tokens":8},
                "item":{"type":"function_call","name":"next","arguments":"[]"}}),
            json!({"type":"response.output_item.done","output_index":3,
                "item":{"type":"reasoning","encrypted_content":"opaque"}}),
        ] {
            assert!(seen.observe(&frame, &mut out), "{frame}");
        }
        assert!(!seen.observe(
            &json!({"type":"response.output_item.done","item":{"id":"f","type":"function_call",
                "name":"lookup","arguments":"{}"}}),
            &mut out
        ));
        assert_eq!(out, "lookup{}next[]");
    }

    #[test]
    fn legacy_functions_cannot_be_dropped_by_channel_overrides_or_retries() {
        assert!(!same_budget(&json!({}), &json!({"functions":null}), None));
        for overrides in [
            json!({"functions":[{"name":"lookup"}]}),
            json!({"function_call":{"name":"lookup"}}),
            json!({"messages":[{"role":"assistant","content":"hi",
                "function_call":{"name":"lookup","arguments":"{}"}}]}),
        ] {
            let mut request = json!({"messages":[{"role":"user","content":"hello"}]});
            channels::apply_param_override(&mut request, &overrides);
            assert!(!same_budget(&json!({}), &overrides, None));
            assert!(same_budget(&overrides, &overrides, None));
            assert!(responses_request(&request).is_err());
            assert!(anthropic::payload(&request).is_err());
        }
    }

    #[test]
    fn legacy_function_fragments_survive_collection_and_translation() -> Result<()> {
        let frames = [
            json!({"delta":{"function_call":{"name":"look","arguments":""}}}),
            json!({"delta":{"function_call":{"name":"up","arguments":"{\"n\":"}}}),
            json!({"delta":{"function_call":{"arguments":"1}"}},"finish_reason":"function_call"}),
        ];
        let mut choice = ChatChoice::default();
        for frame in &frames {
            choice.feed(frame)?;
        }
        let collected = choice.complete(0)?;
        let call = json!({"name":"lookup","arguments":"{\"n\":1}"});
        assert_eq!(collected["message"]["function_call"], call);
        assert_eq!(collected["finish_reason"], "function_call");
        let both = json!({"function_call":call,"tool_calls":[{"id":"modern","function":call}]});
        let mut calls = protocol::reply_functions(&both);
        assert_eq!(calls.next(), Some((Some(&both["tool_calls"][0]), &call)));
        assert!(calls.next().is_none());
        for wire in [Wire::Messages, Wire::Responses] {
            for source in [frames.as_slice(), std::slice::from_ref(&collected)] {
                let mut bridge = Bridge::new(wire, &Value::Null, "m");
                for frame in source {
                    bridge.feed(&json!({"choices":[frame]}))?;
                }
                let (_, reply) = bridge.complete(&Value::Null, 0, 0)?;
                if wire == Wire::Messages {
                    assert_eq!(reply["stop_reason"], "tool_use");
                    assert_eq!(reply["content"][0]["name"], "lookup");
                    assert_eq!(reply["content"][0]["input"], json!({"n":1}));
                } else {
                    assert_eq!(reply["output"][0]["type"], "function_call");
                    assert_eq!(reply["output"][0]["name"], "lookup");
                    assert_eq!(reply["output"][0]["arguments"], call["arguments"]);
                    assert!(!text(&reply["output"][0]["call_id"]).is_empty());
                }
            }
        }
        Ok(())
    }

    #[test]
    fn chat_parts_and_reasoning_alias_survive_collection_and_translation() {
        let mut choice = ChatChoice::default();
        choice
            .feed(&json!({"delta":{"content":[{"type":"text","text":"甲"}],
            "reasoning_content":null,"reasoning":"思考"}}))
            .unwrap();
        choice
            .feed(&json!({"delta":{"content":"乙"},
            "finish_reason":"stop"}))
            .unwrap();
        let chat = json!({"choices":[choice.complete(0).unwrap()]});
        assert_eq!(chat["choices"][0]["message"]["content"][1]["text"], "乙");
        for wire in [Wire::Messages, Wire::Responses] {
            let mut bridge = Bridge::new(wire, &Value::Null, "m");
            bridge.feed(&chat).unwrap();
            let (_, reply) = bridge.complete(&Value::Null, 0, 0).unwrap();
            if wire == Wire::Messages {
                assert_eq!(reply["content"][0]["thinking"], "思考");
                assert_eq!(reply["content"][1]["text"], "甲乙");
            } else {
                assert_eq!(reply["output"][0]["summary"][0]["text"], "思考");
                assert_eq!(reply["output"][1]["content"][0]["text"], "甲乙");
            }
        }
    }

    #[tokio::test]
    async fn responses_reject_unfinished_results_even_when_output_exists() {
        let json_reply =
            |r: &Value| axum::http::Response::new(reqwest::Body::from(r.to_string())).into();
        for status in ["cancelled", "queued", "in_progress", "failed"] {
            let r = json!({"status":status,"output":[]});
            assert!(collect(json_reply(&r)).await.is_err());
            assert!(terminal(&json!({"type":"response.completed","response":r})).is_err());
        }
        let partial = json!({"status":"incomplete","output":[],"incomplete_details":{"reason":"max_output_tokens"}});
        assert_eq!(collect(json_reply(&partial)).await.unwrap(), partial);
        assert!(terminal(&json!({"type":"response.incomplete","response":partial})).unwrap());
        assert_eq!(finish(&partial), "length");
        assert!(terminal(&json!({"type":"response.completed","response":partial})).is_err());
        assert!(terminal(&json!({"type":"response.completed","response":{"output":[]}})).unwrap());
    }

    #[tokio::test]
    async fn streaming_collectors_match_the_media_type_without_case_or_parameters() {
        let stream = |body: String| {
            axum::http::Response::builder()
                .header(header::CONTENT_TYPE, "Text/Event-Stream; charset=utf-8")
                .body(reqwest::Body::from(body))
                .unwrap()
                .into()
        };
        let r = json!({"status":"completed","output":[]});
        let event = json!({"type":"response.completed","response":r});
        assert_eq!(collect(stream(frame(&event))).await.unwrap(), r);
        let chat =
            json!({"id":"chat","choices":[{"delta":{"content":"yes"},"finish_reason":"stop"}]});
        let reply = collect_chat(
            stream(format!("data: {chat}\n\ndata: [DONE]\n\n")),
            1024,
            1,
            None,
        )
        .await
        .unwrap();
        assert_eq!(reply["choices"][0]["message"]["content"], "yes");
        let mut other = stream(String::new());
        other.headers_mut().insert(
            header::CONTENT_TYPE,
            "text/event-stream-other".parse().unwrap(),
        );
        assert!(!is_event_stream(&other));
    }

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
        let chunks = futures_util::stream::iter([
            Ok::<_, std::io::Error>(Bytes::from_static(b"\xef")),
            Ok(Bytes::from_static(b"\xbb\xbf")),
            Ok(Bytes::from_static(b"eve")),
            Ok(Bytes::from(format!(
                "nt: response.completed\ndata: {event}\n\n"
            ))),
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
        assert_eq!(input(&body).unwrap()["input"][2], items[2]);
    }

    #[test]
    fn responses_request_override_fields_and_cap_min() {
        let raw = raw_responses_request(json!({"max_output_tokens":0,"max_completion_tokens":32}));
        assert_eq!(raw["max_output_tokens"], 32);
        assert!(raw.get("max_completion_tokens").is_none());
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
    fn responses_preserve_top_level_cache_measurements() {
        let chat = usage(&json!({"input_tokens":100, "output_tokens":2,
            "cache_read_input_tokens":70,"cache_creation_input_tokens":10}));
        let u = crate::pricing::Usage::upstream(&chat, 1);
        assert_eq!((u.input, u.read, u.write, u.output), (20, 70, 10, 2));
    }

    #[tokio::test]
    async fn responses_merge_detail_aliases_across_frames_and_accept_zero_corrections() {
        let initial = json!({"input_tokens":1000,"output_tokens":120,"total_tokens":1170,
            "input_tokens_details":{"audio_tokens":25},"prompt_tokens_details":{"cached_tokens":300},
            "output_tokens_details":{"audio_tokens":3},"completion_tokens_details":{"reasoning_tokens":50}});
        let chat = usage(&initial);
        assert_eq!(
            chat["prompt_tokens_details"],
            json!({"audio_tokens":25,"cached_tokens":300})
        );
        assert_eq!(
            chat["completion_tokens_details"],
            json!({"audio_tokens":3,"reasoning_tokens":50})
        );
        for corrected in [false, true] {
            let mut observed = StreamUsage::default();
            let mut first = json!({"type":"response.in_progress","usage":initial});
            assert!(!observed.observe(&mut first).await.unwrap());
            let last = if corrected {
                json!({"input_tokens_details":{"cached_tokens":0},"prompt_tokens_details":{"cached_tokens":300},
                    "completion_tokens_details":{},"output_tokens_details":{"reasoning_tokens":0}})
            } else {
                Value::Null
            };
            let mut event =
                json!({"type":"response.completed","response":{"output":[],"usage":last}});
            assert!(observed.observe(&mut event).await.unwrap());
            let final_usage = usage(&event["response"]["usage"]);
            let (meter, estimated) = pricing::Usage::text_meter(&final_usage, 1, 0, || 0);
            assert!(!estimated);
            let expected = if corrected {
                (1000, 0, 120)
            } else {
                (700, 300, 170)
            };
            assert_eq!((meter.input, meter.read, meter.output), expected);
        }
    }

    #[tokio::test]
    async fn malformed_responses_usage_keeps_only_prior_measured_counters() {
        for bad in [
            Value::Null,
            json!("unknown"),
            json!({"output_tokens":-1,"input_tokens_details":"unknown"}),
        ] {
            let mut observed = StreamUsage::default();
            let mut first = json!({"type":"response.in_progress","usage":{
                "input_tokens":1000,"output_tokens":120,"private":"omit",
                "input_tokens_details":{"cached_tokens":300,"custom":"omit"}}});
            assert!(!observed.observe(&mut first).await.unwrap());
            let mut last = json!({"type":"response.completed","response":{
                "status":"completed","output":[],"usage":bad}});
            assert!(observed.observe(&mut last).await.unwrap());
            let measured = &last["response"]["usage"];
            assert_eq!(
                measured,
                &json!({"input_tokens":1000,"output_tokens":120,
                "input_tokens_details":{"cached_tokens":300}})
            );
            assert_eq!(observed.interrupted().unwrap(), usage(measured));
        }
        let alias = usage(&json!({"input_tokens":u64::MAX,"prompt_tokens":12,
            "output_tokens":u64::MAX,"completion_tokens":3}));
        assert_eq!(alias["prompt_tokens"], 12);
        assert_eq!(alias["completion_tokens"], 3);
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
        let last = &chunk["choices"][0]["delta"];
        assert!(last.get("content").is_none());
        assert_eq!(last["tool_calls"][0]["index"], 0);
        assert_eq!(last["tool_calls"][0]["id"], "c1");
        assert_eq!(last["tool_calls"][0]["function"]["arguments"], "{}");
    }

    #[test]
    fn filtered_responses_keep_the_stop_reason_across_both_bridges() {
        let r = json!({"status":"incomplete","incomplete_details":{"reason":"content_filter"},
            "output":[{"type":"message","content":[{"type":"refusal","refusal":"declined"}]}]});
        let chat = completion(&r).unwrap();
        assert_eq!(chat["choices"][0]["finish_reason"], "content_filter");
        for wire in [Wire::Messages, Wire::Responses] {
            let mut bridge = Bridge::new(wire, &Value::Null, "m");
            bridge.feed(&chat).unwrap();
            let (events, reply) = bridge.complete(&Value::Null, 0, 0).unwrap();
            if wire == Wire::Messages {
                assert_eq!(reply["stop_reason"], "refusal");
                assert!(events.contains("refusal"));
            } else {
                assert_eq!(reply["status"], "incomplete");
                assert_eq!(reply["incomplete_details"], r["incomplete_details"]);
                assert!(events.contains("response.incomplete"));
            }
        }
    }

    #[test]
    fn short_cache_lifetimes_survive_request_and_reply_translation() {
        let input = json!({"messages":[{"role":"user","content":"test"}],
            "prompt_cache_options":{"mode":"implicit","ttl":"1h"}});
        assert_eq!(
            responses_request(&input).unwrap()["prompt_cache_options"],
            input["prompt_cache_options"]
        );
        let split = json!({"ttl_5m_tokens":5,"ttl_1h_tokens":12});
        let chat = completion(
            &json!({"output":[],"usage":{"input_tokens":40,"output_tokens":2,
            "input_tokens_details":{"cache_write_tokens":17,"cache_write_tokens_details":split}}}),
        )
        .unwrap();
        for wire in [Wire::Messages, Wire::Responses] {
            let mut bridge = Bridge::new(wire, &Value::Null, "m");
            bridge.feed(&chat).unwrap();
            let (_, reply) = bridge.complete(&chat["usage"], 0, 0).unwrap();
            let u = &reply["usage"];
            if wire == Wire::Messages {
                assert_eq!(u["input_tokens"], 23);
                assert_eq!(
                    u["cache_creation"],
                    json!({"ephemeral_5m_input_tokens":5,"ephemeral_1h_input_tokens":12})
                );
            } else {
                assert_eq!(u["input_tokens"], 40);
                assert_eq!(
                    u["input_tokens_details"]["cache_write_tokens_details"],
                    split
                );
            }
        }
    }

    #[test]
    fn response_cache_write_lifetimes_survive_both_chat_bridges() {
        let split = json!({"ttl_30m_tokens":30,"ttl_12h_tokens":50});
        let r = json!({"output":[],"usage":{"input_tokens":110,"output_tokens":2,
            "cache_write_tokens":85,"cache_write_tokens_details":split}});
        let chat = completion(&r).unwrap();
        let meter = pricing::Usage::upstream(&chat["usage"], 1);
        assert_eq!(
            (meter.input, meter.write, meter.ttls),
            (25, 85, Some((30, 50)))
        );
        for wire in [Wire::Messages, Wire::Responses] {
            let mut bridge = Bridge::new(wire, &Value::Null, "m");
            bridge.feed(&chat).unwrap();
            let (events, reply) = bridge.complete(&chat["usage"], 0, 0).unwrap();
            let u = &reply["usage"];
            assert!(events.contains("ttl_12h_tokens"));
            if wire == Wire::Messages {
                assert_eq!(u["input_tokens"], 25);
                assert_eq!(u["cache_creation_input_tokens"], 85);
                assert_eq!(u["cache_write_tokens_details"], split);
            } else {
                assert_eq!(u["input_tokens"], 110);
                assert_eq!(u["input_tokens_details"]["cache_write_tokens"], 85);
                assert_eq!(
                    u["input_tokens_details"]["cache_write_tokens_details"],
                    split
                );
            }
        }
    }

    #[test]
    fn terminal_appends_matching_utf8_and_tool_suffixes_only() {
        let tool = json!({"type":"function_call","call_id":"a","name":"f","arguments":""});
        let mut dec = Decoder::default();
        for ev in [
            json!({"type":"response.output_item.added","output_index":0,"item":tool}),
            json!({"type":"response.function_call_arguments.delta","output_index":0,"delta":"{"}),
            json!({"type":"response.output_text.delta","output_index":1,"delta":"你好"}),
            json!({"type":"response.reasoning_summary_text.delta","output_index":2,"delta":"original"}),
        ] {
            dec.chat(&ev, "m", false).unwrap().unwrap();
        }
        let ev = json!({"type":"response.completed","response":{"status":"completed","output":[
            {"type":"function_call","call_id":"a","name":"f","arguments":"{}"},
            {"type":"message","content":[{"text":"你"},{"text":"好世界"}]},
            {"type":"reasoning","summary":[{"text":"replacement"}]}
        ]}});
        let chunk = dec.chat(&ev, "m", true).unwrap().unwrap();
        let delta = &chunk["choices"][0]["delta"];
        assert_eq!(
            delta["tool_calls"],
            json!([{"index":0,"function":{"arguments":"}"}}])
        );
        assert_eq!(delta["content"], "世界");
        assert!(delta.get("reasoning_content").is_none());
    }

    #[test]
    fn terminal_fills_only_missing_tool_arguments_and_reasoning() {
        let tool =
            |id: &str| json!({"type":"function_call","call_id":id,"name":"run","arguments":"{}"});
        let r = json!({"status":"completed","output":[
            {"type":"reasoning","summary":[],"content":[{"type":"reasoning_text","text":"why"}]},
            tool("a"),tool("b"),tool("c"),
            {"type":"message","content":[{"type":"output_text","text":"first"}]},
            {"type":"message","content":[{"type":"output_text","text":"second"}]}
        ]});
        let chat = completion(&r).unwrap();
        assert_eq!(chat["choices"][0]["message"]["reasoning_content"], "why");
        assert!(
            chat["choices"][0]["message"]["tool_calls"][0]
                .get("index")
                .is_none()
        );
        let mut dec = Decoder::default();
        for i in [1usize, 2] {
            let ev =
                json!({"type":"response.output_item.added","output_index":i,"item":r["output"][i]});
            let chunk = dec.chat(&ev, "m", false).unwrap().unwrap();
            assert_eq!(
                chunk["choices"][0]["delta"]["tool_calls"][0]["index"],
                i - 1
            );
        }
        let ev =
            json!({"type":"response.function_call_arguments.delta","output_index":2,"delta":"{}"});
        dec.chat(&ev, "m", false).unwrap().unwrap();
        let ev = json!({"type":"response.output_text.delta","output_index":4,"delta":"first"});
        dec.chat(&ev, "m", false).unwrap().unwrap();
        let ev = json!({"type":"response.completed","response":r});
        let chunk = dec.chat(&ev, "m", true).unwrap().unwrap();
        let delta = &chunk["choices"][0]["delta"];
        assert_eq!(delta["reasoning_content"], "why");
        assert_eq!(delta["content"], "second");
        assert_eq!(
            delta["tool_calls"],
            json!([
                {"index":0,"function":{"arguments":"{}"}},
                {"index":2,"id":"c","type":"function","function":{"name":"run","arguments":"{}"}}
            ])
        );
    }
}
