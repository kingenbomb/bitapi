//! Administrator-initiated, credential-free HTTP checks against fixed targets.
use super::*;
use std::net::IpAddr;

const TRACE: &str = "https://www.cloudflare.com/cdn-cgi/trace";
const PROVIDERS: [(&str, &str); 4] = [
    ("OpenAI", "https://api.openai.com/v1/models"),
    ("Anthropic", "https://api.anthropic.com/v1/messages"),
    (
        "Gemini",
        "https://generativelanguage.googleapis.com/v1beta/models",
    ),
    ("Grok", "https://api.x.ai/v1/models"),
];

fn location(body: &[u8]) -> Option<(IpAddr, Option<&str>)> {
    let trace = std::str::from_utf8(body).ok()?;
    let field = |key| trace.lines().find_map(|line| line.strip_prefix(key));
    let ip = field("ip=")?.parse().ok()?;
    let region =
        field("loc=").filter(|s| s.len() == 2 && s.bytes().all(|b| b.is_ascii_uppercase()));
    Some((ip, region))
}

fn classify(code: u16, challenged: bool) -> (&'static str, String) {
    if challenged {
        return ("challenge", "目标要求额外验证。".into());
    }
    match code {
        200..=299 | 401 | 405 => ("pass", format!("HTTP {code}（目标可达）")),
        429 => ("warn", "目标限制请求频率。".into()),
        300..=399 => ("warn", "目标返回重定向，未继续请求。".into()),
        403 => ("fail", "目标拒绝了未携带 API Key 的检测请求。".into()),
        407 => ("fail", "代理认证失败。".into()),
        _ => ("fail", format!("检测未通过（HTTP {code}）。")),
    }
}

async fn probe(http: &reqwest::Client, name: &str, url: &str, trace: bool) -> Value {
    let start = Instant::now();
    let response = http.get(url).timeout(Duration::from_secs(5)).send().await;
    let code = response.as_ref().ok().map(|r| r.status().as_u16());
    let mut item = json!({"name":name,"http_status":code});
    let (status, message) = match response {
        Err(e) if e.is_timeout() => ("fail", "连接检测超时。".into()),
        Err(_) => ("fail", "无法连接检测目标。".into()),
        Ok(r) => {
            let code = r.status().as_u16();
            let challenge = r
                .headers()
                .get("cf-mitigated")
                .is_some_and(|v| v == "challenge");
            if !trace || challenge || !(200..=299).contains(&code) {
                let (state, reason) = classify(code, challenge);
                if trace && state == "pass" {
                    ("fail", "无法获取出口信息。".into())
                } else {
                    (state, reason)
                }
            } else {
                // Only persist the parsed IP and country. Never relay raw response data.
                match outbound::read_response_limit(r, 8192)
                    .await
                    .ok()
                    .as_deref()
                    .and_then(location)
                {
                    Some((ip, region)) => {
                        item["exit_ip"] = json!(ip);
                        item["region"] = json!(region);
                        ("pass", "出口连通正常。".into())
                    }
                    None => ("fail", "未收到有效的出口 IP。".into()),
                }
            }
        }
    };
    item["latency_ms"] = json!(start.elapsed().as_millis() as i64);
    item["status"] = json!(status);
    item["message"] = json!(message);
    item
}

async fn measure(
    http: &reqwest::Client,
    name: &str,
    trace: &str,
    providers: &[(&str, &str)],
) -> Value {
    let mut checks = vec![probe(http, "基础连通性", trace, true)];
    checks.extend(
        providers
            .iter()
            .map(|&(label, url)| probe(http, label, url, false)),
    );
    let items = futures_util::future::join_all(checks).await;
    let base = &items[0];
    let mut result = json!({
        "name":name,"checked_at":now(),"exit_ip":base["exit_ip"],"region":base["region"],
        "ok":base["status"]=="pass","latency_ms":base["latency_ms"],
        "http_status":base["http_status"],"message":base["message"]
    });
    if !providers.is_empty() {
        let mut counts = json!({"pass":0,"warn":0,"fail":0,"challenge":0});
        let mut score = 0;
        for (idx, item) in items.iter().enumerate() {
            let state = text(&item["status"]);
            counts[state] = json!(int(&counts[state]) + 1);
            let weight = if idx == 0 { 12 } else { 22 };
            score += match state {
                "pass" => weight,
                "warn" => weight / 2,
                _ => 0,
            };
        }
        let grade = match score {
            90.. => "A",
            80.. => "B",
            70.. => "C",
            60.. => "D",
            _ => "F",
        };
        result["score"] = json!(score);
        result["grade"] = json!(grade);
        result["counts"] = counts;
        result["items"] = Value::Array(items);
    }
    result
}

// A failed lookup leaves the last known location intact. A new IP must never
// inherit the country of a previous exit when the trace omits its country.
pub(super) fn record(c: &Connection, id: i64, url: &str, result: &Value) -> Result<()> {
    let changed = c.execute("INSERT INTO pool_proxy_info(proxy_id,checked_at,ok,latency_ms,http_status,message,exit_ip,region)
            SELECT id,?,?,?,?,?,?,? FROM pool_proxies WHERE id=? AND url=?
            ON CONFLICT(proxy_id) DO UPDATE SET checked_at=excluded.checked_at,ok=excluded.ok,
            latency_ms=excluded.latency_ms,http_status=excluded.http_status,message=excluded.message,
            exit_ip=coalesce(excluded.exit_ip,pool_proxy_info.exit_ip),
            region=CASE WHEN excluded.exit_ip IS NULL THEN pool_proxy_info.region ELSE excluded.region END",
            params![int(&result["checked_at"]),result["ok"]==true,int(&result["latency_ms"]),
                result["http_status"].as_i64(),text(&result["message"]),
                result["exit_ip"].as_str(),result["region"].as_str(),id,url])?;
    if changed == 0 {
        return Err(Error::conflict("代理地址已变化或已移除，请刷新后重新检测"));
    }
    Ok(())
}

pub(crate) async fn check(app: &App, path: &str) -> Result<Value> {
    let (target, action) = path
        .strip_prefix("/api/admin/proxy-pool/")
        .and_then(|tail| tail.split_once('/'))
        .ok_or_else(Error::missing)?;
    let providers = match action {
        "quality" => &PROVIDERS[..],
        "check" => &[],
        _ => return Err(Error::missing()),
    };
    let _permit = app
        .proxy_checks
        .try_acquire()
        .map_err(|_| Error::limited())?;
    // Use a fresh connection for each measurement on both paths. A warm
    // connection from the live gateway must not skew a latency comparison.
    if target == "direct" && action == "quality" {
        let direct = outbound::http_client()
            .build()
            .map_err(|_| Error::internal())?;
        return Ok(measure(&direct, "网关直连", TRACE, providers).await);
    }
    let id = target
        .parse::<i64>()
        .ok()
        .filter(|i| *i > 0)
        .ok_or_else(Error::missing)?;
    let (name, url) = endpoint(app, id).await?;
    let http = proxy_client(&url)?;
    let result = measure(&http, &name, TRACE, providers).await;
    app.db
        .run(move |c| {
            record(c, id, &url, &result)?;
            Ok(result)
        })
        .await
}

#[cfg(test)]
mod tests {
    use super::*;
    use axum::{Router, routing::get};

    #[tokio::test]
    async fn proxy_reports_score_each_target_and_keep_only_the_parsed_exit() -> Result<()> {
        let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
        let root = format!("http://{}", listener.local_addr().unwrap());
        let paths = [
            "exit",
            "auth",
            "method",
            "denied",
            "warn",
            "challenge",
            "invalid",
        ]
        .map(|p| format!("{root}/{p}"));
        let app = Router::new()
            .route(
                "/exit",
                get(|| async { "ip=2001:db8::7\nloc=MY\nother=opaque\n" }),
            )
            .route("/invalid", get(|| async { "ip=malformed\nloc=unknown\n" }))
            .route("/auth", get(|| async { StatusCode::UNAUTHORIZED }))
            .route("/method", get(|| async { StatusCode::METHOD_NOT_ALLOWED }))
            .route("/denied", get(|| async { StatusCode::FORBIDDEN }))
            .route("/warn", get(|| async { StatusCode::TOO_MANY_REQUESTS }))
            .route(
                "/challenge",
                get(|| async {
                    (
                        StatusCode::FORBIDDEN,
                        [("cf-mitigated", "challenge")],
                        "opaque",
                    )
                }),
            );
        let server = tokio::spawn(async move { axum::serve(listener, app).await.unwrap() });
        let http = outbound::http_client().build().unwrap();
        let urls = |indices: [usize; 4]| {
            std::array::from_fn::<_, 4, _>(|i| (PROVIDERS[i].0, paths[indices[i]].as_str()))
        };
        let r = measure(&http, "fixture", &paths[0], &urls([3, 2, 3, 3])).await;
        assert_eq!(r["score"], 34);
        assert_eq!(r["grade"], "F");
        assert_eq!(
            r["counts"],
            json!({"pass":2,"fail":3,"warn":0,"challenge":0})
        );
        assert_eq!(r["items"][2]["name"], "Anthropic");
        assert_eq!(r["items"][2]["http_status"], 405);
        assert!(r["latency_ms"].is_number() && !r.to_string().contains("opaque"));
        let mixed = measure(&http, "网关直连", &paths[0], &urls([1, 2, 4, 5])).await;
        assert_eq!(mixed["score"], 67);
        assert_eq!(
            mixed["counts"],
            json!({"pass":3,"fail":0,"warn":1,"challenge":1})
        );
        assert!(!mixed.to_string().contains("opaque"));
        let failed = measure(&http, "fixture", &paths[6], &[]).await;
        assert_eq!(failed["ok"], false);
        assert!(failed["exit_ip"].is_null() && failed["items"].is_null());
        server.abort();

        let c = Connection::open_in_memory()?;
        c.execute_batch(include_str!("../schema.sql"))?;
        let url = "http://127.0.0.1:8123";
        let id = int(&save(&c, &json!({"urls":[url],"enabled":false}))?["ids"][0]);
        record(&c, id, url, &r)?;
        let entry = &catalog(&c, false)?[0];
        assert_eq!(entry["exit_ip"], "2001:db8::7");
        assert_eq!(entry["region"], "MY");
        assert_eq!(entry["ok"], 1);
        assert_eq!(entry["enabled"], 0);
        assert_eq!(entry["checked_at"], r["checked_at"]);
        record(&c, id, url, &failed)?;
        let entry = &catalog(&c, false)?[0];
        assert_eq!(entry["ok"], 0);
        assert_eq!(entry["exit_ip"], "2001:db8::7");
        assert_eq!(entry["region"], "MY");
        assert_eq!(location(b"loc=malformed\nip=192.0.2.1").unwrap().1, None);
        Ok(())
    }
}
