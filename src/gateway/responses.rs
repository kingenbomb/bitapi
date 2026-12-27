//! Responses history is scoped to the authenticated key and group, separate from accounting.
use super::*;
use axum::extract::{
    FromRequestParts,
    ws::{Message, WebSocket, WebSocketUpgrade},
};
use rusqlite::params;
use sha2::{Digest, Sha256};
use tokio::time::timeout;
pub(super) fn scope(cx: &Call, who: &Identity) -> String {
    privacy::digest(&format!(
        "{}:{}:{}:{}",
        who.uid,
        who.kid,
        who.group["id"],
        cx.bearer()
    ))
}
fn unavailable() -> Error {
    Error::bad("previous_response_id 不存在、已过期或不属于当前密钥与分组")
}
pub(super) fn check(cx: &Call, who: &Identity, expected: &str) -> Result<()> {
    if scope(cx, who) == expected {
        Ok(())
    } else {
        Err(unavailable())
    }
}
pub(super) struct History {
    pub scope: String,
    pub preferred: Option<i64>,
    owner: String,
    input: Vec<Value>,
    app: App,
}
pub(super) async fn prepare(app: &App, cx: &mut Call) -> Result<History> {
    let prev = cx
        .body
        .as_object_mut()
        .and_then(|o| o.remove("previous_response_id"))
        .unwrap_or(Value::Null);
    let requested = cx.body["store"] != false && cx.body["store"].is_boolean()
        || cx.path.starts_with("/backend-api/codex/") && cx.body["store"].is_null();
    let (a, call) = (app.clone(), cx.clone());
    let mut h=app.db.run(move|c|{
      let who=Identity::load(c,&call,&a)?;
      let scope=scope(&call,&who);
      let mut owner=if !who.team.is_null(){String::new()}else if who.uid==0{privacy::digest(&scope)}else{
          privacy::identity(&one(c,"SELECT id,created_at,aff_code FROM users WHERE id=?",[who.uid])?)
      };
      let mut preferred=None;let mut input=vec![];
      if !owner.is_empty()&&a.vault.run(|v|privacy::zero(v,&owner))?{owner.clear()}
      if !prev.is_null(){
         if owner.is_empty(){return Err(unavailable())}
         let row=a.vault.run(|v|one(v,"SELECT account,context FROM response_sessions WHERE id=? AND owner=? AND scope=? AND expires>?",params![prev.as_str().ok_or_else(unavailable)?,owner,scope,now()]))?;
         preferred=Some(row["account"].as_i64().ok_or_else(unavailable)?);
         input=serde_json::from_str(text(&row["context"])).map_err(|_|unavailable())?;
      }
      if !requested{owner.clear()}
      Ok(History{scope,preferred,owner,input,app:a})
   }).await?;
    if h.preferred.is_some() || !h.owner.is_empty() {
        match &cx.body["input"] {
            Value::String(s) => h.input.push(json!({"role":"user","content":s})),
            Value::Array(v) => h.input.extend(v.iter().cloned()),
            _ => return Err(Error::bad("input 必须是文本或数组")),
        }
        if h.preferred.is_some() {
            // A non-storing continuation needs the merged context only for
            // this request. Do not retain another full copy during streaming.
            cx.body["input"] = Value::Array(if h.owner.is_empty() {
                std::mem::take(&mut h.input)
            } else {
                h.input.clone()
            });
        }
    }
    if !cx.path.ends_with("/compact") {
        cx.body["store"] = json!(!h.owner.is_empty());
    }
    Ok(h)
}
impl History {
    pub async fn remember(mut self, aid: i64, result: &Value) {
        if self.owner.is_empty()
            || result["status"] == "incomplete"
            || result["error"].is_object()
            || self.app.admit_growth().is_err()
        {
            return;
        }
        let Some(id) = result["id"]
            .as_str()
            .filter(|s| s.len() <= 200 && !s.is_empty())
            .map(str::to_owned)
        else {
            return;
        };
        let Some(output) = result["output"].as_array() else {
            return;
        };
        self.input.extend(output.iter().cloned());
        let _=tokio::task::spawn_blocking(move||{
        let Ok(raw)=serde_json::to_string(&self.input)else{return};
        if raw.len()>2*1024*1024{return}
        if self.app.vault.accounted(|v, usage|{
           let bucket = privacy::Bucket::Response;
           if !privacy::zero(v,&self.owner)? && usage.reserve(v,bucket,raw.len())?
               && v.execute("INSERT INTO response_sessions(id,owner,scope,account,expires,context) VALUES(?,?,?,?,?,?) ON CONFLICT(id) DO NOTHING",params![id,self.owner,self.scope,aid,now()+3600,raw])? == 0 {
             usage.invalidate(bucket);
           }
           Ok(())
        }).is_err(){eprintln!("Could not retain response context")}
    }).await;
    }
}
pub(super) fn manifest(list: Vec<Value>, tag: &str) -> Result<Response> {
    let models=list.iter().map(|m|json!({"slug":m["id"],"display_name":m["id"],"visibility":"list","supported_in_api":true})).collect::<Vec<_>>();
    let data = json!({"models":models});
    let etag = format!("\"{}\"", hex::encode(Sha256::digest(data.to_string())));
    let mut response = if tag == etag {
        StatusCode::NOT_MODIFIED.into_response()
    } else {
        Json(data).into_response()
    };
    let headers = response.headers_mut();
    headers.insert(header::ETAG, etag.parse().map_err(|_| Error::internal())?);
    headers.insert(
        header::CACHE_CONTROL,
        header::HeaderValue::from_static("private, max-age=60"),
    );
    headers.insert(
        header::VARY,
        header::HeaderValue::from_static("Authorization, x-api-key"),
    );
    Ok(response)
}
pub(crate) async fn upgrade(
    app: &App,
    mut cx: Call,
    mut parts: axum::http::request::Parts,
) -> Result<Response> {
    if cx.header("authorization").is_empty() && !cx.header("x-api-key").is_empty() {
        let value = format!("Bearer {}", cx.header("x-api-key"));
        cx.headers.insert(
            header::AUTHORIZATION,
            value.parse().map_err(|_| Error::unauthorized())?,
        );
    }
    let (a, call) = (app.clone(), cx.clone());
    app.db
        .run(move |c| Identity::load(c, &call, &a).map(|_| ()))
        .await?;
    let socket = WebSocketUpgrade::from_request_parts(&mut parts, &())
        .await
        .map_err(|_| Error::bad("需要 WebSocket 升级请求"))?;
    let a = app.clone();
    Ok(socket
        .max_message_size(8 << 20)
        .max_frame_size(8 << 20)
        .on_upgrade(move |ws| session(a, cx, ws)))
}
async fn send(ws: &mut WebSocket, data: String) -> bool {
    timeout(Duration::from_secs(30), ws.send(Message::Text(data.into())))
        .await
        .is_ok_and(|r| r.is_ok())
}
async fn session(app: App, mut cx: Call, mut ws: WebSocket) {
    cx.method = "POST".into();
    cx.upstream_ws = Some(super::socket::Session::default());
    cx.headers.remove("x-request-id");
    while let Ok(Some(Ok(frame))) = timeout(Duration::from_secs(120), ws.recv()).await {
        let source = match frame {
            Message::Text(s) => s,
            Message::Close(_) => return,
            _ => continue,
        };
        let mut body = serde_json::from_str::<Value>(source.as_str()).unwrap_or(Value::Null);
        if body["type"] != "response.create" {
            if !send(&mut ws,json!({"type":"error","error":{"code":"invalid_request","message":"expected response.create"}}).to_string()).await{return}
            continue;
        }
        body.as_object_mut().unwrap().remove("type");
        body["stream"] = json!(true);
        let mut call = cx.clone();
        call.body = body;
        let res = match handle(&app, call).await {
            Ok(res) => res,
            Err(e) => {
                if !send(
                    &mut ws,
                    json!({"type":"error","error":{"code":e.0.as_u16(),"message":e.1}}).to_string(),
                )
                .await
                {
                    return;
                }
                continue;
            }
        };
        let mut parser = Events::default();
        let mut bytes = res.into_body().into_data_stream();
        while let Some(b) = bytes.next().await {
            let Ok(b) = b else { return };
            for byte in b {
                match parser.push(byte) {
                    Ok(Some(data)) => {
                        let frame = if data.starts_with("{\"error\":") {
                            json!({"type":"error","error":decode(&Value::String(data),Value::Null)["error"]}).to_string()
                        } else {
                            data
                        };
                        if !send(&mut ws, frame).await {
                            return;
                        }
                    }
                    Err(_) => return,
                    _ => (),
                }
            }
        }
    }
}
