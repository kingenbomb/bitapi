//! Native Messages provider. Return canonical chat events to the shared gateway and billing path.
use crate::*;
use futures_util::StreamExt;

pub(crate) const DEFAULT_MAX_TOKENS: i64 = 4096;

fn bad() -> Error {
    Error::bad("此上游无法保留请求中的内容或工具语义")
}
fn invalid() -> Error {
    Error::upstream("Messages 响应不完整")
}
fn blocks(v: &Value) -> Result<Vec<Value>> {
    if let Some(s) = v.as_str() {
        return Ok(vec![json!({"type":"text","text":s})]);
    }
    if v.is_null() {
        return Ok(vec![]);
    }
    v.as_array()
        .ok_or_else(bad)?
        .iter()
        .map(|block| match text(&block["type"]) {
            "text" => Ok(block.clone()),
            "image_url" => {
                let image = &block["image_url"];
                let url = image
                    .as_str()
                    .or_else(|| image["url"].as_str())
                    .ok_or_else(bad)?;
                let source = if let Some(data) = url.strip_prefix("data:image/") {
                    let (media, payload) = data.split_once(";base64,").ok_or_else(bad)?;
                    json!({"type":"base64","media_type":format!("image/{media}"),"data":payload})
                } else if url.starts_with("https://") {
                    json!({"type":"url","url":url})
                } else {
                    return Err(bad());
                };
                Ok(json!({"type":"image","source":source}))
            }
            _ => Err(bad()),
        })
        .collect()
}
pub fn payload(b: &Value) -> Result<Value> {
    if b["n"].as_i64().unwrap_or(1) != 1
        || gateway::legacy_functions(b)
        || b["response_format"]["type"]
            .as_str()
            .is_some_and(|x| x != "text")
    {
        return Err(bad());
    }
    let mut system = vec![];
    let mut messages = Vec::<Value>::new();
    for m in b["messages"].as_array().ok_or_else(bad)? {
        let mut role = required(m, "role")?;
        let mut content = blocks(&m["content"])?;
        match role {
            "system" | "developer" => {
                system.extend(content);
                continue;
            }
            "tool" => {
                role = "user";
                content = vec![
                    json!({"type":"tool_result","tool_use_id":required(m,"tool_call_id")?,"content":content}),
                ]
            }
            "assistant" => {
                for t in m["tool_calls"].as_array().into_iter().flatten() {
                    if t["type"] != "function" {
                        return Err(bad());
                    }
                    let f = &t["function"];
                    let args = match &f["arguments"] {
                        Value::String(s) if !s.is_empty() => {
                            serde_json::from_str(s).map_err(|_| bad())?
                        }
                        v if v.is_object() => v.clone(),
                        _ => json!({}),
                    };
                    if !args.is_object() {
                        return Err(bad());
                    }
                    content.push(json!({"type":"tool_use","name":required(f,"name")?,"id":required(t,"id")?,"input":args}));
                }
            }
            "user" => (),
            _ => return Err(bad()),
        }
        if let Some(last) = messages.last_mut().filter(|v| v["role"] == role) {
            last["content"].as_array_mut().unwrap().extend(content)
        } else {
            messages.push(json!({"role":role,"content":content}))
        }
    }
    let max = crate::channels::output_cap(b).unwrap_or(DEFAULT_MAX_TOKENS);
    let mut result =
        json!({"model":b["model"],"stream":b["stream"]==true,"max_tokens":max,"messages":messages});
    if !system.is_empty() {
        result["system"] = json!(system)
    }
    for k in ["temperature", "top_k", "top_p", "cache_control", "thinking"] {
        if !b[k].is_null() {
            result[k] = b[k].clone()
        }
    }
    if !b["stop"].is_null() {
        result["stop_sequences"] = if b["stop"].is_string() {
            json!([b["stop"]])
        } else {
            b["stop"].clone()
        }
    }
    let mut tools = vec![];
    for t in b["tools"].as_array().into_iter().flatten() {
        if t["type"] != "function" {
            return Err(bad());
        }
        let f = &t["function"];
        let mut tool = json!({"name":required(f,"name")?,"description":text(&f["description"]),"input_schema":f.get("parameters").cloned().unwrap_or(json!({"type":"object","properties":{}}))});
        if let Some(v) = f.get("strict") {
            tool["strict"] = v.clone()
        }
        if let Some(v) = t.get("cache_control") {
            tool["cache_control"] = v.clone()
        }
        tools.push(tool)
    }
    if !tools.is_empty() {
        result["tools"] = json!(tools);
        let t = &b["tool_choice"];
        result["tool_choice"] = match t.as_str() {
            Some("auto" | "none") => json!({"type":t}),
            Some("required") => json!({"type":"any"}),
            None if t.is_null() => json!({"type":"auto"}),
            None if t["type"] == "function" => {
                json!({"type":"tool","name":required(&t["function"],"name")?})
            }
            _ => return Err(bad()),
        };
        if b["parallel_tool_calls"] == false && result["tool_choice"]["type"] != "none" {
            result["tool_choice"]["disable_parallel_tool_use"] = json!(true)
        }
    }
    Ok(result)
}
fn usage(v: &Value, header_write: Option<i64>) -> Value {
    let count = |name: &str| v[name].as_i64().filter(|&n| n >= 0);
    let mut input = count("input_tokens");
    let output = count("output_tokens");
    let mut details = json!({});
    if v["cache_write_tokens_details"].is_object() {
        details["cache_write_tokens_details"] = v["cache_write_tokens_details"].clone();
    }
    // A complete split can be the only write count supplied. Chat's
    // prompt_tokens must include writes before the meter subtracts them.
    let measured = pricing::Usage::upstream(v, 1);
    let write = match (measured.ttls, measured.short_ttls) {
        (None, None) => measured.reported_write.or(header_write),
        _ => measured.reported_write,
    };
    if let Some((a, b)) = measured.short_ttls {
        // Null is an invalid measurement, distinct from a missing breakdown.
        details["cache_write_tokens_details"] = json!({
            "ttl_5m_tokens":u64::try_from(a).ok(),"ttl_1h_tokens":u64::try_from(b).ok()
        });
    }
    for (count, target) in [
        (count("cache_read_input_tokens"), "cached_tokens"),
        (write, "cache_write_tokens"),
    ] {
        if let Some(count) = count {
            input = input.and_then(|n| n.checked_add(count));
            details[target] = json!(count);
        }
    }
    // Missing dimensions must remain absent for the wallet's independent
    // estimates. In particular, a measured zero is not a missing counter.
    let mut chat = Value::Null;
    if let Some(n) = input {
        chat["prompt_tokens"] = json!(n);
    }
    if let Some(n) = output {
        chat["completion_tokens"] = json!(n);
    }
    if let Some(total) = input.zip(output).and_then(|(i, o)| i.checked_add(o)) {
        chat["total_tokens"] = json!(total);
    }
    if input.is_some() || details.as_object().is_some_and(|map| !map.is_empty()) {
        chat["prompt_tokens_details"] = details;
    }
    chat
}
fn stop(v: &Value) -> Result<&'static str> {
    Ok(match text(v) {
        "tool_use" => "tool_calls",
        "max_tokens" | "model_context_window_exceeded" => "length",
        "stop_sequence" | "end_turn" => "stop",
        "refusal" => "content_filter",
        _ => return Err(invalid()),
    })
}
fn completion(v: &Value, model: &str, header_write: Option<i64>) -> Result<Value> {
    let mut content = String::new();
    let mut reasoning = String::new();
    let mut tools = vec![];
    for b in v["content"].as_array().ok_or_else(invalid)? {
        match text(&b["type"]){
    "text"=>content.push_str(text(&b["text"])),
    "thinking"=>reasoning.push_str(text(&b["thinking"])),
    "tool_use"=>tools.push(json!({"type":"function","id":b["id"],"function":{"name":b["name"],"arguments":b["input"].to_string()}})),
    _=>return Err(invalid())
   }
    }
    if content.is_empty() && reasoning.is_empty() && tools.is_empty() {
        return Err(invalid());
    }
    let mut m = json!({"role":"assistant","content":(!content.is_empty()).then_some(content)});
    if !reasoning.is_empty() {
        m["reasoning_content"] = json!(reasoning)
    }
    if !tools.is_empty() {
        m["tool_calls"] = json!(tools)
    }
    Ok(
        json!({"id":v["id"],"object":"chat.completion","created":now(),"model":model,"choices":[{"index":0,"message":m,"finish_reason":stop(&v["stop_reason"])?}],"usage":usage(&v["usage"], header_write)}),
    )
}
#[derive(Default)]
struct Decoder {
    id: String,
    usage: Value,
    header_write: Option<i64>,
    content_started: bool,
    finish: Option<&'static str>,
    index: i64,
    tools: HashMap<i64, (i64, Option<Value>)>,
}
impl Decoder {
    fn feed(&mut self, v: &Value, model: &str) -> Result<Option<String>> {
        let mut d = json!({});
        let idx = int(&v["index"]);
        let mut done = false;
        match text(&v["type"]) {
            "ping" => return Ok(None),
            "message_start" => {
                self.id = required(&v["message"], "id")
                    .map_err(|_| invalid())?
                    .to_owned();
                self.usage = match &v["message"]["usage"] {
                    Value::Null => json!({}),
                    Value::Object(map) => {
                        let mut usage = map.clone();
                        usage.remove("output_tokens");
                        Value::Object(usage)
                    }
                    _ => return Err(invalid()),
                };
                d["role"] = json!("assistant")
            }
            _ if self.id.is_empty() => return Err(invalid()),
            "content_block_start" => {
                let b = &v["content_block"];
                match text(&b["type"]) {
                    "text" => d["content"] = b["text"].clone(),
                    "thinking" => d["reasoning_content"] = b["thinking"].clone(),
                    "tool_use" => {
                        let index = self.index;
                        self.index += 1;
                        self.tools.insert(idx, (index, Some(b["input"].clone())));
                        d["tool_calls"] = json!([{"index":index,"id":b["id"],"type":"function","function":{"name":b["name"],"arguments":""}}])
                    }
                    _ => return Err(invalid()),
                }
            }
            "content_block_delta" => {
                let delta = &v["delta"];
                match text(&delta["type"]) {
                    "text_delta" => d["content"] = delta["text"].clone(),
                    "thinking_delta" => d["reasoning_content"] = delta["thinking"].clone(),
                    "signature_delta" => return Ok(None),
                    "input_json_delta" => {
                        let (index, initial) = self.tools.get_mut(&idx).ok_or_else(invalid)?;
                        let fragment = delta["partial_json"].as_str().ok_or_else(invalid)?;
                        if fragment.is_empty() {
                            return Ok(None);
                        }
                        *initial = None;
                        d["tool_calls"] = json!([{"index":index,"function":{"arguments":fragment}}])
                    }
                    _ => return Err(invalid()),
                }
            }
            "content_block_stop" => {
                if let Some((index, Some(initial))) = self.tools.remove(&idx) {
                    d["tool_calls"] =
                        json!([{"index":index,"function":{"arguments":initial.to_string()}}])
                } else {
                    return Ok(None);
                }
            }
            "message_delta" => {
                match &v["delta"]["stop_reason"] {
                    Value::Null if v["usage"].is_object() => (),
                    reason => self.finish = Some(stop(reason)?),
                }
                if !v["usage"].is_object() {
                    return Ok(None);
                }
                let mut next = v["usage"].clone();
                gateway::fill_usage(&mut next, &self.usage);
                self.usage = next;
                // Before the first block, buffer an input-only update. Once
                // content starts we may lose the connection before message_stop.
                let measured = usage(&self.usage, self.header_write);
                if measured.is_null()
                    || !self.content_started
                        && self.finish.is_none()
                        && measured["completion_tokens"].is_null()
                {
                    return Ok(None);
                }
                let frame = json!({"id":self.id,"model":model,"created":now(),
                    "object":"chat.completion.chunk","choices":[],"usage":measured});
                return Ok(Some(format!("data: {frame}\n\n")));
            }
            "message_stop" if self.finish.is_some() && self.tools.is_empty() => done = true,
            _ => return Err(invalid()),
        }
        // Empty start frames precede real text/thinking deltas. Attach the
        // input measurement to the first deliverable output, not a placeholder.
        let first_output = !self.content_started
            && (!text(&d["content"]).trim().is_empty()
                || !text(&d["reasoning_content"]).trim().is_empty()
                || d["tool_calls"].is_array());
        self.content_started |= first_output;
        let mut event = json!({"id":self.id,"model":model,"created":now(),"object":"chat.completion.chunk","choices":[{"index":0,"delta":d,"finish_reason":if done{self.finish}else{None}}]});
        if done || first_output {
            let measured = usage(&self.usage, self.header_write);
            if done || !measured.is_null() {
                event["usage"] = measured;
            }
        }
        Ok(Some(format!(
            "data: {event}\n\n{}",
            if done { "data: [DONE]\n\n" } else { "" }
        )))
    }
}
pub async fn convert(r: reqwest::Response, model: &str, stream: bool) -> Result<reqwest::Response> {
    // Messages input excludes cache writes. The gateway must see both the
    // inclusive Chat input and the original headers to validate TTL conflicts.
    let header_write = gateway::usage::CacheWrites::from_headers(r.headers()).complete_total();
    let mut response = axum::http::Response::builder();
    for name in [
        "msh-usage-cache-write-tokens-5m",
        "msh-usage-cache-write-tokens-1h",
    ] {
        for value in r.headers().get_all(name) {
            response = response.header(name, value.clone());
        }
    }
    if !stream {
        let raw = gateway::read_response(r).await?;
        let v = completion(
            &serde_json::from_slice(&raw).map_err(|_| invalid())?,
            model,
            header_write,
        )?;
        return Ok(response
            .header("content-type", "application/json")
            .body(reqwest::Body::from(v.to_string()))
            .unwrap()
            .into());
    }
    let model = model.to_string();
    let frames = async_stream::try_stream! {
       let mut src=r.bytes_stream();let mut parser=gateway::Events::default();let mut decoder=Decoder{header_write,..Default::default()};
       while let Some(chunk)=src.next().await{
          for &byte in chunk.map_err(|_|invalid())?.iter(){
            if let Some(data)=parser.push(byte)?{
               let event:Value=serde_json::from_str(&data).map_err(|_|invalid())?;
               if let Some(s)=decoder.feed(&event,&model)?{yield bytes::Bytes::from(s)}
               if event["type"]=="message_stop"{return}
            }
          }
       }
       Err(invalid())?
    };
    let frames = frames.map(|v: Result<bytes::Bytes>| v);
    Ok(response
        .header("content-type", "text/event-stream")
        .body(reqwest::Body::wrap_stream(frames))
        .unwrap()
        .into())
}
pub async fn send(
    client: reqwest::Client,
    route: &gateway::Route,
    b: &Value,
) -> Result<reqwest::Response> {
    let request = client
        .post(&route.url)
        .header("x-api-key", route.secret.as_str())
        .header("anthropic-version", "2023-06-01")
        .timeout(Duration::from_secs(route.timeout))
        .json(&payload(b)?);
    let res = route
        .send_request(request)
        .await
        .map_err(|_| Error::upstream("Messages 上游不可用"))?;
    if !res.status().is_success() {
        let error = Error::new(res.status(), "Messages 请求失败".into());
        return Err(gateway::http_failure(res, error).await);
    }
    convert(res, text(&b["model"]), b["stream"] == true).await
}
pub async fn models(app: &App, base: &str, key: &str) -> Result<Value> {
    let mut names = vec![];
    let mut cursor = String::new();
    for _ in 0..10 {
        let mut req = app
            .client
            .get(format!("{}/models", base.trim_end_matches('/')))
            .header("x-api-key", key)
            .header("anthropic-version", "2023-06-01")
            .query(&[("limit", "100")])
            .timeout(Duration::from_secs(15));
        if !cursor.is_empty() {
            req = req.query(&[("after_id", &cursor)])
        }
        let v = req
            .send()
            .await
            .and_then(reqwest::Response::error_for_status)
            .map_err(|_| invalid())?
            .json::<Value>()
            .await
            .map_err(|_| invalid())?;
        names.extend(
            v["data"]
                .as_array()
                .ok_or_else(invalid)?
                .iter()
                .filter_map(|x| x["id"].as_str())
                .filter(|n| channels::valid_model(n))
                .map(str::to_owned),
        );
        if v["has_more"] != true {
            break;
        }
        cursor = required(&v, "last_id")?.to_owned()
    }
    Ok(json!({"models":names}))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn partial_messages_usage_estimates_only_the_missing_dimension() {
        let raw =
            json!({"input_tokens":12,"cache_read_input_tokens":7,"cache_creation_input_tokens":2});
        let chat = usage(&raw, Some(40));
        assert_eq!(chat["prompt_tokens"], 21);
        assert!(chat.get("completion_tokens").is_none() && chat.get("total_tokens").is_none());
        let (meter, estimated) = pricing::Usage::text_meter(&chat, 1, 100, || 5);
        assert!(estimated);
        assert_eq!(
            (meter.input, meter.read, meter.write, meter.output),
            (12, 7, 2, 5)
        );
        for n in [0, 23] {
            let chat = usage(&json!({"output_tokens":n}), None);
            assert_eq!(chat, json!({"completion_tokens":n}));
            let (meter, estimated) = pricing::Usage::text_meter(&chat, 1, 100, || panic!());
            assert!(estimated);
            assert_eq!((meter.input, meter.output), (100, n));
        }
        assert!(usage(&Value::Null, None).is_null());
    }

    #[tokio::test]
    async fn messages_keep_cache_headers_and_stream_corrections_without_counting_initial_output() {
        let five = "msh-usage-cache-write-tokens-5m";
        let hour = "msh-usage-cache-write-tokens-1h";
        for stream in [false, true] {
            for duplicate in [false, true] {
                let mut raw =
                    json!({"input_tokens":11,"cache_read_input_tokens":5,"output_tokens":0});
                let content = json!({"type":"text","text":"ok"});
                let body = if stream {
                    raw["output_tokens"] = json!(1);
                    [
                        json!({"type":"message_start","message":{"id":"m","usage":raw}}),
                        json!({"type":"content_block_start","content_block":content}),
                        json!({"type":"content_block_stop"}),
                        json!({"type":"message_delta","usage":{"output_tokens":4}}),
                        json!({"type":"message_delta","delta":{"stop_reason":"end_turn"},"usage":{"output_tokens":0}}),
                        json!({"type":"message_stop"}),
                    ].iter().map(|event|format!("data: {event}\n\n")).collect::<String>()
                } else {
                    json!({"id":"m","stop_reason":"end_turn","content":[content],"usage":raw})
                        .to_string()
                };
                let mut upstream = axum::http::Response::builder()
                    .header(five, "3")
                    .header(hour, "7")
                    .header("x-private", "test");
                if duplicate {
                    upstream = upstream.header(hour, "7");
                }
                let upstream = upstream.body(reqwest::Body::from(body)).unwrap();
                let converted = convert(upstream.into(), "m", stream).await.unwrap();
                assert!(!converted.headers().contains_key("x-private"));
                assert_eq!(converted.headers()[five], "3");
                assert_eq!(
                    converted.headers().get_all(hour).iter().count(),
                    if duplicate { 2 } else { 1 }
                );
                let expected = if duplicate { 16 } else { 26 };
                let result = if stream {
                    let body = converted.text().await.unwrap();
                    let events = body
                        .lines()
                        .filter_map(|line| line.strip_prefix("data: "))
                        .take_while(|data| *data != "[DONE]")
                        .map(|data| serde_json::from_str::<Value>(data).unwrap())
                        .collect::<Vec<_>>();
                    assert_eq!(events[1]["usage"]["prompt_tokens"], expected);
                    assert!(events[1]["usage"].get("completion_tokens").is_none());
                    assert_eq!(events[2]["usage"]["completion_tokens"], 4);
                    assert_eq!(events[3]["usage"], events[4]["usage"]);
                    events[4].clone()
                } else {
                    converted.json::<Value>().await.unwrap()
                };
                let chat = &result["usage"];
                assert_eq!(chat["total_tokens"], expected);
                assert_eq!(chat["completion_tokens"], 0);
                let meter = pricing::Usage::upstream(chat, 1);
                assert_eq!(
                    (meter.input, meter.read, meter.reported_write),
                    (11, 5, if duplicate { None } else { Some(10) })
                );
            }
        }
    }

    #[test]
    fn malformed_message_usage_is_a_stream_error() {
        for usage in [json!(1), json!([]), json!("unknown")] {
            let frame = json!({"type":"message_start","message":{"id":"m","usage":usage}});
            assert!(Decoder::default().feed(&frame, "test").is_err());
        }
        let mut decoder = Decoder::default();
        decoder
            .feed(
                &json!({"type":"message_start","message":{"id":"m"}}),
                "test",
            )
            .unwrap();
        decoder
            .feed(
                &json!({"type":"message_delta","delta":{"stop_reason":"end_turn"},
            "usage":{"input_tokens":3,"output_tokens":2}}),
                "test",
            )
            .unwrap();
        let final_frame = decoder
            .feed(&json!({"type":"message_stop"}), "test")
            .unwrap()
            .unwrap();
        assert!(final_frame.contains("\"total_tokens\":5"));
    }

    #[test]
    fn empty_tool_delta_keeps_the_initial_arguments() {
        let mut decoder = Decoder::default();
        for event in [
            json!({"type":"message_start","message":{"id":"m"}}),
            json!({"type":"content_block_start","index":0,"content_block":{"type":"tool_use","id":"a","name":"run","input":{"x":1}}}),
            json!({"type":"content_block_delta","index":0,"delta":{"type":"input_json_delta","partial_json":""}}),
        ] {
            decoder.feed(&event, "test").unwrap();
        }
        let frame = decoder
            .feed(&json!({"type":"content_block_stop","index":0}), "test")
            .unwrap()
            .unwrap();
        let event: Value =
            serde_json::from_str(frame.trim().strip_prefix("data: ").unwrap()).unwrap();
        assert_eq!(
            event["choices"][0]["delta"]["tool_calls"][0]["function"]["arguments"],
            r#"{"x":1}"#
        );
    }

    #[tokio::test]
    async fn tool_usage_reaches_the_gateway_before_stop_without_completing_a_cut_stream() {
        let mut source = String::new();
        for event in [
            json!({"type":"message_start","message":{"id":"m",
                "usage":{"input_tokens":100,"cache_read_input_tokens":30,"output_tokens":1}}}),
            json!({"type":"content_block_start","index":0,
                "content_block":{"type":"tool_use","id":"a","name":"lookup","input":{}}}),
            json!({"type":"content_block_stop","index":0}),
            json!({"type":"message_delta","delta":{"stop_reason":"tool_use"},"usage":{"output_tokens":7}}),
        ] {
            source.push_str(&format!("data: {event}\n\n"));
        }
        for complete in [false, true] {
            if complete {
                source.push_str("data: {\"type\":\"message_stop\"}\n\n");
            }
            let response = axum::http::Response::builder()
                .body(reqwest::Body::from(source.clone()))
                .unwrap();
            let mut stream = convert(response.into(), "local", true)
                .await
                .unwrap()
                .bytes_stream();
            let mut parser = gateway::Events::default();
            let mut events = vec![];
            let mut done = 0;
            let mut interrupted = false;
            while let Some(chunk) = stream.next().await {
                let Ok(chunk) = chunk else {
                    interrupted = true;
                    break;
                };
                for &byte in chunk.iter() {
                    if let Some(data) = parser.push(byte).unwrap() {
                        if data == "[DONE]" {
                            done += 1;
                        } else {
                            events.push(serde_json::from_str::<Value>(&data).unwrap());
                        }
                    }
                }
            }
            assert_eq!(interrupted, !complete);
            assert_eq!(done, usize::from(complete));
            assert_eq!(events.len(), 4 + usize::from(complete));
            assert_eq!(events[1]["choices"][0]["delta"]["tool_calls"][0]["id"], "a");
            assert_eq!(events[3]["choices"], json!([]));
            let meter = pricing::Usage::upstream(&events[3]["usage"], 1);
            assert_eq!((meter.input, meter.read, meter.output), (100, 30, 7));
            assert!(
                events[..4]
                    .iter()
                    .all(|e| e["choices"][0]["finish_reason"].is_null())
            );
            if complete {
                assert_eq!(events[4]["choices"][0]["finish_reason"], "tool_calls");
                assert_eq!(events[4]["usage"], events[3]["usage"]);
            }
        }
    }

    #[test]
    fn usage_progress_cannot_replace_a_stop_reason() {
        let mut decoder = Decoder::default();
        decoder
            .feed(
                &json!({"type":"message_start","message":{"id":"m"}}),
                "test",
            )
            .unwrap();
        let delta = |usage: Value| json!({"type":"message_delta","delta":{},"usage":usage});
        assert!(
            decoder
                .feed(&delta(json!({"input_tokens":10})), "test")
                .unwrap()
                .is_none()
        );
        let progress = decoder
            .feed(&delta(json!({"output_tokens":2})), "test")
            .unwrap()
            .unwrap();
        assert!(progress.contains("\"total_tokens\":12"));
        assert!(
            decoder
                .feed(&json!({"type":"message_stop"}), "test")
                .is_err()
        );
    }

    #[test]
    fn split_messages_writes_survive_stream_deltas_and_chat_translation() {
        let mut decoder = Decoder::default();
        decoder
            .feed(
                &json!({"type":"message_start","message":{"id":"m",
            "usage":{"input_tokens":7,"cache_read_input_tokens":3,"cache_creation_input_tokens":30,
            "cache_creation":{"ephemeral_5m_input_tokens":10}}}}),
                "test",
            )
            .unwrap();
        decoder
            .feed(
                &json!({"type":"message_delta","delta":{"stop_reason":"end_turn"},
            "usage":{"output_tokens":2,"cache_creation":{"ephemeral_1h_input_tokens":20}}}),
                "test",
            )
            .unwrap();
        let chat = usage(&decoder.usage, None);
        let meter = pricing::Usage::upstream(&chat, 1);
        assert_eq!(
            (
                meter.input,
                meter.read,
                meter.write,
                meter.output,
                meter.short_ttls
            ),
            (7, 3, 30, 2, Some((10, 20)))
        );
    }

    #[test]
    fn messages_cache_write_split_is_included_exactly_once() {
        let mut raw = json!({"input_tokens":25,"output_tokens":2,"cache_read_input_tokens":5,
            "cache_write_tokens_details":{"ttl_30m_tokens":30,"ttl_12h_tokens":50}});
        for total in [80, 85] {
            if total == 85 {
                raw["cache_creation_input_tokens"] = json!(total);
            }
            let chat = usage(&raw, None);
            assert_eq!(chat["prompt_tokens"], 30 + total);
            let meter = pricing::Usage::upstream(&chat, 1);
            assert_eq!((meter.input, meter.read, meter.write), (25, 5, total));
            assert_eq!(meter.ttls, Some((30, 50)));
        }
        raw["cache_creation_input_tokens"] = Value::Null;
        raw["cache_write_tokens_details"]["ttl_12h_tokens"] = Value::Null;
        let chat = usage(&raw, None);
        assert_eq!(chat["prompt_tokens"], 30);
        assert_eq!(pricing::Usage::upstream(&chat, 1).reported_write, None);
    }
}
