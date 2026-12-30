//! Translate the gateway's Chat representation to Gemini generateContent.
//! Both response modes go through the same candidate and usage decoder.
use crate::*;
use futures_util::StreamExt;
use std::collections::HashSet;

#[cfg(test)]
mod tests;

fn bad() -> Error {
    Error::bad("Gemini 无法保留请求中的内容或工具语义")
}

fn invalid() -> Error {
    Error::upstream("Gemini 响应无效或不完整")
}

fn check_cache(v: &Value) -> Result<()> {
    if !v["cache_control"].is_null() || !v["prompt_cache_breakpoint"].is_null() {
        return Err(Error::bad("Gemini 不支持指定缓存断点或写入时长"));
    }
    Ok(())
}

fn parts(content: &Value) -> Result<Vec<Value>> {
    if let Some(s) = content.as_str() {
        return Ok(vec![json!({"text":s})]);
    }
    content
        .as_array()
        .ok_or_else(bad)?
        .iter()
        .map(|part| {
            check_cache(part)?;
            match text(&part["type"]) {
                "text" if part["text"].is_string() => Ok(json!({"text":part["text"]})),
                "image_url" => {
                    let image = &part["image_url"];
                    let (mime, data) = image
                        .as_str()
                        .or_else(|| image["url"].as_str())
                        .and_then(|url| url.strip_prefix("data:"))
                        .and_then(|url| url.split_once(";base64,"))
                        .filter(|(mime, data)| mime.starts_with("image/") && !data.is_empty())
                        .ok_or_else(|| Error::bad("Gemini 图片请使用 base64 内联数据"))?;
                    Ok(json!({"inlineData":{"mimeType":mime,"data":data}}))
                }
                _ => Err(bad()),
            }
        })
        .collect()
}

fn signature(item: &Value, part: &mut Value) -> Result<()> {
    let value = &item["extra_content"]["google"]["thought_signature"];
    if !value.is_null() {
        part["thoughtSignature"] = json!(value.as_str().filter(|s| !s.is_empty()).ok_or_else(bad)?);
    }
    Ok(())
}

fn tool_result(m: &Value, id: &str, name: &str) -> Result<Value> {
    if !m["name"].is_null() && m["name"] != name {
        return Err(bad());
    }
    let mut result = json!({"id":id,"name":name});
    let content = &m["content"];
    result["response"] = if let Some(s) = content.as_str() {
        serde_json::from_str::<Value>(s)
            .ok()
            .filter(Value::is_object)
            .unwrap_or_else(|| json!({"output":s}))
    } else if content.is_object() {
        content.clone()
    } else {
        let mut output = vec![];
        let mut files = vec![];
        for mut part in parts(content)? {
            if part["text"].is_string() {
                output.push(part["text"].take());
            } else {
                let label = format!("image-{}", files.len());
                part["inlineData"]["displayName"] = json!(label);
                output.push(json!({"$ref":label}));
                files.push(part);
            }
        }
        if !files.is_empty() {
            result["parts"] = Value::Array(files);
        }
        json!({"output":output})
    };
    Ok(json!({"functionResponse":result}))
}

fn conversation(b: &Value) -> Result<Value> {
    let mut system = vec![];
    let mut contents = vec![];
    let mut pending: HashMap<&str, (usize, &str)> = HashMap::new();
    let mut results = vec![];
    for m in b["messages"].as_array().ok_or_else(bad)? {
        check_cache(m)?;
        let role = required(m, "role")?;
        if role != "assistant" && !m["tool_calls"].is_null() {
            return Err(bad());
        }
        // All parallel responses share a user turn, in the original call
        // order even if the client finished executing them out of order.
        if role == "tool" {
            let id = required(m, "tool_call_id")?;
            let (index, name) = pending.remove(id).ok_or_else(bad)?;
            results[index] = tool_result(m, id, name)?;
            if pending.is_empty() {
                let mut turn = json!({"role":"user"});
                turn["parts"] = Value::Array(std::mem::take(&mut results));
                contents.push(turn);
            }
            continue;
        }
        if !pending.is_empty() {
            return Err(bad());
        }
        let mut blocks = if role == "assistant" && m["content"].is_null() {
            vec![]
        } else {
            parts(&m["content"])?
        };
        let role = match role {
            "system" | "developer" if blocks.iter().all(|p| p["text"].is_string()) => {
                system.extend(blocks);
                continue;
            }
            "user" => "user",
            "assistant" => {
                let thought = protocol::reply_reasoning(m);
                if !thought.is_empty() {
                    blocks.insert(0, json!({"text":thought,"thought":true}));
                }
                if let Some(last) = blocks.last_mut() {
                    signature(m, last)?;
                }
                if !m["tool_calls"].is_null() {
                    for call in m["tool_calls"].as_array().ok_or_else(bad)? {
                        let f = &call["function"];
                        let id = required(call, "id")?;
                        let name = required(f, "name")?;
                        if call["type"] != "function"
                            || pending.insert(id, (pending.len(), name)).is_some()
                        {
                            return Err(bad());
                        }
                        let args = match &f["arguments"] {
                            Value::String(s) => serde_json::from_str(s).map_err(|_| bad())?,
                            v => v.clone(),
                        };
                        if !args.is_object() {
                            return Err(bad());
                        }
                        let mut part = json!({"functionCall":{"name":name,"id":id,"args":args}});
                        signature(call, &mut part)?;
                        blocks.push(part);
                    }
                    results.resize(pending.len(), Value::Null);
                }
                "model"
            }
            _ => return Err(bad()),
        };
        if blocks.is_empty() {
            return Err(bad());
        }
        let mut turn = json!({"role":role});
        turn["parts"] = Value::Array(blocks);
        contents.push(turn);
    }
    if contents.is_empty() || !pending.is_empty() {
        return Err(bad());
    }
    let mut request = json!({});
    request["contents"] = Value::Array(contents);
    if !system.is_empty() {
        request["systemInstruction"] = json!({"parts":system});
    }
    Ok(request)
}

pub(crate) fn tools_compatible(b: &Value) -> bool {
    !protocol::legacy_functions(b) && tools(b, None).is_ok()
}

fn tools(b: &Value, request: Option<&mut Value>) -> Result<()> {
    let mut declarations = vec![];
    if !b["tools"].is_null() {
        for t in b["tools"].as_array().ok_or_else(bad)? {
            check_cache(t)?;
            let f = &t["function"];
            if t["type"] != "function" || f["strict"] == true || t["strict"] == true {
                return Err(bad());
            }
            let mut declaration = json!({"name":required(f,"name")?});
            if !f["description"].is_null() {
                declaration["description"] = f["description"].clone();
            }
            if !f["parameters"].is_null() {
                if !f["parameters"].is_object() {
                    return Err(bad());
                }
                if request.is_some() {
                    declaration["parametersJsonSchema"] = f["parameters"].clone();
                }
            }
            declarations.push(declaration);
        }
    }
    let choice = &b["tool_choice"];
    if declarations.is_empty() {
        return if choice.is_null() || choice == "auto" || choice == "none" {
            Ok(())
        } else {
            Err(bad())
        };
    }
    if b["parallel_tool_calls"] == false && choice != "none" {
        return Err(Error::bad("Gemini 无法保证禁用并行工具调用"));
    }
    let config = match choice.as_str() {
        None if choice.is_null() => json!({"mode":"AUTO"}),
        Some("auto") => json!({"mode":"AUTO"}),
        Some("none") => json!({"mode":"NONE"}),
        Some("required") => json!({"mode":"ANY"}),
        None if choice["type"] == "function" => {
            let name = required(&choice["function"], "name")?;
            if !declarations.iter().any(|d| d["name"] == name) {
                return Err(bad());
            }
            json!({"mode":"ANY","allowedFunctionNames":[name]})
        }
        _ => return Err(bad()),
    };
    if let Some(request) = request {
        request["tools"] = json!([{}]);
        request["tools"][0]["functionDeclarations"] = Value::Array(declarations);
        request["toolConfig"]["functionCallingConfig"] = config;
    }
    Ok(())
}

pub fn payload(b: &Value) -> Result<Value> {
    check_cache(b)?;
    if !b["n"].is_null() && b["n"] != 1
        || protocol::legacy_functions(b)
        || !b["prompt_cache_options"]["ttl"].is_null()
        || !b["prompt_cache_retention"].is_null()
        || !b["thinking"].is_null()
        || b["logprobs"] == true
        || !b["modalities"].is_null() && b["modalities"] != json!(["text"])
    {
        return Err(bad());
    }
    let mut request = conversation(b)?;
    tools(b, Some(&mut request))?;
    let mut config = json!({});
    for (src, dst) in [
        ("temperature", "temperature"),
        ("top_p", "topP"),
        ("top_k", "topK"),
        ("seed", "seed"),
        ("presence_penalty", "presencePenalty"),
        ("frequency_penalty", "frequencyPenalty"),
    ] {
        if !b[src].is_null() {
            config[dst] = b[src].clone();
        }
    }
    if let Some(cap) = channels::output_cap(b) {
        config["maxOutputTokens"] = json!(cap);
    }
    if !b["stop"].is_null() {
        config["stopSequences"] = match &b["stop"] {
            Value::String(s) => json!([s]),
            Value::Array(a) if a.iter().all(Value::is_string) => b["stop"].clone(),
            _ => return Err(bad()),
        };
    }
    let format = &b["response_format"];
    match format["type"].as_str() {
        None if format.is_null() => (),
        Some("text") => (),
        Some("json_object") => config["responseMimeType"] = json!("application/json"),
        Some("json_schema") if format["json_schema"]["schema"].is_object() => {
            config["responseMimeType"] = json!("application/json");
            config["responseJsonSchema"] = format["json_schema"]["schema"].clone();
        }
        _ => return Err(bad()),
    }
    if !b["reasoning_effort"].is_null() {
        config["thinkingConfig"] = match text(&b["reasoning_effort"]) {
            "none" => json!({"thinkingBudget":0}),
            level @ ("minimal" | "low" | "medium" | "high" | "xhigh") => {
                json!({"thinkingLevel":level.to_ascii_uppercase(),"includeThoughts":true})
            }
            _ => return Err(Error::bad("Gemini 不支持该思考等级")),
        };
    }
    if config != json!({}) {
        request["generationConfig"] = config;
    }
    Ok(request)
}

// Metadata is cumulative, sometimes split across events. Keep the individual
// counters until projection, so a later correction (including zero) wins.
#[derive(Default)]
struct Usage {
    prompt: Option<i64>,
    tools: Option<i64>,
    cached: Option<i64>,
    candidates: Option<i64>,
    thoughts: Option<i64>,
    total: Option<i64>,
}

impl Usage {
    fn update(&mut self, v: &Value) -> Result<()> {
        if !v.is_object() {
            return Err(invalid());
        }
        for (name, counter) in [
            ("promptTokenCount", &mut self.prompt),
            ("toolUsePromptTokenCount", &mut self.tools),
            ("cachedContentTokenCount", &mut self.cached),
            ("candidatesTokenCount", &mut self.candidates),
            ("thoughtsTokenCount", &mut self.thoughts),
            ("totalTokenCount", &mut self.total),
        ] {
            if let Some(n) = v.get(name) {
                *counter = Some(n.as_i64().filter(|&n| n >= 0).ok_or_else(invalid)?);
            }
        }
        Ok(())
    }

    fn chat(&self) -> Value {
        // Prompt already includes cache hits. Tool prompts and thoughts
        // are billed as input and output respectively, each exactly once.
        let mut v = Value::Null;
        let input = self
            .prompt
            .and_then(|n| n.checked_add(self.tools.unwrap_or(0)));
        let output = self
            .candidates
            .and_then(|n| n.checked_add(self.thoughts.unwrap_or(0)));
        if let Some(n) = input {
            v["prompt_tokens"] = json!(n);
        }
        if let Some(n) = output {
            v["completion_tokens"] = json!(n);
        }
        if let Some(n) = self.cached {
            v["prompt_tokens_details"]["cached_tokens"] = json!(n);
        }
        if let Some(n) = self.thoughts {
            v["completion_tokens_details"]["reasoning_tokens"] = json!(n);
        }
        if let Some(n) = input
            .zip(output)
            .and_then(|(i, o)| i.checked_add(o))
            .or(self.total)
        {
            v["total_tokens"] = json!(n);
        }
        v
    }
}

#[derive(Default)]
struct Decoder {
    id: String,
    calls: HashSet<String>,
    usage: Usage,
    role_sent: bool,
    output: bool,
    done: bool,
}

impl Decoder {
    fn call(&mut self, f: &Value, stream: bool) -> Result<Value> {
        // Partial arguments are not enabled. Treating them as an empty
        // argument object could cause the client to execute a different call.
        if !f["partialArgs"].is_null() || f["willContinue"] == true {
            return Err(invalid());
        }
        let name = required(f, "name").map_err(|_| invalid())?;
        let id = match f.get("id") {
            Some(v) => v
                .as_str()
                .filter(|s| !s.is_empty())
                .ok_or_else(invalid)?
                .to_owned(),
            None => format!("call_{}", crate::identifiers::random_hex::<12>()),
        };
        let args = match f.get("args") {
            None => "{}".to_owned(),
            Some(args) if args.is_object() => args.to_string(),
            _ => return Err(invalid()),
        };
        let mut call = json!({"type":"function","id":id,"function":{"name":name,"arguments":args}});
        if stream {
            call["index"] = json!(self.calls.len());
        }
        if !self.calls.insert(id) {
            return Err(invalid());
        }
        Ok(call)
    }

    fn choice(&mut self, candidate: &Value, stream: bool) -> Result<Value> {
        let content = &candidate["content"];
        if self.done
            || !candidate.is_object()
            || !candidate["error"].is_null()
            || !content.is_null() && !content.is_object()
            || !candidate["index"].is_null() && candidate["index"] != 0
            || !content["role"].is_null() && content["role"] != "model"
        {
            return Err(invalid());
        }
        let mut output = String::new();
        let mut thought = String::new();
        let mut calls = vec![];
        let mut message = json!({});
        if !self.role_sent {
            message["role"] = json!("assistant");
            self.role_sent = true;
        }
        if let Some(parts) = content.get("parts") {
            for part in parts.as_array().ok_or_else(invalid)? {
                let dest = match (part["text"].as_str(), part.get("functionCall")) {
                    (Some(s), None) => {
                        if part["thought"] == true {
                            thought.push_str(s);
                        } else {
                            output.push_str(s);
                        }
                        &mut message
                    }
                    (None, Some(call)) if part["thought"] != true => {
                        calls.push(self.call(call, stream)?);
                        calls.last_mut().unwrap()
                    }
                    // A final SSE part can carry only a text signature.
                    (None, None)
                        if part.as_object().is_some_and(|p| {
                            p.len() == 1 && p.contains_key("thoughtSignature")
                        }) =>
                    {
                        &mut message
                    }
                    _ => return Err(invalid()),
                };
                if let Some(sig) = part.get("thoughtSignature") {
                    let sig = sig.as_str().filter(|s| !s.is_empty()).ok_or_else(invalid)?;
                    if !dest["extra_content"].is_null() {
                        return Err(invalid());
                    }
                    dest["extra_content"]["google"]["thought_signature"] = json!(sig);
                }
            }
        }
        self.output |= !output.is_empty() || !thought.is_empty() || !calls.is_empty();
        if !output.is_empty() || !stream {
            message["content"] = json!((!output.is_empty()).then_some(output));
        }
        if !thought.is_empty() {
            message["reasoning_content"] = json!(thought);
        }
        if !calls.is_empty() {
            message["tool_calls"] = Value::Array(calls);
        }
        let finish = match candidate["finishReason"].as_str() {
            None if candidate["finishReason"].is_null() && stream => None,
            Some("FINISH_REASON_UNSPECIFIED" | "") if stream => None,
            Some("STOP") if !self.calls.is_empty() => Some("tool_calls"),
            Some("STOP") => Some("stop"),
            Some("MAX_TOKENS") => Some("length"),
            Some(
                "SAFETY"
                | "RECITATION"
                | "BLOCKLIST"
                | "PROHIBITED_CONTENT"
                | "SPII"
                | "IMAGE_SAFETY"
                | "IMAGE_PROHIBITED_CONTENT"
                | "IMAGE_RECITATION"
                | "ESCALATION",
            ) => Some("content_filter"),
            _ => return Err(invalid()),
        };
        self.done = finish.is_some();
        if self.done && !self.output {
            return Err(invalid());
        }
        let key = if stream { "delta" } else { "message" };
        Ok(json!({"index":0,(key):message,"finish_reason":finish}))
    }

    fn event(&mut self, v: &Value, model: &str, stream: bool) -> Result<Value> {
        if !v["error"].is_null()
            || !v["type"].is_null()
            || !v["promptFeedback"]["blockReason"].is_null()
        {
            return Err(invalid());
        }
        if self.id.is_empty() {
            self.id = v["responseId"]
                .as_str()
                .filter(|s| !s.is_empty())
                .map(str::to_owned)
                .unwrap_or_else(|| format!("chatcmpl-{}", crate::identifiers::random_hex::<12>()));
        }
        let metadata = &v["usageMetadata"];
        if !metadata.is_null() {
            self.usage.update(metadata)?;
        }
        let choices = match &v["candidates"] {
            Value::Array(a) if a.len() == 1 => vec![self.choice(&a[0], stream)?],
            c if stream
                && (c.is_null() || c.as_array().is_some_and(Vec::is_empty))
                && metadata.is_object() =>
            {
                vec![]
            }
            _ => return Err(invalid()),
        };
        let kind = if stream {
            "chat.completion.chunk"
        } else {
            "chat.completion"
        };
        let mut event =
            json!({"id":self.id,"model":model,"created":now(),"object":kind,"choices":choices});
        if self.done || metadata.is_object() {
            event["usage"] = self.usage.chat();
        }
        Ok(event)
    }
}

pub async fn convert(r: reqwest::Response, model: &str, stream: bool) -> Result<reqwest::Response> {
    let response = axum::http::Response::builder();
    let mut decoder = Decoder::default();
    if !stream {
        let raw = outbound::read_response(r).await?;
        let v = serde_json::from_slice(&raw).map_err(|_| invalid())?;
        let result = decoder.event(&v, model, false)?;
        return Ok(response
            .header("content-type", "application/json")
            .body(reqwest::Body::from(result.to_string()))
            .unwrap()
            .into());
    }
    let model = model.to_owned();
    let frames = async_stream::try_stream! {
        let mut src = r.bytes_stream();
        let mut parser = protocol::sse::Events::default();
        while let Some(chunk) = src.next().await {
            for &byte in chunk.map_err(|_| invalid())?.iter() {
                if let Some(data) = parser.push(byte)? {
                    let v = serde_json::from_str(&data).map_err(|_| invalid())?;
                    let event = decoder.event(&v, &model, true)?;
                    yield bytes::Bytes::from(format!("data: {event}\n\n"));
                }
            }
        }
        // Gemini closes the SSE stream instead of sending Chat's sentinel.
        // A cut stream must never be cached or reported as completed.
        if !decoder.done {
            Err(invalid())?;
        }
        yield bytes::Bytes::from_static(b"data: [DONE]\n\n");
    };
    let frames = frames.map(|v: Result<bytes::Bytes>| v);
    Ok(response
        .header("content-type", "text/event-stream")
        .body(reqwest::Body::wrap_stream(frames))
        .unwrap()
        .into())
}
