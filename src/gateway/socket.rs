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
}
#[derive(Default, Clone)]
pub(crate) struct Session(Arc<tokio::sync::Mutex<Option<Idle>>>);

fn failed() -> Error {
    Error::upstream("上游 WebSocket 连接失败")
}

#[cfg(test)]
#[tokio::test]
async fn websocket_upgrade_preserves_retry_after() {
    use tokio::io::{AsyncReadExt, AsyncWriteExt};
    let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
    let addr = listener.local_addr().unwrap();
    let peer = tokio::spawn(async move {
        let (mut stream, _) = listener.accept().await.unwrap();
        let mut request = [0; 2048];
        stream.read(&mut request).await.unwrap();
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
        let mut socket = match previous {
            Some(idle) if keep && idle.key == key => idle.socket,
            _ => connect(req).await?,
        };
        payload["type"] = json!("response.create");
        let outbound = Message::Text(payload.to_string().into());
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
            while let Ok(Some(Ok(msg)))=timeout_at(deadline,socket.next()).await {
                let parsed=match msg {
                    Message::Text(s)=>serde_json::from_str::<Value>(&s),
                    Message::Binary(b)=>serde_json::from_slice::<Value>(&b),
                    Message::Close(_)=>break,
                    _=>continue,
                };
                let Ok(value)=parsed else {break};
                // Let the common stream parser record any measured usage
                // and translate the failure. Never reuse a failed socket.
                let done=codex::terminal(&value);
                let frame=Bytes::from(codex::frame(&value));
                let Ok(done)=done else {
                    reusable = false;
                    if let Some(until) = cooldown::websocket_error(&value, now()) {
                        diagnostics::rejected(&app, &route, 429, Some(until)).await;
                    }
                    yield Ok::<_,std::io::Error>(frame);
                    // Only the bounded usage tail reader polls after a bare
                    // error. A following response.failed may carry the 429.
                    if value["type"] == "error" && value["response"].is_null() {
                        continue;
                    }
                    break
                };
                if done {
                    if reusable {
                        *session.0.lock().await=Some(Idle{key,socket});
                    }
                    yield Ok::<_,std::io::Error>(frame);
                    break
                }
                if text(&value["type"]).ends_with(".delta") || value["type"]=="response.output_item.added" {
                    deadline=Clock::now()+idle;
                }
                yield Ok::<_,std::io::Error>(frame);
            }
        };
        Ok(axum::http::Response::builder()
            .header(header::CONTENT_TYPE, "text/event-stream")
            .body(reqwest::Body::wrap_stream(stream))
            .map_err(|_| failed())?
            .into())
    }
}
