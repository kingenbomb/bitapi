//! Shared streaming and tool-history rules and translations for Chat Completions.
use crate::{pricing::Usage, *};
use std::collections::BTreeMap;

pub(crate) mod sse;

// Check the translated history as well as the current tool declarations.
// Responses and Messages can continue a tool turn without declaring it again.
pub(crate) fn legacy_functions(body: &Value) -> bool {
    !body["functions"].is_null()
        || !body["function_call"].is_null()
        || body["messages"].as_array().is_some_and(|messages| {
            messages
                .iter()
                .any(|m| m["role"] == "function" || m["function_call"].is_object())
        })
}
pub(crate) fn needs_tool_history(body: &Value) -> bool {
    legacy_functions(body)
        || body["tool_choice"] == "required"
        || body["messages"].as_array().is_some_and(|messages| {
            messages.iter().any(|m| {
                m["role"] == "tool"
                    || m["tool_calls"]
                        .as_array()
                        .is_some_and(|calls| !calls.is_empty())
            })
        })
}

pub(crate) fn text_parts(value: &Value) -> impl Iterator<Item = &str> {
    value
        .as_str()
        .into_iter()
        .chain(value.as_array().into_iter().flatten().filter_map(
            |part| match part["text"].as_str() {
                Some(s) if !s.trim().is_empty() => Some(s),
                other => part["refusal"].as_str().or(other),
            },
        ))
        .filter(|s| !s.is_empty())
}

pub(crate) fn reply_text(message: &Value) -> impl Iterator<Item = &str> {
    let mut parts = text_parts(&message["content"]).peekable();
    let refusal = message["refusal"]
        .as_str()
        .filter(|s| !s.is_empty() && parts.peek().is_none());
    parts.chain(refusal)
}

pub(crate) fn reply_reasoning(message: &Value) -> &str {
    message["reasoning_content"]
        .as_str()
        .filter(|s| !s.is_empty())
        .unwrap_or_else(|| text(&message["reasoning"]))
}

// Some compatible providers emit both representations of the same call.
// Use one representation for translation and output estimation.
pub(crate) fn reply_functions(message: &Value) -> impl Iterator<Item = (Option<&Value>, &Value)> {
    let tools = message["tool_calls"].as_array();
    let legacy = &message["function_call"];
    tools
        .into_iter()
        .flatten()
        .map(|t| (Some(t), &t["function"]))
        .chain((tools.is_none_or(Vec::is_empty) && legacy.is_object()).then_some((None, legacy)))
}

// Gemini verifies this opaque field when a client replies to a tool call.
// No other provider metadata or thought text belongs in the tool item.
fn gemini_signature(item: &Value) -> Option<&str> {
    item["extra_content"]["google"]["thought_signature"]
        .as_str()
        .filter(|s| !s.is_empty())
}

fn signed_tool(src: &Value, mut dst: Value) -> Value {
    if let Some(signature) = gemini_signature(src) {
        dst["extra_content"]["google"]["thought_signature"] = json!(signature);
    }
    dst
}

pub(crate) fn has_gemini_history(body: &Value) -> bool {
    // A Responses request with a native-only tool can fail Chat translation.
    // Its unconverted history must not then be sent to a different provider.
    if let Some(items) = body["input"].as_array()
        && items
            .iter()
            .any(|item| item["type"] == "function_call" && gemini_signature(item).is_some())
    {
        return true;
    }
    body["messages"].as_array().is_some_and(|messages| {
        messages.iter().any(|m| {
            m["role"] == "assistant"
                && (gemini_signature(m).is_some()
                    || m["tool_calls"].as_array().is_some_and(|calls| {
                        calls.iter().any(|call| gemini_signature(call).is_some())
                    }))
        })
    })
}

#[derive(Clone, Copy, PartialEq, Eq)]
pub enum Wire {
    Chat,
    Messages,
    Responses,
}
impl Wire {
    pub fn for_path(path: &str) -> Self {
        match path {
            "/v1/messages" | "/v1/messages/count_tokens" => Self::Messages,
            "/v1/responses" | "/backend-api/codex/responses" => Self::Responses,
            _ => Self::Chat,
        }
    }
    pub fn request(self, b: &Value) -> Result<Value> {
        if self == Self::Chat {
            return Ok(b.clone());
        }
        if !b["previous_response_id"].is_null() {
            return Err(Error::bad("请在 input 中提供完整的对话历史"));
        }
        let mut messages = vec![];
        let system = if self == Self::Messages {
            &b["system"]
        } else {
            &b["instructions"]
        };
        if !system.is_null() {
            messages.push(json!({"role":"system","content":content(system)?}));
        }
        let input = if self == Self::Messages {
            &b["messages"]
        } else {
            &b["input"]
        };
        if let Some(s) = input.as_str().filter(|s| !s.is_empty()) {
            messages.push(json!({"role":"user","content":s}));
        } else if let Some(turns) = input.as_array().filter(|a| !a.is_empty()) {
            for t in turns {
                match text(&t["type"]){
                    "function_call"=>{
                        let call=signed_tool(t,json!({"id":t["call_id"],"type":"function","function":{"name":t["name"],"arguments":t["arguments"]}}));
                        if let Some(last)=messages.last_mut().filter(|v|v["role"]=="assistant"&&v["tool_calls"].is_array()){
                            last["tool_calls"].as_array_mut().unwrap().push(call);
                        }else{messages.push(json!({"role":"assistant","content":null,"tool_calls":[call]}));}
                    }
                    "function_call_output"=>messages.push(json!({"role":"tool","tool_call_id":t["call_id"],"content":tool_result(&t["output"])?})),
                    "reasoning"=>continue,
                    ""|"message"=>{
                        let role=match text(&t["role"]){"developer"|"system"=>"system","assistant"=>"assistant","user"|""=>"user",_=>return Err(Error::bad("消息角色不支持"))};
                        let mut turn=json!({"role":role});
                        let mut calls=vec![];
                        let mut parts=vec![];
                        for block in t["content"].as_array().into_iter().flatten(){
                            match text(&block["type"]){
                                "tool_use"=>calls.push(signed_tool(block,json!({"id":block["id"],"type":"function","function":{
                                    "name":block["name"],"arguments":block["input"].to_string()}}))),
                                "tool_result"=>messages.push(json!({"role":"tool","tool_call_id":block["tool_use_id"],"content":tool_result(&block["content"])?})),
                                "thinking"=>turn["reasoning_content"]=block["thinking"].clone(),
                                _=>parts.push(block.clone())
                            }
                        }
                        if !calls.is_empty(){turn["tool_calls"]=json!(calls);}
                        if let Some(s)=t["content"].as_str(){turn["content"]=json!(s);}
                        else if !parts.is_empty(){turn["content"]=content(&Value::Array(parts))?;}
                        else if role=="assistant"{turn["content"]=Value::Null;}
                        else{continue}
                        copy(t,&mut turn,&["prompt_cache_breakpoint"]);
                        messages.push(turn);
                    }
                    _=>return Err(Error::bad("上游不支持该类型的历史项"))
                }
            }
        } else {
            return Err(Error::bad("消息内容不能为空"));
        }
        let mut out = json!({"model":b["model"],"stream":b["stream"]==true,"messages":messages});
        copy(
            b,
            &mut out,
            &[
                "temperature",
                "top_p",
                "max_tokens",
                "max_completion_tokens",
                "parallel_tool_calls",
                "prompt_cache_options",
                "prompt_cache_key",
                "prompt_cache_retention",
            ],
        );
        // Translating Responses and Messages collapses two spellings into
        // max_tokens. A later alias must not raise a tighter ceiling.
        if !b["max_output_tokens"].is_null()
            && let Some(limit) = crate::channels::output_cap(b)
        {
            out["max_tokens"] = json!(limit);
        }
        for (a, k) in [
            (&b["reasoning"]["effort"], "reasoning_effort"),
            (&b["stop_sequences"], "stop"),
        ] {
            if !a.is_null() {
                out[k] = a.clone();
            }
        }
        let fmt = &b["text"]["format"];
        if fmt["type"] == "json_schema" {
            let mut schema = fmt.clone();
            schema.as_object_mut().unwrap().remove("type");
            out["response_format"] = json!({"type":"json_schema","json_schema":schema});
        } else if fmt["type"] == "json_object" {
            out["response_format"] = fmt.clone();
        }
        let mut tools = vec![];
        for tool in b["tools"].as_array().into_iter().flatten() {
            if self == Self::Responses && tool["type"] != "function"
                || self == Self::Messages && !tool["type"].is_null() && tool["type"] != "custom"
            {
                return Err(Error::bad(
                    "当前渠道仅支持函数工具，无法保留该原生工具的语义",
                ));
            }
            let params = tool
                .get("input_schema")
                .or_else(|| tool.get("parameters"))
                .cloned()
                .unwrap_or(json!({"type":"object","properties":{}}));
            let mut item = json!({"type":"function","function":{"name":required(tool,"name")?,"description":text(&tool["description"]),"parameters":params}});
            copy(tool, &mut item["function"], &["strict"]);
            copy(
                tool,
                &mut item,
                &["cache_control", "prompt_cache_breakpoint"],
            );
            tools.push(item);
        }
        if !tools.is_empty() {
            out["tools"] = json!(tools);
        }
        let choice = &b["tool_choice"];
        if !choice.is_null() {
            let mode = choice.as_str().unwrap_or(text(&choice["type"]));
            out["tool_choice"] = match mode {
                "tool" | "function" => {
                    json!({"type":"function","function":{"name":required(choice,"name")?}})
                }
                "any" | "required" => json!("required"),
                "auto" | "none" => json!(mode),
                _ => return Err(Error::bad("不支持的工具策略")),
            };
            if choice["disable_parallel_tool_use"] == true {
                out["parallel_tool_calls"] = json!(false);
            }
        }
        Ok(out)
    }
}
fn copy(src: &Value, dst: &mut Value, fields: &[&str]) {
    for k in fields {
        if !src[*k].is_null() {
            dst[*k] = src[*k].clone();
        }
    }
}
fn tool_result(v: &Value) -> Result<Value> {
    if v.is_array() {
        content(v)
    } else if v.is_string() {
        Ok(v.clone())
    } else {
        Ok(json!(v.to_string()))
    }
}
fn content(value: &Value) -> Result<Value> {
    if value.is_string() {
        return Ok(value.clone());
    }
    let mut parts = vec![];
    for p in value.as_array().ok_or_else(|| Error::bad("消息内容无效"))? {
        let mut part = match text(&p["type"]) {
            "text" | "input_text" | "output_text" => json!({"type":"text","text":p["text"]}),
            "image_url" => p.clone(),
            "image" | "input_image" => {
                let src = &p["source"];
                let url = if src["type"] == "base64" {
                    format!(
                        "data:{};base64,{}",
                        required(src, "media_type")?,
                        required(src, "data")?
                    )
                } else {
                    src.get("url")
                        .or_else(|| p.get("image_url"))
                        .and_then(Value::as_str)
                        .ok_or_else(|| Error::bad("图片地址无效"))?
                        .to_owned()
                };
                let mut image = json!({"url":url});
                copy(p, &mut image, &["detail"]);
                json!({"type":"image_url","image_url":image})
            }
            _ => return Err(Error::bad("不支持的内容块")),
        };
        copy(p, &mut part, &["cache_control", "prompt_cache_breakpoint"]);
        parts.push(part);
    }
    if parts
        .iter()
        .all(|p| p["type"] == "text" && p.as_object().unwrap().len() == 2)
    {
        return Ok(json!(
            parts
                .iter()
                .map(|v| text(&v["text"]))
                .collect::<Vec<_>>()
                .join("\n")
        ));
    }
    Ok(json!(parts))
}
fn usage(wire: Wire, u: &Value, input: i64, output: i64) -> Value {
    let (count, _) = Usage::text_meter(u, 1, input, || output);
    let i = count.input;
    let o = count.output;
    let split = count
        .ttls
        .filter(|&(a, b)| a >= 0 && b >= 0)
        .map(|(a, b)| json!({"ttl_30m_tokens":a,"ttl_12h_tokens":b}));
    let short = count.short_ttls.filter(|&(a, b)| a >= 0 && b >= 0);
    if wire == Wire::Messages {
        let mut v = json!({"input_tokens":i,"output_tokens":o});
        if count.reported_read.is_some() {
            v["cache_read_input_tokens"] = json!(count.read);
        }
        if count.reported_write.is_some() {
            v["cache_creation_input_tokens"] = json!(count.write);
        }
        if let Some(split) = split {
            v["cache_write_tokens_details"] = split;
        }
        if let Some((a, b)) = short {
            v["cache_creation"] =
                json!({"ephemeral_5m_input_tokens":a,"ephemeral_1h_input_tokens":b});
        }
        v
    } else {
        let total = i.saturating_add(count.read).saturating_add(count.write);
        let mut v = json!({"input_tokens":total,"output_tokens":o,"total_tokens":total.saturating_add(o),
            "input_tokens_details":{},"output_tokens_details":{"reasoning_tokens":0}});
        // Keep unrelated provider details, but project cache counters from
        // the validated meter. A rejected counter must not reappear on wire.
        if let Some(details) = ["prompt_tokens_details", "input_tokens_details"]
            .into_iter()
            .find_map(|k| u[k].as_object())
        {
            let mut details = details.clone();
            for field in [
                "cached_tokens",
                "cache_write_tokens",
                "cache_write_tokens_details",
            ] {
                details.remove(field);
            }
            v["input_tokens_details"] = Value::Object(details);
        }
        if let Some(read) = count.reported_read {
            v["input_tokens_details"]["cached_tokens"] = json!(read);
        }
        if let Some(write) = count.reported_write {
            v["input_tokens_details"]["cache_write_tokens"] = json!(write);
        }
        if let Some(split) =
            split.or_else(|| short.map(|(a, b)| json!({"ttl_5m_tokens":a,"ttl_1h_tokens":b})))
        {
            v["input_tokens_details"]["cache_write_tokens_details"] = split;
        }
        let output_details = ["completion_tokens_details", "output_tokens_details"];
        if let Some(details) = output_details.into_iter().find_map(|k| u[k].as_object()) {
            let mut details = details.clone();
            details.remove("reasoning_tokens");
            if let Some(n) = output_details
                .into_iter()
                .find_map(|k| u[k]["reasoning_tokens"].as_i64().filter(|&n| n >= 0))
            {
                details.insert("reasoning_tokens".into(), json!(n));
            }
            v["output_tokens_details"] = Value::Object(details);
        }
        v
    }
}

pub struct Bridge {
    wire: Wire,
    started: bool,
    has_output: bool,
    seq: usize,
    base: Value,
    parts: Vec<Value>,
    numbers: BTreeMap<String, usize>,
    legacy_name: String,
    finish: String,
}
impl Bridge {
    pub fn new(wire: Wire, body: &Value, model: &str) -> Self {
        let mut base = if wire == Wire::Messages {
            json!({"id":format!("msg_{}",crate::identifiers::random_hex::<12>()),"type":"message","model":model,"role":"assistant","content":[],"stop_reason":null,"stop_sequence":null,"usage":{"input_tokens":0,"output_tokens":0}})
        } else {
            json!({"id":format!("resp_{}",crate::identifiers::random_hex::<12>()),"object":"response","created_at":now(),"model":model,"status":"in_progress",
                "output":[],"usage":null,"error":null,"incomplete_details":null,"store":false,"tools":[],"metadata":{},"tool_choice":"auto","parallel_tool_calls":true})
        };
        if wire == Wire::Responses {
            base["store"] = json!(body["store"] == true);
            copy(
                body,
                &mut base,
                &[
                    "instructions",
                    "max_output_tokens",
                    "parallel_tool_calls",
                    "tool_choice",
                    "tools",
                    "temperature",
                    "top_p",
                    "metadata",
                ],
            );
        }
        Self {
            wire,
            base,
            started: false,
            has_output: false,
            seq: 0,
            parts: vec![],
            numbers: BTreeMap::new(),
            legacy_name: String::new(),
            finish: String::new(),
        }
    }
    fn frame(&mut self, name: &str, mut data: Value) -> String {
        data["type"] = json!(name);
        if self.wire == Wire::Responses {
            data["sequence_number"] = json!(self.seq);
            self.seq += 1;
        }
        format!("event: {name}\ndata: {data}\n\n")
    }
    pub fn feed(&mut self, v: &Value) -> Result<String> {
        if self.wire == Wire::Chat {
            return Ok(format!("data: {v}\n\n"));
        }
        let mut events = String::new();
        if !self.started {
            self.started = true;
            if self.wire == Wire::Messages {
                events += &self.frame("message_start", json!({"message":self.base}));
            } else {
                events += &self.frame("response.created", json!({"response":self.base}));
                events += &self.frame("response.in_progress", json!({"response":self.base}));
            }
        }
        let choice = &v["choices"][0];
        if let Some(s) = choice["finish_reason"].as_str() {
            self.finish = s.to_owned();
        }
        let m = choice.get("delta").unwrap_or(&choice["message"]);
        let reasoning = reply_reasoning(m);
        if !reasoning.is_empty() {
            events += &self.delta("thinking", "thinking", reasoning, None)?;
        }
        for part in reply_text(m) {
            events += &self.delta("text", "text", part, None)?;
        }
        for (i, (tool, function)) in reply_functions(m).enumerate() {
            let args = text(&function["arguments"]);
            if let Some(tool) = tool {
                let key = format!("tool:{}", tool["index"].as_u64().unwrap_or(i as u64));
                events += &self.delta(&key, "tool", args, Some(tool))?;
            } else {
                // A legacy name may span chunks. Commit its generated call ID
                // once, when arguments start or the response finishes.
                self.legacy_name.push_str(text(&function["name"]));
                if !args.is_empty() {
                    events += &self.legacy_delta(args)?;
                }
            }
        }
        Ok(events)
    }
    fn legacy_delta(&mut self, args: &str) -> Result<String> {
        let name = std::mem::take(&mut self.legacy_name);
        let call = json!({"function":{"name":name}});
        self.delta("legacy", "tool", args, Some(&call))
    }
    fn delta(&mut self, key: &str, kind: &str, s: &str, call: Option<&Value>) -> Result<String> {
        let mut events = String::new();
        let index = if let Some(&i) = self.numbers.get(key) {
            i
        } else {
            let i = self.parts.len();
            if i >= 512 {
                return Err(Error::upstream("响应内容块过多"));
            }
            let id = format!(
                "{}_{}",
                match kind {
                    "tool" => "fc",
                    "thinking" => "rs",
                    _ => "msg",
                },
                crate::identifiers::random_hex::<12>()
            );
            let item = if let Some(t) = call {
                let cid = t["id"]
                    .as_str()
                    .map(str::to_owned)
                    .unwrap_or_else(|| format!("call_{}", crate::identifiers::random_hex::<12>()));
                let name = required(&t["function"], "name")
                    .map_err(|_| Error::upstream("缺少工具名称"))?;
                let item = if self.wire == Wire::Messages {
                    json!({"type":"tool_use","id":cid,"name":name,"input":{}})
                } else {
                    json!({"type":"function_call","id":id,"call_id":cid,"name":name,"arguments":"","status":"in_progress"})
                };
                signed_tool(t, item)
            } else if self.wire == Wire::Messages {
                if kind == "thinking" {
                    json!({"type":"thinking","thinking":""})
                } else {
                    json!({"type":"text","text":""})
                }
            } else if kind == "thinking" {
                json!({"type":"reasoning","id":id,"summary":[]})
            } else {
                json!({"type":"message","id":id,"status":"in_progress","role":"assistant","content":[]})
            };
            if self.wire == Wire::Messages {
                events += &self.frame(
                    "content_block_start",
                    json!({"index":i,"content_block":item}),
                );
            } else {
                events += &self.frame(
                    "response.output_item.added",
                    json!({"output_index":i,"item":item}),
                );
                if kind == "text" {
                    events+=&self.frame("response.content_part.added",json!({"item_id":id,"output_index":i,"content_index":0,"part":{"type":"output_text","text":"","annotations":[]}}));
                }
                if kind == "thinking" {
                    events+=&self.frame("response.reasoning_summary_part.added",json!({"item_id":id,"output_index":i,"summary_index":0,"part":{"type":"summary_text","text":""}}));
                }
            }
            self.parts.push(json!({"item":item,"body":"","kind":kind}));
            self.numbers.insert(key.to_owned(), i);
            i
        };
        if !s.is_empty() {
            if let Value::String(buf) = &mut self.parts[index]["body"] {
                buf.push_str(s);
            }
            if self.wire == Wire::Messages {
                let delta = match kind {
                    "tool" => json!({"type":"input_json_delta","partial_json":s}),
                    "thinking" => json!({"type":"thinking_delta","thinking":s}),
                    _ => json!({"type":"text_delta","text":s}),
                };
                events += &self.frame("content_block_delta", json!({"index":index,"delta":delta}));
            } else {
                let mut data = json!({"item_id":self.parts[index]["item"]["id"],"output_index":index,"delta":s});
                let event = match kind {
                    "tool" => "response.function_call_arguments.delta",
                    "thinking" => {
                        data["summary_index"] = json!(0);
                        "response.reasoning_summary_text.delta"
                    }
                    _ => {
                        data["content_index"] = json!(0);
                        "response.output_text.delta"
                    }
                };
                events += &self.frame(event, data);
            }
        }
        self.has_output |= kind == "tool" || !s.trim().is_empty();
        Ok(events)
    }
}

impl Bridge {
    // Chat is passed through. For translated replies, only material that
    // actually survives conversion can count as a delivered answer.
    pub(crate) fn has_output(&self) -> bool {
        self.wire == Wire::Chat || self.has_output
    }

    pub fn complete(&mut self, raw: &Value, input: i64, output: i64) -> Result<(String, Value)> {
        if self.wire == Wire::Chat {
            return Ok(("data: [DONE]\n\n".into(), Value::Null));
        }
        if !self.started {
            return Err(Error::upstream("没有收到有效事件"));
        }
        let mut events = String::new();
        if !self.legacy_name.is_empty() {
            events += &self.legacy_delta("")?;
        }
        let mut done = vec![];
        let mut tools = false;
        for (i, mut part) in std::mem::take(&mut self.parts).into_iter().enumerate() {
            let kind = text(&part["kind"]).to_owned();
            let body = part["body"].take();
            let mut item = part["item"].take();
            if self.wire == Wire::Messages {
                if kind == "tool" {
                    tools = true;
                    item["input"] = if body == "" {
                        json!({})
                    } else {
                        serde_json::from_str(text(&body))
                            .map_err(|_| Error::upstream("上游工具参数不完整"))?
                    };
                } else {
                    item[kind] = body;
                }
                events += &self.frame("content_block_stop", json!({"index":i}));
            } else {
                let id = item["id"].clone();
                item["status"] = json!("completed");
                match kind.as_str() {
                    "tool" => {
                        item["arguments"] = body;
                        events += &self.frame(
                            "response.function_call_arguments.done",
                            json!({"item_id":id,"output_index":i,"arguments":item["arguments"]}),
                        );
                    }
                    "thinking" => {
                        item["summary"] = json!([{"type":"summary_text","text":body}]);
                        events += &self.frame(
                            "response.reasoning_summary_text.done",
                            json!({"item_id":id,"output_index":i,"summary_index":0,"text":body}),
                        );
                        events+=&self.frame("response.reasoning_summary_part.done",json!({"item_id":id,"output_index":i,"summary_index":0,"part":item["summary"][0]}));
                    }
                    _ => {
                        item["content"] =
                            json!([{"type":"output_text","text":body,"annotations":[]}]);
                        events += &self.frame(
                            "response.output_text.done",
                            json!({"item_id":id,"output_index":i,"content_index":0,"text":body}),
                        );
                        events+=&self.frame("response.content_part.done",json!({"item_id":id,"output_index":i,"content_index":0,"part":item["content"][0]}));
                    }
                }
                events += &self.frame(
                    "response.output_item.done",
                    json!({"output_index":i,"item":item}),
                );
            }
            done.push(item);
        }
        self.base["usage"] = usage(self.wire, raw, input, output);
        if self.wire == Wire::Messages {
            let stop = match self.finish.as_str() {
                "length" => "max_tokens",
                "content_filter" => "refusal",
                "tool_calls" => "tool_use",
                _ if tools => "tool_use",
                _ => "end_turn",
            };
            self.base["content"] = Value::Array(done);
            self.base["stop_reason"] = json!(stop);
            events+=&self.frame("message_delta",json!({"delta":{"stop_reason":stop,"stop_sequence":null},"usage":self.base["usage"]}));
            events += &self.frame("message_stop", json!({}));
        } else {
            let reason = match self.finish.as_str() {
                "length" => Some("max_output_tokens"),
                "content_filter" => Some("content_filter"),
                _ => None,
            };
            if let Some(reason) = reason {
                self.base["incomplete_details"] = json!({"reason":reason});
            }
            self.base["status"] = json!(if reason.is_some() {
                "incomplete"
            } else {
                "completed"
            });
            self.base["output"] = Value::Array(done);
            events += &self.frame(
                if reason.is_some() {
                    "response.incomplete"
                } else {
                    "response.completed"
                },
                json!({"response":self.base}),
            );
        }
        Ok((events, self.base.take()))
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn gemini_tool_signature_survives_stream_and_history_translation() -> Result<()> {
        let frame = json!({"choices":[{"delta":{"tool_calls":[{
            "index":0,"id":"call_1","type":"function",
            "function":{"name":"lookup","arguments":"{}"},
            "extra_content":{"google":{"thought_signature":"opaque","thought":"not-for-client"}}
        }]},"finish_reason":"tool_calls"}]});
        for wire in [Wire::Responses, Wire::Messages] {
            let mut bridge = Bridge::new(wire, &Value::Null, "test");
            let events = bridge.feed(&frame)?;
            assert!(events.contains("opaque"));
            assert!(!events.contains("not-for-client"));
            let (_, reply) = bridge.complete(&Value::Null, 1, 1)?;
            let history = if wire == Wire::Responses {
                let raw = json!({"input":reply["output"]});
                assert!(has_gemini_history(&raw));
                raw
            } else {
                json!({"messages":[{"role":"assistant","content":reply["content"]}]})
            };
            let chat = wire.request(&history)?;
            assert!(has_gemini_history(&chat));
            assert_eq!(
                chat["messages"][0]["tool_calls"][0]["extra_content"],
                json!({"google":{"thought_signature":"opaque"}})
            );
        }
        Ok(())
    }

    #[test]
    fn translated_responses_project_only_accepted_cache_and_reasoning_counts() {
        for (input, expected) in [
            (
                json!({"audio_tokens":25,"cached_tokens":1001,"cache_write_tokens":-1}),
                json!({"audio_tokens":25}),
            ),
            (
                json!({"audio_tokens":25,"cached_tokens":300,"cache_write_tokens":40,
                "cache_write_tokens_details":{"ttl_30m_tokens":12,"ttl_12h_tokens":89}}),
                json!({"audio_tokens":25,"cached_tokens":300,"cache_write_tokens":40}),
            ),
        ] {
            let raw = json!({"prompt_tokens":1000,"completion_tokens":120,"total_tokens":1170,
                "prompt_tokens_details":input,"completion_tokens_details":{"audio_tokens":3},
                "output_tokens_details":{"reasoning_tokens":50}});
            let mut bridge = Bridge::new(Wire::Responses, &Value::Null, "model");
            bridge
                .feed(&json!({"choices":[{"message":{"content":"ok"}}]}))
                .unwrap();
            let (events, result) = bridge.complete(&raw, 0, 0).unwrap();
            let usage = &result["usage"];
            assert_eq!(usage["input_tokens_details"], expected);
            assert_eq!(usage["output_tokens"], 170);
            assert_eq!(
                usage["output_tokens_details"],
                json!({"audio_tokens":3,"reasoning_tokens":50})
            );
            let terminal: Value =
                serde_json::from_str(events.rsplit_once("data: ").unwrap().1).unwrap();
            assert_eq!(terminal["response"]["usage"], *usage);
        }
    }
}
