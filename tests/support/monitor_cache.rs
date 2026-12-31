use super::*;
use std::time::{Duration, Instant};

const SETTINGS: &str = "admin/model-status/settings";

async fn save(s: &TestSite, settings: &Value) -> reqwest::Response {
    s.client
        .put(format!("{}/api/{SETTINGS}", s.root))
        .bearer_auth(&s.admin)
        .json(settings)
        .send()
        .await
        .unwrap()
}

#[tokio::test]
async fn settings_validate_selected_models_and_preserve_legacy_edits() {
    let s = TestSite::new().await;
    s.app
        .db
        .run(|c| {
            c.execute(
                "UPDATE channels SET models=? WHERE name='demo'",
                [json!(["local", "other"]).to_string()],
            )?;
            Ok(())
        })
        .await
        .unwrap();
    let mut b = s.get(SETTINGS).await["settings"].take();
    assert_eq!(b["model_cache_probes"], json!({}));
    b["models"] = json!(["local"]);
    b["model_intervals"] = json!({"local":420});
    for invalid in [
        json!(null),
        json!([]),
        json!({"local":300}),
        json!({"local":{}}),
        json!({"local":{"interval":299}}),
        json!({"local":{"interval":86401}}),
        json!({"local":{"interval":300.5}}),
        json!({"local":{"interval":"300"}}),
        json!({"local":{"interval":300,"prompt":1}}),
        json!({"local":{"interval":300,"prompt":"🧪".repeat(1001)}}),
        json!({"other":{"interval":300}}),
        json!({"missing":{"interval":300}}),
    ] {
        b["model_cache_probes"] = invalid;
        assert_eq!(
            save(&s, &b).await.status(),
            StatusCode::BAD_REQUEST,
            "{}",
            b["model_cache_probes"]
        );
    }
    b["models"] = Value::Null;
    let prompt = "🧪".repeat(1000);
    b["model_cache_probes"] = json!({
        "local":{"interval":300,"prompt":format!(" \n{prompt}\t")},
        "other":{"interval":86400}
    });
    value(save(&s, &b).await).await;
    let saved = s.get(SETTINGS).await;
    let probes = &saved["settings"]["model_cache_probes"];
    assert_eq!(probes["local"], json!({"interval":300,"prompt":prompt}));
    assert_eq!(probes["other"]["interval"], 86400);

    // A legacy client can change the shared prompt and narrow the selection.
    b.as_object_mut().unwrap().remove("model_cache_probes");
    b["prompt"] = json!("new shared prompt");
    value(save(&s, &b).await).await;
    assert_eq!(
        s.get(SETTINGS).await["settings"]["model_cache_probes"],
        *probes
    );
    b["models"] = json!(["local"]);
    value(save(&s, &b).await).await;
    assert_eq!(
        s.get(SETTINGS).await["settings"]["model_cache_probes"],
        json!({"local":{"interval":300,"prompt":prompt}})
    );
    b["model_cache_probes"] = json!({});
    value(save(&s, &b).await).await;
    let cleared = s.get(SETTINGS).await;
    assert_eq!(cleared["settings"]["model_cache_probes"], json!({}));
    assert_eq!(cleared["settings"]["model_intervals"], json!({"local":420}));
    assert_eq!(cleared["settings"]["prompt"], "new shared prompt");
}

#[tokio::test]
async fn automatic_and_manual_rounds_pair_only_configured_models_and_count_both_samples() {
    let s = TestSite::new().await;
    let calls = Arc::new(std::sync::Mutex::new(Vec::<(Instant, Value)>::new()));
    let seen = calls.clone();
    let base = spawn(Router::new().route(
        "/v1/chat/completions",
        post(move |Json(body): Json<Value>| {
            let mut seen = seen.lock().unwrap();
            let warm = seen.iter().any(|(_, b)| b["model"] == body["model"]);
            seen.push((Instant::now(), body));
            async move {
                let (input, read) = if warm { (300, 240) } else { (100, 0) };
                Json(json!({
                    "choices":[{"message":{"content":"pong"},"finish_reason":"stop"}],
                    "usage":{"prompt_tokens":input,"prompt_tokens_details":{"cached_tokens":read}}
                }))
            }
        }),
    ))
    .await;
    s.app
        .db
        .run(move |c| {
            c.execute(
                "UPDATE channels SET base_url=?,models=? WHERE name='demo'",
                [format!("{base}/v1"), json!(["local", "other"]).to_string()],
            )?;
            Ok(())
        })
        .await
        .unwrap();
    let mut b = s.get(SETTINGS).await["settings"].take();
    b["enabled"] = json!(true);
    b["prompt"] = json!("shared");
    b["model_intervals"] = json!({"local":420});
    b["model_cache_probes"] = json!({"local":{"interval":900,"prompt":"  cache only  "}});
    value(save(&s, &b).await).await;
    let check_round = |prompt: &str| {
        let calls = std::mem::take(&mut *calls.lock().unwrap());
        assert_eq!(calls.len(), 3, "{calls:?}");
        let pair: Vec<_> = calls
            .iter()
            .filter(|(_, b)| b["model"] == "upstream")
            .collect();
        assert_eq!(pair.len(), 2);
        assert_eq!(pair[0].1["messages"][0]["content"], prompt);
        assert_eq!(pair[0].1, pair[1].1);
        assert!(pair[1].0.duration_since(pair[0].0) >= Duration::from_millis(950));
        let (_, other) = calls.iter().find(|(_, b)| b["model"] == "other").unwrap();
        assert_eq!(other["messages"][0]["content"], "shared");
    };
    // Both schedules are due on first use. The second tick must stay idle.
    s.app.maintain().await.unwrap();
    wait_for_monitor(&s).await;
    check_round("cache only");
    s.app.maintain().await.unwrap();
    wait_for_monitor(&s).await;
    assert!(calls.lock().unwrap().is_empty());
    let samples = s
        .app
        .db
        .run(|c| {
            db::rows(
                c,
                "SELECT ok,input_tokens,cache_read_tokens FROM model_status
                 WHERE model='local' ORDER BY id",
                [],
            )
        })
        .await
        .unwrap();
    assert_eq!(
        samples,
        vec![
            json!({"ok":1,"input_tokens":100,"cache_read_tokens":0}),
            json!({"ok":1,"input_tokens":300,"cache_read_tokens":240}),
        ]
    );
    let board = s.get("model-status?view=channels").await;
    let row = &board["rows"][0];
    assert_eq!(row["model"], "local");
    assert_eq!(row["interval"], 420);
    assert_eq!(row["successful_probes_90m"], 2);
    assert_eq!(row["cache_probes_90m"], 2);
    // 240 / (100 + 300) includes the cold miss and weights unequal inputs.
    close(&row["cache_hit_rate_90m"], 60.);

    b["model_cache_probes"]["local"]["prompt"] = json!(" \n\t ");
    value(save(&s, &b).await).await;
    run_monitor(&s).await;
    check_round("shared");
    assert_eq!(s.get("usage").await["total"], 0);
    close(&s.get("wallet").await["summary"]["balance"], 1.);
}

#[tokio::test]
async fn missing_prompt_uses_shared_prompt_and_a_failed_first_request_stops_the_pair() {
    let s = TestSite::new().await;
    let mut b = s.get(SETTINGS).await["settings"].take();
    b["enabled"] = json!(true);
    b["prompt"] = json!("fail");
    b["model_cache_probes"] = json!({"local":{"interval":300}});
    value(save(&s, &b).await).await;
    run_monitor(&s).await;
    assert_eq!(s.mock.count.load(Ordering::SeqCst), 1);
    let board = s.get("model-status?view=channels").await;
    let row = &board["rows"][0];
    assert_eq!(row["recent"].as_array().unwrap().len(), 1);
    assert_eq!(row["ok"], 0);
    assert_eq!(row["cache_probes_90m"], 0);
    assert!(row["cache_hit_rate_90m"].is_null());
}
