use super::*;

#[test]
fn maps_inline_images_limits_and_formats_without_forwarding_private_fields() {
    let mut chat = json!({
        "messages":[{"role":"developer","content":"read"},{"role":"system","content":"only text"},
            {"role":"user","content":[{"type":"text","text":"what?"},
                {"type":"image_url","image_url":{"url":"data:image/png;base64,YWJj"}}]}],
        "max_completion_tokens":20,"max_tokens":50,"reasoning_effort":"medium",
        "top_p":0.6,"stop":"end","response_format":{"type":"json_schema","json_schema":{"schema":{"type":"object"}}},
        "metadata":{"internal":"private"}});
    let body = payload(&chat).unwrap();
    assert_eq!(
        body["systemInstruction"]["parts"],
        json!([{"text":"read"},{"text":"only text"}])
    );
    assert_eq!(
        body["contents"][0]["parts"][1],
        json!({"inlineData":{"mimeType":"image/png","data":"YWJj"}})
    );
    assert_eq!(
        body["generationConfig"],
        json!({
        "maxOutputTokens":20,"thinkingConfig":{"thinkingLevel":"MEDIUM","includeThoughts":true},
        "topP":0.6,"stopSequences":["end"],"responseMimeType":"application/json","responseJsonSchema":{"type":"object"}})
    );
    assert!(body.get("metadata").is_none());
    chat["messages"][2]["content"][1]["image_url"]["url"] = json!("https://example.invalid/img");
    assert!(payload(&chat).is_err());
}

#[test]
fn parallel_results_follow_the_calls_even_when_replies_arrive_reversed() {
    let mut chat = json!({
        "messages":[{"role":"user","content":"run"},
            {"role":"assistant","content":null,"tool_calls":[
                {"id":"a","type":"function","function":{"name":"read","arguments":"{}"}},
                {"id":"b","type":"function","function":{"name":"read","arguments":{"id":2}}}]},
            {"role":"tool","tool_call_id":"b","content":"second"},
            {"role":"tool","tool_call_id":"a","content":[{"type":"text","text":"file"},
                {"type":"image_url","image_url":"data:image/jpeg;base64,AQID"}]}],
        "tools":[{"type":"function","function":{"name":"read"}}],
        "tool_choice":{"type":"function","function":{"name":"read"}}});
    let body = payload(&chat).unwrap();
    assert_eq!(
        body["toolConfig"]["functionCallingConfig"],
        json!({"mode":"ANY","allowedFunctionNames":["read"]})
    );
    let parts = &body["contents"][2]["parts"];
    assert_eq!(parts[0]["functionResponse"]["id"], "a");
    assert_eq!(
        parts[0]["functionResponse"]["parts"][0]["inlineData"]["data"],
        "AQID"
    );
    assert_eq!(
        parts[1]["functionResponse"],
        json!({"id":"b","name":"read","response":{"output":"second"}})
    );
    chat["messages"][3]["tool_call_id"] = json!("b");
    assert!(payload(&chat).is_err());
    chat["messages"].as_array_mut().unwrap().pop();
    assert!(payload(&chat).is_err());
}

#[test]
fn stream_projects_cumulative_usage_and_calls_with_stable_indices() {
    let mut decoder = Decoder::default();
    let first = decoder.event(&json!({"responseId":"response",
        "candidates":[{"content":{"parts":[{"functionCall":{"name":"check"},"thoughtSignature":"opaque"}]}}],
        "usageMetadata":{"promptTokenCount":24,"cachedContentTokenCount":4,"thoughtsTokenCount":2}}),"model",true).unwrap();
    let tool = &first["choices"][0]["delta"]["tool_calls"][0];
    assert_eq!(tool["index"], 0);
    assert_eq!(tool["function"]["arguments"], "{}");
    assert_eq!(
        tool["extra_content"]["google"]["thought_signature"],
        "opaque"
    );
    assert!(first["usage"].get("completion_tokens").is_none());
    let last = decoder.event(&json!({
        "candidates":[{"content":{"parts":[{"functionCall":{"name":"check","args":{"x":3}}}]},"finishReason":"STOP"}],
        "usageMetadata":{"candidatesTokenCount":6,"thoughtsTokenCount":0}}),"model",true).unwrap();
    assert_eq!(last["id"], first["id"]);
    assert_eq!(last["choices"][0]["finish_reason"], "tool_calls");
    let next_tool = &last["choices"][0]["delta"]["tool_calls"][0];
    assert_eq!(next_tool["index"], 1);
    assert_ne!(tool["id"], next_tool["id"]);
    let (meter, estimated) = pricing::Usage::text_meter(&last["usage"], 1, 0, || 0);
    assert!(!estimated);
    assert_eq!((meter.input, meter.read, meter.output), (20, 4, 6));
    let tail = decoder
        .event(
            &json!({"usageMetadata":{"candidatesTokenCount":7}}),
            "model",
            true,
        )
        .unwrap();
    assert_eq!(tail["choices"], json!([]));
    assert_eq!(tail["usage"]["total_tokens"], 31);
}

#[test]
fn ambiguous_or_incomplete_responses_never_look_successful() {
    let valid = json!({"content":{"parts":[{"text":"ok"}]},"finishReason":"STOP"});
    for event in [
        json!({"candidates":[valid,valid]}),
        json!({"error":{"code":500},"candidates":[valid]}),
        json!({"candidates":[{"content":{"parts":[{"text":"cut"}]}}]}),
        json!({"candidates":[{"content":{"parts":[{"text":"broken"}]},"finishReason":"MALFORMED_FUNCTION_CALL"}]}),
        json!({"candidates":[{"content":{"parts":[{"text":"partial"},{"executableCode":{}}]},"finishReason":"STOP"}]}),
        json!({"candidates":[valid],"usageMetadata":{"candidatesTokenCount":-1}}),
    ] {
        assert!(
            Decoder::default().event(&event, "model", false).is_err(),
            "{event}"
        );
    }
}
