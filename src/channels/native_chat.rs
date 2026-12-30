//! Chat protocols configured directly on an ordinary, Key-backed channel.
use super::*;

pub(crate) fn supports(typ: &str) -> bool {
    matches!(typ, "anthropic-messages" | "gemini")
}

// Previously a provider switch could hide otherwise online channels. Transfer
// that decision once, leaving explicit channel switches and history intact.
pub(crate) fn upgrade_native_messages(tx: &Connection) -> Result<()> {
    if tx.execute(
        "INSERT INTO settings(key,value) VALUES('native_messages_cutover','true') ON CONFLICT(key) DO NOTHING",
        [],
    )? == 0 {
        return Ok(());
    }
    let names = rows(
        tx,
        "SELECT name FROM channels WHERE type='anthropic-messages'",
        [],
    )?;
    if names.is_empty() {
        return Ok(());
    }
    let state = market::provider_state(tx, "anthropic-messages")?;
    if state["version"] == "1.0.0"
        && state["enabled"] == true
        && market::lifecycle::plugin_enabled(tx, "anthropic-messages")?
    {
        return Ok(());
    }
    let mut disabled =
        crate::api_fields::list_values(&setting(tx, "disabled_channels", json!([]))?)?;
    for row in names {
        let name = required(&row, "name")?.to_owned();
        if !disabled.contains(&name) {
            disabled.push(name);
        }
    }
    put_setting(tx, "disabled_channels", &json!(disabled))
}

pub(super) fn address(typ: &str, raw: &str) -> Result<String> {
    let raw = raw.trim_end_matches('/');
    let url = outbound::base(raw)?;
    if !supports(typ) {
        return Ok(raw.to_owned());
    }
    if url.scheme() != "https" || url.port() == Some(0) {
        return Err(Error::bad("请使用 HTTPS 上游地址"));
    }
    Ok(if url.path() == "/" {
        let version = if typ == "gemini" { "v1beta" } else { "v1" };
        format!("{raw}/{version}")
    } else {
        raw.to_owned()
    })
}

pub(crate) fn gemini_model(model: &str) -> Result<&str> {
    let id = model.strip_prefix("models/").unwrap_or(model);
    if !valid_model(id) || matches!(id, "." | "..") || id.contains(['/', '\\', '?', '#', ':', '%'])
    {
        return Err(Error::bad("请填写 Gemini 上游模型 ID，如 gemini-2.5-flash"));
    }
    Ok(id)
}

pub(super) fn check_headers(extra: &Value) -> Result<()> {
    if extra.as_object().is_some_and(|headers| {
        headers.keys().any(|k| {
            matches!(
                k.to_ascii_lowercase().as_str(),
                "x-api-key" | "anthropic-version" | "x-goog-api-key"
            )
        })
    }) {
        return Err(Error::bad("不能覆盖上游的 API Key 或版本请求头"));
    }
    Ok(())
}

pub(crate) fn with_native_headers(
    request: reqwest::RequestBuilder,
    extra: &Value,
) -> Result<reqwest::RequestBuilder> {
    check_headers(extra)?;
    with_headers(request, extra)
}

// The upstream cursor is opaque. Reuse the same client and endpoint on every
// page and never follow an address supplied by a model list response.
pub(super) async fn models(
    typ: &str,
    client: reqwest::Client,
    addr: &str,
    key: &str,
    extra: &Value,
) -> Result<Value> {
    outbound::base(addr)?;
    if !key_valid(key) {
        return Err(Error::bad("请填写单个有效的 API Key"));
    }
    let gemini = typ == "gemini";
    let url = format!("{}/models", addr.trim_end_matches('/'));
    let mut models = Vec::new();
    let mut seen = HashSet::new();
    let mut cursors = HashSet::new();
    let mut cursor = String::new();
    let invalid = || Error::upstream("上游未返回有效的模型列表");
    let mut remaining = 2 * 1024 * 1024;
    for _ in 0..10 {
        let request = client.get(&url).timeout(Duration::from_secs(15));
        let mut request = if gemini {
            request
                .header("x-goog-api-key", key)
                .query(&[("pageSize", "100")])
        } else {
            request
                .header("x-api-key", key)
                .header("anthropic-version", "2023-06-01")
                .query(&[("limit", "100")])
        };
        if !cursor.is_empty() {
            let param = if gemini { "pageToken" } else { "after_id" };
            request = request.query(&[(param, &cursor)]);
        }
        let mut response = with_native_headers(request, extra)?
            .send()
            .await
            .map_err(|_| Error::upstream("无法连接模型接口"))?;
        match response.status().as_u16() {
            200..=299 => {}
            401 | 403 => return Err(Error::bad("上游拒绝访问，请检查 API Key 和权限")),
            _ => return Err(invalid()),
        }
        let mut raw = Vec::new();
        while let Some(chunk) = response.chunk().await.map_err(|_| invalid())? {
            if chunk.len() > remaining {
                return Err(Error::bad("模型列表过大"));
            }
            remaining -= chunk.len();
            raw.extend_from_slice(&chunk);
        }
        let doc: Value = serde_json::from_slice(&raw).map_err(|_| invalid())?;
        let items = doc[if gemini { "models" } else { "data" }]
            .as_array()
            .ok_or_else(invalid)?;
        for item in items {
            let id = if gemini {
                if !has(&item["supportedGenerationMethods"], "generateContent") {
                    continue;
                }
                let Ok(id) = gemini_model(text(&item["name"])) else {
                    continue;
                };
                id
            } else {
                text(&item["id"])
            };
            if valid_model(id)
                && id != key
                && !(key.len() >= 8 && id.contains(key))
                && seen.insert(id.to_owned())
            {
                models.push(id.to_owned());
            }
        }
        let next = if gemini {
            match &doc["nextPageToken"] {
                Value::Null => "",
                Value::String(token) => token.as_str(),
                _ => return Err(invalid()),
            }
        } else if doc["has_more"] == true {
            doc["last_id"]
                .as_str()
                .filter(|s| !s.is_empty())
                .ok_or_else(invalid)?
        } else {
            ""
        };
        if next.is_empty() {
            return Ok(json!({"models":models, "base_url":addr}));
        }
        if !cursors.insert(next.to_owned()) {
            return Err(invalid());
        }
        cursor = next.to_owned();
    }
    Err(Error::bad("模型列表超过 10 页，请手动填写模型"))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn messages_cutover_preserves_effective_switches_only_once() -> Result<()> {
        for (state, lifecycle, was_online) in [
            (json!({}), json!({}), false),
            (json!({"version":"1.0.0","enabled":false}), json!({}), false),
            (json!({"version":"0.9","enabled":true}), json!({}), false),
            (
                json!({"version":"1.0.0","enabled":true}),
                json!({"anthropic-messages":"deleted"}),
                false,
            ),
            (json!({"version":"1.0.0","enabled":true}), json!({}), true),
        ] {
            let c = Connection::open_in_memory()?;
            c.execute_batch(include_str!("../schema.sql"))?;
            c.execute_batch(
                r#"INSERT INTO channels(name,type,base_url,models)
                VALUES('west','anthropic-messages','https://west.invalid/v1','["alpha"]'),
                      ('east','anthropic-messages','https://east.invalid/v1','["beta"]'),
                      ('other','openai','https://other.invalid/v1','["tau"]')"#,
            )?;
            put_setting(&c, "disabled_channels", &json!(["east", "other"]))?;
            put_setting(&c, "provider_plugin.anthropic-messages", &state)?;
            put_setting(&c, "plugin_lifecycle", &lifecycle)?;
            write(&c, upgrade_native_messages)?;
            let west = load_for_probe(&c, "west")?;
            assert_eq!(west.channel["disabled"], !was_online);
            assert_eq!(west.channel["plugin_blocked"], false);
            assert_eq!(west.channel["kind"], "chat");
            assert_eq!(west.channel["models"], json!(["alpha"]));
            assert!(west.providers.is_null());
            write(&c, |tx| set_disabled(tx, "west", was_online))?;
            write(&c, upgrade_native_messages)?;
            assert_eq!(load_for_probe(&c, "west")?.channel["disabled"], was_online);
            for name in ["east", "other"] {
                assert_eq!(load_for_probe(&c, name)?.channel["disabled"], true);
            }
        }
        Ok(())
    }

    #[tokio::test]
    async fn messages_discovery_follows_cursor_and_protects_credentials() -> Result<()> {
        use axum::{Json, Router, extract::Query, http::HeaderMap, routing::get};
        let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
        let base = format!("http://{}/v1", listener.local_addr().unwrap());
        let app = Router::new().route("/v1/models", get(
            |headers: HeaderMap, Query(query): Query<BTreeMap<String, String>>| async move {
                assert_eq!(headers["x-api-key"], "test-secret");
                assert_eq!(headers["anthropic-version"], "2023-06-01");
                assert_eq!(headers["x-extra"], "header");
                assert!(!headers.contains_key("authorization"));
                assert_eq!(query["limit"], "100");
                if let Some(after) = query.get("after_id") {
                    assert_eq!(after, "alpha");
                    Json(json!({"data":[{"id":"beta"},{"id":"alpha"},{"id":"test-secret"}],"has_more":false}))
                } else {
                    Json(json!({"data":[{"id":"alpha"}],"has_more":true,"last_id":"alpha"}))
                }
            }
        ));
        let server = tokio::spawn(async move { axum::serve(listener, app).await.unwrap() });
        let result = models(
            "anthropic-messages",
            crate::outbound::http_client().build().unwrap(),
            &base,
            "test-secret",
            &json!({"x-extra":"header"}),
        )
        .await;
        server.abort();
        assert_eq!(result?, json!({"models":["alpha","beta"],"base_url":base}));
        for header in ["X-Api-Key", "Anthropic-Version", "x-goOg-api-key"] {
            assert!(check_headers(&json!({header:"blocked"})).is_err());
        }
        Ok(())
    }
}
