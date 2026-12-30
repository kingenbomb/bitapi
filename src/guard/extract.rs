use super::*;

fn append(out: &mut String, s: &str) {
    if !s.trim().is_empty() {
        if !out.is_empty() {
            out.push('\n');
        }
        out.push_str(s);
    }
}

fn media(v: &Value) -> bool {
    matches!(
        text(&v["type"]),
        "image"
            | "input_image"
            | "image_url"
            | "file"
            | "input_file"
            | "document"
            | "audio"
            | "input_audio"
            | "video"
            | "input_video"
            | "video_url"
    )
}

// Only tool payloads have application-defined field names. Never walk the
// entire request, which also contains tool definitions and transport data.
fn tool_values(v: &Value, out: &mut String) {
    match v {
        Value::String(s) => {
            let trimmed = s.trim_start();
            let data_uri = trimmed
                .get(..5)
                .is_some_and(|p| p.eq_ignore_ascii_case("data:"))
                && trimmed.split_once(',').is_some_and(|(head, _)| {
                    head.contains('/')
                        || head
                            .rsplit(';')
                            .next()
                            .is_some_and(|token| token.eq_ignore_ascii_case("base64"))
                });
            if !data_uri {
                append(out, s);
            }
        }
        Value::Array(items) => {
            for item in items {
                tool_values(item, out);
            }
        }
        Value::Object(fields) if !media(v) => {
            for (key, value) in fields {
                if key == "data" && value.is_string() {
                    continue;
                }
                if !matches!(
                    key.as_str(),
                    "type"
                        | "media_type"
                        | "file_data"
                        | "image_url"
                        | "input_audio"
                        | "b64_json"
                        | "base64"
                        | "tools"
                        | "functions"
                        | "input_schema"
                ) {
                    tool_values(value, out);
                }
            }
        }
        _ => (),
    }
}

fn tool(v: &Value, out: &mut String) {
    // Chat / Responses commonly encode arguments as a JSON string, while
    // Messages passes an object. Decode only the outer tool payload.
    if let Some(s) = v.as_str()
        && s.trim_start().starts_with(['{', '['])
        && let Ok(parsed) = serde_json::from_str::<Value>(s)
    {
        tool_values(&parsed, out);
    } else {
        tool_values(v, out);
    }
}

fn collect(v: &Value, out: &mut String) {
    match v {
        Value::String(s) => append(out, s),
        Value::Array(items) => {
            for item in items {
                collect(item, out);
            }
        }
        Value::Object(m) if !media(v) => {
            let is_result =
                matches!(text(&v["role"]), "tool" | "function") || v["type"] == "tool_result";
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
                if let Some(value) = m.get(key) {
                    match key {
                        "arguments" | "output" => tool(value, out),
                        "content" if is_result => tool(value, out),
                        "input" if matches!(text(&v["type"]), "tool_use" | "custom_tool_call") => {
                            tool(value, out)
                        }
                        _ => collect(value, out),
                    }
                }
            }
            if let Some(calls) = v["tool_calls"].as_array().filter(|v| !v.is_empty()) {
                for call in calls {
                    tool(&call["function"]["arguments"], out);
                }
            } else if let Some(call) = m.get("function_call") {
                tool(&call["arguments"], out);
            }
        }
        _ => (),
    }
}

pub(super) fn extract(body: &Value, latest: bool) -> String {
    let mut out = String::new();
    for key in [
        "system",
        "instructions",
        "input",
        "messages",
        "prompt",
        "contents",
        "systemInstruction",
    ] {
        let value = &body[key];
        if latest
            && let Some(turns) = value.as_array()
            && let Some(i) = turns.iter().rposition(|m| m["role"] == "user")
        {
            if let Some(prev) = turns[..i]
                .iter()
                .rev()
                .find(|m| matches!(text(&m["role"]), "assistant" | "model"))
            {
                collect(prev, &mut out);
            }
            // A continuation can append a tool result without a new user role.
            for item in &turns[i..] {
                collect(item, &mut out);
            }
        } else {
            collect(value, &mut out);
        }
    }
    out
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn latest_chat_includes_tool_arguments_and_trailing_results() {
        let body = json!({"messages":[
            {"role":"user","content":"old"},
            {"role":"assistant","content":"previous"},
            {"role":"user","content":"latest"},
            {"role":"assistant","tool_calls":[{"function":{"arguments":r#"{"query":"lookup","file_data":"ignored"}"#}}]},
            {"role":"tool","content":"tool result"},
            {"role":"assistant","function_call":{"arguments":r#"{"query":"second"}"#}},
            {"role":"function","content":"legacy result"}
        ],"tools":[{"description":"ignored"}]});
        assert_eq!(
            extract(&body, true),
            "previous\nlatest\nlookup\ntool result\nsecond\nlegacy result"
        );
    }

    #[test]
    fn tool_payloads_exclude_media_and_keep_nested_text() {
        let body = json!({"input":[
            {"role":"user","content":"question"},
            {"type":"function_call","arguments":r#"{"lookup":["input"]}"#},
            {"type":"function_call_output","output":[
                {"type":"input_text","text":"answer"},
                {"type":"input_image","image_url":"data:image/png;base64,ignored"},
                {"type":"input_file","file_data":"ignored","filename":"ignored"}
            ]}
        ]});
        assert_eq!(extract(&body, true), "question\ninput\nanswer");
        let body = json!({"messages":[
            {"role":"assistant","content":[{"type":"tool_use","input":{"data":{"query":"search"}}}]},
            {"role":"user","content":[{"type":"tool_result","content":[
                {"type":"text","text":"response"},
                {"type":"image","source":{"type":"base64","data":"ignored"}}
            ]}]}
        ]});
        assert_eq!(extract(&body, false), "search\nresponse");
    }
}
