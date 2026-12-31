//! Proxy credentials stay on the server, including for the dependency export.
use crate::storage::Connection;
use crate::{db::*, *};
use rusqlite::params;
use std::{collections::BTreeSet, time::Instant};
use url::Url;

pub(crate) mod diagnostics;

pub(crate) fn supported_scheme(scheme: &str) -> bool {
    matches!(scheme, "http" | "https" | "socks5" | "socks5h")
}

fn parse(raw: &str) -> Option<Url> {
    if raw.chars().any(char::is_whitespace) {
        return None;
    }
    let mut url = Url::parse(raw).ok()?;
    if !supported_scheme(url.scheme())
        || url.host().is_none()
        || !matches!(url.path(), "" | "/")
        || url.port() == Some(0)
        || url.query().is_some()
        || url.fragment().is_some()
        || url.username().is_empty() && url.password().is_some()
    {
        return None;
    }
    // url has no built-in SOCKS port. Match reqwest's default in the catalog and on export.
    if matches!(url.scheme(), "socks5" | "socks5h") && url.port().is_none() {
        url.set_port(Some(1080)).ok()?;
    }
    Some(url)
}
pub(crate) fn normalize(raw: &str) -> Option<String> {
    let raw = raw.trim();
    let url = if raw.contains("://") {
        parse(raw)?
    } else {
        let mut found = BTreeSet::new();
        let mut insert = |endpoint: &str, auth: &str| {
            let (Some((_, port)), Some((user, pass))) =
                (endpoint.rsplit_once(':'), auth.split_once(':'))
            else {
                return;
            };
            if user.is_empty() || endpoint.contains('@') || port.parse::<u16>().is_err() {
                return;
            }
            let Some(mut p) = parse(&format!("http://{endpoint}")) else {
                return;
            };
            if p.set_username(user).is_ok() && p.set_password(Some(pass)).is_ok() {
                found.insert(p);
            }
        };
        if let Some((l, r)) = raw.split_once('@') {
            insert(l, r);
            insert(r, l);
        } else {
            let parts: Vec<_> = raw.split(':').collect();
            if parts.len() >= 4 && !raw.contains('[') {
                insert(&parts[..2].join(":"), &parts[2..].join(":"));
                insert(
                    &parts[parts.len() - 2..].join(":"),
                    &parts[..parts.len() - 2].join(":"),
                );
            }
        }
        match found.len() {
            0 => parse(&format!("http://{raw}"))?,
            1 => found.pop_first()?,
            _ => return None,
        }
    };
    let prefix = &url[..url::Position::AfterHost];
    Some(format!("{prefix}:{}", url.port_or_known_default()?))
}
fn catalog(c: &Connection, refs_only: bool) -> Result<Vec<Value>> {
    read_snapshot(c, |tx| catalog_in(tx, refs_only))
}
fn catalog_in(c: &Connection, refs_only: bool) -> Result<Vec<Value>> {
    let mut items = if refs_only {
        rows(c, "SELECT id,enabled FROM pool_proxies ORDER BY id", [])?
    } else {
        rows(c,"SELECT p.id,p.name,p.enabled,p.url,i.region,i.exit_ip,i.expires_at,i.created_at,i.checked_at,i.ok,i.latency_ms,i.http_status,i.message
        FROM pool_proxies p LEFT JOIN pool_proxy_info i ON i.proxy_id=p.id ORDER BY p.id DESC",[])?
    };
    let mut refs: HashMap<i64, Vec<Value>> = HashMap::new();
    for mut r in rows(
        c,
        "SELECT id,channel,status,proxy_id FROM accounts WHERE proxy_id IS NOT NULL ORDER BY id",
        [],
    )? {
        let pid = int(&r["proxy_id"]);
        if refs_only {
            r.as_object_mut().unwrap().remove("proxy_id");
        }
        api_fields::preserve_large_ids(&mut r, &["id", "proxy_id"]);
        refs.entry(pid).or_default().push(r);
    }
    for p in &mut items {
        api_fields::preserve_large_ids(p, &["id"]);
        p["references"] = json!(refs.remove(&int(&p["id"])).unwrap_or_default());
        if let Some(raw) = p.as_object_mut().unwrap().remove("url")
            && let Some(url) = parse(text(&raw))
        {
            p["address"] = json!(format!(
                "{}:{}",
                url.host_str().unwrap(),
                url.port_or_known_default().unwrap()
            ));
            p["protocol"] = json!(url.scheme());
            p["authenticated"] = json!(!url.username().is_empty());
        }
    }
    Ok(items)
}
pub fn references(c: &Connection, cx: &Call) -> Result<Value> {
    let items = catalog(c, true)?;
    let version = crate::sha256_hex(json!(items).to_string());
    if cx.method == "GET" {
        return Ok(json!({"items":items,"version":version,"can_manage":true}));
    }
    let mut chosen = selection(&cx.body)?;
    let mut csv = "代理编号,启用,渠道,账号编号,账号状态\r\n".to_owned();
    for p in &items {
        if !chosen.remove(&int(&p["id"])) {
            continue;
        }
        let base = format!("{},{},", p["id"], p["enabled"]);
        let rs = p["references"].as_array().unwrap();
        if rs.is_empty() {
            csv.push_str(&format!("{base},,\r\n"))
        }
        for r in rs {
            csv.push_str(&format!(
                "{base}{},{},{}\r\n",
                reports::csv_field(&r["channel"]),
                r["id"],
                reports::csv_field(&r["status"])
            ));
        }
    }
    if cx.body["version"] != version || !chosen.is_empty() {
        return Err(Error::conflict("代理或引用已变化，请刷新预览"));
    }
    Ok(json!({"csv":csv}))
}
pub(crate) fn selected_id(value: &Value) -> Result<i64> {
    api_fields::record_id(value)
        .filter(|id| *id > 0)
        .ok_or_else(|| Error::bad("代理编号无效"))
}
fn selection(b: &Value) -> Result<BTreeSet<i64>> {
    let ids = b["ids"]
        .as_array()
        .filter(|v| (1..=500).contains(&v.len()))
        .ok_or_else(|| Error::bad("请选择代理"))?;
    ids.iter().map(selected_id).collect()
}
fn batch(c: &Connection, b: &Value) -> Result<Value> {
    let ids = selection(b)?;
    let list = json!(ids).to_string();
    if scalar(
        c,
        "SELECT count(*) FROM pool_proxies WHERE id IN (SELECT value FROM json_each(?))",
        [&list],
    )? != ids.len() as i64
    {
        return Err(Error::conflict("代理已变化，请刷新后重试"));
    }
    match text(&b["action"]) {
        "remove" => {
            if scalar(
                c,
                "SELECT count(*) FROM accounts WHERE proxy_id IN (SELECT value FROM json_each(?))",
                [&list],
            )? > 0
            {
                return Err(Error::conflict("存在已绑定账号，请先解除绑定"));
            }
            c.execute(
                "DELETE FROM pool_proxy_info WHERE proxy_id IN (SELECT value FROM json_each(?))",
                [&list],
            )?;
            c.execute(
                "DELETE FROM pool_proxies WHERE id IN (SELECT value FROM json_each(?))",
                [&list],
            )?;
        }
        "enable" | "disable" => {
            c.execute(
                "UPDATE pool_proxies SET enabled=? WHERE id IN (SELECT value FROM json_each(?))",
                params![b["action"] == "enable", list],
            )?;
        }
        _ => return Err(Error::bad("无效操作")),
    }
    Ok(json!({"count":ids.len()}))
}
pub(crate) fn save(c: &Connection, b: &Value) -> Result<Value> {
    let pid = api_fields::record_id(&b["id"]).unwrap_or_default();
    let old = if pid > 0 {
        let row = one(
            c,
            "SELECT p.url,p.name,p.enabled,i.region,i.exit_ip,i.expires_at
             FROM pool_proxies p LEFT JOIN pool_proxy_info i ON i.proxy_id=p.id WHERE p.id=?",
            [pid],
        )?;
        if row.is_null() {
            return Err(Error::bad("该代理已移除"));
        }
        row
    } else {
        Value::Null
    };
    // A name-only edit must not enable a disabled proxy or erase its expiry.
    // Explicit null still clears optional fields in the full editor.
    let field = |key: &str| b.get(key).unwrap_or(&old[key]);
    let mut urls = vec![];
    let name = text(field("name")).trim();
    let mut region = field("region").as_str();
    let mut exit_ip = field("exit_ip").as_str();
    let enabled = b["enabled"].as_bool().unwrap_or(old["enabled"] != 0);
    if (!b["id"].is_null() && pid <= 0)
        || name.chars().count() > 100
        || region.is_some_and(|value| value.chars().count() > 50)
        || (!b["expires_at"].is_null() && !(1..=253402300799).contains(&int(&b["expires_at"])))
        || (!b["exit_ip"].is_null() && text(&b["exit_ip"]).parse::<std::net::IpAddr>().is_err())
    {
        return Err(Error::bad("请检查代理信息"));
    }
    for (pos, line) in b["urls"].as_array().into_iter().flatten().enumerate() {
        let url = normalize(text(line))
            .ok_or_else(|| Error::bad(format!("第 {} 行代理格式无效，请使用完整地址", pos + 1)))?;
        if urls.contains(&url) {
            return Err(Error::bad("列表中存在重复地址"));
        }
        urls.push(url);
    }
    if (pid == 0 && !(1..=200).contains(&urls.len())) || (pid > 0 && urls.len() > 1) {
        return Err(Error::bad("请检查代理地址数量"));
    }
    let mut ids = vec![];
    if pid > 0 {
        if urls.is_empty() {
            urls.push(text(&old["url"]).to_owned());
        }
        if old["url"] != urls[0] {
            // Observed location belongs to the old endpoint. Keep only new manual labels.
            region = b["region"].as_str();
            exit_ip = b["exit_ip"].as_str();
            c.execute("UPDATE pool_proxy_info SET checked_at=NULL,ok=NULL,latency_ms=NULL,http_status=NULL,message=NULL WHERE proxy_id=?",[pid])?;
        }
    }
    for (idx, url) in urls.iter().enumerate() {
        let id = if pid == 0 {
            c.execute(
                "INSERT INTO pool_proxies(name,url,enabled) VALUES(?,?,?)",
                params![name, url, enabled],
            )?;
            c.last_insert_rowid()
        } else {
            pid
        };
        let label = if name.is_empty() {
            format!("代理 {id}")
        } else if urls.len() > 1 {
            format!("{name} {}", idx + 1)
        } else {
            name.into()
        };
        c.execute(
            "UPDATE pool_proxies SET name=?,url=?,enabled=? WHERE id=?",
            params![label, url, enabled, id],
        )?;
        c.execute("INSERT INTO pool_proxy_info(proxy_id,region,exit_ip,expires_at,created_at) VALUES(?,?,?,?,?)
            ON CONFLICT(proxy_id) DO UPDATE SET region=excluded.region,exit_ip=excluded.exit_ip,expires_at=excluded.expires_at",
            params![id,region,exit_ip,field("expires_at").as_i64(),(pid==0).then(now)])?;
        ids.push(id);
    }
    let mut result = json!({"ids":ids});
    api_fields::preserve_large_ids(&mut result, &["ids"]);
    Ok(result)
}
pub(crate) fn legacy(c: &Connection, cx: &Call, tail: &[&str]) -> Result<Value> {
    match (cx.method.as_str(), tail) {
        ("GET", []) => (),
        ("POST", []) => write(c, |tx| {
            let b = &cx.body;
            let mut url = required(b, "url")?.to_owned();
            if !url.contains("://") && supported_scheme(text(&b["scheme"])) {
                url = format!("{}://{url}", text(&b["scheme"]))
            }
            let url = normalize(&url).ok_or_else(|| Error::bad("代理格式无效"))?;
            let old = one(tx, "SELECT id FROM pool_proxies WHERE url=?", [&url])?;
            if let Some(id) = old["id"].as_i64() {
                tx.execute(
                    "UPDATE pool_proxies SET enabled=coalesce(?,enabled),
                     name=coalesce(nullif(?,''),name) WHERE id=?",
                    params![b["enabled"].as_bool(), text(&b["name"]).trim(), id],
                )?;
            } else {
                save(
                    tx,
                    &json!({"urls":[url],"name":b["name"],"enabled":b["enabled"]}),
                )?;
            }
            Ok(())
        })?,
        ("DELETE", [id]) => {
            return write(c, |tx| {
                batch(
                    tx,
                    &json!({"action":"remove","ids":[id.parse::<i64>().map_err(|_|Error::missing())?]}),
                )
            });
        }
        _ => return Err(Error::missing()),
    }
    let mut entries = catalog(c, false)?;
    for p in &mut entries {
        p["enabled"] = json!(
            int(&p["enabled"]) == 1
                && (int(&p["expires_at"]) == 0 || int(&p["expires_at"]) > now())
        );
        p["accounts"] = json!(p["references"].as_array().map_or(0, Vec::len));
        p["address"] = json!(format!(
            "{}://{}",
            text(&p["protocol"]),
            text(&p["address"])
        ));
        p.as_object_mut().unwrap().remove("references");
    }
    Ok(json!({"proxies":entries}))
}
pub fn handle(c: &Connection, cx: &Call, tail: &[&str]) -> Result<Value> {
    match (cx.method.as_str(), tail) {
        ("GET", []) => Ok(json!({"items":catalog(c,false)?})),
        ("POST", []) => write(c, |tx| save(tx, &cx.body)),
        ("POST", ["batch"]) => write(c, |tx| batch(tx, &cx.body)),
        _ => Err(Error::missing()),
    }
}
fn proxy_client(url: &str) -> Result<reqwest::Client> {
    let proxy = reqwest::Proxy::all(url).map_err(|_| Error::upstream("无效的代理地址"))?;
    outbound::http_client()
        .proxy(proxy)
        .build()
        .map_err(|_| Error::internal())
}

pub fn client(app: &App, url: &str) -> Result<reqwest::Client> {
    if url.is_empty() {
        return Ok(app.client.clone());
    }
    let mut cache = app.proxy_clients.lock().map_err(|_| Error::internal())?;
    if let Some(c) = cache.get(url) {
        return Ok(c.clone());
    }
    let client = proxy_client(url)?;
    if cache.len() >= 128
        && let Some(evict_key) = cache.keys().next().cloned()
    {
        cache.remove(&evict_key);
    }
    cache.insert(url.into(), client.clone());
    Ok(client)
}
async fn endpoint(app: &App, id: i64) -> Result<(String, String)> {
    app.db
        .run(move |c| {
            let p = one(c, "SELECT name,url FROM pool_proxies WHERE id=?", [id])?;
            p["url"]
                .as_str()
                .filter(|s| !s.is_empty())
                .map(|url| (text(&p["name"]).to_owned(), url.to_owned()))
                .ok_or_else(Error::missing)
        })
        .await
}

// The account editor explicitly checks GPT, independently of IP management.
pub async fn check_gpt(app: &App, id: i64) -> Result<Value> {
    let _permit = app
        .proxy_checks
        .try_acquire()
        .map_err(|_| Error::limited())?;
    let (_, url) = endpoint(app, id).await?;
    let start = Instant::now();
    let response = client(app, &url)?
        .get("https://chatgpt.com/backend-api/codex/models?client_version=0.166.0")
        .header("Accept", "application/json")
        .header("originator", "codex_cli_rs")
        .timeout(Duration::from_secs(10))
        .send()
        .await;
    let ms = start.elapsed().as_millis() as i64;
    let status = response.as_ref().ok().map(|r| r.status().as_u16());
    let ok = matches!(status, Some(200 | 401))
        && response.as_ref().is_ok_and(|r| {
            r.headers()
                .get("content-type")
                .and_then(|s| s.to_str().ok())
                .is_some_and(|v| v.contains("json"))
        });
    // This is a service-specific result. Do not replace the exit latency or
    // status shown by IP management with the outcome of a GPT request.
    let current = app
        .db
        .run(move |c| {
            scalar(
                c,
                "SELECT count(*) FROM pool_proxies WHERE id=? AND url=?",
                params![id, url],
            )
        })
        .await?;
    if current == 0 {
        return Err(Error::conflict("代理地址已变化或已移除，请刷新后重新检测"));
    }
    let msg = if ok {
        "连接正常"
    } else if status == Some(407) {
        "代理认证失败"
    } else {
        "代理未返回有效响应"
    };
    Ok(json!({"ok":ok,"latency_ms":ms,"http_status":status,"message":msg}))
}

#[test]
fn proxy_partial_edits_preserve_settings_and_reject_late_checks() -> Result<()> {
    let c = Connection::open_in_memory()?;
    c.execute_batch(include_str!("schema.sql"))?;
    let original = "http://127.0.0.1:8123";
    let next = "http://127.0.0.1:8124";
    let saved = save(
        &c,
        &json!({"name":"before","urls":[original],"enabled":false,
        "region":"west","exit_ip":"192.0.2.1","expires_at":1200}),
    )?;
    let id = int(&saved["ids"][0]);
    let sample = |ok: bool, ms: i64, code: u16| json!({"ok":ok,"latency_ms":ms,"http_status":code,"checked_at":now()});
    diagnostics::record(&c, id, original, &sample(true, 25, 200))?;
    save(&c, &json!({"id":id,"name":"after"}))?;
    let item = &catalog(&c, false)?[0];
    assert_eq!(item["name"], "after");
    assert_eq!(item["enabled"], 0);
    assert_eq!(item["region"], "west");
    assert_eq!(item["exit_ip"], "192.0.2.1");
    assert_eq!(item["expires_at"], 1200);
    assert_eq!(item["latency_ms"], 25);
    save(
        &c,
        &json!({"id":id,"urls":[next],"exit_ip":null,"expires_at":null}),
    )?;
    assert_eq!(
        diagnostics::record(&c, id, original, &sample(true, 1, 200))
            .unwrap_err()
            .0,
        StatusCode::CONFLICT
    );
    let item = &catalog(&c, false)?[0];
    assert!(item["checked_at"].is_null());
    assert!(item["exit_ip"].is_null());
    assert!(item["expires_at"].is_null());
    assert_eq!(item["name"], "after");
    diagnostics::record(&c, id, next, &sample(false, 15, 407))?;
    let failed = &catalog(&c, false)?[0];
    assert_eq!(failed["ok"], 0);
    assert_eq!(failed["http_status"], 407);
    Ok(())
}

#[test]
fn proxy_socks_catalog_redacts_auth_and_clears_previous_location() -> Result<()> {
    let c = Connection::open_in_memory()?;
    c.execute_batch(include_str!("schema.sql"))?;
    let saved = save(
        &c,
        &json!({"urls":["socks5h://example:p%40ss@proxy.test"],"region":"MY","exit_ip":"192.0.2.1"}),
    )?;
    let id = &saved["ids"][0];
    let row = &catalog(&c, false)?[0];
    assert_eq!(row["protocol"], "socks5h");
    assert_eq!(row["address"], "proxy.test:1080");
    assert_eq!(row["authenticated"], true);
    assert!(!row.to_string().contains("example"));
    assert!(!row.to_string().contains("p%40ss"));
    assert!(row.get("url").is_none());

    save(&c, &json!({"id":id,"urls":["socks5://[::1]:1081/"]}))?;
    let row = &catalog(&c, false)?[0];
    assert_eq!(row["protocol"], "socks5");
    assert_eq!(row["address"], "[::1]:1081");
    assert_eq!(row["authenticated"], false);
    assert!(row["region"].is_null() && row["exit_ip"].is_null());
    save(
        &c,
        &json!({"id":id,"urls":["proxy.test:3128"],"region":"JP","exit_ip":"192.0.2.2"}),
    )?;
    let row = &catalog(&c, false)?[0];
    assert_eq!(row["protocol"], "http");
    assert_eq!(row["region"], "JP");
    assert_eq!(row["exit_ip"], "192.0.2.2");
    assert!(normalize("socks5h://proxy.test:0").is_none());
    assert!(normalize("socks5://proxy.test/path").is_none());
    Ok(())
}

#[tokio::test]
async fn proxy_socks5h_sends_decoded_auth_and_hostname_to_local_mock() {
    use tokio::io::{AsyncReadExt, AsyncWriteExt};

    let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
    let addr = listener.local_addr().unwrap();
    let url = normalize(&format!("socks5h://a%40b:x%25y@{addr}")).unwrap();
    let client = outbound::http_client()
        .resolve("mock.test", addr)
        .proxy(reqwest::Proxy::all(url).unwrap())
        .build()
        .unwrap();
    let mock = async {
        let (mut socket, _) = listener.accept().await.unwrap();
        let mut hello = [0; 3];
        socket.read_exact(&mut hello).await.unwrap();
        assert_eq!(hello, [5, 1, 2]);
        socket.write_all(&[5, 2]).await.unwrap();
        let mut auth = [0; 9];
        socket.read_exact(&mut auth).await.unwrap();
        assert_eq!(&auth, b"\x01\x03a@b\x03x%y");
        socket.write_all(&[1, 0]).await.unwrap();
        let mut dest = [0; 16];
        socket.read_exact(&mut dest).await.unwrap();
        assert_eq!(&dest, b"\x05\x01\x00\x03\x09mock.test\x00\x50");
        socket
            .write_all(&[5, 0, 0, 1, 127, 0, 0, 1, 0, 80])
            .await
            .unwrap();
        let mut request = Vec::new();
        while !request.ends_with(b"\r\n\r\n") {
            request.push(socket.read_u8().await.unwrap());
        }
        assert!(request.starts_with(b"GET / HTTP/1.1"));
        socket
            .write_all(b"HTTP/1.1 204 No Content\r\n\r\n")
            .await
            .unwrap();
    };
    let (_, result) = tokio::time::timeout(Duration::from_secs(5), async {
        tokio::join!(mock, client.get("http://mock.test/").send())
    })
    .await
    .unwrap();
    assert_eq!(result.unwrap().status(), StatusCode::NO_CONTENT);
}
