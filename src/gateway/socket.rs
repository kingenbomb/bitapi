//! One upstream WebSocket per downstream Responses session. HTTP upgrade uses
//! the same proxy, TLS, and per-account authorization as ordinary native calls.
use super::*;
use futures_util::SinkExt;
use tokio::time::{Instant as Clock, timeout, timeout_at};
use tokio_tungstenite::{
    WebSocketStream,
    tungstenite::{
        Message,
        handshake::{client::generate_key, derive_accept_key},
        protocol::{Role, WebSocketConfig},
    },
};

type Socket = WebSocketStream<reqwest::Upgraded>;
struct Idle {
    key: [u8; 32],
    socket: Socket,
    response_id: String,
}
#[derive(Default, Clone)]
pub(crate) struct Session(Arc<tokio::sync::Mutex<Option<Idle>>>);

struct TurnLimit<'a> {
    app: &'a App,
    route: &'a Route,
    signals: cooldown::WebsocketLimit,
    written: Option<i64>,
}

impl<'a> TurnLimit<'a> {
    fn new(app: &'a App, route: &'a Route) -> Self {
        Self {
            app,
            route,
            signals: Default::default(),
            written: None,
        }
    }

    fn pending(&self, finished: bool) -> Option<i64> {
        self.signals
            .until(finished)
            .filter(|t| Some(*t) > self.written)
    }

    async fn persist(&mut self, finished: bool) {
        if let Some(until) = self.pending(finished) {
            diagnostics::rejected(self.app, self.route, 429, Some(until)).await;
            self.written = Some(until);
        }
    }
}

impl Drop for TurnLimit<'_> {
    fn drop(&mut self) {
        // A cancelled reader or an expired tail may never poll after yield.
        // Finish a provisional cooldown even then, including during shutdown.
        let Some(until) = self.pending(true) else {
            return;
        };
        let (app, route) = (self.app.clone(), self.route.clone());
        let task = app.gateway_shutdown.subscribe();
        tokio::spawn(async move {
            diagnostics::rejected(&app, &route, 429, Some(until)).await;
            drop(task);
        });
    }
}

fn failed() -> Error {
    Error::upstream("上游 WebSocket 连接失败")
}

// These out-of-band notices are neither Responses events nor evidence of
// model output. Never swallow an explicit provider rejection as a notice.
fn metadata(event: &Value) -> bool {
    matches!(
        text(&event["type"]),
        "codex.rate_limits" | "rate_limits.updated" | "codex.response.metadata"
    ) && [event, &event["response"]].into_iter().all(|part| {
        part["error"].is_null()
            && ["status", "status_code", "code"].into_iter().all(|key| {
                let v = &part[key];
                v.is_null()
                    || matches!(text(v).trim(), "ok" | "success" | "allowed" | "200")
                    || (200..300).contains(&int(v))
            })
    })
}

#[cfg(test)]
#[test]
fn websocket_quota_notices_cannot_hide_a_rejection() {
    for event in [
        json!({"type":"codex.rate_limits","status":429}),
        json!({"type":"rate_limits.updated","status_code":"429"}),
        json!({"type":"codex.response.metadata","response":{"error":{"code":"rate_limit_exceeded"}}}),
    ] {
        assert!(!metadata(&event));
        assert!(codex::terminal(&event).is_err());
    }
}

#[cfg(test)]
#[tokio::test]
async fn dropped_websocket_tail_finishes_fallback_without_shortening_other_turns() -> Result<()> {
    let dir = tempfile::tempdir().unwrap();
    let path = dir.path().join("turn-limit.db");
    let app = super::tests::gateway_test_app(&path);
    let c = Connection::open(&path)?;
    c.execute(
        "INSERT INTO accounts(id,channel,identity,status) VALUES(57,'gpt','mock','active')",
        [],
    )?;
    let route = Route {
        provider: "gpt".into(),
        name: "gpt".into(),
        aid: 57,
        identity: "mock".into(),
        ..Route::default()
    };
    let deadline = || scalar(&c, "SELECT upstream_until FROM accounts WHERE id=57", []);
    let at = now();
    let bare = json!({"type":"error","status_code":429});
    let mut turn = TurnLimit::new(&app, &route);
    turn.signals.observe(&bare, at);
    turn.persist(false).await;
    assert_eq!(deadline()?, at + 1);
    drop(turn);
    timeout(Duration::from_secs(3), app.gateway_shutdown.closed())
        .await
        .unwrap();
    assert_eq!(deadline()?, at + 30);

    let mut next = TurnLimit::new(&app, &route);
    next.signals.observe(&bare, at);
    next.persist(false).await;
    next.signals.observe(
        &json!({"type":"response.failed","response":{
            "error":{"status":429,"resets_in_seconds":5}
        }}),
        at,
    );
    next.persist(true).await;
    assert_eq!(deadline()?, at + 30);
    Ok(())
}

#[cfg(test)]
#[tokio::test]
async fn websocket_upgrade_preserves_retry_after() {
    use tokio::io::{AsyncBufReadExt, AsyncWriteExt, BufReader};
    let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
    let addr = listener.local_addr().unwrap();
    let peer = tokio::spawn(async move {
        let (mut stream, _) = listener.accept().await.unwrap();
        let mut headers = BufReader::new(&mut stream).lines();
        while !headers.next_line().await.unwrap().unwrap().is_empty() {}
        stream.write_all(b"HTTP/1.1 429 Too Many Requests\r\nRetry-After: 61\r\nContent-Length: 0\r\nConnection: close\r\n\r\n").await.unwrap();
    });
    let client = reqwest::Client::builder().no_proxy().build().unwrap();
    let before = now();
    let error = connect(client.get(format!("http://{addr}/responses")))
        .await
        .err()
        .unwrap();
    assert_eq!(error.0, StatusCode::TOO_MANY_REQUESTS);
    assert!((before + 61..=now() + 61).contains(&cooldown::deadline(&error).unwrap()));
    peer.await.unwrap();
}

async fn connect(request: reqwest::RequestBuilder) -> Result<Socket> {
    let key = generate_key();
    let expected = derive_accept_key(key.as_bytes());
    let response = request
        .version(axum::http::Version::HTTP_11)
        .header(header::CONNECTION, "Upgrade")
        .header(header::UPGRADE, "websocket")
        .header(header::SEC_WEBSOCKET_VERSION, "13")
        .header(header::SEC_WEBSOCKET_KEY, key)
        .header("openai-beta", "responses_websockets=2026-02-06")
        .timeout(Duration::from_secs(25))
        .send()
        .await
        .map_err(|_| failed())?;
    if response.status() != StatusCode::SWITCHING_PROTOCOLS {
        if response.status() == StatusCode::TOO_MANY_REQUESTS {
            let error = Error::new(response.status(), "上游 WebSocket 返回 HTTP 429".into());
            return Err(http_failure(response, error).await);
        }
        return Err(
            if response.status().is_client_error() || response.status().is_server_error() {
                Error::new(
                    response.status(),
                    format!("上游 WebSocket 返回 HTTP {}", response.status().as_u16()),
                )
            } else {
                failed()
            },
        );
    }
    let header = |name| {
        response
            .headers()
            .get(name)
            .and_then(|s| s.to_str().ok())
            .unwrap_or("")
    };
    if !header(header::UPGRADE).eq_ignore_ascii_case("websocket")
        || !header(header::CONNECTION)
            .split(',')
            .any(|s| s.trim().eq_ignore_ascii_case("upgrade"))
        || header(header::SEC_WEBSOCKET_ACCEPT) != expected
        || response
            .headers()
            .contains_key(header::SEC_WEBSOCKET_EXTENSIONS)
        || response
            .headers()
            .contains_key(header::SEC_WEBSOCKET_PROTOCOL)
    {
        return Err(failed());
    }
    let stream = timeout(Duration::from_secs(10), response.upgrade())
        .await
        .map_err(|_| failed())?
        .map_err(|_| failed())?;
    let config = WebSocketConfig::default()
        .max_message_size(Some(32 << 20))
        .max_frame_size(Some(32 << 20));
    Ok(WebSocketStream::from_raw_socket(stream, Role::Client, Some(config)).await)
}
impl Session {
    pub(super) async fn create(
        &self,
        app: &App,
        route: &Route,
        mut payload: Value,
        session_id: &str,
    ) -> Result<reqwest::Response> {
        let keep = route.policy["ws_mode"] == "passthrough";
        let (req, key) = pool::native::socket_request(
            app,
            route.aid,
            &route.policy["header_overrides"],
            session_id,
        )
        .await?;
        let previous = self.0.lock().await.take();
        let (mut socket, previous_id) = match previous {
            Some(idle) if keep && idle.key == key => (idle.socket, Some(idle.response_id)),
            _ => (connect(req).await?, None),
        };
        payload["type"] = json!("response.create");
        let outbound = Message::Text(payload.to_string().into());
        route.check_dispatch().await?;
        route.mark_probe_dispatched();
        timeout(Duration::from_secs(25), socket.send(outbound))
            .await
            .map_err(|_| failed())?
            .map_err(|_| failed())?;
        let session = self.clone();
        let idle = Duration::from_secs(route.timeout);
        let (app, route) = (app.clone(), route.clone());
        let stream = async_stream::stream! {
            let mut deadline=Clock::now()+idle;
            let mut reusable = keep;
            let mut response_id = None;
            let mut limit = TurnLimit::new(&app, &route);
            while let Ok(Some(Ok(msg)))=timeout_at(deadline,socket.next()).await {
                let parsed=match msg {
                    Message::Text(s)=>serde_json::from_str::<Value>(&s),
                    Message::Binary(b)=>serde_json::from_slice::<Value>(&b),
                    Message::Close(_)=>break,
                    _=>continue,
                };
                let Ok(value)=parsed else {break};
                // Delayed progress, failures and duplicate terminal frames must
                // not bind the new turn, alter its counters or cool its account.
                let mut frame_id = None;
                if codex::bind_response_id(&mut frame_id, &value)
                    && frame_id.is_some() && frame_id == previous_id
                {
                    continue;
                }
                if metadata(&value) {
                    continue;
                }
                reusable &= codex::bind_response_id(&mut response_id, &value);
                // Let the common stream parser record any measured usage
                // and translate the failure. Never reuse a failed socket.
                let done=codex::terminal(&value);
                let frame=Bytes::from(codex::frame(&value));
                let Ok(done)=done else {
                    reusable = false;
                    let bare = value["type"] == "error" && value["response"].is_null();
                    limit.signals.observe(&value, now());
                    limit.persist(!bare).await;
                    yield Ok::<_,std::io::Error>(frame);
                    // Only the bounded usage tail reader polls after a bare
                    // error. A following response.failed may carry the 429.
                    if bare {
                        continue;
                    }
                    break
                };
                if done {
                    limit.persist(true).await;
                    // A prior delta cannot identify a replay of an anonymous end.
                    if reusable && let Some(response_id) = frame_id.filter(|id| valid_upstream_id(id)) {
                        *session.0.lock().await=Some(Idle{key,socket,response_id});
                    }
                    yield Ok::<_,std::io::Error>(frame);
                    break
                }
                if text(&value["type"]).ends_with(".delta") || value["type"]=="response.output_item.added" {
                    deadline=Clock::now()+idle;
                }
                yield Ok::<_,std::io::Error>(frame);
            }
            limit.persist(true).await;
        };
        Ok(axum::http::Response::builder()
            .header(header::CONTENT_TYPE, "text/event-stream")
            .body(reqwest::Body::wrap_stream(stream))
            .map_err(|_| failed())?
            .into())
    }
}
