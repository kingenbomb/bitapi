use super::*;
use catalog::Release;
use flate2::read::GzDecoder;
use std::fs;

fn invalid() -> Error {
    Error::bad("安装包内容或目录结构无效")
}
fn check_prior(c: &Connection, meta: &Value) -> Result<Value> {
    let pkg = required(meta, "package")?;
    let prev = prior(c, pkg)?;
    if meta["mode"].is_null()
        && (prev["enabled"] == true
            || prev["providers"].as_object().is_some_and(|m| {
                m.keys().any(|id| {
                    setting(c, &state_key(id), json!({})).is_ok_and(|s| s["enabled"] == true)
                })
            }))
    {
        return Err(Error::conflict("请先停用已安装版本"));
    }
    if !prev["integrity"].is_null() && prev["providers"].is_object() != (meta["kind"] == "provider")
    {
        return Err(Error::conflict("不能变更已安装插件类型"));
    }
    Ok(prev)
}
async fn resolve(app: &App, b: &Value) -> Result<Release> {
    let package = required(b, "package")?;
    runtime::node().await?;
    let mut release = catalog::resolve(
        app,
        package,
        text(&b["version"]),
        text(&b["revision"]),
        false,
    )
    .await?;
    if release.deps != json!({}) && !runtime::bun().await {
        return Err(Error::conflict("该插件需要 Bun 安装依赖"));
    }
    let meta = release.meta.clone();
    let prior = app.db.run(move |c| check_prior(c, &meta)).await?;
    release.meta["previous"] = prior["integrity"].clone();
    release.meta["previous_version"] = prior["version"].clone();
    Ok(release)
}
pub(super) async fn preview(app: &App, b: &Value) -> Result<Value> {
    Ok(resolve(app, b).await?.meta)
}

fn unpack(root: &Path, data: &[u8], release: &Release, room: u64) -> Result<Value> {
    let m = &release.meta;
    let github = m["revision"].is_string();
    if !github && integrity(data) != m["integrity"] {
        return Err(Error::conflict("下载包与确认版本不一致"));
    }
    if m["source"] == "upload" {
        return upload::unpack(data, Some((root, room)));
    }
    let mut archive = tar::Archive::new(GzDecoder::new(data));
    let dir = root.join("package");
    fs::create_dir(&dir).map_err(|_| invalid())?;
    let mut size = 0u64;
    let mut prefix = None;
    for (i, entry) in archive.entries().map_err(|_| invalid())?.enumerate() {
        let mut e = entry.map_err(|_| invalid())?;
        size = size.saturating_add(e.size());
        if i > 6000 || size > 96 << 20 || e.size() > 24 << 20 {
            return Err(invalid());
        }
        space::check(size, room)?;
        let path = e.path().map_err(|_| invalid())?.to_path_buf();
        let Some(s) = path.to_str() else {
            return Err(invalid());
        };
        let kind = e.header().entry_type();
        if s.len() > 512
            || s.contains(['\\', ':', '\0'])
            || !(kind.is_dir() || kind.is_file())
            || path
                .components()
                .any(|p| !matches!(p, Component::Normal(_)))
        {
            return Err(invalid());
        }
        let mut components = path.components();
        let top = components
            .next()
            .and_then(|v| v.as_os_str().to_str())
            .ok_or_else(invalid)?;
        if prefix.get_or_insert_with(|| top.to_owned()) != top
            || github && !top.ends_with(text(&m["revision"]))
            || !github && top != "package" && !(m["package"] == FINGERPRINT && top == FINGERPRINT)
        {
            return Err(invalid());
        }
        let rest = components.as_path();
        if rest.as_os_str().is_empty() {
            if kind.is_dir() {
                continue;
            }
            return Err(invalid());
        }
        if rest
            .components()
            .any(|p| p.as_os_str().eq_ignore_ascii_case("node_modules"))
        {
            return Err(invalid());
        }
        let dest = dir.join(rest);
        if kind.is_dir() {
            fs::create_dir_all(&dest).map_err(|_| invalid())?;
            continue;
        }
        fs::create_dir_all(dest.parent().ok_or_else(invalid)?).map_err(|_| invalid())?;
        let mut file = fs::File::create_new(&dest).map_err(|_| invalid())?;
        let length = std::io::copy(&mut e, &mut file).map_err(|_| invalid())?;
        if length != e.size() {
            return Err(invalid());
        }
    }
    let raw = fs::read(dir.join("package.json")).map_err(|_| invalid())?;
    if github
        && catalog::git_digest(text(&m["package"]), text(&m["revision"]), &raw) != m["integrity"]
    {
        return Err(invalid());
    }
    let mut info: Value = serde_json::from_slice(&raw).map_err(|_| invalid())?;
    if info["name"] != m["npm_name"] || info["version"] != m["version"] {
        return Err(invalid());
    }
    if info["dist"].is_null() {
        info["dist"] = json!({})
    }
    let check = catalog::release(m.clone(), &info, release.url.clone())?;
    if check.deps != release.deps || check.meta["permissions"] != m["permissions"] {
        return Err(invalid());
    }
    Ok(info)
}
async fn dependencies(root: &Path, deps: &Value, room: u64) -> Result<()> {
    if deps == &json!({}) {
        return Ok(());
    }
    let work = tempfile::Builder::new()
        .prefix("deps-")
        .tempdir_in(root)
        .map_err(|_| invalid())?;
    let path = work.path();
    let manifest = json!({"private":true,"dependencies":deps}).to_string();
    space::check(manifest.len() as u64, room)?;
    space::verify(root, room - manifest.len() as u64).await?;
    fs::write(path.join("package.json"), manifest).map_err(|_| invalid())?;
    let mut cmd = runtime::command("bun");
    cmd.current_dir(path)
        .env("HOME", path)
        .env("USERPROFILE", path)
        .env("BUN_INSTALL_CACHE_DIR", path.join(".cache"))
        .env("TMPDIR", path)
        .env("TEMP", path)
        .env("TMP", path)
        .args([
            "install",
            "--ignore-scripts",
            "--production",
            "--no-progress",
            "--backend=copyfile",
            "--linker=hoisted",
            "--registry=https://registry.npmjs.org/",
        ])
        .stdout(std::process::Stdio::null());
    let failed = || Error::conflict("依赖安装失败，请检查 Bun 及网络");
    let mut child = cmd.spawn().map_err(|_| failed())?;
    let result = tokio::time::timeout(Duration::from_secs(90), async {
        loop {
            tokio::select! {
                status = child.wait() => {
                    if !status.is_ok_and(|s| s.success()) {
                        return Err(failed());
                    }
                    return space::verify(root, room).await;
                }
                _ = tokio::time::sleep(Duration::from_secs(1)) => space::verify(root, room).await?,
            }
        }
    })
    .await
    .unwrap_or_else(|_| Err(failed()));
    if let Err(e) = result {
        let _ = child.kill().await;
        return Err(e);
    }
    fs::rename(path.join("node_modules"), root.join("node_modules")).map_err(|_| invalid())?;
    // Never publish Bun's transient cache as part of the permanent bundle.
    work.close()
        .map_err(|_| Error::conflict("依赖暂存清理失败，已停止安装"))
}
async fn inspect(app: &App, dir: &Path, meta: &Value) -> Result<Value> {
    let mut worker = runtime::Worker::start(app, dir, text(&meta["kind"]), "", false).await?;
    let info = worker.invoke(json!({"operation":"inspect"}), 15).await;
    // Windows holds the staging directory until the inspecting process exits.
    worker.stop().await?;
    let info = info?;
    if !info.is_object() || info.to_string().len() > 512 << 10 {
        return Err(invalid());
    }
    if meta["kind"] != "provider" {
        return Ok(info);
    }
    let mut all = json!({});
    for p in info["providers"].as_array().into_iter().flatten().take(32) {
        let remote = text(&p["id"]);
        if !catalog::valid(r"^[A-Za-z0-9_.-]{1,100}$", remote) {
            continue;
        }
        if !text(&p["base_url"]).is_empty()
            && !outbound::base(text(&p["base_url"])).is_ok_and(|u| u.scheme() == "https")
        {
            continue;
        }
        let id = format!(
            "mp-{}",
            hash(&format!("{}/{remote}", text(&meta["package"])))
        );
        let models = p["models"]
            .as_array()
            .into_iter()
            .flatten()
            .filter(|v| channels::valid_model(text(v)))
            .take(500)
            .collect::<Vec<_>>();
        all[id] = json!({"remote":remote,"name":p["name"].as_str().unwrap_or(remote),"base_url":p["base_url"],"methods":p["methods"],"models":models,"custom_url":p["custom_url"],"messages":p["messages"],"refresh_lead":p["refresh_lead"],"concurrency":int(&p["concurrency"]).clamp(0,1000)});
    }
    if all == json!({}) {
        return Err(Error::conflict("供应商登录或协议不兼容"));
    }
    Ok(all)
}
fn publish(app: &App, c: &Connection, meta: &Value) -> Result<Value> {
    let pkg = required(meta, "package")?;
    let prev = check_prior(c, meta)?;
    if prev["integrity"] != meta["previous"] {
        return Err(Error::conflict("安装状态已变化，请重新核对"));
    }
    if pkg == FINGERPRINT {
        put_setting(c, PAGE, meta)?;
        return Ok(json!({"page":extension(app,meta.clone()),"providers":[]}));
    }
    updates::published(c, &prev, meta)?;
    if !meta["providers"].is_object() {
        let mut table = setting(c, EXTENSIONS, json!({}))?;
        table[pkg] = meta.clone();
        table[pkg]["options"] = prev.get("options").cloned().unwrap_or(json!({}));
        if meta["mode"].is_string() {
            if prev["gateway"] == true && !api_fields::has(&meta["details"]["hooks"], "onRequest") {
                return Err(Error::conflict("新版缺少网关请求入口"));
            }
            for k in ["enabled", "gateway"] {
                table[pkg][k] = json!(prev[k] == true)
            }
        }
        put_setting(c, EXTENSIONS, &table)?;
        return Ok(
            json!({"extension":describe_extension(app,c,table[pkg].clone())?,"providers":[]}),
        );
    }
    let mut all = setting(c, PACKAGES, json!({}))?;
    for id in prev["providers"]
        .as_object()
        .into_iter()
        .flat_map(|m| m.keys())
    {
        if meta["mode"].is_string() && meta["providers"].get(id).is_none() {
            return Err(Error::conflict("新版移除了已安装的供应商"));
        }
        if scalar(c, "SELECT count(*) FROM channels WHERE type=?", [id])? > 0
            && ["base_url", "custom_url", "messages"]
                .iter()
                .any(|k| prev["providers"][id][*k] != meta["providers"][id][*k])
        {
            return Err(Error::conflict("已绑定供应商的地址或协议发生变化"));
        }
        if meta["providers"].get(id).is_none() {
            if scalar(c, "SELECT count(*) FROM channels WHERE type=?", [id])? > 0 {
                return Err(Error::conflict("新版本不再支持已绑定的渠道"));
            }
            c.execute("DELETE FROM settings WHERE key=?", [state_key(id)])?;
        }
    }
    // Updating a multi-provider bundle must never bring back a deleted sibling.
    let mut meta = meta.clone();
    let states = lifecycle::states(c)?;
    let providers = meta["providers"]
        .as_object_mut()
        .ok_or_else(Error::internal)?;
    providers.retain(|id, _| states[id] != "deleted");
    if providers.is_empty() {
        return Err(Error::conflict("此包的供应商已永久删除"));
    }
    all[pkg] = meta.clone();
    put_setting(c, PACKAGES, &all)?;
    let mut items = vec![];
    for id in meta["providers"].as_object().unwrap().keys() {
        let enabled = (!meta["mode"].is_string()).then_some(false);
        set_provider_state(c, id, &meta["version"], enabled)?;
        items.push(describe(c, provider(c, id)?)?);
    }
    Ok(json!({"providers":items}))
}
pub(super) async fn prepare(app: &App, rel: Release, data: Vec<u8>) -> Result<Value> {
    app.admit_growth()?;
    app.market.stage("extract", 0, 0);
    let parent = store(app)?;
    let limit = space::limit();
    let (parent, temp, room, mut meta, info, deps) = tokio::task::spawn_blocking(move || {
        let (temp, room) = space::stage(&parent, limit)?;
        let info = unpack(&temp.path().join("bundle"), &data, &rel, room)?;
        Ok::<_, Error>((parent, temp, room, rel.meta, info, rel.deps))
    })
    .await
    .map_err(|_| invalid())??;
    app.market.stage("dependencies", 0, 0);
    let bundle = temp.path().join("bundle");
    dependencies(&bundle, &deps, room).await?;
    app.market.stage("inspect", 0, 0);
    meta["enabled"] = json!(false);
    meta["gateway"] = json!(false);
    meta["example"] = info["magpie"].get("options").cloned().unwrap_or(json!({}));
    if meta["package"] == FINGERPRINT {
        meta["digest"] = json!(pages::digest(&bundle.join("package")).await?);
    } else if meta["kind"] == "page" {
        let file = required(&info["magpie"]["page"], "file")?;
        pages::resource(&bundle.join("package"), file)?;
        meta["details"] = json!({"file":file})
    } else {
        match inspect(app, &bundle, &meta).await {
            Ok(details) if meta["kind"] == "provider" => meta["providers"] = details,
            Ok(details) => meta["details"] = details,
            Err(e)
                if meta["source"] == "github"
                    && meta["kind"] == "provider"
                    && meta["previous"].is_null()
                    && e.1 == "供应商登录或协议不兼容" =>
            {
                meta["pending"] = json!(e.1);
                meta["extension"] = json!(true);
                meta["details"] = json!({})
            }
            Err(e) => return Err(e),
        }
    }
    app.market.stage("publish", 0, 0);
    space::verify(&parent, limit).await?;
    let a = app.clone();
    let package = required(&meta, "package")?.to_string();
    let result = app
        .db
        .run(move |c| {
            let bundle = crate::identifiers::random_hex::<16>();
            let dest = parent.join(&bundle);
            meta["bundle"] = json!(bundle);
            write(c, |tx| {
                let prev = prior(tx, text(&meta["package"]))?;
                if prev["integrity"] != meta["previous"] || dest.exists() {
                    return Err(Error::conflict("安装状态已变化"));
                }
                let mut out = publish(&a, tx, &meta)?;
                fs::rename(temp.path().join("bundle"), &dest)
                    .map_err(|_| Error::conflict("插件文件发布失败，请检查目录权限或占用"))?;
                for k in ["extension", "page"] {
                    if out[k].is_object() {
                        out[k]["missing"] = json!(false)
                    }
                }
                Ok(out)
            })
        })
        .await?;
    app.market.workers.lock().await.clear();
    app.market
        .sessions
        .lock()
        .await
        .retain(|_, s| s.provider["package"] != package);
    Ok(result)
}
pub(super) struct Clear<'a>(&'a Market);
impl Drop for Clear<'_> {
    fn drop(&mut self) {
        if let Ok(mut g) = self.0.progress.lock() {
            *g = None
        }
    }
}
pub(super) fn begin<'a>(app: &'a App, uid: i64, b: &Value, mirror: bool) -> Result<Clear<'a>> {
    *app.market.progress.lock().map_err(|_| Error::internal())? = Some((
        uid,
        json!({"package":b["package"],"version":b["version"],"started":now(),"updated":now(),"stage":"resolve","source":if mirror{"mirror"}else if text(&b["package"]).starts_with("github:"){"github"}else if text(&b["package"]).starts_with("upload:"){"upload"}else{"npm"},"fallback":false,"received":0,"total":0,"retries":0}),
    ));
    Ok(Clear(&app.market))
}
pub(super) async fn install(app: &App, uid: i64, b: &Value) -> Result<Value> {
    if b["trusted"] != true {
        return Err(Error::bad("请确认信任该版本及其依赖"));
    }
    let _guard = app
        .market
        .installing
        .try_lock()
        .map_err(|_| Error::conflict("已有安装任务"))?;
    let _progress = begin(app, uid, b, b["mirror"] == true)?;
    if text(&b["package"]).starts_with("upload:") {
        let (mut release, data) = upload::take(app, uid, b)?;
        if !release.meta["previous"].is_null() {
            release.meta["mode"] = json!("upload");
        }
        return prepare(app, release, data).await;
    }
    let mut rel = resolve(app, b).await?;
    for k in ["version", "integrity", "previous", "revision"] {
        if b[k] != rel.meta[k]
            && !(k == "revision" && text(&b[k]).is_empty() && text(&rel.meta[k]).is_empty())
        {
            return Err(Error::conflict("确认版本已变化，请重新预览"));
        }
    }
    let mirror = b["mirror"] == true && rel.meta["source"] == "npm";
    app.market.stage("connect", 0, 0);
    let data = if mirror {
        let url = rel.url.replacen(
            "https://registry.npmjs.org/",
            "https://registry.npmmirror.com/",
            1,
        );
        match catalog::download(app, &url, 24 << 20, true).await {
            Ok(buf) if integrity(&buf) == rel.meta["integrity"] => buf,
            _ => {
                if let Some((_, p)) = app
                    .market
                    .progress
                    .lock()
                    .map_err(|_| Error::internal())?
                    .as_mut()
                {
                    p["fallback"] = json!(true);
                    p["retries"] = json!(1);
                    p["source"] = json!("npm")
                }
                catalog::download(app, &rel.url, 24 << 20, true).await?
            }
        }
    } else {
        catalog::download(app, &rel.url, 24 << 20, true).await?
    };
    rel.meta["installed"] = json!(true);
    prepare(app, rel, data).await
}
pub(super) async fn recheck(app: &App, b: &Value) -> Result<Value> {
    let package = required(b, "package")?.to_owned();
    let mut meta = app.db.run(move |c| prior(c, &package)).await?;
    if !meta["pending"].is_string() || meta["integrity"] != b["integrity"] {
        return Err(Error::conflict("请重新载入插件"));
    }
    meta["providers"] = inspect(app, &root(app, &meta)?, &meta).await?;
    meta["pending"] = json!("");
    meta["extension"] = json!(false);
    meta["previous"] = Value::Null;
    let app2 = app.clone();
    app.db
        .run(move |c| {
            write(c, |tx| {
                let mut table = setting(tx, EXTENSIONS, json!({}))?;
                let pkg = required(&meta, "package")?;
                if table[pkg]["integrity"] != meta["integrity"] || table[pkg]["enabled"] == true {
                    return Err(Error::conflict("安装状态已变化"));
                }
                table.as_object_mut().unwrap().remove(pkg);
                put_setting(tx, EXTENSIONS, &table)?;
                publish(&app2, tx, &meta)
            })
        })
        .await
}
