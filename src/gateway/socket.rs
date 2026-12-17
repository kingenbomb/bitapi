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
        let (req, key) =
            pool::native::socket_request(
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
        let stream = async_stream::stream! {
            let mut deadline=Clock::now()+idle;
            while let Ok(Some(Ok(msg)))=timeout_at(deadline,socket.next()).await {
                let parsed=match msg {
                    Message::Text(s)=>serde_json::from_str::<Value>(&s),
                    Message::Binary(b)=>serde_json::from_slice::<Value>(&b),
                    Message::Close(_)=>break,
                    _=>continue,
                };
                let Ok(value)=parsed else {break};
                let Ok(done)=codex::terminal(&value) else {break};
                let frame=Bytes::from(codex::frame(&value));
                if done {
                    if keep {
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
