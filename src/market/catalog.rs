use super::*;
use std::collections::BTreeMap;

const REGISTRY: &str =
    "https://raw.githubusercontent.com/magpie-community/plugins/main/registry.json";
pub(super) const DIGEST: &str = "sha512-Udzvw6Fk601fA2Mr/eFR233THe6mvSL/r5xXu8maf68afSOP61u9HqJRMjquVdY+dVLZ70eDfXMh7oiXkX+/sA==";
pub(super) fn valid(re: &str, s: &str) -> bool {
    regex::Regex::new(re).unwrap().is_match(s)
}
fn npm(s: &str) -> bool {
    s.len() <= 214 && valid(r"^(@[a-z0-9][a-z0-9._-]*/)?[a-z0-9][a-z0-9._-]*$", s)
}
fn version(s: &str) -> bool {
    s.len() <= 80 && valid(r"^\d+\.\d+\.\d+([-+][A-Za-z0-9.-]+)?$", s)
}
fn repo(s: &str) -> bool {
    valid(
        r"^[A-Za-z0-9][A-Za-z0-9-]{0,38}/[A-Za-z0-9_][A-Za-z0-9_.-]{0,99}$",
        s,
    )
}
fn label(v: &Value, max: usize) -> String {
    text(v)
        .trim()
        .chars()
        .filter(|c| !c.is_control())
        .take(max)
        .collect()
}
pub(super) async fn download(app: &App, url: &str, cap: usize, progress: bool) -> Result<Vec<u8>> {
    let parsed = url::Url::parse(url).map_err(|_| Error::bad("来源地址无效"))?;
    if parsed.scheme() != "https" || !parsed.username().is_empty() || parsed.password().is_some() {
        return Err(Error::bad("来源须为 HTTPS 地址"));
    }
    let mut res = app
        .client
        .get(parsed)
        .header("User-Agent", "bit-api-market")
        .timeout(Duration::from_secs(if progress { 75 } else { 12 }))
        .send()
        .await
        .map_err(|_| Error::upstream("无法连接插件来源"))?;
    if !res.status().is_success() {
        return Err(Error::upstream(format!(
            "插件源 HTTP {}",
            res.status().as_u16()
        )));
    }
    let total = res.content_length().unwrap_or(0);
    if total > cap as u64 {
        return Err(Error::bad("插件文件过大"));
    }
    let mut buf = Vec::new();
    while let Some(chunk) = res
        .chunk()
        .await
        .map_err(|_| Error::upstream("插件下载中断"))?
    {
        if buf.len() + chunk.len() > cap {
            return Err(Error::bad("插件文件过大"));
        }
        buf.extend_from_slice(&chunk);
        if progress {
            app.market.stage("download", buf.len(), total)
        }
    }
    Ok(buf)
}
pub(super) fn entry(package: &str, m: &Value) -> Value {
    let mut ids = m["providers"].as_array().cloned().unwrap_or_default();
    if let Some(map) = m["providers"].as_object() {
        ids = map.keys().map(|s| json!(s)).collect()
    }
    ids.retain(|x| !text(x).is_empty());
    ids.truncate(24);
    let kind = if !ids.is_empty() {
        "provider"
    } else if let Some(k) = ["agent", "middleware", "tools", "page"]
        .into_iter()
        .find(|k| m["kind"] == *k || !m[*k].is_null())
    {
        k
    } else if !m["hooks"].is_null() {
        "middleware"
    } else {
        "unknown"
    };
    let name = label(&m["name"], 96);
    let icon = label(&m["icon"], 64);
    json!({"package":package,"name":if name.is_empty(){package}else{&name},"kind":kind,"providers":ids,"summary":label(&m["summary"],300),"icon":if icon.bytes().all(|c|c.is_ascii_lowercase()||c.is_ascii_digit()||c==b'-'){icon}else{String::new()},"page_supported":package==FINGERPRINT})
}
async fn fetch(app: &App, url: &str) -> Result<Value> {
    let raw = download(app, url, 6 << 20, false).await?;
    serde_json::from_slice(&raw).map_err(|_| Error::bad("插件来源返回了无效的 JSON"))
}
async fn catalog(app: &App, url: &str, refresh: bool) -> Result<Vec<Value>> {
    if !refresh
        && let Some((at, items)) = app.market.cache.lock().await.get(url)
        && *at > now() - 600
    {
        return Ok(items.clone());
    }
    let doc = fetch(app, url).await?;
    let items = doc["plugins"]
        .as_array()
        .into_iter()
        .flatten()
        .filter_map(|item| {
            let p = text(&item["package"]);
            if !npm(p) {
                return None;
            }
            let row = entry(p, item);
            (row["kind"] != "unknown").then_some(row)
        })
        .collect::<Vec<_>>();
    if items.is_empty() {
        return Err(Error::bad("未找到有效的插件目录"));
    }
    app.market
        .cache
        .lock()
        .await
        .insert(url.to_owned(), (now(), items.clone()));
    Ok(items)
}
async fn sources(app: &App) -> Result<Value> {
    app.db
        .run(|c| setting(c, "magpie_sources", json!([])))
        .await
}
pub(super) async fn set(app: &App, b: &Value) -> Result<Value> {
    let mut urls = api_fields::list_values(&b["urls"])?;
    if urls.len() > 4 || !b["urls"].is_array() {
        return Err(Error::bad("最多添加四个目录"));
    }
    urls.retain(|s| s != REGISTRY);
    for url in &urls {
        if !valid(
            r"^https://raw\.githubusercontent\.com/([A-Za-z0-9._-]+/){3,}[A-Za-z0-9._-]+\.json$",
            url,
        ) || url.split('/').any(|s| matches!(s, "." | ".."))
        {
            return Err(Error::bad("请填写 GitHub Raw 的 JSON 地址"));
        }
        catalog(app, url, false).await?;
    }
    app.db
        .run(move |c| {
            put_setting(c, "magpie_sources", &json!(urls))?;
            Ok(json!({"sources":urls}))
        })
        .await
}
async fn listed(app: &App, refresh: bool) -> Result<(BTreeMap<String, Value>, String, Value)> {
    let extra = sources(app).await?;
    let mut urls = vec![REGISTRY.to_owned()];
    urls.extend(api_fields::list_values(&extra)?);
    urls.extend(
        opt("MAGPIE_MARKETS", "")
            .split(',')
            .map(str::trim)
            .filter(|s| s.starts_with("https://"))
            .map(String::from),
    );
    let mut jobs = vec![];
    for url in urls.into_iter().take(12) {
        let a = app.clone();
        jobs.push(async move { catalog(&a, &url, refresh).await });
    }
    let results = futures_util::future::join_all(jobs).await;
    let mut map = BTreeMap::new();
    let mut error = String::new();
    for result in results {
        match result {
            Ok(rows) => {
                for r in rows {
                    map.entry(text(&r["package"]).to_owned()).or_insert(r);
                }
            }
            Err(e) => error = e.1,
        }
    }
    map.entry(FINGERPRINT.to_owned()).or_insert_with(||entry(FINGERPRINT,&json!({"name":"模型指纹检测","kind":"page","summary":"检测模型指纹，查看检测记录、信任看板和趋势。"})));
    Ok((map, error, extra))
}
pub(super) async fn list(app: &App, refresh: bool) -> Result<Value> {
    let (all, error, extra) = listed(app, refresh).await?;
    let (entries, extensions): (Vec<_>, Vec<_>) = all
        .into_values()
        .partition(|r| matches!(text(&r["kind"]), "provider" | "unknown"));
    let runtime = runtime::node().await.err().map(|e| e.1).unwrap_or_default();
    Ok(
        json!({"entries":entries,"extensions":extensions,"sources":extra,"error":error,"runtime_error":runtime,"bun":runtime::bun().await}),
    )
}
fn query(base: &str, pairs: &[(&str, &str)]) -> String {
    url::Url::parse_with_params(base, pairs)
        .unwrap()
        .to_string()
}
fn github(s: &str) -> Result<(&str, &str)> {
    let path = s
        .trim()
        .trim_end_matches('/')
        .trim_start_matches("https://github.com/")
        .trim_start_matches("github:")
        .trim_end_matches(".git");
    let (repo_name, branch) = path
        .split_once("/tree/")
        .or_else(|| path.split_once('#'))
        .unwrap_or((path, "HEAD"));
    if !repo(repo_name) || !valid(r"^[A-Za-z0-9_][A-Za-z0-9_.-]{0,120}$", branch) {
        return Err(Error::bad("请填写公开 GitHub 仓库地址"));
    }
    Ok((repo_name, branch))
}
pub(super) async fn search(app: &App, cx: &Call) -> Result<Value> {
    let source = cx.query("source");
    let page = cx.n("page", 1);
    let q = cx.query("q").trim();
    if !(1..=10).contains(&page) || q.len() > 256 || !matches!(source, "npm" | "github") {
        return Err(Error::bad("搜索条件无效"));
    }
    if source == "github" {
        if q.contains('/') || q.starts_with("github:") {
            let (repo, branch) = github(q)?;
            let r = git_release(app, repo, branch).await?;
            return Ok(json!({"items":[r.meta],"more":false,"error":""}));
        }
        let url = query(
            "https://api.github.com/search/repositories",
            &[
                (
                    "q",
                    &format!("topic:magpie-plugin archived:false fork:false {q}"),
                ),
                ("sort", "stars"),
                ("per_page", "100"),
                ("page", &page.to_string()),
            ],
        );
        let v = fetch(app, &url).await?;
        let mut items = vec![];
        for x in v["items"].as_array().into_iter().flatten() {
            let name = text(&x["full_name"]);
            if !repo(name) || x["fork"] == true || x["archived"] == true {
                continue;
            }
            let mut item = entry(
                &format!("github:{}", name.to_lowercase()),
                &json!({"name":x["name"],"summary":x["description"]}),
            );
            item["kind"] = json!("github");
            item["source"] = json!("github");
            item["repository"] = json!(format!("https://github.com/{name}"));
            items.push(item)
        }
        return Ok(
            json!({"items":items,"more":page<10&&int(&v["total_count"])>page*100,"error":""}),
        );
    }
    if q.is_empty() {
        return Err(Error::bad("请输入关键词"));
    }
    let urls = [
        format!("{q} magpie"),
        format!("{q} opencode"),
        format!("keywords:pi-package {q}"),
    ]
    .map(|term| {
        query(
            "https://registry.npmjs.org/-/v1/search",
            &[
                ("text", &term),
                ("size", "60"),
                ("from", &((page - 1) * 60).to_string()),
            ],
        )
    });
    let (listed, one, two, three) = tokio::join!(
        listed(app, false),
        fetch(app, &urls[0]),
        fetch(app, &urls[1]),
        fetch(app, &urls[2])
    );
    let data = [one, two, three];
    let (trusted, _, _) = listed?;
    let mut found = BTreeMap::new();
    let mut more = false;
    let mut error = String::new();
    for res in data {
        let v = match res {
            Ok(v) => v,
            Err(e) => {
                error = e.1;
                continue;
            }
        };
        more |= int(&v["total"]) > page * 60;
        for row in v["objects"].as_array().into_iter().flatten() {
            let p = &row["package"];
            let name = text(&p["name"]);
            let tags = format!("{name} {}", p["keywords"]).to_lowercase();
            if !npm(name)
                || !["magpie", "opencode", "pi-package"]
                    .iter()
                    .any(|s| tags.contains(s))
            {
                continue;
            }
            let mut item = trusted
                .get(name)
                .cloned()
                .unwrap_or_else(|| entry(name, &json!({"summary":p["description"]})));
            if !trusted.contains_key(name) && !allowed(name) {
                item["blocked"] = json!("未加入受信任目录")
            }
            item["version"] = p["version"].clone();
            item["source"] = json!("npm");
            found.insert(name.to_owned(), item);
        }
    }
    Ok(json!({"items":found.into_values().collect::<Vec<_>>(),"more":more&&page<10,"error":error}))
}
fn allowed(name: &str) -> bool {
    name.starts_with("@magpie-community/")
        || opt("MAGPIE_PACKAGES", "")
            .split(',')
            .any(|s| s.trim() == name)
}
pub(super) struct Release {
    pub meta: Value,
    pub url: String,
    pub deps: Value,
}
pub(super) fn git_digest(p: &str, sha: &str, raw: &[u8]) -> String {
    integrity(&[p.as_bytes(), b"\0", sha.as_bytes(), b"\0", raw].concat())
}
async fn git_release(app: &App, path: &str, branch: &str) -> Result<Release> {
    let sha = if valid("^[a-f0-9]{40}$", branch) {
        branch.to_owned()
    } else {
        let commit = fetch(
            app,
            &format!("https://api.github.com/repos/{path}/commits/{branch}"),
        )
        .await?;
        required(&commit, "sha")?.to_owned()
    };
    if !valid("^[a-f0-9]{40}$", &sha) {
        return Err(Error::bad("无效的 GitHub 提交"));
    }
    let raw = download(
        app,
        &format!("https://raw.githubusercontent.com/{path}/{sha}/package.json"),
        512 << 10,
        false,
    )
    .await?;
    let pkg = format!("github:{}", path.to_lowercase());
    let info: Value =
        serde_json::from_slice(&raw).map_err(|_| Error::bad("无效的 GitHub 插件清单"))?;
    let mut meta = entry(&pkg, &info["magpie"]);
    if meta["kind"] == "unknown" {
        let tags = format!("{} {}", info["name"], info["keywords"]);
        meta["kind"] = json!(
            if tags.contains("tools") || tags.contains("opencode-tool") {
                "tools"
            } else if tags.contains("magpie")
                || tags.contains("opencode")
                || info["magpie"].is_object()
            {
                "provider"
            } else {
                return Err(Error::bad("未找到可识别的插件声明"));
            }
        );
    }
    meta["repository"] = json!(format!("https://github.com/{path}"));
    meta["revision"] = json!(sha);
    meta["source"] = json!("github");
    meta["integrity"] = json!(git_digest(&pkg, &sha, &raw));
    release(
        meta,
        &info,
        format!("https://codeload.github.com/{path}/tar.gz/{sha}"),
    )
}
pub(super) fn release(mut meta: Value, info: &Value, url: String) -> Result<Release> {
    let pkg = required(&meta, "package")?.to_string();
    if !npm(text(&info["name"]))
        || !version(text(&info["version"]))
        || !text(&meta["integrity"]).starts_with("sha512-")
        || text(&meta["integrity"]).len() != 95
    {
        return Err(Error::bad("清单名称、版本或摘要不正确"));
    }
    let deps = info.get("dependencies").cloned().unwrap_or(json!({}));
    let mut specs = vec![];
    for (k, v) in deps.as_object().ok_or_else(|| Error::bad("依赖无效"))? {
        if specs.len() >= 64 || !npm(k) || !valid(r"^[0-9a-zA-Z*.^~|<>= +_-]{1,100}$", text(v)) {
            return Err(Error::bad("仅支持 npm 版本依赖"));
        }
        specs.push(format!("{k}@{}", text(v)));
    }
    let m = &info["magpie"];
    let permissions = m.get("permissions").cloned().unwrap_or(json!([]));
    if permissions
        .as_array()
        .is_none_or(|a| a.iter().any(|x| !x.is_string() || text(x).len() > 96))
    {
        return Err(Error::bad("权限声明无效"));
    }
    if pkg == FINGERPRINT {
        if meta["integrity"] != DIGEST
            || info["version"] != "0.1.4"
            || m["page"]["file"] != "page/index.html"
            || !m["page"]["service"].is_object()
            || permissions != json!([])
            || !specs.is_empty()
        {
            return Err(Error::bad("指纹页面仅支持已核对的 0.1.4 发布包"));
        }
        meta["kind"] = json!("page");
    } else if meta["kind"] == "page"
        && (!m["page"]["file"].is_string()
            || !m["page"]["service"].is_null()
            || permissions
                .as_array()
                .unwrap()
                .iter()
                .any(|p| p != "usage:summary"))
    {
        return Err(Error::bad("页面服务或权限不受支持"));
    }
    if meta["kind"] == "unknown" {
        meta["kind"] = json!("provider")
    }
    meta["npm_name"] = info["name"].clone();
    meta["version"] = info["version"].clone();
    meta["dependencies"] = json!(specs);
    meta["permissions"] = permissions;
    if text(&meta["summary"]).is_empty() {
        meta["summary"] = json!(label(&info["description"], 300))
    }
    meta["extension"] = json!(meta["kind"] != "provider" && pkg != FINGERPRINT);
    Ok(Release { meta, url, deps })
}
pub(super) async fn resolve(
    app: &App,
    package: &str,
    v: &str,
    sha: &str,
    lookup: bool,
) -> Result<Release> {
    if let Some(path) = package.strip_prefix("github:") {
        if !repo(path) || !sha.is_empty() && !valid("^[0-9a-f]{40}$", sha) {
            return Err(Error::bad("GitHub 地址或版本无效"));
        }
        return git_release(app, path, if sha.is_empty() { "HEAD" } else { sha }).await;
    }
    if !npm(package) || !v.is_empty() && !version(v) {
        return Err(Error::bad("请填写完整的 npm 包名和版本"));
    }
    let target = if !v.is_empty() {
        v
    } else if package == FINGERPRINT {
        "0.1.4"
    } else {
        "latest"
    };
    let url = format!(
        "https://registry.npmjs.org/{}/{target}",
        package.replace('/', "%2f")
    );
    let info = match fetch(app, &url).await {
        Ok(x) => x,
        Err(_) if package == FINGERPRINT => {
            json!({"version":"0.1.4","name":FINGERPRINT,"magpie":{"kind":"page","name":"模型指纹检测","page":{"file":"page/index.html","service":{}}},"dist":{"integrity":DIGEST,"tarball":"https://registry.npmjs.org/magpie-fingerprint-lab/-/magpie-fingerprint-lab-0.1.4.tgz"}})
        }
        Err(e) => return Err(e),
    };
    if info["name"] != package || !v.is_empty() && info["version"] != v {
        return Err(Error::bad("发布包名或版本不符"));
    }
    let mut meta = entry(package, &info["magpie"]);
    if package != FINGERPRINT
        && (!allowed(package) || !matches!(text(&meta["kind"]), "provider" | "unknown"))
    {
        let (mut all, _, _) = listed(app, false).await?;
        if let Some(listing) = all.remove(package) {
            meta["kind"] = listing["kind"].clone()
        } else if lookup {
            meta["blocked"] = json!("该包不在插件目录或本站允许列表中")
        } else {
            return Err(Error::forbidden("该包不在插件目录或本站允许列表中"));
        }
    }
    meta["integrity"] = info["dist"]["integrity"].clone();
    meta["source"] = json!("npm");
    let u = required(&info["dist"], "tarball")?;
    if !u.starts_with("https://registry.npmjs.org/") {
        return Err(Error::bad("发布源不受信任"));
    }
    release(meta, &info, u.to_owned())
}
