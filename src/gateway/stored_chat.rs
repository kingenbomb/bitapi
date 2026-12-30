//! Reconcile stored Chat Completions without ever replaying a generation.
//! The original call and each accepted failover bind a private, independent
//! lookup marker in the wallet transaction before making any network request.
use super::*;
use std::collections::HashSet;

pub(super) const MARKER: &str = "bitapi_lookup";

pub(crate) struct Recovery {
    channels: HashSet<String>,
    active: Mutex<HashSet<i64>>,
}

pub(super) fn accepts_marker(body: &Value) -> bool {
    body["store"] == true
        && (body["n"].is_null() || body["n"] == 1)
        && (body["metadata"].is_null()
            || body["metadata"].as_object().is_some_and(|m| {
                m.len() < 16 && !m.contains_key(MARKER) && m.values().all(Value::is_string)
            }))
}

fn fingerprint(route: &Route, nonce: &str, uid: i64, rid: &str, model: &str) -> String {
    // No credential, request text or caller metadata in the quote.
    crate::sha256_hex(
        json!([
            nonce,
            uid,
            rid,
            model,
            route.name,
            route.aid,
            route.identity,
            route.url,
            route.proxy,
            route.secret,
            route.headers,
            route.mapped
        ])
        .to_string(),
    )
}

// Ordinary inventory channels may contain donated keys. Neither a channel
// allowlist nor an administrator's ability to probe an offline key suffices.
fn owned(c: &Connection, aid: i64, channel: &str) -> Result<bool> {
    Ok(scalar(
        c,
        concat!(
            "SELECT count(*) FROM accounts WHERE id=? AND channel=?
        AND status='active' AND NOT (",
            sharing::donated_sql!("meta"),
            ")"
        ),
        params![aid, channel],
    )? == 1)
}

impl Recovery {
    pub(crate) fn new(names: &str) -> Self {
        Self {
            channels: names
                .split(',')
                .map(str::trim)
                .filter(|s| !s.is_empty())
                .map(str::to_owned)
                .collect(),
            active: Default::default(),
        }
    }

    pub(crate) fn enabled(&self) -> bool {
        !self.channels.is_empty()
    }

    fn supports(&self, route: &Route) -> bool {
        self.channels.contains(&route.name)
            && route.provider == "openai"
            && !route.responses_upstream
            && !route.injected
            && !route.shared
            && !route.sealed
            && route.aid > 0
            && !route.secret.is_empty()
            && outbound::base(&route.url).is_ok_and(|url| {
                url.path()
                    .trim_end_matches('/')
                    .ends_with("/chat/completions")
                    && (url.scheme() == "https"
                        || url.host_str().is_some_and(|host| {
                            host.trim_matches(['[', ']'])
                                .parse::<std::net::IpAddr>()
                                .is_ok_and(|ip| ip.is_loopback())
                        }))
            })
    }

    pub(super) fn bind(
        &self,
        tx: &Connection,
        ticket: &Ticket,
        route: &Route,
        body: &Value,
        replacing: bool,
    ) -> Result<Option<String>> {
        if ticket.uid == 0 {
            return Ok(None);
        }
        let mut options = json!({"store":body["store"],"metadata":body["metadata"],"n":body["n"]});
        channels::apply_param_override(&mut options, &route.param_override);
        if ticket.units != 1
            || !self.supports(route)
            || !accepts_marker(&options)
            || !owned(tx, route.aid, &route.name)?
        {
            if replacing {
                ticket.bind_lookup(tx, None)?;
            }
            return Ok(None);
        }
        let nonce = crate::identifiers::random_hex::<16>();
        let proof = json!({"nonce":nonce,"channel":route.name,"account":route.aid,
            "model":route.mapped,"multiplier":route.multiplier,
            "sent":now(),"timeout":route.timeout,
            "fingerprint":fingerprint(route,&nonce,ticket.uid,&ticket.rid,&ticket.model)});
        ticket.bind_lookup(tx, Some(proof))?;
        Ok(Some(nonce))
    }

    fn prepare(&self, c: &Connection, id: i64, manual: Option<&Value>) -> Result<(Route, Value)> {
        let h = one(
            c,
            concat!(
                "SELECT h.user_id,h.request_id,h.model,h.quote FROM wallet_holds h
            WHERE h.id=? AND h.units=1 AND h.usage_id IS NULL AND ",
                wallet::missing_meter_sql!()
            ),
            [id],
        )?;
        if h.is_null() || manual.is_some_and(|b| !wallet::reconcile::matches_hold(b, &h)) {
            return Err(Error::conflict("原预占不匹配或已处理，请刷新后核对"));
        }
        let uid = int(&h["user_id"]);
        let mut quote = decode(&h["quote"], Value::Null);
        if wallet::remote_wait(&quote) {
            return Err(Error::conflict("请先完成远程计量凭据核验"));
        }
        let proof = quote["lookup"].take();
        let channel = text(&proof["channel"]);
        let nonce = text(&proof["nonce"]);
        if proof["meter_id"] != quote["meter_id"]
            || text(&proof["meter_id"]).is_empty()
            || !self.channels.contains(channel)
            || nonce.len() != 32
            || !nonce.bytes().all(|b| b.is_ascii_hexdigit())
        {
            return Err(Error::bad("未启用该渠道或原请求缺少查回凭据，请手动核对"));
        }
        let unavailable = || Error::bad("原渠道、模型或账号已变更或不可用，请核对后再试");
        let ch = channels::load_for_probe(c, channel)
            .map_err(|_| unavailable())?
            .channel;
        if ch["type"] != "openai" || ch["plugin_blocked"] == true {
            return Err(unavailable());
        }
        let model = required(&h, "model")?;
        let rid = required(&h, "request_id")?;
        let aid = int(&proof["account"]);
        if !owned(c, aid, channel)? {
            return Err(unavailable());
        }
        let mut found = None;
        visit_routes(
            c,
            RouteFor::AdminTest(Some(aid)),
            model,
            "chat",
            [ch],
            |r| {
                if r.aid == aid
                    && self.supports(&r)
                    && proof["model"] == r.mapped
                    && proof["fingerprint"] == fingerprint(&r, nonce, uid, rid, model)
                {
                    found = Some(r);
                }
                false
            },
        )?;
        Ok((found.ok_or_else(unavailable)?, proof))
    }
}

// This must be the only stored result, not just the first match on a page.
// Never carry the answer or arbitrary metadata over to the wallet.
fn receipt(list: &Value, proof: &Value) -> Result<Value> {
    let invalid = || Error::upstream("上游未返回唯一、完整且与原请求一致的记录，已保留预占");
    let [item] = list["data"]
        .as_array()
        .map(Vec::as_slice)
        .ok_or_else(invalid)?
    else {
        return Err(invalid());
    };
    let [choice] = item["choices"]
        .as_array()
        .map(Vec::as_slice)
        .ok_or_else(invalid)?
    else {
        return Err(invalid());
    };
    let id = text(&item["id"]);
    let sent = int(&proof["sent"]);
    let created = int(&item["created"]);
    let timeout = int(&proof["timeout"]);
    let msg = &choice["message"];
    if list["object"] != "list"
        || list["has_more"] != false
        || check_provider_error(list).is_err()
        || item["object"] != "chat.completion"
        || item["metadata"][MARKER] != proof["nonce"]
        || item["model"] != proof["model"]
        || check_provider_error(item).is_err()
        || (!item["status"].is_null() && item["status"] != "completed")
        || !id.starts_with("chatcmpl-")
        || id.len() <= 9
        || !valid_upstream_id(id)
        || !id
            .bytes()
            .all(|b| b.is_ascii_alphanumeric() || matches!(b, b'_' | b'-'))
        || sent <= 0
        || !(1..=3600).contains(&timeout)
        || created < sent - 300
        || created > sent.saturating_add(timeout + 300)
        || created > now() + 300
        || choice["index"] != 0
        || msg["role"] != "assistant"
        || check_choice(choice).is_err()
        || !matches!(
            text(&choice["finish_reason"]),
            "stop" | "length" | "tool_calls" | "function_call"
        )
        || !(choice_parts(choice, msg).any(|s| !s.trim().is_empty()) || other_chat_output(msg))
    {
        return Err(invalid());
    }
    let u = &item["usage"];
    if !["prompt_tokens", "completion_tokens", "total_tokens"]
        .iter()
        .all(|k| u[*k].as_i64().is_some_and(|n| n >= 0))
        || int(&u["prompt_tokens"]).checked_add(int(&u["completion_tokens"]))
            != u["total_tokens"].as_i64()
        || int(&u["total_tokens"]) == 0
    {
        return Err(invalid());
    }
    let mut receipt = json!({"id":id,"usage":u});
    if let Some(rid) = item["request_id"].as_str().filter(|v| valid_upstream_id(v)) {
        receipt["request_id"] = json!(rid);
    }
    Ok(receipt)
}

struct InFlight<'a>(&'a Recovery, i64);
impl Drop for InFlight<'_> {
    fn drop(&mut self) {
        if let Ok(mut set) = self.0.active.lock() {
            set.remove(&self.1);
        }
    }
}

async fn lookup(
    app: &App,
    id: i64,
    actor: Option<i64>,
    confirmation: Option<Value>,
) -> Result<Value> {
    let state = app.stored_chat.clone();
    {
        let mut active = state.active.lock().map_err(|_| Error::internal())?;
        if active.contains(&id) {
            return Err(Error::conflict("该预占正在核对，请稍后刷新"));
        }
        if active.len() >= 4 {
            return Err(Error::limited());
        }
        active.insert(id);
    }
    let _guard = InFlight(&app.stored_chat, id);
    let (route, proof) = app
        .db
        .run(move |c| read_snapshot(c, |tx| state.prepare(tx, id, confirmation.as_ref())))
        .await?;
    let request = route_client(app, &route)
        .await?
        .get(&route.url)
        .bearer_auth(&route.secret)
        .timeout(Duration::from_secs(8))
        .query(&[
            ("metadata[bitapi_lookup]", text(&proof["nonce"])),
            ("limit", "2"),
        ]);
    let res = channels::with_headers(request, &route.headers)?
        .send()
        .await
        .map_err(|_| Error::upstream("上游查询失败，请稍后重试"))?;
    if res.status() != StatusCode::OK {
        return Err(Error::upstream("上游未接受查询，请检查账号权限与存储设置"));
    }
    let bytes = outbound::read_response_limit(res, 4 * 1024 * 1024).await?;
    let list =
        serde_json::from_slice(&bytes).map_err(|_| Error::upstream("上游查询结果格式无效"))?;
    let verified = receipt(&list, &proof)?;
    app.db
        .run(move |c| wallet::reconcile::settle_upstream(c, id, actor, &proof, &verified))
        .await
}

pub(crate) async fn manual(app: &App, user: &Value, cx: &Call) -> Result<Value> {
    if user["role"] != "admin" {
        return Err(Error::forbidden("仅管理员可查回计量记录"));
    }
    let id = cx
        .path
        .strip_prefix("/api/ops/funds/lookup/")
        .and_then(|s| s.parse::<i64>().ok())
        .filter(|n| *n > 0)
        .ok_or_else(Error::missing)?;
    if cx.body["confirm"] != true
        || cx.body.as_object().is_none_or(|b| {
            b.keys()
                .any(|k| !matches!(k.as_str(), "confirm" | "user_id" | "request_id"))
        })
    {
        return Err(Error::bad("请确认原预占，只能通过上游实测用量结算"));
    }
    lookup(app, id, Some(int(&user["id"])), Some(cx.body.clone())).await
}

// Automatic retries are bounded and persisted per hold. A stale failure
// cannot put a concurrent manual decision back into the queue.
async fn sweep(app: &App) -> Result<()> {
    let jobs = app
        .db
        .run(|c| {
            rows(
                c,
                concat!(
                    "SELECT h.id,h.quote FROM wallet_holds h WHERE ",
                    wallet::missing_meter_sql!(),
                    " AND NOT coalesce((",
                    wallet::remote_wait_sql!(),
                    "),FALSE)",
                    " AND json_extract(h.quote,'$.lookup.nonce') IS NOT NULL
          AND (json_extract(h.quote,'$.lookup_after') IS NULL
             OR CAST(json_extract(h.quote,'$.lookup_after') AS BIGINT) BETWEEN 1 AND ?)
          ORDER BY h.id LIMIT 12"
                ),
                [now()],
            )
        })
        .await?;
    for job in jobs {
        let id = int(&job["id"]);
        if let Err(error) = lookup(app, id, None, None).await {
            eprintln!("bit-api: hold {id} still requires usage verification: {error}");
            app.db
                .run(move |c| {
                    let mut quote = decode(&job["quote"], Value::Null);
                    let attempt = int(&quote["lookup_attempts"]);
                    let delay = [60, 300, 1800, 7200].get(attempt as usize).copied();
                    quote["lookup_attempts"] = json!(attempt.saturating_add(1));
                    quote["lookup_after"] = json!(delay.map_or(0, |d| now() + d));
                    c.execute(
                        "UPDATE wallet_holds SET quote=? WHERE id=? AND quote=?
                    AND state='held' AND released_at IS NULL AND payload IS NULL",
                        params![quote.to_string(), id, text(&job["quote"])],
                    )?;
                    Ok(())
                })
                .await?;
        }
    }
    Ok(())
}

pub(crate) async fn worker(app: App) {
    let mut interval = tokio::time::interval(Duration::from_secs(60));
    interval.set_missed_tick_behavior(tokio::time::MissedTickBehavior::Skip);
    loop {
        interval.tick().await;
        if let Err(error) = sweep(&app).await {
            eprintln!("bit-api: stored usage lookup failed: {error}");
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn stored_lookup_rejects_incomplete_or_unrelated_chats() -> Result<()> {
        let proof = json!({"model":"m","sent":now(),"timeout":10,"nonce":"marker"});
        let reply = json!({"object":"list","has_more":false,"data":[{
            "object":"chat.completion","model":"m","created":now(),"id":"chatcmpl-demo",
            "request_id":"req_one","metadata":{"bitapi_lookup":"marker","extra":"private"},
            "choices":[{"index":0,"finish_reason":"stop","message":{"role":"assistant","content":"answer"}}],
            "usage":{"prompt_tokens":20,"completion_tokens":8,"total_tokens":28}
        }]});
        assert_eq!(
            receipt(&reply, &proof)?,
            json!({"id":"chatcmpl-demo","request_id":"req_one","usage":reply["data"][0]["usage"]})
        );
        for (key, bad) in [
            ("/has_more", json!(true)),
            ("/data", json!([])),
            ("/data/0/id", json!("req_wrong")),
            ("/data/0/model", json!("other")),
            ("/data/0/created", json!(now() - 600)),
            ("/data/0/metadata/bitapi_lookup", json!("unrelated")),
            ("/data/0/choices/0/message/content", json!(" ")),
            ("/data/0/choices/0/finish_reason", json!("failed")),
            ("/data/0/usage/prompt_tokens", Value::Null),
            ("/data/0/usage/completion_tokens", json!(-1)),
            ("/data/0/usage/total_tokens", json!(29)),
        ] {
            let mut wrong = reply.clone();
            *wrong.pointer_mut(key).unwrap() = bad;
            assert!(receipt(&wrong, &proof).is_err(), "{key}");
        }
        Ok(())
    }

    #[test]
    fn only_active_first_party_keys_are_eligible() -> Result<()> {
        let c = Connection::open_in_memory()?;
        c.execute_batch(include_str!("../schema.sql"))?;
        c.execute_batch(
            r#"INSERT INTO accounts(id,channel,identity,secret,status,meta)
            VALUES(1,'west','own','{}','active','{}'),
                  (2,'west','off','{}','invalid','{}'),
                  (3,'west','donated','{}','active','{"shared_by":10}')"#,
        )?;
        assert!(owned(&c, 1, "west")?);
        assert!(!owned(&c, 1, "east")?);
        assert!(!owned(&c, 2, "west")?);
        assert!(!owned(&c, 3, "west")?);
        Ok(())
    }
}
