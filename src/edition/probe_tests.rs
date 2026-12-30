use super::*;
use crate::market::tests::{PROBE_PROVIDER, set_probe_provider};
use crate::{Config, Error, db, gateway::diagnostics};
use axum::{Json, Router, http::StatusCode, routing::post};
use serde_json::json;
use std::sync::{
    Mutex,
    atomic::{AtomicBool, AtomicUsize, Ordering},
};

struct Legacy {
    base: String,
    injected: Mutex<Option<Vec<Value>>>,
    shared: AtomicBool,
    shared_defaults: Mutex<Option<Value>>,
    provider: AtomicBool,
    defaults: Mutex<Option<Value>>,
    keyless: AtomicBool,
    keyless_lookups: AtomicUsize,
    redirect_next: AtomicBool,
    redirected: AtomicBool,
    gpt_models: Mutex<Option<Value>>,
    gpt_lookups: AtomicUsize,
    plugin_transport: Mutex<Option<&'static str>>,
}

fn runtime_key() -> Value {
    json!({"id":0,"identity":"runtime","api_key":"mock-injected"})
}

impl Channels for Legacy {
    fn mount(&self, _: &Connection, out: &mut Vec<Value>) -> Result<()> {
        if let Some(models) = self.gpt_models.lock().unwrap().as_ref() {
            out.push(json!({
                "name":"gpt", "type":"gpt", "private":true, "models":models,
                "base_url":self.base, "chat_path":"/probe"
            }));
            return Ok(());
        }
        let defaults = self.defaults.lock().unwrap().clone();
        if defaults.is_some() || self.keyless.load(Ordering::SeqCst) {
            let mut ch = json!({
                "name":"limited", "type":"openai", "private":true, "stateless_keys":true,
                "models":["A","B"], "base_url":self.base, "chat_path":"/probe"
            });
            if let Some(defaults) = defaults {
                ch["default_models"] = defaults;
            }
            out.push(ch);
            return Ok(());
        }
        let kind = if self.provider.load(Ordering::SeqCst) {
            PROBE_PROVIDER.as_str()
        } else {
            "openai"
        };
        for name in ["injected", "limited"] {
            out.push(json!({
                "name":name, "type":kind, "private":true, "stateless_keys":true,
                "models":["retired","paused","local","second"],
                "default_models":["retired-default","local","second"],
                "model_map":{"retired":"old","retired-alias":"old"},
                "base_url":self.base, "chat_path":"/probe"
            }));
        }
        if self.shared.load(Ordering::SeqCst) {
            let mut ch = json!({
                "name":"shared", "type":"openai", "private":true, "stateless_keys":true,
                "shared_key":1, "base_url":self.base, "chat_path":"/probe",
                "models":["A","B"], "model_map":{"A":"channel-a","B":"channel-b"}
            });
            if let Some(defaults) = self.shared_defaults.lock().unwrap().clone() {
                ch["default_models"] = defaults;
            }
            out.push(ch);
        }
        Ok(())
    }
    fn registered(&self, name: &str) -> bool {
        matches!(name, "injected" | "limited" | "shared" | "gpt")
    }
    fn normalize<'a>(&self, name: &'a str) -> &'a str {
        name
    }
    fn deployed(&self, _: &Connection) -> Result<Vec<Value>> {
        Ok(vec![])
    }
    fn supports(&self, _: &Value, kind: &str, _: &str) -> bool {
        kind == "chat"
    }
    fn accounts(&self, ch: &Value) -> Option<Vec<Value>> {
        if ch["name"] == "gpt" {
            return self.injected.lock().unwrap().clone();
        }
        if ch["name"] == "limited" && self.keyless.load(Ordering::SeqCst) {
            assert_eq!(ch["disabled"], false);
            self.keyless_lookups.fetch_add(1, Ordering::SeqCst);
            return self.injected.lock().unwrap().clone();
        }
        if ch["name"] == "injected" || ch["name"] == "shared" {
            assert_eq!(ch["kind"], "chat");
            assert!(ch["model_map"].is_object());
            // Legacy extensions resolve credentials from the normalized channel.
            assert_eq!(ch["disabled"], false);
            if ch["name"] == "injected" {
                assert_eq!(ch["weight"], 1);
                assert_eq!(ch["priority"], 0);
                assert_eq!(ch["models"], json!(["paused", "local", "second"]));
                assert_eq!(ch["default_models"], json!(["local", "second"]));
                assert_eq!(ch["paused_models"], json!(["paused"]));
                assert_eq!(ch["model_map"], json!({}));
                assert_eq!(ch["model_exclusions"], json!({"local":[17]}));
            } else {
                assert_eq!(ch["weight"], 6);
                assert_eq!(ch["priority"], 4);
                assert_eq!(ch["paused_models"], json!([]));
            }
            self.injected.lock().unwrap().clone()
        } else {
            None
        }
    }
    fn transport(&self, ch: &Value) -> Option<&'static str> {
        if let Some(id) = *self.plugin_transport.lock().unwrap() {
            assert_eq!(ch["type"], "openai");
            assert_eq!(ch["weight"], 1);
            assert_eq!(ch["kind"], "chat");
            assert_eq!(ch["paused_models"], json!(["paused"]));
            return Some(id);
        }
        if ch["name"] == "gpt" {
            self.gpt_lookups.fetch_add(1, Ordering::SeqCst);
        }
        if ch["name"] == "limited" && ch["weight"] == 9 {
            return Some("site-alternate");
        }
        Some("site-legacy")
    }
    fn needs_key(&self, ch: &Value) -> bool {
        ch["name"] != "limited" || !self.keyless.load(Ordering::SeqCst)
    }
    fn tools(&self, _: &str) -> bool {
        false
    }
    fn send<'a>(
        &self,
        app: &'a App,
        route: &'a Route,
        body: &'a Value,
    ) -> BoxFuture<'a, Result<reqwest::Response>> {
        // Older adapters only implement send and use reqwest directly.
        let defaults = self.defaults.lock().unwrap().is_some();
        Box::pin(async move {
            let expected_id = match (route.name.as_str(), route.mapped.as_str()) {
                ("injected", "local") if route.identity == "same" => 3,
                ("injected", "local") => 0,
                ("limited", "local" | "A") => 2,
                ("limited", "B") if defaults => 2,
                ("limited", "B") => 5,
                ("injected", "second") => 3,
                ("shared", "verified-a") => 7,
                ("shared", "verified-b") => 4,
                ("shared", "channel-a") => 8,
                ("gpt", "A" | "B" | "mapped-a") => 6,
                _ => panic!("unexpected channel or model"),
            };
            assert_eq!(route.aid, expected_id);
            if route.name == "limited" && route.aid == 5 {
                assert!(route.secret.is_empty());
            } else {
                assert_eq!(route.secret, format!("mock-{}", route.name));
            }
            assert_eq!(body["model"], route.mapped);
            app.http()
                .post(&route.url)
                .bearer_auth(&route.secret)
                .json(body)
                .send()
                .await
                .map_err(|_| Error::upstream("loopback probe failed"))
        })
    }
    fn endpoint(&self, _: &mut Call) -> Option<&'static str> {
        None
    }
    fn url(&self, _: &str) -> Option<&'static str> {
        self.redirected
            .load(Ordering::SeqCst)
            .then_some("http://127.0.0.1:0/changed")
    }
}

#[tokio::test]
async fn legacy_channel_probes() -> Result<()> {
    // Edition is process-wide. Only the isolated child may register this adapter.
    const CHILD: &str = "BITAPI_LEGACY_PROBE_CHILD";
    if std::env::var_os(CHILD).is_none() {
        let mut cmd = std::process::Command::new(std::env::current_exe().unwrap());
        cmd.env_clear().env(CHILD, "1");
        for name in ["SYSTEMROOT", "WINDIR", "TEMP", "TMP", "BITAPI_PG_TEST_URL"] {
            if let Some(value) = std::env::var_os(name) {
                cmd.env(name, value);
            }
        }
        let child = cmd
            .args(["--exact", "edition::probe_tests::legacy_channel_probes"])
            .output()
            .unwrap();
        let stdout = String::from_utf8_lossy(&child.stdout);
        assert!(
            child.status.success() && stdout.contains("1 passed"),
            "{stdout}\n{}",
            String::from_utf8_lossy(&child.stderr)
        );
        return Ok(());
    }
    let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
    static SITE: OnceLock<Legacy> = OnceLock::new();
    let site = SITE.get_or_init(|| Legacy {
        base: format!("http://{}", listener.local_addr().unwrap()),
        shared: AtomicBool::new(false),
        shared_defaults: Mutex::new(None),
        provider: AtomicBool::new(false),
        defaults: Mutex::new(None),
        keyless: AtomicBool::new(false),
        keyless_lookups: AtomicUsize::new(0),
        redirect_next: AtomicBool::new(false),
        redirected: AtomicBool::new(false),
        gpt_models: Mutex::new(None),
        gpt_lookups: AtomicUsize::new(0),
        plugin_transport: Mutex::new(None),
        injected: Mutex::new(Some(vec![runtime_key()])),
    });
    install(Edition {
        channels: Some(site),
        ..Default::default()
    })
    .unwrap();
    let dir = tempfile::tempdir().unwrap();
    let cfg = Config {
        path: dir.path().join("probe.db"),
        ..Config::from_env().unwrap()
    };
    let app = match std::env::var("BITAPI_PG_TEST_URL") {
        Ok(url) => {
            let target = crate::test_postgres::test_database(&url).await;
            App::open_postgres(cfg, target.as_str()).unwrap()
        }
        Err(_) => App::open(cfg).unwrap(),
    };
    let hits = Arc::new(AtomicUsize::new(0));
    let count = hits.clone();
    let replacement = Arc::new(Mutex::new(None));
    let next = replacement.clone();
    let database = app.db.clone();
    let mock = Router::new().route(
        "/probe",
        post(move |Json(body): Json<Value>| {
            count.fetch_add(1, Ordering::SeqCst);
            if body["messages"][0]["content"] == "replace" {
                *site.injected.lock().unwrap() = next.lock().unwrap().take();
            }
            let database = database.clone();
            async move {
                let prompt = &body["messages"][0]["content"];
                if prompt == "disable-provider" {
                    set_provider_enabled(&database, false).await.unwrap();
                } else if prompt == "unmount" {
                    database
                        .run(|c| {
                            db::write(c, |tx| {
                                crate::market::lifecycle::delete(tx, "channel.injected")
                            })
                        })
                        .await
                        .unwrap();
                }
                if prompt == "switch-transport" {
                    database
                        .run(|c| {
                            db::put_setting(c, "channel_routing", &json!({"limited":{"weight":9}}))
                        })
                        .await
                        .unwrap();
                } else if prompt == "remap-gpt" {
                    database
                        .run(|c| {
                            c.execute(
                                r#"UPDATE accounts SET meta=json_patch(meta,'{"gpt_settings":{"model_mapping":{"A":"new-a"}}}') WHERE id=6"#,
                                [],
                            )
                        })
                        .await
                        .unwrap();
                }
                if site.redirect_next.swap(false, Ordering::SeqCst) {
                    site.redirected.store(true, Ordering::SeqCst);
                }
                if body["model"] == "second"
                    || prompt == "switch-transport"
                    || prompt == "remap-gpt"
                    || site.redirected.load(Ordering::SeqCst)
                {
                    return (StatusCode::FORBIDDEN, Json(json!({"error":"denied"})));
                }
                (
                    StatusCode::OK,
                    Json(json!({"choices":[{"message":{"content":"ok"}}]})),
                )
            }
        }),
    );
    let server = tokio::spawn(async move { axum::serve(listener, mock).await.unwrap() });
    app.db
        .run(|c| {
            db::put_setting(c, "disabled_channels", &json!(["injected"]))?;
            db::put_setting(
                c,
                "channel_routing",
                &json!({"shared":{"priority":4,"weight":6}}),
            )?;
            c.execute_batch(
                r#"INSERT INTO catalog_changes(kind,target,actor_id,after_json,created_at)
                   VALUES('model','retired',1,NULL,1),
                         ('model','retired-default',1,NULL,1),
                         ('model','retired-alias',1,NULL,1),
                         ('model','paused',1,'{"published":false}',1),
                         ('model','local',1,'{"excluded_groups":[17]}',1)"#,
            )
        })
        .await?;
    check_probe_plan(&app, 0, json!(["local", "second"])).await?;
    // Both manual paths allow an offline channel with no stored credentials.
    for body in [json!({}), json!({"model":"local"})] {
        let report = diagnostics::manual(&app, Some("injected".into()), None, &body).await?;
        assert_eq!(report["ok"], true, "{report}");
        assert_eq!(report["identity"], "runtime");
    }
    app.db
        .run(|c| {
            db::put_setting(c, "disabled_channels", &json!([]))?;
            c.execute_batch(
                r#"INSERT INTO accounts(id,channel,identity,secret,status,base_rpm)
                   VALUES(1,'injected','stale','{"api_key":"mock-stale"}','active',0),
                         (2,'limited','stored','{"api_key":"mock-limited"}','active',1),
                         (3,'injected','same','{"api_key":"mock-injected"}','unchecked',0);
                   INSERT INTO pool_test_results(account_id,created_at,model,result)
                   VALUES(3,100,'local','{"ok":true}')"#,
            )
        })
        .await?;

    let batch = diagnostics::health_check_all(&app).await?;
    assert_eq!(batch["passed"], 2, "{batch}");
    // The batch spent the stored account's one request for this minute.
    let busy = diagnostics::manual(&app, Some("limited".into()), None, &json!({})).await;
    assert_eq!(busy.unwrap_err().0, StatusCode::TOO_MANY_REQUESTS);
    assert_eq!(hits.load(Ordering::SeqCst), 4);

    check_injected_inventory(&app, site, &hits).await?;
    *site.injected.lock().unwrap() = Some(vec![runtime_key()]);
    check_transport_provider(&app, site, &hits).await?;
    check_provider_disabled_during_probe(&app, site).await?;
    assert_eq!(hits.load(Ordering::SeqCst), 8);
    check_injected_replacements(&app, site, &replacement).await?;
    assert_eq!(hits.load(Ordering::SeqCst), 18);
    check_inventory_replacements(&app, site, &replacement, &hits).await?;
    assert_eq!(hits.load(Ordering::SeqCst), 22);
    check_unmounted_probe(&app).await?;
    assert_eq!(hits.load(Ordering::SeqCst), 23);
    *site.injected.lock().unwrap() = None;
    check_shared_probe(&app, site).await?;
    assert_eq!(hits.load(Ordering::SeqCst), 24);
    check_legacy_verified_models(&app, &hits).await?;
    assert_eq!(hits.load(Ordering::SeqCst), 26);
    check_injected_shared_target(&app, site, &replacement).await?;
    assert_eq!(hits.load(Ordering::SeqCst), 28);
    check_shared_access(&app, site, &hits).await?;
    check_default_inventory(&app, site).await?;
    check_keyless_mount(&app, site, &hits).await?;
    check_offline_access(&app, site).await?;
    check_inventory_endpoint(&app, site, &hits).await?;
    check_gpt_contribution(&app, site, &hits).await?;
    check_gpt_probe_ranking(&app, site, &hits).await?;
    check_gpt_inventory_target(&app, site).await?;
    server.abort();
    let _ = server.await;
    Ok(())
}

async fn check_default_inventory(app: &App, site: &Legacy) -> Result<()> {
    // A stale name without a catalog tombstone must not be sent. Defaults
    // constrain the channel's original order, including on account probes.
    *site.defaults.lock().unwrap() = Some(json!(["gone", "B", "A", "B"]));
    check_access(app, "limited", 0, &["A", "B"]).await?;
    check_stored_inventory(app, "limited", 2, &["A", "B"]).await?;
    for (channel, aid) in [(None, Some(2)), (Some("limited".into()), None)] {
        let report = diagnostics::manual(app, channel, aid, &json!({})).await?;
        assert_eq!(report["ok"], true, "{report}");
        assert_eq!(report["model"], "A");
    }
    let denied = diagnostics::manual(app, None, Some(2), &json!({"model":"gone"})).await;
    assert_eq!(denied.unwrap_err().0, StatusCode::BAD_REQUEST);

    *site.defaults.lock().unwrap() = Some(json!(["gone", "gone"]));
    check_access(app, "limited", 0, &[]).await?;
    check_stored_inventory(app, "limited", 2, &[]).await?;
    let empty = diagnostics::manual(app, None, Some(2), &json!({})).await;
    assert_eq!(empty.unwrap_err().0, StatusCode::BAD_REQUEST);
    assert_eq!(diagnostics::health_check_all(app).await?["skipped"], 1);
    let worker = app.clone();
    app.db
        .run(move |c| {
            let cx = pool_request("GET", Value::Null);
            let options = crate::pool::handle(&worker, c, &cx, &["options"], 1)?;
            let limited = options["channels"]
                .as_array()
                .unwrap()
                .iter()
                .find(|ch| ch["name"] == "limited")
                .unwrap();
            assert_eq!(limited["models"], json!(["A", "B"]));
            assert_eq!(limited["default_models"], json!([]));
            c.execute("UPDATE accounts SET status='unchecked' WHERE id=2", [])?;
            let cx = pool_request(
                "PATCH",
                json!({"status":"active","expected_status":"unchecked"}),
            );
            let result = crate::pool::handle(&worker, c, &cx, &["accounts", "2"], 1);
            assert_eq!(result.unwrap_err().0, StatusCode::BAD_REQUEST);
            Ok(())
        })
        .await?;
    let activate = || {
        let body = json!({"action":"edit","ids":[2],"changes":{"status":"active"}});
        crate::pool::batch::bulk(app, Arc::new(pool_request("POST", body)))
    };
    assert_eq!(activate().await?["failed"], 1);

    *site.defaults.lock().unwrap() = Some(json!(["B"]));
    assert_eq!(activate().await?["success"], 1);
    check_access(app, "limited", 0, &["B"]).await?;
    check_stored_inventory(app, "limited", 2, &["B"]).await?;
    let batch = diagnostics::health_check_all(app).await?;
    assert_eq!(batch["results"][0]["model"], "B", "{batch}");
    assert_eq!(batch["passed"], 1);
    app.db
        .run(|c| c.execute("UPDATE accounts SET group_ids='[57]' WHERE id=2", []))
        .await?;
    check_access(app, "limited", 57, &["B"]).await?;
    let denied = shared_request(app, "/v1/chat/completions", "A").await;
    assert_eq!(denied.unwrap_err().0, StatusCode::SERVICE_UNAVAILABLE);

    // Only the default is paused. A remains available to explicit selections.
    app.db
        .run(|c| {
            c.execute(
                r#"INSERT INTO catalog_changes(kind,target,actor_id,after_json,created_at)
                   VALUES('model','B',1,'{"disabled_channels":["limited"]}',1)"#,
                [],
            )
        })
        .await?;
    check_stored_inventory(app, "limited", 2, &[]).await?;
    assert_eq!(
        shared_request(app, "/v1/models", "").await?["data"],
        json!([])
    );
    assert_eq!(diagnostics::health_check_all(app).await?["skipped"], 1);
    app.db
        .run(|c| c.execute("UPDATE accounts SET quota_limit=1 WHERE id=2", []))
        .await?;
    check_stored_inventory(app, "limited", 2, &[]).await?;
    app.db
        .run(|c| {
            c.execute(
                r#"UPDATE accounts SET meta='{"model_routes":{"A":"A"}}' WHERE id=2"#,
                [],
            )
        })
        .await?;
    check_access(app, "limited", 57, &["A"]).await?;
    check_stored_inventory(app, "limited", 2, &["A"]).await?;
    let batch = diagnostics::health_check_all(app).await?;
    assert_eq!(batch["results"][0]["model"], "A", "{batch}");
    assert_eq!(batch["passed"], 1);
    app.db
        .run(|c| {
            c.execute_batch(
                "UPDATE accounts SET group_ids='[]',meta=NULL,quota_limit=0 WHERE id=2;
                 INSERT INTO catalog_changes(kind,target,actor_id,after_json,created_at)
                    VALUES('model','B',1,'{}',2)",
            )
        })
        .await?;
    *site.defaults.lock().unwrap() = None;
    Ok(())
}

async fn batch_result(app: &App, channel: &str) -> Result<Value> {
    let batch = diagnostics::health_check_all(app).await?;
    Ok(batch["results"]
        .as_array()
        .unwrap()
        .iter()
        .find(|row| row["channel"] == channel)
        .unwrap()
        .clone())
}

async fn check_keyless_mount(app: &App, site: &Legacy, hits: &AtomicUsize) -> Result<()> {
    site.keyless.store(true, Ordering::SeqCst);
    *site.injected.lock().unwrap() = Some(vec![json!({
        "id":5, "identity":"session", "group_ids":[], "model_routes":{"B":"B"}
    })]);
    let report = app.db.run(crate::channels::list).await?;
    let channel = report["channels"]
        .as_array()
        .unwrap()
        .iter()
        .find(|ch| ch["name"] == "limited")
        .unwrap();
    assert_eq!(channel["probe_models"], json!(["B"]));
    check_access(app, "limited", 0, &["B"]).await?;
    site.keyless_lookups.store(0, Ordering::SeqCst);
    for body in [json!({}), json!({"model":"B"})] {
        let report = diagnostics::manual(app, Some("limited".into()), None, &body).await?;
        assert_eq!(report["ok"], true, "{report}");
        assert_eq!(report["model"], "B");
        assert_eq!(report["identity"], "session");
        // One lookup at selection and another to validate the dispatched result.
        assert_eq!(site.keyless_lookups.swap(0, Ordering::SeqCst), 2);
    }
    let result = batch_result(app, "limited").await?;
    assert_eq!(result["ok"], true, "{result}");
    assert_eq!(result["model"], "B");
    assert_eq!(site.keyless_lookups.swap(0, Ordering::SeqCst), 2);

    let sent = hits.load(Ordering::SeqCst);
    let body = json!({"model":"A"});
    let rejected = diagnostics::manual(app, Some("limited".into()), None, &body).await;
    assert_eq!(rejected.unwrap_err().0, StatusCode::SERVICE_UNAVAILABLE);
    assert_eq!(site.keyless_lookups.swap(0, Ordering::SeqCst), 1);
    *site.injected.lock().unwrap() = Some(vec![]);
    assert_no_route(app, "limited", "A").await;
    assert_eq!(site.keyless_lookups.swap(0, Ordering::SeqCst), 2);
    let skipped = batch_result(app, "limited").await?;
    assert_eq!(skipped["skipped"], true, "{skipped}");
    assert_eq!(site.keyless_lookups.swap(0, Ordering::SeqCst), 1);
    assert_eq!(hits.load(Ordering::SeqCst), sent);

    let explicit = diagnostics::manual(app, None, Some(2), &body).await?;
    assert_eq!(explicit["ok"], true, "{explicit}");
    assert_eq!(explicit["model"], "A");
    assert_eq!(site.keyless_lookups.load(Ordering::SeqCst), 0);
    *site.injected.lock().unwrap() = None;
    let stock = diagnostics::manual(app, Some("limited".into()), None, &json!({})).await?;
    assert_eq!(stock["ok"], true, "{stock}");
    assert_eq!(stock["model"], "A");
    assert_eq!(stock["identity"], "stored");
    assert_eq!(site.keyless_lookups.load(Ordering::SeqCst), 2);
    Ok(())
}

async fn check_offline_access(app: &App, site: &Legacy) -> Result<()> {
    app.db
        .run(|c| {
            c.execute("UPDATE accounts SET group_ids='[57]' WHERE id=2", [])?;
            db::put_setting(c, "disabled_channels", &json!(["limited"]))
        })
        .await?;
    // A keyless adapter can supply an unassigned account even though the
    // inventory for this channel belongs to the API user's group.
    let session = json!({"id":5,"identity":"session","group_ids":[]});
    for (source, group) in [
        (Some(vec![session]), Some(0)),
        (Some(vec![]), None),
        (None, Some(57)),
    ] {
        *site.injected.lock().unwrap() = source;
        let expected: &[&str] = if group.is_some() { &["A", "B"] } else { &[] };
        check_access(app, "limited", group.unwrap_or(0), expected).await?;
        app.db
            .run(move |c| {
                let catalog = crate::catalog::inventory(c, 57, true)?;
                let model = catalog["models"]
                    .as_array()
                    .unwrap()
                    .iter()
                    .find(|row| row["model"] == "B")
                    .unwrap();
                assert_eq!(model["state"], "offline");
                let stock = group == Some(57);
                let groups = if stock { json!([57]) } else { json!([]) };
                assert_eq!(model["allowed_groups"], groups);
                let mut cx = pool_request("POST", json!({"rule":{
                    "model_pattern":"B","group_id":57,"billing_mode":"per_request","per_request_price":1
                }}));
                cx.path = "/api/admin/pricing/preview".into();
                let preview = crate::pricing::handle(c, &cx, 1, &["preview"])?;
                let impacts = preview["impacts"].as_array().unwrap();
                assert_eq!(impacts.len(), usize::from(stock));
                Ok(())
            })
            .await?;
        assert_eq!(
            shared_request(app, "/v1/models", "").await?["data"],
            json!([])
        );
    }
    app.db
        .run(|c| {
            c.execute("UPDATE accounts SET group_ids='[]' WHERE id=2", [])?;
            db::put_setting(c, "disabled_channels", &json!([]))
        })
        .await
}

async fn check_inventory_endpoint(app: &App, site: &Legacy, hits: &AtomicUsize) -> Result<()> {
    let stock = || {
        app.db.run(|c| {
            Ok((
                db::one(c, "SELECT * FROM accounts WHERE id=2", [])?,
                db::rows(c, "SELECT * FROM pool_test_results WHERE account_id=2", [])?,
                db::scalar(
                    c,
                    "SELECT count(*) FROM model_status WHERE channel='limited'",
                    [],
                )?,
            ))
        })
    };
    let before = stock().await?;
    let sent = hits.load(Ordering::SeqCst);
    // The mount itself is unchanged. A new routing weight selects another transport.
    let body = json!({"prompt":"switch-transport"});
    let result = diagnostics::manual(app, Some("limited".into()), None, &body).await;
    assert_eq!(result.unwrap_err().0, StatusCode::CONFLICT);
    assert_eq!(stock().await?, before);

    // The new transport is stable but the adapter changes its URL during dispatch.
    site.redirect_next.store(true, Ordering::SeqCst);
    let result = diagnostics::manual(app, None, Some(2), &json!({})).await;
    assert_eq!(result.unwrap_err().0, StatusCode::CONFLICT);
    assert!(site.redirected.swap(false, Ordering::SeqCst));
    assert_eq!(stock().await?, before);

    site.redirect_next.store(true, Ordering::SeqCst);
    let body = json!({"prompt":"ping","max_tokens":32});
    crate::gateway::probe(app, "limited".into(), "A".into(), &body).await?;
    assert!(site.redirected.swap(false, Ordering::SeqCst));
    assert_eq!(stock().await?, before);
    assert_eq!(hits.load(Ordering::SeqCst), sent + 3);
    Ok(())
}

async fn check_gpt_contribution(app: &App, site: &Legacy, hits: &AtomicUsize) -> Result<()> {
    *site.gpt_models.lock().unwrap() = Some(json!(["A", "B"]));
    let sent = hits.load(Ordering::SeqCst);
    let mut meta = json!({
        "shared_by":9,"shared_models":["A"],"pool_gpt_manifest":{"models":["A","B"]}
    });
    let inject = |meta: &Value| {
        *site.injected.lock().unwrap() = Some(vec![json!({
            "id":6,"identity":"native","api_key":"mock-gpt","group_ids":[],
            "routing_meta":meta.to_string()
        })]);
    };
    inject(&meta);
    let report = app.db.run(crate::channels::list).await?;
    let gpt = report["channels"]
        .as_array()
        .unwrap()
        .iter()
        .find(|row| row["name"] == "gpt")
        .unwrap();
    assert_eq!(gpt["probe_models"], json!([]));
    check_access(app, "gpt", 0, &[]).await?;
    assert_no_route(app, "gpt", "A").await;
    for model in ["A", "B"] {
        let mut cx = Call {
            method: "POST".into(),
            path: "/v1/chat/completions".into(),
            q: Default::default(),
            headers: Default::default(),
            ip: "127.0.0.1".parse().unwrap(),
            body: json!({"model":model,"messages":[{"role":"user","content":"ping"}]}),
            models: vec![],
            session_uid: None,
            audio: None,
            image_edit: None,
            upstream_ws: None,
        };
        cx.headers.insert(
            "authorization",
            format!("Bearer {}", app.cfg.api_key).parse().unwrap(),
        );
        let result = crate::gateway::handle(app, cx).await;
        assert_eq!(result.unwrap_err().0, StatusCode::SERVICE_UNAVAILABLE);
    }
    assert_eq!(hits.load(Ordering::SeqCst), sent);
    meta.as_object_mut().unwrap().remove("shared_by");
    inject(&meta);
    check_access(app, "gpt", 0, &["A", "B"]).await?;
    let report = diagnostics::manual(app, Some("gpt".into()), None, &json!({})).await?;
    assert_eq!(report["ok"], true, "{report}");
    assert_eq!(report["model"], "A");
    assert_eq!(hits.load(Ordering::SeqCst), sent + 1);
    Ok(())
}

async fn check_gpt_probe_ranking(app: &App, site: &Legacy, hits: &AtomicUsize) -> Result<()> {
    let sent = hits.load(Ordering::SeqCst);
    let models = (0..500).map(|i| format!("m{i}")).collect::<Vec<_>>();
    *site.gpt_models.lock().unwrap() = Some(json!(models));
    let limited = json!({"id":16, "identity":"limited", "quota_limit":1,
        "routing_meta":json!({"pool_gpt_manifest":{"models":models}}).to_string()});
    *site.injected.lock().unwrap() = Some(vec![limited]);
    app.db.run(|c| {
        c.execute(
            r#"INSERT INTO usage_logs(user_id,channel,model,created_at,account_cost,pricing_snapshot)
               VALUES(1,'gpt','m0',unixepoch(),1,'{"injected_account_id":"16"}')"#, [])
    }).await?;
    // Each selection resolves the transport once, not once per model.
    site.gpt_lookups.store(0, Ordering::SeqCst);
    let result = diagnostics::manual(app, Some("gpt".into()), None, &json!({})).await;
    assert_eq!(result.unwrap_err().0, StatusCode::BAD_REQUEST);
    assert_eq!(site.gpt_lookups.load(Ordering::SeqCst), 1);
    assert_eq!(hits.load(Ordering::SeqCst), sent);

    *site.gpt_models.lock().unwrap() = Some(json!(["A", "B"]));
    let key = |id: i64, model: &str| {
        json!({"id":id, "identity":model, "base_rpm":1,"api_key":"mock-gpt",
        "routing_meta":json!({"pool_gpt_manifest":{"models":[model]},
            "gpt_settings":{"model_mapping":{(model):"mapped-a"}}}).to_string()})
    };
    *site.injected.lock().unwrap() = Some(vec![key(17, "B"), key(6, "A")]);
    let report = diagnostics::manual(app, Some("gpt".into()), None, &json!({})).await?;
    assert_eq!(report["model"], "A");
    assert_eq!(report["ok"], true, "{report}");
    let busy = diagnostics::manual(app, Some("gpt".into()), None, &json!({})).await;
    assert_eq!(busy.unwrap_err().0, StatusCode::TOO_MANY_REQUESTS);
    assert_eq!(hits.load(Ordering::SeqCst), sent + 1);
    Ok(())
}

async fn check_gpt_inventory_target(app: &App, site: &Legacy) -> Result<()> {
    *site.injected.lock().unwrap() = None;
    app.db.run(|c| {
        c.execute(
            r#"INSERT INTO accounts(id,channel,identity,secret,status,meta)
               VALUES(6,'gpt','native','{"api_key":"mock-gpt","native":"fixture"}','active',
                   '{"pool_gpt_manifest":{"models":["A"]},"gpt_settings":{"model_mapping":{"A":"mapped-a"}}}')"#,
            [],
        )
    }).await?;
    let body = json!({"model":"A"});
    let report = diagnostics::manual(app, Some("gpt".into()), None, &body).await?;
    assert_eq!(report["ok"], true, "{report}");
    let body = json!({"model":"A","prompt":"remap-gpt"});
    let result = diagnostics::manual(app, Some("gpt".into()), None, &body).await;
    assert_eq!(result.unwrap_err().0, StatusCode::CONFLICT);
    let status = app
        .db
        .run(|c| db::one(c, "SELECT status,last_error FROM accounts WHERE id=6", []))
        .await?;
    assert_eq!(status, json!({"status":"active","last_error":""}));
    Ok(())
}

async fn check_probe_plan(app: &App, stored: i64, probes: Value) -> Result<()> {
    let worker = app.clone();
    app.db
        .run(move |c| {
            let cx = Call {
                method: "GET".into(),
                path: "/api/admin/pool".into(),
                q: [("view".into(), "dashboard".into())].into(),
                headers: Default::default(),
                ip: "127.0.0.1".parse().unwrap(),
                body: Value::Null,
                models: vec![],
                session_uid: None,
                audio: None,
                image_edit: None,
                upstream_ws: None,
            };
            let direct = crate::channels::list(c)?;
            let dashboard = crate::pool::handle(&worker, c, &cx, &[], 1)?;
            for report in [&direct, &dashboard["channel_report"]] {
                let channels = report["channels"].as_array().unwrap();
                let row = channels
                    .iter()
                    .find(|row| row["name"] == "injected")
                    .unwrap();
                assert_eq!(row["pool"]["available"], stored);
                assert_eq!(
                    row["available_models"],
                    if stored == 0 {
                        json!([])
                    } else {
                        json!(["local", "second"])
                    }
                );
                assert_eq!(row["probe_models"], probes);
                assert!(!row.to_string().contains("mock-injected"));
                let limited = channels
                    .iter()
                    .find(|row| row["name"] == "limited")
                    .unwrap();
                assert!(limited.get("probe_models").is_none());
            }
            Ok(())
        })
        .await
}

async fn check_injected_inventory(app: &App, site: &Legacy, hits: &AtomicUsize) -> Result<()> {
    // An injected ID can match a stored record in every credential field.
    // Even a failed probe must leave that record and its test history alone.
    *site.injected.lock().unwrap() = Some(vec![json!({
        "id":3, "identity":"same", "api_key":"mock-injected", "model_routes":{"second":"second"},
        "quota_limit":1
    })]);
    // Neither the matching stored ID nor other injected credentials spend this quota.
    app.db.run(|c| {
        c.execute_batch(
            r#"INSERT INTO usage_logs(user_id,channel,model,created_at,upstream_account_id,account_cost,pricing_snapshot)
               VALUES(1,'injected','second',unixepoch(),3,1,'{}'),
                     (1,'other','second',unixepoch(),NULL,1,'{"injected_account_id":"3"}'),
                     (1,'injected','second',unixepoch(),NULL,1,'{"injected_account_id":"4"}')"#,
        )
    }).await?;
    check_probe_plan(app, 1, json!(["second"])).await?;
    for body in [json!({}), json!({"model":"second"})] {
        let report = diagnostics::manual(app, Some("injected".into()), None, &body).await?;
        assert_eq!(report["model"], "second");
        assert_eq!(report["identity"], "same");
        assert_eq!(report["ok"], false);
        assert_eq!(report["error_code"], 403);
        app.db
            .run(|c| {
                let row = db::one(
                    c,
                    "SELECT status,last_check,last_error FROM accounts WHERE id=3",
                    [],
                )?;
                assert_eq!(
                    row,
                    json!({"status":"unchecked","last_check":0,"last_error":""})
                );
                let history = db::rows(
                    c,
                    "SELECT created_at,model,result FROM pool_test_results WHERE account_id=3",
                    [],
                )?;
                assert_eq!(
                    history,
                    vec![json!({"created_at":100,"model":"local","result":r#"{"ok":true}"#})]
                );
                Ok(())
            })
            .await?;
    }
    assert_eq!(hits.load(Ordering::SeqCst), 6);

    app.db.run(|c| {
        c.execute(
            r#"INSERT INTO usage_logs(user_id,channel,model,created_at,upstream_account_id,account_cost,pricing_snapshot)
               VALUES(1,'injected','second',unixepoch(),NULL,1,'{"injected_account_id":"3"}')"#,
            [],
        )
    }).await?;
    check_probe_plan(app, 1, json!([])).await?;
    assert_no_route(app, "injected", "second").await;
    assert_eq!(hits.load(Ordering::SeqCst), 6);

    // Some([]) is authoritative even with a usable credential still in SQLite.
    *site.injected.lock().unwrap() = Some(vec![]);
    check_probe_plan(app, 1, json!([])).await?;
    assert_no_route(app, "injected", "local").await;
    assert_eq!(hits.load(Ordering::SeqCst), 6);
    Ok(())
}

async fn assert_no_route(app: &App, channel: &str, model: &str) {
    for (body, status) in [
        (json!({}), StatusCode::BAD_REQUEST),
        (json!({"model":model}), StatusCode::SERVICE_UNAVAILABLE),
    ] {
        let result = diagnostics::manual(app, Some(channel.into()), None, &body).await;
        assert_eq!(result.unwrap_err().0, status, "{channel} {body}");
    }
}

async fn set_provider_enabled(database: &db::Db, enabled: bool) -> Result<()> {
    database.run(move |c| set_probe_provider(c, enabled)).await
}

async fn check_transport_provider(app: &App, site: &Legacy, hits: &AtomicUsize) -> Result<()> {
    let sent = hits.load(Ordering::SeqCst);
    set_provider_enabled(&app.db, false).await?;
    for plugin in ["mp-missing", PROBE_PROVIDER.as_str()] {
        *site.plugin_transport.lock().unwrap() = Some(plugin);
        let report = app.db.run(crate::channels::list).await?;
        let row = report["channels"]
            .as_array()
            .unwrap()
            .iter()
            .find(|row| row["name"] == "injected")
            .unwrap();
        assert_eq!(row["type"], "openai");
        assert_eq!(row["plugin_blocked"], true);
        assert_eq!(row["disabled"], true);
        assert!(row.get("probe_models").is_none());
        for (name, id) in [(Some("injected".into()), None), (None, Some(2))] {
            let error = diagnostics::manual(app, name, id, &json!({}))
                .await
                .unwrap_err();
            assert_eq!(error.0, StatusCode::BAD_REQUEST);
            assert_eq!(error.1, "渠道插件未启用");
        }
        let batch = diagnostics::health_check_all(app).await?;
        assert_eq!(batch["skipped"], 2, "{batch}");
        app.db
            .run(|c| {
                assert!(crate::monitor::target(c, "injected", "local")?.is_none());
                Ok(())
            })
            .await?;
    }
    set_provider_enabled(&app.db, true).await?;
    check_probe_plan(app, 1, json!(["local", "second"])).await?;
    *site.plugin_transport.lock().unwrap() = Some("anthropic-messages");
    check_probe_plan(app, 1, json!(["local", "second"])).await?;
    assert_eq!(hits.load(Ordering::SeqCst), sent);
    *site.plugin_transport.lock().unwrap() = None;
    Ok(())
}

async fn check_provider_disabled_during_probe(app: &App, site: &Legacy) -> Result<()> {
    // Reuse the stored account after its one-RPM test. Both mounts still send via site-legacy.
    app.db
        .run(|c| c.execute("UPDATE accounts SET base_rpm=0 WHERE id=2", []))
        .await?;
    site.provider.store(true, Ordering::SeqCst);
    let body = json!({"prompt":"disable-provider"});
    for name in ["injected", "limited"] {
        set_provider_enabled(&app.db, true).await?;
        let result = diagnostics::manual(app, Some(name.into()), None, &body).await;
        assert_eq!(result.unwrap_err().0, StatusCode::CONFLICT, "{name}");
    }
    site.provider.store(false, Ordering::SeqCst);
    Ok(())
}

async fn check_injected_replacements(
    app: &App,
    site: &Legacy,
    replacement: &Mutex<Option<Vec<Value>>>,
) -> Result<()> {
    // The HTTP handler swaps only accounts(), leaving the mount unchanged.
    let changed = |field: &str, value: Value| {
        let mut account = runtime_key();
        account[field] = value;
        Some(vec![account])
    };
    let body = json!({"prompt":"replace","max_tokens":32});
    for next in [
        None,
        Some(vec![]),
        Some(vec![
            json!({"id":1,"identity":"runtime","api_key":"mock-injected"}),
            json!({"id":"0","identity":"runtime","api_key":"mock-injected"}),
            json!({"identity":"runtime","api_key":"mock-injected"}),
        ]),
        changed("identity", json!("other")),
        changed("api_key", json!("mock-rotated")),
        changed("model_routes", json!({"second":"second"})),
    ] {
        *site.injected.lock().unwrap() = Some(vec![runtime_key()]);
        *replacement.lock().unwrap() = next;
        let result = diagnostics::manual(app, Some("injected".into()), None, &body).await;
        assert_eq!(result.unwrap_err().0, StatusCode::CONFLICT);
    }

    // The matching credential can move among duplicate IDs. Its current
    // quota is exhausted by the earlier fixture, but the probe already ran.
    let mut key = json!({"id":3,"identity":"same","api_key":"mock-injected"});
    *site.injected.lock().unwrap() = Some(vec![key.clone()]);
    key["quota_limit"] = json!(1);
    let mut other = key.clone();
    other["api_key"] = json!("mock-other");
    *replacement.lock().unwrap() = Some(vec![other, key]);
    let mut second = body.clone();
    second["model"] = json!("second");
    let report = diagnostics::manual(app, Some("injected".into()), None, &second).await?;
    assert_eq!(report["error_code"], 403);

    app.db
        .run(|c| db::put_setting(c, "published_site", &json!({"features":{"probes":true}})))
        .await?;
    for (next, expected) in [
        (changed("api_key", json!("mock-new")), 0),
        (Some(vec![contributed_key()]), 0),
        (Some(vec![runtime_key()]), 1),
    ] {
        *site.injected.lock().unwrap() = Some(vec![runtime_key()]);
        *replacement.lock().unwrap() = next;
        crate::gateway::probe(app, "injected".into(), "local".into(), &body).await?;
        let count = app
            .db
            .run(|c| db::scalar(c, "SELECT count(*) FROM model_status", []))
            .await?;
        assert_eq!(count, expected);
    }
    Ok(())
}

fn contributed_key() -> Value {
    let mut key = runtime_key();
    key["routing_meta"] = json!({"shared_by":1,"shared_models":["local"]});
    key
}

async fn check_inventory_replacements(
    app: &App,
    site: &Legacy,
    replacement: &Mutex<Option<Vec<Value>>>,
    hits: &AtomicUsize,
) -> Result<()> {
    app.db
        .run(|c| {
            c.execute(
                "UPDATE accounts SET status='active',priority=1 WHERE id=3",
                [],
            )
        })
        .await?;
    let stock = || {
        app.db.run(|c| {
            Ok((
                db::one(c, "SELECT * FROM accounts WHERE id=3", [])?,
                db::rows(c, "SELECT * FROM pool_test_results WHERE account_id=3", [])?,
            ))
        })
    };
    let before = stock().await?;
    *site.injected.lock().unwrap() = None;
    *replacement.lock().unwrap() = Some(vec![]);
    let body = json!({"prompt":"replace","model":"second","max_tokens":32});
    let result = diagnostics::manual(app, Some("injected".into()), None, &body).await;
    assert_eq!(result.unwrap_err().0, StatusCode::CONFLICT);
    assert_eq!(stock().await?, before);

    // An explicit inventory test bypasses the now empty injected list.
    let report = diagnostics::manual(app, None, Some(3), &json!({"model":"local"})).await?;
    assert_eq!(report["ok"], true);
    assert_eq!(report["account_id"], 3);
    assert_eq!(stock().await?.1.len(), before.1.len() + 1);

    // Even a matching injected credential has a different source.
    *site.injected.lock().unwrap() = None;
    *replacement.lock().unwrap() = Some(vec![json!({
        "id":3,"identity":"same","api_key":"mock-injected"
    })]);
    crate::gateway::probe(app, "injected".into(), "second".into(), &body).await?;
    let samples = app
        .db
        .run(|c| {
            db::scalar(
                c,
                "SELECT count(*) FROM model_status WHERE model='second'",
                [],
            )
        })
        .await?;
    assert_eq!(samples, 0);

    // A verified contribution can be tested by the admin, but monitoring
    // cannot send it an upstream request.
    *site.injected.lock().unwrap() = Some(vec![contributed_key()]);
    let report = diagnostics::manual(
        app,
        Some("injected".into()),
        None,
        &json!({"model":"local"}),
    )
    .await?;
    assert_eq!(report["ok"], true);
    let sent = hits.load(Ordering::SeqCst);
    crate::gateway::probe(app, "injected".into(), "local".into(), &body).await?;
    assert_eq!(hits.load(Ordering::SeqCst), sent);
    let sample = app
        .db
        .run(|c| {
            db::one(
                c,
                "SELECT ok,error FROM model_status WHERE model='local' ORDER BY id DESC LIMIT 1",
                [],
            )
        })
        .await?;
    assert_eq!(sample, json!({"ok":-1,"error":"暂无可用账号"}));
    *site.injected.lock().unwrap() = Some(vec![runtime_key()]);
    Ok(())
}

async fn check_unmounted_probe(app: &App) -> Result<()> {
    let stock = || {
        app.db.run(|c| {
            Ok((
                db::rows(c, "SELECT * FROM accounts ORDER BY id", [])?,
                db::rows(c, "SELECT * FROM pool_test_results ORDER BY id", [])?,
            ))
        })
    };
    let before = stock().await?;
    // The mock removes the mount in SQLite before returning HTTP 200.
    let body = json!({"prompt":"unmount"});
    let result = diagnostics::manual(app, Some("injected".into()), None, &body).await;
    assert_eq!(result.unwrap_err().0, StatusCode::CONFLICT);
    assert_eq!(stock().await?, before);
    Ok(())
}

async fn check_access(app: &App, channel: &str, group: i64, models: &[&str]) -> Result<()> {
    let (_, access) = app.db.run(crate::pool::ModelAccess::snapshot).await?;
    for id in [0, 57, 58] {
        for model in ["A", "B"] {
            assert_eq!(
                access.allows(&json!({"id":id}), channel, model),
                id == group && models.contains(&model),
                "{channel} {id} {model}"
            );
        }
    }
    Ok(())
}

async fn shared_request(app: &App, path: &str, model: &str) -> Result<Value> {
    let mut cx = Call {
        method: if model.is_empty() { "GET" } else { "POST" }.into(),
        path: path.into(),
        q: Default::default(),
        headers: Default::default(),
        ip: "127.0.0.1".parse().unwrap(),
        body: json!({"model":model,"messages":[{"role":"user","content":"ping"}],"max_tokens":32}),
        models: vec![],
        session_uid: None,
        audio: None,
        image_edit: None,
        upstream_ws: None,
    };
    cx.headers
        .insert("authorization", "Bearer sk-mock-catalog".parse().unwrap());
    let response = crate::gateway::handle(app, cx).await?;
    assert_eq!(response.status(), StatusCode::OK);
    let bytes = axum::body::to_bytes(response.into_body(), 1024 * 1024)
        .await
        .unwrap();
    Ok(serde_json::from_slice(&bytes).unwrap())
}

async fn check_shared_access(app: &App, site: &Legacy, hits: &AtomicUsize) -> Result<()> {
    app.db
        .run(|c| {
            c.execute_batch(
                "INSERT INTO groups(id,name,billing_policy,key_access) VALUES(57,'catalog','free','public');
                 INSERT INTO users(id,email,password_hash,aff_code,group_id)
                    VALUES(57,'catalog@example.org','mock','mockcatalog',57);
                 INSERT INTO api_keys(user_id,key,route_group_id) VALUES(57,'sk-mock-catalog',57);
                 INSERT INTO model_pricing(model_pattern,group_id,billing_mode)
                    VALUES('A',57,'free'),('B',57,'free');
                 UPDATE accounts SET group_ids='[57]' WHERE id=4",
            )
        })
        .await?;
    let injected = json!({
        "id":7, "identity":"injected-donor", "group_ids":"[57]", "api_key":"mock-shared",
        "model_routes":{"A":"verified-a","B":"channel-b"},
        "routing_meta":{"shared_models":["A"]}
    });
    let legacy = json!({
        "id":8, "identity":"legacy-donor", "group_ids":"[57]", "api_key":"mock-shared",
        "routing_meta":{"shared_by":9,"verified_models":["channel-a"]}
    });
    for (defaults, source, ready) in [
        (None, Some(vec![injected]), Some("A")),
        // The donor inherited the channel mapping. Only an empty array
        // removes A, and the explicitly bound inventory B stays available.
        (None, Some(vec![legacy.clone()]), Some("A")),
        (Some(Value::Null), Some(vec![legacy.clone()]), Some("A")),
        (Some(json!([])), Some(vec![legacy]), None),
        (None, Some(vec![]), None),
        (None, None, Some("B")),
    ] {
        let overrides = source.is_some();
        *site.shared_defaults.lock().unwrap() = defaults;
        *site.injected.lock().unwrap() = source;
        let expected: Vec<_> = ready.into_iter().collect();
        check_access(app, "shared", 57, &expected).await?;
        let report = app.db.run(crate::channels::list).await?;
        let row = report["channels"]
            .as_array()
            .unwrap()
            .iter()
            .find(|row| row["name"] == "shared")
            .unwrap();
        assert_eq!(row["pool"]["available"], 1);
        assert_eq!(row["available_models"], json!(["B"]));
        assert_eq!(
            row.get("probe_models"),
            overrides.then(|| json!(expected)).as_ref()
        );
        let sent = hits.load(Ordering::SeqCst);
        let models = shared_request(app, "/v1/models", "").await?;
        let ids: Vec<_> = models["data"]
            .as_array()
            .unwrap()
            .iter()
            .map(|row| row["id"].as_str().unwrap())
            .collect();
        assert_eq!(ids, expected);
        for model in ["A", "B"] {
            let count = shared_request(app, "/v1/messages/count_tokens", model).await;
            let chat = shared_request(app, "/v1/chat/completions", model).await;
            if ready == Some(model) {
                assert!(count?["input_tokens"].as_i64().unwrap() > 0);
                assert_eq!(chat?["choices"][0]["message"]["content"], "ok");
            } else {
                assert_eq!(count.unwrap_err().0, StatusCode::FORBIDDEN);
                assert_eq!(chat.unwrap_err().0, StatusCode::SERVICE_UNAVAILABLE);
            }
        }
        let probe = diagnostics::manual(app, Some("shared".into()), None, &json!({})).await;
        if let Some(model) = ready {
            let probe = probe?;
            assert_eq!(probe["ok"], true, "{probe}");
            assert_eq!(probe["model"], model);
            assert_eq!(hits.load(Ordering::SeqCst), sent + 2);
        } else {
            assert_eq!(probe.unwrap_err().0, StatusCode::BAD_REQUEST);
            assert_eq!(hits.load(Ordering::SeqCst), sent);
        }
        if overrides {
            let result = batch_result(app, "shared").await?;
            if let Some(model) = ready {
                assert_eq!(result["ok"], true, "{result}");
                assert_eq!(result["model"], model);
            } else {
                assert_eq!(result["skipped"], true, "{result}");
            }
        }
    }
    Ok(())
}

async fn check_shared_inventory(app: &App, ready: bool) -> Result<()> {
    let models: &[&str] = if ready { &["B"] } else { &[] };
    check_access(app, "shared", 0, models).await?;
    check_stored_inventory(app, "shared", 4, models).await
}

fn pool_request(method: &str, body: Value) -> Call {
    Call {
        method: method.into(),
        path: "/api/admin/pool".into(),
        q: Default::default(),
        headers: Default::default(),
        ip: "127.0.0.1".parse().unwrap(),
        body,
        models: vec![],
        session_uid: None,
        audio: None,
        image_edit: None,
        upstream_ws: None,
    }
}

async fn check_stored_inventory(
    app: &App,
    channel: &'static str,
    aid: i64,
    models: &'static [&'static str],
) -> Result<()> {
    let worker = app.clone();
    let ready = !models.is_empty();
    app.db
        .run(move |c| {
            assert_eq!(
                db::scalar(c, "SELECT count(*) FROM channels WHERE name=?", [channel])?,
                0
            );
            let mut cx = pool_request("GET", Value::Null);
            cx.q = [
                ("view".into(), "dashboard".into()),
                ("channel".into(), channel.into()),
                ("schedulable".into(), "true".into()),
            ]
            .into();
            let direct = crate::channels::list(c)?;
            let dashboard = crate::pool::handle(&worker, c, &cx, &[], 1)?;
            assert_eq!(dashboard["total"], i64::from(ready));
            assert_eq!(
                dashboard["summary"]["totals"]["schedulable"],
                i64::from(ready)
            );
            for report in [&direct, &dashboard["channel_report"]] {
                let row = report["channels"]
                    .as_array()
                    .unwrap()
                    .iter()
                    .find(|row| row["name"] == channel)
                    .unwrap();
                assert_eq!(row["pool"]["available"], i64::from(ready));
                assert_eq!(row["available_models"], json!(models));
                assert!(row.get("probe_models").is_none());
            }
            cx.q.insert("view".into(), "page".into());
            let page = crate::pool::handle(&worker, c, &cx, &[], 1)?;
            assert_eq!(page["total"], i64::from(ready));
            assert_eq!(page["summary"]["totals"]["schedulable"], i64::from(ready));
            cx.q.remove("schedulable");
            let summary = crate::pool::handle(&worker, c, &cx, &["summary"], 1)?;
            assert_eq!(summary["totals"]["schedulable"], i64::from(ready));
            cx.q.clear();
            let detail = crate::pool::handle(&worker, c, &cx, &["accounts", &aid.to_string()], 1)?;
            assert_eq!(detail["account"]["schedulable"], ready);
            let account = &detail["account"];
            assert_eq!(
                account.get("test_models").unwrap_or(&account["models"]),
                &json!(models)
            );
            let catalog = crate::pool::handle(
                &worker,
                c,
                &cx,
                &["accounts", &aid.to_string(), "models"],
                1,
            )?;
            let choices: Vec<_> = catalog["models"]
                .as_array()
                .unwrap()
                .iter()
                .map(|m| m["id"].as_str().unwrap())
                .collect();
            assert_eq!(choices, models);
            if channel == "limited" {
                let (_, access) = crate::pool::ModelAccess::snapshot(c)?;
                assert!(!access.allows(&json!({"id":0}), channel, "gone"));
            }
            cx.method = "POST".into();
            cx.body = json!({"filters":{"channel":channel,"schedulable":true},"ids_only":true});
            let preview = crate::pool::handle(&worker, c, &cx, &["preview"], 1)?;
            assert_eq!(preview["ids"], if ready { json!([aid]) } else { json!([]) });
            Ok(())
        })
        .await
}

async fn check_shared_probe(app: &App, site: &Legacy) -> Result<()> {
    // A has a matching route but was never verified. B has its own verified target.
    app.db
        .run(|c| {
            c.execute(
                r#"INSERT INTO accounts(id,channel,identity,secret,status,account_type,meta)
                   VALUES(4,'shared','donor','{"api_key":"mock-shared"}','active','apikey',?)"#,
                [json!({
                    "shared_key":1, "shared_by":1, "shared_models":["B"],
                    "model_routes":{"A":"channel-a","B":"verified-b"}
                })
                .to_string()],
            )
        })
        .await?;
    site.shared.store(true, Ordering::SeqCst);
    check_shared_inventory(app, true).await?;
    assert_shared_target(app, json!({})).await
}

async fn assert_shared_target(app: &App, body: Value) -> Result<()> {
    let report = diagnostics::manual(app, Some("shared".into()), None, &body).await?;
    assert_eq!(report["model"], "B");
    assert_eq!(report["identity"], "donor");
    assert_eq!(report["ok"], true, "{report}");
    assert_eq!(report["reply"], "ok");
    Ok(())
}

async fn check_legacy_verified_models(app: &App, hits: &AtomicUsize) -> Result<()> {
    let verify = |target: &'static str| {
        app.db.run(move |c| {
            let patch = json!({"shared_models":null,"verified_models":[target]});
            c.execute(
                "UPDATE accounts SET meta=json_patch(meta,?) WHERE id=4",
                [patch.to_string()],
            )
        })
    };
    // Legacy verification names the upstream target, not the channel's default.
    verify("channel-b").await?;
    check_shared_inventory(app, false).await?;
    assert_no_route(app, "shared", "B").await;
    assert_eq!(hits.load(Ordering::SeqCst), 24);
    verify("verified-b").await?;
    check_shared_inventory(app, true).await?;
    assert_shared_target(app, json!({})).await?;
    assert_shared_target(app, json!({"model":"B"})).await
}

async fn check_injected_shared_target(
    app: &App,
    site: &Legacy,
    replacement: &Mutex<Option<Vec<Value>>>,
) -> Result<()> {
    let donor = json!({
        "id":4,"identity":"donor","api_key":"mock-shared",
        "model_routes":{"B":"verified-b"},"routing_meta":{"shared_models":["B"]}
    });
    let mut remapped = donor.clone();
    remapped["model_routes"]["B"] = json!("new-target");
    let mut unverified = donor.clone();
    unverified["routing_meta"]["shared_models"] = json!(["A"]);
    for next in [remapped, unverified] {
        *site.injected.lock().unwrap() = Some(vec![donor.clone()]);
        *replacement.lock().unwrap() = Some(vec![next]);
        let body = json!({"prompt":"replace","model":"B"});
        let result = diagnostics::manual(app, Some("shared".into()), None, &body).await;
        assert_eq!(result.unwrap_err().0, StatusCode::CONFLICT);
    }
    Ok(())
}
