use super::*;
use axum::{extract::Query, http::Uri, routing::get};
use std::collections::HashMap;

const GENERATE: &str = "/v1beta/models/gemini-test:generateContent";
const STREAM: &str = "/v1beta/models/gemini-test:streamGenerateContent";

async fn site(routes: Router) -> TestSite {
    let s = TestSite::new().await;
    let switch = |name: &str, disabled| {
        s.client
            .patch(format!("{}/api/admin/channels/{name}/switch", s.root))
            .bearer_auth(&s.admin)
            .json(&json!({"disabled":disabled}))
            .send()
    };
    value(switch("demo", true).await.unwrap()).await;
    let channel = json!({
        "name":"google-test","type":"gemini","base_url":"https://mock.invalid",
        "api_key":"fixture-google-key","account":{"group_ids":[1]},
        "models":["other","local"],
        "model_map":{"other":"gemini-other","local":"models/gemini-test"}
    });
    let saved = s.post("admin/channels", channel).await;
    assert_eq!(saved["channel"]["type"], "gemini");
    assert_eq!(saved["channel"]["disabled"], true);
    assert_eq!(saved["channel"]["model_map"]["local"], "gemini-test");
    assert_eq!(saved["channel"]["base_url"], "https://mock.invalid/v1beta");
    // Only the test database accepts a cleartext loopback target. Set it before
    // switching the channel on so every request stays inside this test.
    let address = format!("{}/v1beta", spawn(routes).await);
    s.app
        .db
        .run(move |c| {
            assert_eq!(
                c.execute(
                    "UPDATE channels SET base_url=? WHERE name='google-test'",
                    [address]
                )?,
                1
            );
            Ok(())
        })
        .await
        .unwrap();
    value(switch("google-test", false).await.unwrap()).await;
    s
}

fn check_auth(h: &HeaderMap) {
    assert_eq!(h["x-goog-api-key"], "fixture-google-key");
    assert!(!h.contains_key("authorization"));
}

#[tokio::test]
async fn gemini_paged_discovery_and_batch_probe_use_the_selected_mapping() {
    let list = get(
        |h: HeaderMap, Query(q): Query<HashMap<String, String>>| async move {
            check_auth(&h);
            assert!(!q.contains_key("key"));
            let first = json!({
                "name":"models/gemini-extra","supportedGenerationMethods":["generateContent"]
            });
            match q.get("pageToken").map(String::as_str) {
                None => Json(json!({
                    "models":[first,{"name":"models/gemini-other","supportedGenerationMethods":["embedContent"]}],
                    "nextPageToken":"part+2/="
                })),
                Some("part+2/=") => Json(json!({
                    "models":[first,{"name":"models/gemini-test",
                        "supportedGenerationMethods":["countTokens","generateContent"]}]
                })),
                other => panic!("unexpected page token: {other:?}"),
            }
        },
    );
    let probe = post(|h: HeaderMap, uri: Uri, Json(b): Json<Value>| async move {
        check_auth(&h);
        assert!(uri.query().is_none());
        assert!(b["contents"][0]["parts"][0]["text"].is_string());
        Json(
            json!({"candidates":[{"content":{"role":"model","parts":[{"text":"Gemini OK"}]},"finishReason":"STOP"}]}),
        )
    });
    let s = site(
        Router::new()
            .route("/v1beta/models", list)
            .route(GENERATE, probe),
    )
    .await;
    let detect = "admin/pool/accounts/2/models/detect";
    let preview = s.post(detect, json!({"preview":true})).await;
    assert_eq!(
        preview["upstream_models"],
        json!(["gemini-extra", "gemini-test"])
    );
    let detected = s.post(detect, json!({})).await;
    assert_eq!(detected["models"].as_array().unwrap().len(), 1);
    assert_eq!(detected["models"][0]["id"], "local");
    let models = value(
        s.client
            .get(format!("{}/v1/models", s.root))
            .bearer_auth(&s.key)
            .send()
            .await
            .unwrap(),
    )
    .await;
    assert_eq!(models["data"].as_array().unwrap().len(), 1);
    assert_eq!(models["data"][0]["id"], "local");
    let tested = s
        .post(
            "admin/pool/bulk",
            json!({"action":"test","pool_kind":"key","ids":[2],"model":"local"}),
        )
        .await;
    assert_eq!(tested["success"], 1, "{tested}");
    let history = s.get("admin/pool/accounts/2/tests").await;
    assert_eq!(history["history"][0]["model"], "local");
    assert_eq!(history["history"][0]["reply"], "Gemini OK");
    assert_eq!(s.get("admin/usage").await["total"], 0);
    close(&s.get("billing").await["balance"], 1.);
}

#[tokio::test]
async fn gemini_chat_round_trips_signed_tool_calls_and_meters_cached_and_thinking_tokens() {
    let generate = post(|h: HeaderMap, uri: Uri, Json(b): Json<Value>| async move {
        check_auth(&h);
        assert!(uri.query().is_none());
        assert!(
            b.get("model").is_none() && b.get("messages").is_none() && b.get("stream").is_none()
        );
        assert_eq!(b["systemInstruction"]["parts"][0]["text"], "Be brief");
        assert_eq!(b["generationConfig"]["maxOutputTokens"], 32);
        assert_eq!(b["contents"][0]["role"], "user");
        assert_eq!(b["contents"][0]["parts"][0]["text"], "Look up 42");
        let function = &b["tools"][0]["functionDeclarations"][0];
        assert_eq!(function["name"], "lookup");
        assert_eq!(
            function["parametersJsonSchema"]["properties"]["id"]["type"],
            "integer"
        );
        let call = json!({"id":"call_1","name":"lookup","args":{"id":42}});
        if b["contents"].as_array().unwrap().len() == 1 {
            assert_eq!(b["toolConfig"]["functionCallingConfig"]["mode"], "ANY");
            return Json(json!({"candidates":[{"content":{"role":"model","parts":[
                {"thought":true,"text":"plan"},{"functionCall":call,"thoughtSignature":"YWJj"}]},"finishReason":"STOP"}],
                "usageMetadata":{"promptTokenCount":100,"toolUsePromptTokenCount":10,"cachedContentTokenCount":40,
                    "candidatesTokenCount":8,"thoughtsTokenCount":2,"totalTokenCount":120}}));
        }
        let last = &b["contents"][1];
        assert_eq!(last["role"], "model");
        let part = last["parts"].as_array().unwrap().last().unwrap();
        assert_eq!(part["functionCall"], call);
        assert_eq!(part["thoughtSignature"], "YWJj");
        let result = &b["contents"][2]["parts"][0]["functionResponse"];
        assert_eq!(
            result,
            &json!({"id":"call_1","name":"lookup","response":{"found":true}})
        );
        Json(
            json!({"candidates":[{"content":{"role":"model","parts":[{"text":"Found"}]},"finishReason":"STOP"}],
            "usageMetadata":{"promptTokenCount":50,"candidatesTokenCount":1,"totalTokenCount":51}}),
        )
    });
    let s = site(Router::new().route(GENERATE, generate)).await;
    let mut chat = json!({"model":"local","max_tokens":32,"tool_choice":"required",
        "messages":[{"role":"system","content":"Be brief"},{"role":"user","content":"Look up 42"}],
        "tools":[{"type":"function","function":{"name":"lookup","parameters":{"type":"object","properties":{"id":{"type":"integer"}}}}}]});
    let request = |id: &str, body: &Value| {
        s.client
            .post(format!("{}/v1/chat/completions", s.root))
            .bearer_auth(&s.key)
            .header("X-Request-ID", id)
            .json(body)
            .send()
    };
    let first = value(request("gemini-call", &chat).await.unwrap()).await;
    assert_eq!(first["model"], "local");
    assert_eq!(first["choices"][0]["finish_reason"], "tool_calls");
    let message = &first["choices"][0]["message"];
    assert_eq!(message["reasoning_content"], "plan");
    let call = &message["tool_calls"][0];
    assert_eq!(call["id"], "call_1");
    assert_eq!(call["function"]["name"], "lookup");
    assert_eq!(call["extra_content"]["google"]["thought_signature"], "YWJj");
    assert_eq!(first["usage"]["prompt_tokens"], 110);
    assert_eq!(first["usage"]["prompt_tokens_details"]["cached_tokens"], 40);
    assert_eq!(first["usage"]["completion_tokens"], 10);
    assert_eq!(
        first["usage"]["completion_tokens_details"]["reasoning_tokens"],
        2
    );
    let report = s.get("usage?request_id=gemini-call").await;
    assert_eq!(report["recent"][0]["token_source"], "upstream");
    assert_eq!(report["totals"]["input_tokens"], 70);
    assert_eq!(report["totals"]["cache_tokens"], 40);
    assert_eq!(report["totals"]["tokens"], 120);
    close(&report["recent"][0]["actual_cost"], 0.11);
    chat["tool_choice"] = json!("auto");
    chat["messages"].as_array_mut().unwrap().extend([
        message.clone(),
        json!({"role":"tool","tool_call_id":"call_1","content":"{\"found\":true}"}),
    ]);
    let answer = value(request("gemini-answer", &chat).await.unwrap()).await;
    assert_eq!(answer["choices"][0]["message"]["content"], "Found");
    close(&s.get("billing").await["balance"], 0.838);
}

#[tokio::test]
async fn gemini_stream_requires_a_finish_reason_and_counts_cumulative_usage_once() {
    let stream = post(|h: HeaderMap, uri: Uri, Json(b): Json<Value>| async move {
        check_auth(&h);
        assert_eq!(uri.query(), Some("alt=sse"));
        let first = json!({"candidates":[{"content":{"role":"model","parts":[{"text":"你"}]}}],
            "usageMetadata":{"promptTokenCount":20,"candidatesTokenCount":1,"totalTokenCount":21}});
        let mut events = format!("data: {first}\r\n\r\n");
        if b["contents"][0]["parts"][0]["text"] == "complete" {
            let last = json!({"candidates":[{"content":{"role":"model","parts":[{"text":"好"}]},"finishReason":"STOP"}],
                "usageMetadata":{"promptTokenCount":20,"candidatesTokenCount":2,"totalTokenCount":22}});
            events.push_str(&format!("data: {last}\n\n"));
        }
        let fragments = events
            .as_bytes()
            .chunks(2)
            .map(|part| Ok::<_, std::io::Error>(bytes::Bytes::copy_from_slice(part)))
            .collect::<Vec<_>>();
        (
            [("content-type", "text/event-stream")],
            Body::from_stream(tokio_stream::iter(fragments)),
        )
    });
    let s = site(Router::new().route(STREAM, stream)).await;
    let complete = s
        .call("gemini-stream", "complete", true, 16)
        .send()
        .await
        .unwrap()
        .text()
        .await
        .unwrap();
    assert!(
        complete.contains('你') && complete.contains('好'),
        "{complete}"
    );
    assert!(
        complete.contains("\"model\":\"local\"") && complete.contains("\"finish_reason\":\"stop\""),
        "{complete}"
    );
    assert!(complete.ends_with("data: [DONE]\n\n"), "{complete}");
    let report = s.get("usage?request_id=gemini-stream").await;
    assert_eq!(report["recent"][0]["token_source"], "upstream");
    assert_eq!(report["totals"]["tokens"], 22);
    close(&report["recent"][0]["actual_cost"], 0.024);
    let cut = s
        .call("gemini-cut", "cut", true, 16)
        .send()
        .await
        .unwrap()
        .text()
        .await
        .unwrap();
    assert!(cut.contains("error") && !cut.contains("[DONE]"), "{cut}");
    close(&s.get("billing").await["balance"], 0.976);
}

#[tokio::test]
async fn gemini_rejects_unrepresentable_requests_before_dispatch() {
    let calls = Arc::new(AtomicUsize::new(0));
    let seen = calls.clone();
    let s = site(Router::new().fallback(move || async move {
        seen.fetch_add(1, Ordering::SeqCst);
        StatusCode::BAD_REQUEST
    }))
    .await;
    for (endpoint, body) in [
        (
            "chat/completions",
            json!({"model":"local","max_tokens":8,"messages":[{"role":"user","content":"hi"}],"n":2}),
        ),
        (
            "chat/completions",
            json!({"model":"local","max_tokens":8,"messages":[{"role":"user","content":"hi"}],
            "parallel_tool_calls":false,"tools":[{"type":"function","function":{"name":"lookup"}}]}),
        ),
        (
            "responses",
            json!({"model":"local","input":"question","max_output_tokens":8,"tools":[{"type":"web_search"}]}),
        ),
        (
            "messages",
            json!({"model":"local","max_tokens":8,"messages":[{"role":"user","content":"hi"}],
            "cache_control":{"type":"ephemeral","ttl":"1h"}}),
        ),
    ] {
        let response = s
            .client
            .post(format!("{}/v1/{endpoint}", s.root))
            .bearer_auth(&s.key)
            .json(&body)
            .send()
            .await
            .unwrap();
        assert_eq!(response.status(), StatusCode::BAD_REQUEST, "{body}");
    }
    assert_eq!(calls.load(Ordering::SeqCst), 0);
    close(&s.get("billing").await["balance"], 1.);
}
