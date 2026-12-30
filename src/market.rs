//! Admin-only extension marketplace. Search and preview never execute package code.
use crate::storage::Connection;
use crate::{db::*, *};
use base64::{Engine, engine::general_purpose::STANDARD};
use rusqlite::params;
use sha2::{Digest, Sha256, Sha512};
use std::path::{Component, Path};
use tokio::sync::Mutex as AsyncMutex;
mod accounts;
mod catalog;
mod install;
pub(crate) mod lifecycle;
pub(crate) mod pages;
mod runtime;
mod space;
pub use space::is_transient_directory;
mod updates;
pub(crate) mod upload;
pub(crate) use accounts::{Renewal, Request, send};
pub(crate) mod hooks;

const FINGERPRINT: &str = "magpie-fingerprint-lab";
const PACKAGES: &str = "magpie_packages";
const EXTENSIONS: &str = "magpie_extensions";
const PAGE: &str = "magpie_fingerprint_page";
const PREFIX: &str = "/api/admin/plugins/magpie";
#[derive(Default)]
pub struct Market {
    pub(crate) middleware: std::sync::atomic::AtomicBool,
    editing: Mutex<()>,
    cache: AsyncMutex<HashMap<String, (i64, Vec<Value>)>>,
    progress: Mutex<Option<(i64, Value)>>,
    staged: Mutex<Vec<upload::Staged>>,
    installing: AsyncMutex<()>,
    runtime_budget: std::sync::OnceLock<Arc<space::RuntimeBudget>>,
    sessions: AsyncMutex<HashMap<String, accounts::Login>>,
    service: AsyncMutex<Option<pages::Service>>,
    workers: AsyncMutex<HashMap<String, Arc<AsyncMutex<Option<runtime::CachedWorker>>>>>,
}
impl Market {
    fn stage(&self, name: &str, bytes: usize, total: u64) {
        if let Ok(mut state) = self.progress.lock()
            && let Some((_, p)) = state.as_mut()
        {
            p["stage"] = json!(name);
            p["updated"] = json!(now());
            if bytes > 0 {
                p["received"] = json!(bytes);
                p["total"] = json!(total);
                p["bytes_per_second"] = json!(bytes as i64 / (now() - int(&p["started"])).max(1))
            }
        }
    }
    fn progress(&self, uid: i64) -> Result<Value> {
        let guard = self.progress.lock().map_err(|_| Error::internal())?;
        Ok(match guard.as_ref() {
            Some((owner, p)) if *owner == uid => {
                let mut v = p.clone();
                v["elapsed"] = json!(now() - int(&p["started"]));
                v["idle"] = json!(now() - int(&p["updated"]));
                v
            }
            _ => Value::Null,
        })
    }
}
fn hash(s: &str) -> String {
    crate::sha256_hex(s)[..24].to_string()
}
fn integrity(raw: &[u8]) -> String {
    format!("sha512-{}", STANDARD.encode(Sha512::digest(raw)))
}
fn store(app: &App) -> Result<PathBuf> {
    let mut s = app.cfg.path.as_os_str().to_owned();
    s.push(".magpie");
    let p = std::path::absolute(PathBuf::from(s)).map_err(|_| Error::internal())?;
    if p.is_symlink() {
        return Err(Error::bad("插件存储路径不能是链接"));
    }
    Ok(p)
}
fn root(app: &App, item: &Value) -> Result<PathBuf> {
    let bundle = required(item, "bundle")?;
    if bundle.len() != 32 || !bundle.bytes().all(|b| b.is_ascii_hexdigit()) {
        return Err(Error::bad("安装记录无效"));
    }
    let path = store(app)?.join(bundle);
    if path.is_symlink()
        || path.join("package").is_symlink()
        || !path.join("package/package.json").is_file()
    {
        return Err(Error::conflict("插件文件缺失，请重新安装"));
    }
    Ok(path)
}
/// Records written before the marketplace rewrite stored only version,
/// integrity, bundle, digest and enabled. Restore the package identity so the
/// page shows up in the installed list and can be disabled or reinstalled.
pub(super) fn page_record(mut v: Value) -> Value {
    if !v["package"].is_string() && v["bundle"].is_string() {
        v["package"] = json!(FINGERPRINT);
        v["kind"] = json!("page");
        v["name"] = json!("模型指纹检测");
        v["summary"] = json!("检测模型指纹，查看检测记录、信任看板和趋势。");
    }
    v
}
fn prior(c: &Connection, pkg: &str) -> Result<Value> {
    lifecycle::check(c, &format!("package:{pkg}"))?;
    if pkg == FINGERPRINT {
        return Ok(page_record(setting(c, PAGE, json!({}))?));
    }
    for k in [PACKAGES, EXTENSIONS] {
        if let Some(item) = setting(c, k, json!({}))?.get(pkg) {
            return Ok(item.clone());
        }
    }
    Ok(json!({}))
}
fn state_key(id: &str) -> String {
    format!("provider_plugin.{id}")
}
pub(crate) fn provider_state(c: &Connection, id: &str) -> Result<Value> {
    setting(c, &state_key(id), json!({}))
}
fn set_provider_state(
    c: &Connection,
    id: &str,
    version: &Value,
    enabled: Option<bool>,
) -> Result<()> {
    let state = provider_state(c, id)?;
    // A package update preserves each provider's previous activation.
    let enabled = enabled.unwrap_or_else(|| state["enabled"] == true);
    if state["version"] == *version && state["enabled"] == enabled {
        return Ok(());
    }
    // A disable and re-enable can finish before the same probe returns.
    put_setting(
        c,
        &state_key(id),
        &json!({"version":version,"enabled":enabled,"activation_revision":crate::identifiers::random_hex::<16>()}),
    )
}
fn provider_definitions(c: &Connection, only: Option<&str>) -> Result<Vec<Value>> {
    let mut items = Vec::new();
    let all = setting(c, PACKAGES, json!({}))?;
    for (package, record) in all.as_object().into_iter().flatten() {
        for (id, p) in record["providers"].as_object().into_iter().flatten() {
            if only.is_some_and(|selected| id != selected)
                || id != &format!("mp-{}", hash(&format!("{package}/{}", text(&p["remote"]))))
            {
                continue;
            }
            let mut v = p.clone();
            for k in [
                "bundle",
                "version",
                "integrity",
                "repository",
                "revision",
                "npm_name",
                "summary",
            ] {
                v[k] = record[k].clone()
            }
            v["package"] = json!(package);
            v["id"] = json!(id);
            v["path"] = json!("/chat/completions");
            items.push(v);
        }
    }
    Ok(items)
}
fn provider_enabled(v: &Value, state: &Value) -> bool {
    state["version"] == v["version"] && state["enabled"] == true
}
fn provider_items(c: &Connection, only: Option<&str>) -> Result<Vec<Value>> {
    let mut items = provider_definitions(c, only)?;
    for v in &mut items {
        let state = provider_state(c, text(&v["id"]))?;
        v["installed"] = json!(state["version"].is_string());
        v["installed_version"] = state["version"].clone();
        v["enabled"] = json!(provider_enabled(v, &state));
        v["update_available"] = json!(v["installed"] == true && state["version"] != v["version"]);
    }
    Ok(items)
}
pub(crate) fn providers(c: &Connection) -> Result<Vec<Value>> {
    provider_items(c, None)
}
// Selection can reuse the exact states read while normalizing its channel.
// A later transaction must always resolve the current provider revision.
pub(crate) fn selected_provider_state(
    c: &Connection,
    id: &str,
    selected: Option<&Value>,
) -> Result<Value> {
    match selected.and_then(|providers| providers.get(id)) {
        Some(state) => Ok(state.clone()),
        None => probe_provider_state(c, id),
    }
}

pub(crate) fn probe_provider_state(c: &Connection, id: &str) -> Result<Value> {
    let v = provider_definitions(c, Some(id))?
        .into_iter()
        .next()
        .unwrap_or(Value::Null);
    let state = provider_state(c, id)?;
    // GitHub updates can replace an enabled bundle without changing its version.
    Ok(json!({
        "id":id, "enabled":!v.is_null() && provider_enabled(&v, &state),
        "version":v["version"], "installed_version":state["version"],
        "package":v["package"], "bundle":v["bundle"],
        "integrity":v["integrity"], "revision":v["revision"],
        "activation_revision":state["activation_revision"]
    }))
}
fn provider(c: &Connection, id: &str) -> Result<Value> {
    provider_items(c, Some(id))?
        .into_iter()
        .next()
        .ok_or_else(Error::missing)
}
fn describe(c: &Connection, mut v: Value) -> Result<Value> {
    let disabled = setting(c, "disabled_channels", json!([]))?;
    let mut channels = rows(
        c,
        "SELECT ch.name,ch.models,
            (SELECT CASE WHEN count(*)=1 AND coalesce(max(json_extract(meta,'$.magpie')),0)=1
                THEN 1 ELSE 0 END FROM accounts WHERE channel=ch.name) AS connection
         FROM channels ch WHERE ch.type=? ORDER BY ch.name",
        [text(&v["id"])],
    )?;
    for ch in &mut channels {
        let name = text(&ch["name"]).to_owned();
        ch["model_ids"] = decode(&ch["models"], json!([]));
        ch["models"] = json!(ch["model_ids"].as_array().map_or(0, Vec::len));
        ch["offline"] = json!(api_fields::has(&disabled, &name));
        ch["connection"] = json!(int(&ch["connection"]) == 1);
    }
    v["channels"] = json!(channels);
    v["runtime"] = json!({"enabled":v["enabled"]});
    if let Some(pkg) = v["package"].as_str() {
        v["update"] = updates::status(c, pkg, text(&v["integrity"]))?
    }
    v.as_object_mut().unwrap().remove("bundle");
    Ok(v)
}
fn extension(app: &App, mut v: Value) -> Value {
    if !v["package"].is_string() {
        return Value::Null;
    }
    let name = text(&v["package"]).to_owned();
    v["id"] = if name == FINGERPRINT {
        json!(FINGERPRINT)
    } else {
        json!(format!("ext-{}", hash(&name)))
    };
    v["installed"] = json!(true);
    v["missing"] = json!(root(app, &v).is_err());
    v.as_object_mut().unwrap().remove("bundle");
    v
}
fn describe_extension(app: &App, c: &Connection, v: Value) -> Result<Value> {
    let mut entry = extension(app, v);
    if entry.is_object() {
        entry["update"] = updates::status(c, text(&entry["package"]), text(&entry["integrity"]))?;
    }
    Ok(entry)
}
pub fn plugins(app: &App, c: &Connection, uid: i64) -> Result<Value> {
    let mut out = sharing::plugins(c)?;
    out["deployed"] = json!(lifecycle::deployed(app, c)?);
    out["local_upload"] = json!(true);
    let mut entries = vec![];
    for mut p in providers(c)? {
        if p["package"].is_string() && root(app, &p).is_err() {
            p["missing"] = json!(true);
            p["enabled"] = json!(false)
        }
        entries.push(describe(c, p)?)
    }
    out["providers"] = json!(entries);
    out["extensions"] = json!(
        setting(c, EXTENSIONS, json!({}))?
            .as_object()
            .into_iter()
            .flat_map(|m| m.values())
            .map(|v| describe_extension(app, c, v.clone()))
            .collect::<Result<Vec<_>>>()?
    );
    let mut page = extension(app, page_record(setting(c, PAGE, json!({}))?));
    if !page.is_null() {
        page["running"] = json!(pages::running(app));
    }
    if !page.is_null() {
        out["pages"] = json!([page])
    }
    out["installation"] = app.market.progress(uid)?;
    Ok(out)
}
fn change(c: &Connection, app: &App, id: &str, b: &Value) -> Result<Value> {
    write(c, |tx| {
        let v = provider(tx, id)?;
        let action = required(b, "action")?;
        if action == "enable" {
            root(app, &v)?;
        }
        match action {
            "enable" | "disable" if v["installed"] == true => {
                set_provider_state(tx, id, &v["version"], Some(action == "enable"))?
            }
            "uninstall" | "delete"
                if action == "delete" || (v["installed"] == true && v["enabled"] != true) =>
            {
                if scalar(tx, "SELECT count(*) FROM channels WHERE type=?", [id])? > 0 {
                    return Err(Error::conflict("请先移除关联渠道"));
                }
                if action == "delete" {
                    if v["integrity"] != b["integrity"] {
                        return Err(Error::conflict("插件版本已变化，请刷新"));
                    }
                    lifecycle::confirm(b, id)?;
                    lifecycle::delete(tx, id)?;
                }
                tx.execute("DELETE FROM settings WHERE key=?", [state_key(id)])?;
                if let Some(package) = v["package"].as_str() {
                    let mut all = setting(tx, PACKAGES, json!({}))?;
                    let p = all[package]["providers"]
                        .as_object_mut()
                        .ok_or_else(Error::internal)?;
                    p.remove(id);
                    if p.is_empty() {
                        all.as_object_mut().unwrap().remove(package);
                        updates::forget(tx, package)?;
                        if action == "delete" {
                            lifecycle::delete(tx, &format!("package:{package}"))?;
                        }
                    }
                    put_setting(tx, PACKAGES, &all)?;
                }
            }
            _ => return Err(Error::conflict("请核对插件安装与启用状态")),
        }
        if action == "delete" {
            return Ok(json!({"ok":true}));
        }
        let mut next = provider(tx, id).unwrap_or(v);
        if action == "uninstall" {
            next["installed"] = json!(false);
            next["installed_version"] = Value::Null
        }
        describe(tx, next)
    })
}
pub(crate) fn accepts(p: &Value, base: &str) -> Result<()> {
    if p["enabled"] != true {
        return Err(Error::conflict("请先启用供应商插件"));
    }
    let u = outbound::base(base)?;
    if u.scheme() != "https"
        || p["custom_url"] != true
            && !text(&p["base_url"]).is_empty()
            && text(&p["base_url"]).trim_end_matches('/') != base.trim_end_matches('/')
    {
        return Err(Error::bad("请使用供应商声明的 HTTPS 地址"));
    }
    Ok(())
}
pub(crate) async fn handle(app: &App, cx: &Call, uid: i64) -> Result<Value> {
    let path = cx.path.strip_prefix(PREFIX).unwrap_or(&cx.path);
    let m = cx.method.as_str();
    let b = &cx.body;
    match (m, path) {
        ("GET", "") => catalog::list(app, matches!(cx.query("refresh"), "true" | "1")).await,
        ("GET", "/progress") => Ok(json!({"progress":app.market.progress(uid)?})),
        ("GET", "/search") => catalog::search(app, cx).await,
        ("GET", "/lookup") => {
            Ok(
                catalog::resolve(app, cx.query("package"), cx.query("version"), "", true)
                    .await?
                    .meta,
            )
        }
        ("POST", "/sources") => catalog::set(app, b).await,
        ("POST", "/preview") => install::preview(app, b).await,
        ("POST", "/updates") => updates::action(app, uid, b).await,
        ("POST", "/install") => install::install(app, uid, b).await,
        ("POST", "/recheck") => install::recheck(app, b).await,
        ("GET" | "POST", "/connect" | "/connect/finish") => accounts::connect(app, cx, uid).await,
        ("POST", "/extension") => hooks::operate(app, b).await,
        ("POST", "/fingerprint/state") => pages::change(app, b).await,
        ("GET", "/fingerprint/ui") => pages::ui(app).await,
        ("POST", p) if p.starts_with("/api/admin/plugins/providers/") => {
            let route = p.trim_start_matches("/api/admin/plugins/providers/");
            if let Some(id) = route.strip_suffix("/models") {
                return accounts::models(app, id, b).await;
            }
            let (id, data, a) = (route.to_string(), b.clone(), app.clone());
            let item = app.db.run(move |c| change(c, &a, &id, &data)).await?;
            app.market.workers.lock().await.remove(route);
            app.market
                .sessions
                .lock()
                .await
                .retain(|_, s| s.provider["id"] != route);
            Ok(item)
        }
        _ => Err(Error::missing()),
    }
}
pub(crate) async fn maintenance(app: &App) {
    app.market
        .sessions
        .lock()
        .await
        .retain(|_, s| s.expires > now());
    if let Ok(mut list) = app.market.staged.lock() {
        list.retain(|s| s.expires > now());
    }
}
impl App {
    pub async fn plugin_maintenance(self) {
        let mut timer = tokio::time::interval(Duration::from_secs(60));
        timer.set_missed_tick_behavior(tokio::time::MissedTickBehavior::Skip);
        loop {
            timer.tick().await;
            if self.pending() {
                continue;
            }
            space::cleanup(&self).await;
            if let Err(e) = pages::resume(&self).await {
                eprintln!("Page service unavailable: {e}")
            }
            if let Err(e) = updates::due(&self).await {
                eprintln!("Plugin update checks failed: {e}")
            }
        }
    }
}

#[cfg(test)]
pub(crate) mod tests {
    use super::*;

    const PROBE_PACKAGE: &str = "github:example/probe";
    pub(crate) static PROBE_PROVIDER: std::sync::LazyLock<String> =
        std::sync::LazyLock::new(|| format!("mp-{}", hash(&format!("{PROBE_PACKAGE}/chat"))));

    pub(crate) fn set_probe_provider(c: &Connection, enabled: bool) -> Result<()> {
        let id = PROBE_PROVIDER.as_str();
        put_setting(
            c,
            PACKAGES,
            &json!({(PROBE_PACKAGE):{"version":"1.0.0","providers":{(id):{"remote":"chat"}}}}),
        )?;
        set_provider_state(c, id, &json!("1.0.0"), Some(enabled))
    }

    #[test]
    fn channel_connection_requires_exactly_one_plugin_account() -> Result<()> {
        let c = Connection::open_in_memory()?;
        c.execute_batch(
            r#"CREATE TABLE settings(key TEXT PRIMARY KEY,value TEXT);
            CREATE TABLE channels(name TEXT PRIMARY KEY,models TEXT,type TEXT);
            CREATE TABLE accounts(channel TEXT,meta TEXT);
            INSERT INTO channels VALUES('empty','[]','test'),('multiple','[]','test'),
                ('normal','[]','test'),('single','["alpha"]','test'),('unrelated','[]','other');
            INSERT INTO accounts VALUES('multiple','{"magpie":true}'),('multiple','{}'),
                ('normal','{}'),('single','{"magpie":true}');"#,
        )?;
        let info = describe(&c, json!({"id":"test"}))?;
        let rows = info["channels"].as_array().unwrap();
        assert_eq!(rows.len(), 4);
        assert!(rows[..3].iter().all(|r| r["connection"] == false));
        assert_eq!(rows[3]["connection"], true);
        assert_eq!(rows[3]["models"], 1);
        Ok(())
    }

    #[test]
    fn legacy_fingerprint_record_is_identified_for_the_marketplace() -> Result<()> {
        let c = Connection::open_in_memory()?;
        c.execute_batch("CREATE TABLE settings(key TEXT PRIMARY KEY,value TEXT)")?;
        let legacy = json!({"version":"0.1.4","integrity":"sha512-old","bundle":"0123456789abcdef0123456789abcdef","digest":"abc","enabled":true});
        put_setting(&c, PAGE, &legacy)?;
        let prev = prior(&c, FINGERPRINT)?;
        assert_eq!(prev["enabled"], true);
        assert_eq!(prev["package"], FINGERPRINT);
        assert_eq!(prev["kind"], "page");
        assert_eq!(prev["name"], "模型指纹检测");
        assert_eq!(prev["bundle"], legacy["bundle"]);
        // An empty record stays empty and is not turned into an installed page.
        put_setting(&c, PAGE, &json!({}))?;
        assert_eq!(prior(&c, FINGERPRINT)?, json!({}));
        Ok(())
    }

    #[test]
    fn provider_probe_tracks_only_its_release_and_activation() -> Result<()> {
        let c = Connection::open_in_memory()?;
        c.execute_batch("CREATE TABLE settings(key TEXT PRIMARY KEY,value TEXT)")?;
        let pkg = "github:example/providers";
        let id = format!("mp-{}", hash(&format!("{pkg}/chat")));
        let other = format!("mp-{}", hash(&format!("{pkg}/other")));
        let mut packages = json!({});
        packages[pkg] = json!({
            "version":"1.0.0", "bundle":"old", "revision":"a", "integrity":"digest-a",
            "providers":{}
        });
        packages[pkg]["providers"][&id] = json!({"remote":"chat","name":"Example"});
        packages[pkg]["providers"][&other] = json!({"remote":"other"});
        put_setting(&c, PACKAGES, &packages)?;
        let legacy = json!({"version":"1.0.0","enabled":true,"token":"mock-private"});
        put_setting(&c, &state_key(&id), &legacy)?;
        let snapshot = || probe_provider_state(&c, &id);
        let before = snapshot()?;
        assert_eq!(before["enabled"], true);
        assert!(!before.to_string().contains("mock-private"));

        set_provider_state(&c, &other, &legacy["version"], Some(true))?;
        set_provider_state(&c, &id, &legacy["version"], None)?;
        packages[pkg]["summary"] = json!("Edited description");
        put_setting(&c, PACKAGES, &packages)?;
        assert_eq!(snapshot()?, before);

        for (key, value) in [
            ("revision", "b"),
            ("integrity", "digest-b"),
            ("bundle", "new"),
        ] {
            let previous = snapshot()?;
            packages[pkg][key] = json!(value);
            put_setting(&c, PACKAGES, &packages)?;
            let updated = snapshot()?;
            assert_eq!(updated["enabled"], true);
            assert_eq!(updated["version"], before["version"]);
            assert_ne!(updated, previous, "{key}");
        }
        let active = snapshot()?;
        set_provider_state(&c, &id, &legacy["version"], Some(false))?;
        assert_eq!(snapshot()?["enabled"], false);
        set_provider_state(&c, &id, &legacy["version"], Some(true))?;
        let resumed = snapshot()?;
        assert_eq!(resumed["enabled"], true);
        assert_ne!(
            resumed["activation_revision"],
            active["activation_revision"]
        );

        packages[pkg]["version"] = json!("1.1.0");
        put_setting(&c, PACKAGES, &packages)?;
        assert_eq!(snapshot()?["enabled"], false);
        put_setting(&c, PACKAGES, &json!({}))?;
        assert_eq!(snapshot()?["enabled"], false);
        Ok(())
    }
}
