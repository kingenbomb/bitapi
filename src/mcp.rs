//! Streamable HTTP MCP. Credentials, sticky sessions and wallet summaries are local to this process.
use crate::*;
use futures_util::StreamExt;
use rusqlite::params;
use sha2::{Digest, Sha256};
use std::collections::HashSet;

#[derive(Default)]
pub struct Pool {
    loaded: bool,
    keys: Arc<Vec<String>>,
    index: usize,
    sessions: HashMap<(i64, String), (String, i64)>,
    last_prune_at: i64,
    cool: HashMap<String, i64>,
    wallets: HashMap<String, (f64, i64)>,
    metered: u64,
    scanning: bool,
    done: usize,
    total: usize,
}
fn upstream() -> String {
    opt("MCP_UPSTREAM", "https://agent.tinyfish.ai/mcp")
}
fn open() -> bool {
    matches!(
        opt("MCP_OPEN", "").to_lowercase().as_str(),
        "true" | "1" | "yes" | "on"
    )
}
fn rpm() -> i64 {
    opt("MCP_RPM", "60").parse().unwrap_or(60)
}
fn read(root: &std::path::Path) -> Vec<String> {
    let mut seen = HashSet::new();
    let mut keys = Vec::new();
    for pattern in opt("MCP_KEY_GLOB", "data/tf_*.txt")
        .split(',')
        .map(str::trim)
        .filter(|s| !s.is_empty())
    {
        let Ok(paths) = glob::glob(&root.join(pattern).to_string_lossy()) else {
            continue;
        };
        for path in paths.flatten() {
            if !path.is_file() {
                continue;
            }
            let Ok(file) = std::fs::read_to_string(path) else {
                continue;
            };
            for key in file.lines().flat_map(|s| s.split('\t')).map(str::trim) {
                if key.starts_with("sk-tinyfish-") && seen.insert(key.to_owned()) {
                    keys.push(key.to_string())
                }
            }
        }
    }
    keys
}
impl Pool {
    fn replace(&mut self, keys: Vec<String>) {
        let allowed: HashSet<&String> = keys.iter().collect();
        self.sessions.retain(|_, (k, _)| allowed.contains(k));
        self.cool.retain(|k, _| allowed.contains(k));
        self.wallets.retain(|k, _| allowed.contains(k));
        self.keys = Arc::new(keys);
        self.index = 0;
        self.loaded = true;
    }
    // A reload can finish while a request is in flight. The common case
    // needs only a pointer comparison, even when scanning thousands of keys.
    fn current(&self, source: &Arc<Vec<String>>, key: &String) -> bool {
        Arc::ptr_eq(&self.keys, source) || self.keys.contains(key)
    }
    fn cool_down(&mut self, source: &Arc<Vec<String>>, key: String, seconds: i64) {
        if self.current(source, &key) {
            // A late transport failure cannot shorten an authorization cooldown.
            let until = self.cool.entry(key).or_default();
            *until = (*until).max(now() + seconds);
        }
    }
    fn next(&mut self, sticky: &(i64, String), tried: &HashSet<String>) -> Result<String> {
        let at = now();
        self.cool.retain(|_, t| *t > at);
        if at - self.last_prune_at >= 60 {
            self.sessions.retain(|_, (_, ts)| *ts + 3600 > at);
            self.last_prune_at = at;
        }
        if !sticky.1.is_empty()
            && let Some((key, ts)) = self.sessions.get_mut(sticky)
            && *ts + 3600 > at
            && !self.cool.contains_key(key)
            && !tried.contains(key)
        {
            *ts = at;
            return Ok(key.clone());
        }
        for _ in 0..self.keys.len() {
            let key = &self.keys[self.index % self.keys.len()];
            self.index += 1;
            if !tried.contains(key) && !self.cool.contains_key(key) {
                return Ok(key.clone());
            }
        }
        Err(Error::new(
            StatusCode::SERVICE_UNAVAILABLE,
            "没有可用的 MCP 渠道".into(),
        ))
    }
    pub(crate) fn snapshot(&self, full: bool) -> Value {
        let cooling = self.cool.values().filter(|t| **t > now()).count();
        let scan = json!({"running":self.scanning,"done":self.done,"total":self.total});
        if !full {
            return json!({"keys":self.keys.len(),"cooling":cooling,"sessions":self.sessions.len(),"metered":self.metered,"rpm":rpm(),"wallet_known":self.wallets.len(),"scan":scan,"upstream":upstream(),"open":open()});
        }
        let keys=self.keys.iter().map(|k|{
       let until=self.cool.get(k).filter(|t|**t>now()).copied().unwrap_or(0);
       let w=self.wallets.get(k);
       json!({"id":format!("tf-{}",&hex::encode(Sha256::digest(k))[..12]),"status":if until>0{"cooldown"}else{"active"},"cooldown_until":until,"balance":w.map(|x|x.0),"wallet_at":w.map(|x|x.1)})
    }).collect::<Vec<_>>();
        json!({"total":keys.len(),"cooling":cooling,"by_status":{"active":keys.len()-cooling,"cooldown":cooling},"keys":keys,"scan":scan,"wallet_known":self.wallets.len(),"wallet_total":wallet::total(self.wallets.values().map(|x|x.0))})
    }
}
async fn scan_one(app: &App, key: &str) -> Option<f64> {
    let post = |v: Value| {
        app.client
            .post(upstream())
            .bearer_auth(key)
            .header("accept", "application/json, text/event-stream")
            .timeout(Duration::from_secs(30))
            .json(&v)
    };
    let res=post(json!({"jsonrpc":"2.0","id":1,"method":"initialize","params":{"protocolVersion":"2025-11-25","capabilities":{},"clientInfo":{"name":"scan","version":"1"}}})).send().await.ok()?.error_for_status().ok()?;
    let mut req = post(
        json!({"jsonrpc":"2.0","id":2,"method":"tools/call","params":{"name":"get_wallet","arguments":{}}}),
    );
    if let Some(s) = res.headers().get("mcp-session-id") {
        req = req.header("mcp-session-id", s)
    }
    let res = req.send().await.ok()?.error_for_status().ok()?;
    let bytes = outbound::read_response(res).await.ok()?;
    let raw = std::str::from_utf8(&bytes).ok()?;
    wallet_reply(raw)
}
fn wallet_reply(raw: &str) -> Option<f64> {
    // An SSE stream can end with a notification or [DONE] after the reply.
    let parse = |s: &str| {
        let msg: Value = serde_json::from_str(s).ok()?;
        (msg.get("id").is_none_or(|id| id == 2)
            && !msg["result"].is_null()
            && msg["result"]["isError"] != true)
            .then_some(msg)
    };
    let msg = parse(raw).or_else(|| {
        raw.lines()
            .rev()
            .filter_map(|line| line.strip_prefix("data:"))
            .find_map(parse)
    })?;
    let content: Value =
        serde_json::from_str(msg["result"]["content"][0]["text"].as_str()?).ok()?;
    let v = &content["available_balance"];
    v.as_f64()
        .or_else(|| text(v).parse().ok())
        .filter(|x| x.is_finite())
}
fn scan(app: App) -> Result<Value> {
    let mut pool = app.mcp.lock().map_err(|_| Error::internal())?;
    let started = !pool.scanning;
    if started {
        let keys = pool.keys.clone();
        pool.scanning = true;
        pool.done = 0;
        pool.total = keys.len();
        let a = app.clone();
        tokio::spawn(async move {
            futures_util::stream::iter(keys.iter())
                .for_each_concurrent(8, |key| {
                    let app = a.clone();
                    let source = &keys;
                    async move {
                        let balance = scan_one(&app, key).await;
                        if let Ok(mut p) = app.mcp.lock() {
                            p.done += 1;
                            if let Some(value) = balance
                                && p.current(source, key)
                            {
                                p.wallets.insert(key.clone(), (value, now()));
                            }
                        }
                    }
                })
                .await;
            if let Ok(mut p) = a.mcp.lock() {
                p.scanning = false
            }
        });
    }
    Ok(json!({"ok":true,"started":started,"done":pool.done,"total":pool.total}))
}
pub async fn handle(app: &App, mut cx: Call, raw: bytes::Bytes) -> Result<Response> {
    let lock = || app.mcp.lock().map_err(|_| Error::internal());
    let path = cx.path.as_str();
    let admin = matches!(
        path,
        "/admin/mcp/keys" | "/mcp/reload" | "/mcp/status" | "/mcp/scan"
    );
    if app.pending()
        || !matches!(cx.method.as_str(), "GET" | "POST" | "DELETE")
        || (!admin && path.matches('/').count() > 2)
    {
        return Err(Error::missing());
    }
    if admin && !auth::equal(cx.bearer(), &app.cfg.admin_key) {
        return Err(Error::unauthorized());
    }
    if !lock()?.loaded || path == "/mcp/reload" && cx.method == "POST" {
        let root = app.cfg.assets.clone();
        let keys = tokio::task::spawn_blocking(move || read(&root))
            .await
            .map_err(|_| Error::internal())?;
        let mut pool = lock()?;
        if !pool.loaded || path == "/mcp/reload" && cx.method == "POST" {
            pool.replace(keys);
        }
    }
    if admin {
        let value = match (cx.method.as_str(), path) {
            ("GET", "/admin/mcp/keys" | "/mcp/status") => {
                lock()?.snapshot(path.starts_with("/admin"))
            }
            ("POST", "/mcp/reload") => json!({"ok":true,"keys":lock()?.keys.len()}),
            ("POST", "/mcp/scan") => scan(app.clone())?,
            _ => return Err(Error::missing()),
        };
        return Ok(Json(value).into_response());
    }
    if cx.bearer().is_empty() && !cx.query("key").is_empty() {
        let h = format!("Bearer {}", cx.query("key"))
            .parse()
            .map_err(|_| Error::unauthorized())?;
        cx.headers.insert(header::AUTHORIZATION, h);
    }
    let (uid, kid) = if open() {
        (0, 0)
    } else {
        let (a, call) = (app.clone(), cx.clone());
        app.db
            .run(move |c| {
                let identity = wallet::Identity::load(c, &call, &a)?;
                if !identity.team.is_null() {
                    return Err(Error::forbidden("团队密钥仅授权模型调用"));
                }
                Ok((identity.uid, identity.kid))
            })
            .await?
    };
    if uid != 0 {
        gateway::throttle(app, format!("mcp:{uid}"), rpm())?
    }
    let sticky = (kid, cx.header("mcp-session-id").to_owned());
    let mut forwarded = HeaderMap::new();
    for k in [
        "content-type",
        "accept",
        "mcp-session-id",
        "mcp-protocol-version",
        "user-agent",
    ] {
        if let Some(h) = cx.headers.get(k) {
            forwarded.insert(k, h.clone());
        }
    }
    let (has_tool, name) = tool_request(&raw);
    let metered = uid != 0 && name.is_some();
    if uid != 0
        && let Some(name) = name
    {
        app.admit_growth()?;
        let worker = app.clone();
        app.db.run(move |c| {
            worker.admit_growth()?;
            let inserted = c.execute(
                "INSERT INTO usage_logs(user_id,api_key_id,channel,model,billing_mode,token_source,created_at)
                 VALUES(?,?,'mcp',?,'free','estimate',?)", params![uid,kid,name,now()],
            );
            if !matches!(inserted, Ok(1)) {
                return Err(crate::wallet::meter_unavailable());
            }
            Ok(())
        }).await?;
        lock()?.metered += 1
    }
    relay(&app.mcp, sticky, &cx.method, has_tool, |key| {
        let req = app
            .client
            .request(
                cx.method.parse().map_err(|_| Error::bad("请求方法无效"))?,
                upstream(),
            )
            .headers(forwarded.clone())
            .bearer_auth(key)
            .body(raw.clone())
            .timeout(Duration::from_secs(300));
        if metered {
            app.admit_growth()?;
        }
        Ok(req)
    })
    .await
}

// Meter only the existing single-call form. Anonymous calls and batches
// containing a tool can still have external side effects.
fn tool_request(raw: &[u8]) -> (bool, Option<String>) {
    let body = serde_json::from_slice::<Value>(raw).unwrap_or_default();
    if let Some(batch) = body.as_array() {
        return (
            batch.iter().any(|call| call["method"] == "tools/call"),
            None,
        );
    }
    if body["method"] != "tools/call" {
        return (false, None);
    }
    let name = body["params"]["name"]
        .as_str()
        .unwrap_or("mcp")
        .chars()
        .take(200)
        .collect();
    (true, Some(name))
}

async fn relay(
    pool: &Mutex<Pool>,
    sticky: (i64, String),
    method: &str,
    has_tool: bool,
    prepare: impl Fn(&str) -> Result<reqwest::RequestBuilder>,
) -> Result<Response> {
    let lock = || pool.lock().map_err(|_| Error::internal());
    let mut tried = HashSet::new();
    for _ in 0..4 {
        let (key, source) = {
            let mut pool = lock()?;
            (pool.next(&sticky, &tried)?, pool.keys.clone())
        };
        tried.insert(key.clone());
        let res = match prepare(&key)?.send().await {
            Ok(res) => res,
            Err(error) => {
                lock()?.cool_down(&source, key, 60);
                // No redirects are followed. Once connected, losing the
                // response cannot prove that the upstream did not run a tool.
                if method == "POST" && has_tool && !error.is_connect() {
                    return Err(Error::upstream("未收到 MCP 工具响应，请先核对执行结果"));
                }
                continue;
            }
        };
        let status = res.status();
        if matches!(status.as_u16(), 401..=403) {
            lock()?.cool_down(&source, key, 600);
            continue;
        }
        if method == "DELETE" {
            if !sticky.1.is_empty() {
                lock()?.sessions.remove(&sticky);
            }
        } else if let Some(id) = res
            .headers()
            .get("mcp-session-id")
            .and_then(|v| v.to_str().ok())
            .filter(|s| !s.is_empty())
            && let mut pool = lock()?
            && pool.current(&source, &key)
        {
            let at = now();
            let session = (sticky.0, id.to_owned());
            if pool.sessions.len() >= 10_000 && !pool.sessions.contains_key(&session) {
                pool.sessions.retain(|_, (_, ts)| *ts + 3600 > at);
                pool.last_prune_at = at;
                if pool.sessions.len() >= 10_000
                    && let Some(evict) = pool
                        .sessions
                        .iter()
                        .min_by_key(|(_, (_, ts))| *ts)
                        .map(|(k, _)| k.clone())
                {
                    pool.sessions.remove(&evict);
                }
            }
            pool.sessions.insert(session, (key, at));
        }
        let mut headers = HeaderMap::new();
        for k in ["content-type", "mcp-session-id", "cache-control"] {
            if let Some(h) = res.headers().get(k) {
                headers.insert(k, h.clone());
            }
        }
        return Ok((
            status,
            headers,
            axum::body::Body::from_stream(res.bytes_stream()),
        )
            .into_response());
    }
    Err(Error::upstream("MCP 上游不可用"))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn tool_replay_protection_also_covers_unmetered_batches() {
        assert_eq!(tool_request(br#"{"method":"initialize"}"#), (false, None));
        assert_eq!(
            tool_request(br#"{"method":"tools/call","params":{"name":"sample"}}"#),
            (true, Some("sample".into()))
        );
        assert_eq!(
            tool_request(br#"[{"method":"tools/list"},{"method":"tools/call"}]"#),
            (true, None)
        );
    }

    #[test]
    fn late_disconnect_preserves_longer_authorization_cooldown() {
        let mut pool = Pool::default();
        pool.replace(vec!["a".into()]);
        let source = pool.keys.clone();
        pool.cool_down(&source, "a".into(), 600);
        let until = pool.cool["a"];
        pool.cool_down(&source, "a".into(), 60);
        assert_eq!(pool.cool["a"], until);
    }

    // Consume the complete POST, then either reply or close before headers.
    async fn mock_tool(reply: &'static [u8]) -> (String, tokio::task::JoinHandle<()>) {
        use tokio::io::{AsyncReadExt, AsyncWriteExt};
        let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
        let url = format!("http://{}/mcp", listener.local_addr().unwrap());
        let task = tokio::spawn(async move {
            let (mut stream, _) = listener.accept().await.unwrap();
            let mut received = Vec::new();
            while !received.ends_with(br#"{"method":"tools/call"}"#) {
                assert!(stream.read_buf(&mut received).await.unwrap() > 0);
            }
            stream.write_all(reply).await.unwrap();
        });
        (url, task)
    }

    #[tokio::test]
    async fn lost_tool_reply_is_not_replayed_on_another_key() {
        let (url, peer) = mock_tool(b"").await;
        let pool = Mutex::new(Pool::default());
        pool.lock().unwrap().replace(vec!["a".into(), "b".into()]);
        let client = outbound::http_client().build().unwrap();
        let result = relay(&pool, (1, String::new()), "POST", true, |key| {
            assert_eq!(key, "a");
            Ok(client.post(&url).body(r#"{"method":"tools/call"}"#))
        })
        .await;
        peer.await.unwrap();
        assert_eq!(result.unwrap_err().0, StatusCode::BAD_GATEWAY);
        assert_eq!(pool.lock().unwrap().cool.len(), 1);
    }

    #[tokio::test]
    async fn rejected_tool_can_switch_keys_but_must_pass_admission_again() {
        let (url, peer) =
            mock_tool(b"HTTP/1.1 401 Unauthorized\r\nContent-Length: 0\r\n\r\n").await;
        let pool = Mutex::new(Pool::default());
        pool.lock().unwrap().replace(vec!["a".into(), "b".into()]);
        let client = outbound::http_client().build().unwrap();
        let result = relay(&pool, (1, String::new()), "POST", true, |key| {
            if key == "b" {
                return Err(Error::new(StatusCode::INSUFFICIENT_STORAGE, "full".into()));
            }
            Ok(client.post(&url).body(r#"{"method":"tools/call"}"#))
        })
        .await;
        peer.await.unwrap();
        assert_eq!(result.unwrap_err().0, StatusCode::INSUFFICIENT_STORAGE);
        let pool = pool.lock().unwrap();
        assert!(pool.cool.contains_key("a"));
        assert!(!pool.cool.contains_key("b"));
    }

    #[test]
    fn wallet_event_survives_trailing_notifications_and_done() {
        let reply = json!({"id":2, "result":{"content":[{"text":r#"{"available_balance":"0"}"#}]}})
            .to_string();
        assert_eq!(wallet_reply(&reply), Some(0.));
        assert_eq!(
            wallet_reply(&format!(
                "data: {reply}\r\n\r\ndata: {{\"method\":\"progress\"}}\n\ndata: [DONE]\n"
            )),
            Some(0.)
        );
        assert_eq!(wallet_reply(&reply.replace("\"id\":2", "\"id\":1")), None);
    }

    #[test]
    fn late_failure_does_not_add_removed_channels_to_cooldown() {
        let mut pool = Pool::default();
        pool.replace(vec!["removed".into(), "active".into()]);
        let source = pool.keys.clone();
        pool.replace(vec!["active".into()]);
        pool.cool_down(&source, "removed".into(), 60);
        pool.cool_down(&source, "active".into(), 60);
        assert_eq!(
            pool.snapshot(true)["by_status"],
            json!({"active":0,"cooldown":1})
        );
    }
}
