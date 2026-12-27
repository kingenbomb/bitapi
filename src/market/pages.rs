use super::*;
use regex::Regex;
use std::collections::BTreeMap;
use std::fs;
const BRIDGE: &str = r#"
const seed = SEED;
const theme = {lang:"zh", dark:seed.dark, theme:seed.dark?"dark":"light"};
document.documentElement.style.colorScheme=theme.theme;
let settings=seed.options;
globalThis.magpie = {
  ready:Promise.resolve(theme),onTheme:fn=>{fn(theme);return ()=>{};},
  read:async (what,{period="today"}={})=>{
    if(what!=="usage:summary" || !seed.summary[period]) throw Error("Permission unavailable");
    return seed.summary[period];
  },
  options:{get:async()=>settings,set:async next=>{
    if (!next || typeof next!=="object" || Array.isArray(next)) throw Error("Invalid settings");
    settings=next;
    parent.postMessage({type:"bit-api.page-options",options:next},"*");
    return settings;
  }}
};
"#;
fn invalid() -> Error {
    Error::bad("页面资源无效或缺失")
}
pub(super) fn resource(dir: &Path, name: &str) -> Result<PathBuf> {
    if name.contains(['\\', ':', '\0']) || name.len() > 512 || dir.is_symlink() {
        return Err(invalid());
    }
    let mut path = dir.to_path_buf();
    for p in Path::new(name.trim_start_matches("./")).components() {
        if !matches!(p, Component::Normal(_)) {
            return Err(invalid());
        }
        path.push(p);
        if path.is_symlink() {
            return Err(invalid());
        }
    }
    if !path.is_file() || path.metadata().map_err(|_| invalid())?.len() > 2 << 20 {
        return Err(invalid());
    }
    Ok(path)
}
fn files(dir: &Path, root: &Path, map: &mut BTreeMap<String, PathBuf>) -> Result<()> {
    for f in fs::read_dir(dir).map_err(|_| invalid())? {
        let p = f.map_err(|_| invalid())?.path();
        if p.is_symlink() {
            return Err(invalid());
        }
        if p.is_dir() {
            files(&p, root, map)?
        } else {
            map.insert(
                p.strip_prefix(root)
                    .map_err(|_| invalid())?
                    .to_string_lossy()
                    .replace('\\', "/"),
                p,
            );
        }
    }
    Ok(())
}
pub(super) async fn digest(root: &Path) -> Result<String> {
    let root = root.to_owned();
    tokio::task::spawn_blocking(move || package_digest(&root))
        .await
        .map_err(|_| invalid())?
}
fn package_digest(root: &Path) -> Result<String> {
    let mut list = BTreeMap::new();
    files(root, root, &mut list)?;
    for n in [
        "lib/server.mjs",
        "lib/engine/index.mjs",
        "ui/index.html",
        "ui/app.js",
        "ui/style.css",
        "page/index.html",
    ] {
        if !list.contains_key(n) {
            return Err(invalid());
        }
    }
    let mut sha = Sha256::new();
    for (name, path) in list {
        sha.update(name.as_bytes());
        sha.update([0]);
        sha.update(Sha256::digest(fs::read(path).map_err(|_| invalid())?))
    }
    Ok(hex::encode(sha.finalize()))
}
fn summary(c: &Connection) -> Result<Value> {
    let mut out = json!({});
    for (key, days) in [("today", 0), ("7d", 6), ("30d", 29)] {
        let since = (now() + 28800) / 86400 * 86400 - 28800 - days * 86400;
        let models = rows(
            c,
            "SELECT model,sum(requests) calls,sum(CASE WHEN reason<>'done' THEN requests ELSE 0 END) errors,
     sum(coalesce(inputs,0)) input,sum(coalesce(output_tokens,0)) output,
     sum(coalesce(rd,0)) cacheRead,sum(coalesce(actual_cost,0)) cost
     FROM usage_daily WHERE day>=? GROUP BY model ORDER BY calls DESC",
            [since],
        )?;
        let stamp = time::OffsetDateTime::from_unix_timestamp(since)
            .map_err(|_| invalid())?
            .to_offset(time::UtcOffset::from_hms(8, 0, 0).unwrap())
            .format(&time::format_description::well_known::Rfc3339)
            .map_err(|_| invalid())?;
        let mut x = json!({"models":models,"since":stamp});
        for k in ["calls", "errors", "input", "output", "cacheRead"] {
            x[k] = json!(models.iter().map(|v| int(&v[k])).sum::<i64>())
        }
        x["cost"] = json!(wallet::total(models.iter().map(|v| num(&v["cost"]))));
        out[key] = x;
    }
    Ok(out)
}
pub(super) fn document(app: &App, c: &Connection, p: &Value, dark: bool) -> Result<String> {
    let html = resource(
        &root(app, p)?.join("package"),
        required(&p["details"], "file")?,
    )?;
    if !matches!(
        html.extension().and_then(|s| s.to_str()),
        Some("html" | "htm")
    ) {
        return Err(invalid());
    }
    let text = fs::read_to_string(&html).map_err(|_| invalid())?;
    let seed = json!({"options":p["options"],"dark":dark,"summary":if channels::has(&p["permissions"],"usage:summary"){summary(c)?}else{json!({})}});
    let script = STANDARD.encode(BRIDGE.replace("SEED", &seed.to_string()));
    let mut result = format!(
        r#"<!doctype html><meta charset="utf-8"><meta http-equiv="Content-Security-Policy" content="default-src 'none'; script-src data:; style-src data: 'unsafe-inline'; img-src data:; font-src data:; form-action 'none'; base-uri 'none'; connect-src 'none'"><script src="data:text/javascript;base64,{script}"></script>"#
    );
    let re = Regex::new(r#"(?i)\b(src|href)\s*=\s*["']([^"']+)["']"#).unwrap();
    let mut start = 0;
    for m in re.captures_iter(&text) {
        let whole = m.get(0).unwrap();
        let name = &m[2];
        let mime = match name.rsplit('.').next().unwrap_or("") {
            "js" | "mjs" => "text/javascript",
            "css" => "text/css",
            "svg" => "image/svg+xml",
            "png" => "image/png",
            "jpg" | "jpeg" => "image/jpeg",
            "webp" => "image/webp",
            _ => continue,
        };
        let bytes = if name.trim_start_matches("./") == "_magpie/bridge.js" {
            vec![]
        } else {
            fs::read(resource(html.parent().unwrap(), name)?).map_err(|_| invalid())?
        };
        result.push_str(&text[start..whole.start()]);
        start = whole.end();
        result.push_str(&format!(
            r#"{}="data:{mime};base64,{}""#,
            &m[1],
            STANDARD.encode(bytes)
        ));
        if result.len() > 12 << 20 {
            return Err(invalid());
        }
    }
    result.push_str(&text[start..]);
    Ok(result)
}
pub(super) struct Service {
    worker: runtime::Worker,
    info: Value,
    bundle: String,
}
impl Service {
    fn matches(&self, item: &Value) -> bool {
        self.bundle == item["bundle"] && self.worker.alive()
    }
}
pub(super) fn running(app: &App) -> bool {
    app.market
        .service
        .try_lock()
        .is_ok_and(|mut slot| slot.as_mut().is_some_and(|s| s.worker.alive()))
}
pub(super) async fn resume(app: &App) -> Result<()> {
    if !running(app) && page(app).await?["enabled"] == true {
        connect(app).await?;
    }
    Ok(())
}
async fn start(app: &App, item: &Value) -> Result<Service> {
    let path = root(app, item)?.join("package");
    if item["integrity"] != catalog::DIGEST || digest(&path).await? != item["digest"] {
        return Err(invalid());
    }
    let mut worker = runtime::Worker::start(app, &path, "fingerprint", "", false).await?;
    let info = tokio::time::timeout(Duration::from_secs(12), worker.line())
        .await
        .map_err(|_| invalid())??;
    if !(1..65536).contains(&int(&info["port"])) {
        return Err(invalid());
    }
    required(&info, "key")?;
    required(&info, "secret")?;
    Ok(Service {
        worker,
        info,
        bundle: required(item, "bundle")?.into(),
    })
}
async fn page(app: &App) -> Result<Value> {
    app.db.run(|c| setting(c, PAGE, json!({}))).await
}
async fn connect(app: &App) -> Result<(Value, Value)> {
    let mut guard = app.market.service.lock().await;
    let item = page(app).await?;
    if item["enabled"] != true {
        return Err(Error::conflict("页面插件未启用"));
    }
    if !guard.as_ref().is_some_and(|s| s.matches(&item)) {
        *guard = Some(start(app, &item).await?)
    }
    let service = guard.as_ref().unwrap();
    service.worker.admit().await?;
    Ok((item, service.info.clone()))
}
pub(super) async fn change(app: &App, b: &Value) -> Result<Value> {
    let mut guard = app.market.service.lock().await;
    let mut item = page(app).await?;
    if !item["integrity"].is_string() || item["integrity"] != b["integrity"] {
        return Err(Error::conflict("版本已变更"));
    }
    let action = required(b, "action")?;
    let original = item.clone();
    let reuse = action == "enable" && guard.as_ref().is_some_and(|s| s.matches(&item));
    let next = match action {
        "enable" => {
            item["enabled"] = json!(true);
            if reuse {
                guard.as_ref().unwrap().worker.admit().await?;
                None
            } else {
                Some(start(app, &item).await?)
            }
        }
        "disable" => {
            item["enabled"] = json!(false);
            None
        }
        "uninstall" | "delete" if action == "delete" || item["enabled"] != true => {
            if action == "delete" {
                lifecycle::confirm(b, FINGERPRINT)?;
            }
            item = json!({});
            None
        }
        _ => return Err(Error::conflict("请检查插件状态")),
    };
    let saved = item.clone();
    let deleting = action == "delete";
    app.db
        .run(move |c| {
            write(c, |tx| {
                if setting(tx, PAGE, json!({}))? != original {
                    return Err(Error::conflict("版本已变更"));
                }
                if deleting {
                    lifecycle::delete(tx, &format!("package:{FINGERPRINT}"))?;
                }
                put_setting(tx, PAGE, &saved)
            })
        })
        .await?;
    // Leave the current service alive if the settings transaction fails.
    if !reuse {
        *guard = next;
    }
    let mut result = extension(app, item);
    if result.is_object() {
        result["running"] = json!(guard.is_some())
    }
    Ok(json!({"page":result}))
}
pub(super) async fn ui(app: &App) -> Result<Value> {
    let (item, _) = connect(app).await?;
    let ui = root(app, &item)?.join("package/ui");
    let mut list = BTreeMap::new();
    files(&ui, &ui, &mut list)?;
    let mut modules = json!({});
    let re = Regex::new(r#"(\bfrom\s+["'])(\.\.?/[^"']+\.js)(["'])"#).unwrap();
    let sync = Regex::new(r#"(?s)button\(t\("prov.syncNow"\).*?\} \}\),"#).unwrap();
    let toggle = Regex::new(r#"toggle\(\{ label: t\("bank.sdkAuto"\).*?\}\)\),"#).unwrap();
    for (name, file) in list {
        if !name.ends_with(".js") {
            continue;
        }
        let mut src = fs::read_to_string(file).map_err(|_| invalid())?;
        if name == "views/detect.js" {
            src = src.replace(", syncInfo, syncBtn)", ")")
        }
        if name == "views/settings.js" {
            src = sync
                .replace(&src, "")
                .replace(", gateway),\n    auto, orderLine", "),\n    orderLine");
            src = toggle.replace(&src, "null),").into_owned();
        }
        let url = url::Url::parse(&format!("https://local/{name}")).map_err(|_| invalid())?;
        let code = re.replace_all(&src, |m: &regex::Captures| {
            format!(
                "{}fp{}{}",
                &m[1],
                url.join(&m[2])
                    .map(|u| u.path().to_string())
                    .unwrap_or_default(),
                &m[3]
            )
        });
        modules[format!("fp/{name}")] = json!(code);
    }
    Ok(
        json!({"modules":modules,"style":fs::read_to_string(ui.join("style.css")).map_err(|_|invalid())?}),
    )
}
pub(crate) async fn proxy(app: &App, cx: &Call, path: &str, raw: bytes::Bytes) -> Result<Response> {
    if !matches!(
        cx.method.as_str(),
        "GET" | "POST" | "PUT" | "PATCH" | "DELETE"
    ) || path
        .split('/')
        .any(|x| matches!(x, "." | ".." | "") || x.contains(['\\', '%']))
        || raw.len() > 4 << 20
    {
        return Err(Error::bad("无效的插件请求"));
    }
    let (_, h) = connect(app).await?;
    let url = format!("http://127.0.0.1:{}/api/{path}", int(&h["port"]));
    let res = app
        .client
        .request(cx.method.parse().map_err(|_| invalid())?, url)
        .query(&cx.q)
        .body(raw)
        .header("x-bitapi-page", required(&h, "secret")?)
        .header("x-fplab-key", required(&h, "key")?)
        .header("content-type", "application/json")
        .timeout(Duration::from_secs(90))
        .send()
        .await
        .map_err(|_| Error::upstream("页面服务不可用"))?;
    let media = res
        .headers()
        .get(header::CONTENT_TYPE)
        .and_then(|h| h.to_str().ok())
        .unwrap_or("")
        .split(';')
        .next()
        .unwrap_or("")
        .to_owned();
    if res.status().is_redirection()
        || !matches!(media.as_str(), "application/json" | "text/event-stream")
    {
        return Err(invalid());
    }
    Ok((
        res.status(),
        [
            (header::CONTENT_TYPE, media),
            (header::CACHE_CONTROL, "no-store".to_string()),
        ],
        axum::body::Body::from_stream(res.bytes_stream()),
    )
        .into_response())
}
