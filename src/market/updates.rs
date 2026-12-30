use super::*;
use semver::Version;
fn key(pkg: &str) -> String {
    format!("magpie_update.{pkg}")
}
fn changed() -> Error {
    Error::conflict("插件或更新目标已变化，请重新检查版本")
}
fn take_history(state: &mut Value) -> Vec<Value> {
    match state.get_mut("history").map(Value::take) {
        Some(Value::Array(entries)) => entries,
        _ => Vec::new(),
    }
}
fn version(v: &Value) -> Result<Version> {
    Version::parse(required(v, "version")?).map_err(|_| Error::bad("无效的插件版本"))
}
fn check_old(c: &Connection, pkg: &str, digest: &str) -> Result<Value> {
    let item = prior(c, pkg)?;
    if digest.is_empty()
        || item["integrity"] != digest
        || !text(&item["pending"]).is_empty()
        || pkg.starts_with("upload:")
        || pkg == FINGERPRINT
    {
        return Err(changed());
    }
    Ok(item)
}
pub(super) fn status(c: &Connection, pkg: &str, digest: &str) -> Result<Value> {
    let mut v = setting(c, &key(pkg), json!({}))?;
    let history = take_history(&mut v).into_iter().rev().take(20).collect();
    if v["current"] != digest {
        v = json!({})
    }
    v["history"] = Value::Array(history);
    v["auto"] = json!(v["auto"] == true);
    v["available"] = json!(v["available"] == true);
    if v["source"].is_null() {
        v["source"] = json!(if pkg.starts_with("upload:") {
            "upload"
        } else if pkg.starts_with("github:") {
            "github"
        } else {
            "npm"
        })
    }
    Ok(v)
}
fn candidate(prev: &Value, m: &Value) -> Result<Value> {
    if prev["kind"].as_str().unwrap_or("provider") != text(&m["kind"])
        || prev["npm_name"].is_string() && prev["npm_name"] != m["npm_name"]
    {
        return Err(Error::conflict("新版变更了插件类型或包名"));
    }
    let cmp = version(m)?.cmp_precedence(&version(prev)?);
    if cmp.is_lt()
        || cmp.is_eq() && !m["revision"].is_string() && prev["integrity"] != m["integrity"]
    {
        return Err(Error::conflict("来源版本回退或相同版本的摘要变化"));
    }
    Ok(
        json!({"version":m["version"],"integrity":m["integrity"],"source":m["source"],"revision":m["revision"],"dependencies":m["dependencies"],"permissions":m["permissions"]}),
    )
}
fn verify(c: &Connection, prev: &Value, m: &Value) -> Result<()> {
    let state = status(c, required(m, "package")?, required(prev, "integrity")?)?;
    if state["available"] != true || state["latest"] != candidate(prev, m)? {
        return Err(changed());
    }
    if m["mode"] == "auto"
        && (state["auto"] != true
            || !version(m)?.pre.is_empty()
            || state["source"] != m["source"]
            || m["permissions"]
                .as_array()
                .into_iter()
                .flatten()
                .any(|p| !api_fields::has(&prev["permissions"], text(p))))
    {
        return Err(Error::conflict(
            "自动更新已停用，或新版来源、版本类型和权限需要手动确认",
        ));
    }
    Ok(())
}
pub(super) fn published(c: &Connection, prev: &Value, m: &Value) -> Result<()> {
    let pkg = required(m, "package")?;
    let updating = matches!(text(&m["mode"]), "auto" | "manual");
    if updating {
        verify(c, prev, m)?
    }
    let mut state = setting(c, &key(pkg), json!({}))?;
    let mode = m["mode"]
        .as_str()
        .unwrap_or(if prev["version"].is_string() {
            "reinstall"
        } else {
            "install"
        });
    let mut history = take_history(&mut state);
    history.push(json!({"at":now(),"action":mode,"version":m["version"],"revision":m["revision"],"previous":prev["version"],"from_revision":prev["revision"],"error":""}));
    let auto = state["current"] == prev["integrity"]
        && state["source"] == m["source"]
        && state["auto"] == true;
    let latest = state["latest"].take();
    state = json!({"auto":auto,"source":m["source"],"current":m["integrity"]});
    state["history"] = Value::Array(history);
    if updating {
        state["checked"] = json!(now());
        state["latest"] = latest
    }
    put_setting(c, &key(pkg), &state)
}
pub(super) fn forget(c: &Connection, pkg: &str) -> Result<()> {
    let v = setting(c, &key(pkg), json!({}))?;
    put_setting(c, &key(pkg), &json!({"history":v["history"]}))
}
async fn check(app: &App, pkg: String, digest: String) -> Result<Value> {
    let (p, d) = (pkg.clone(), digest.clone());
    let old = app.db.run(move |c| check_old(c, &p, &d)).await?;
    let latest = catalog::resolve(app, &pkg, "", "", false)
        .await
        .and_then(|rel| candidate(&old, &rel.meta));
    app.db
        .run(move |c| {
            write(c, |tx| {
                check_old(tx, &pkg, &digest)?;
                let mut state = setting(tx, &key(&pkg), json!({}))?;
                state["current"] = json!(digest);
                state["checked"] = json!(now());
                match latest {
                    Ok(v) => {
                        state["latest"] = v;
                        state["error"] = json!("")
                    }
                    Err(e) => {
                        state["error"] = json!(e.1);
                        state["latest"] = Value::Null
                    }
                }
                state["available"] =
                    json!(state["latest"].is_object() && state["latest"]["integrity"] != digest);
                put_setting(tx, &key(&pkg), &state)?;
                status(tx, &pkg, &digest)
            })
        })
        .await
}
async fn upgrade(
    app: &App,
    uid: i64,
    pkg: String,
    digest: String,
    target: String,
    auto: bool,
) -> Result<Value> {
    let mode = if auto { "auto" } else { "manual" };
    let (p, d) = (pkg.clone(), digest.clone());
    let (prev, latest) = app
        .db
        .run(move |c| {
            let old = check_old(c, &p, &d)?;
            let s = status(c, &p, &d)?;
            if s["available"] != true || s["latest"]["integrity"] != target {
                return Err(changed());
            }
            Ok((old, s["latest"].clone()))
        })
        .await?;
    let result = async {
        let _guard = app
            .market
            .installing
            .try_lock()
            .map_err(|_| Error::conflict("已有安装任务"))?;
        let mut r = catalog::resolve(
            app,
            &pkg,
            text(&latest["version"]),
            text(&latest["revision"]),
            false,
        )
        .await?;
        r.meta["previous"] = json!(digest);
        r.meta["mode"] = json!(mode);
        let m = r.meta.clone();
        app.db.run(move |c| verify(c, &prev, &m)).await?;
        let _progress = install::begin(app, uid, &r.meta, false)?;
        let data = catalog::download(app, &r.url, 24 << 20, true).await?;
        install::prepare(app, r, data).await
    }
    .await;
    if let Err(e) = &result {
        let error = e.1.clone();
        app.db.run(move|c|write(c,|tx|{
      if let Ok(old)=check_old(tx,&pkg,&digest){
        let mut state=setting(tx,&key(&pkg),json!({}))?;
        let mut history=take_history(&mut state);
        history.push(json!({"at":now(),"action":mode,"version":latest["version"],"previous":old["version"],"revision":latest["revision"],"from_revision":old["revision"],"error":error}));
        state["history"]=Value::Array(history);state["error"]=json!(error);
        put_setting(tx,&key(&pkg),&state)?;
      }
      Ok(())
   })).await?;
    }
    result
}
pub(super) async fn action(app: &App, uid: i64, b: &Value) -> Result<Value> {
    let pkg = required(b, "package")?.to_owned();
    let digest = required(b, "integrity")?.to_owned();
    match required(b, "action")? {
        "check" => check(app, pkg, digest).await,
        "auto" if b["enabled"].is_boolean() && (b["enabled"] == false || b["trusted"] == true) => {
            let enabled = b["enabled"] == true;
            app.db
                .run(move |c| {
                    write(c, |tx| {
                        check_old(tx, &pkg, &digest)?;
                        let mut state = setting(tx, &key(&pkg), json!({}))?;
                        state["current"] = json!(digest);
                        state["auto"] = json!(enabled);
                        put_setting(tx, &key(&pkg), &state)?;
                        status(tx, &pkg, &digest)
                    })
                })
                .await
        }
        "upgrade" if b["trusted"] == true => {
            let out = upgrade(
                app,
                uid,
                pkg,
                digest,
                required(b, "target")?.to_owned(),
                false,
            )
            .await?;
            Ok(
                json!({"items":if out["extension"].is_object(){json!([out["extension"]])}else{out["providers"].clone()}}),
            )
        }
        _ => Err(Error::bad("请先确认更新目标或授权自动更新")),
    }
}
pub(super) async fn due(app: &App) -> Result<()> {
    let pending = app
        .db
        .run(|c| {
            let mut pending = vec![];
            for k in [PACKAGES, EXTENSIONS] {
                let table = setting(c, k, json!({}))?;
                for (pkg, v) in table.as_object().into_iter().flatten() {
                    let digest = text(&v["integrity"]);
                    if !pkg.starts_with("upload:")
                        && text(&v["pending"]).is_empty()
                        && int(&status(c, pkg, digest)?["checked"]) <= now() - 21600
                    {
                        pending.push((pkg.clone(), digest.to_string()))
                    }
                }
            }
            Ok(pending)
        })
        .await?;
    for (pkg, digest) in pending {
        if let Ok(s) = check(app, pkg.clone(), digest.clone()).await
            && s["auto"] == true
            && s["available"] == true
        {
            let _ = upgrade(
                app,
                0,
                pkg,
                digest,
                text(&s["latest"]["integrity"]).to_owned(),
                true,
            )
            .await;
        }
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn recent_release_view_keeps_the_full_stored_history() -> Result<()> {
        let c = Connection::open_in_memory()?;
        c.execute_batch("CREATE TABLE settings(key TEXT PRIMARY KEY,value TEXT)")?;
        let history = (0..30).collect::<Vec<_>>();
        put_setting(
            &c,
            &key("example"),
            &json!({"current":"a","history":history}),
        )?;
        let old = json!({"integrity":"a", "version":"1.0.0"});
        let next = json!({"integrity":"b","version":"2.0.0","package":"example","source":"upload"});
        published(&c, &old, &next)?;
        let view = status(&c, "example", "b")?;
        assert_eq!(view["history"].as_array().unwrap().len(), 20);
        assert_eq!(view["history"][0]["previous"], "1.0.0");
        assert_eq!(view["history"][19], 11);
        let stored = setting(&c, &key("example"), Value::Null)?;
        assert_eq!(stored["history"].as_array().unwrap().len(), 31);
        assert_eq!(stored["history"][0], 0);
        Ok(())
    }
    #[test]
    fn automation_revalidates_consent_target_and_permissions() {
        let c = Connection::open_in_memory().unwrap();
        c.execute_batch("CREATE TABLE settings(key TEXT PRIMARY KEY,value TEXT)")
            .unwrap();
        let old = json!({"kind":"tools","package":"example","version":"1.0.0","integrity":"a","permissions":[]});
        let mut m = json!({"kind":"tools","package":"example","version":"1.1.0","integrity":"b","permissions":[],"source":"npm","mode":"auto","dependencies":[]});
        let record = |new: &Value, consent: bool| {
            put_setting(&c,&key("example"),&json!({"current":"a","source":"npm","auto":consent,"latest":candidate(&old,new).unwrap(),"available":true})).unwrap();
        };
        record(&m, false);
        assert!(verify(&c, &old, &m).is_err());
        record(&m, true);
        verify(&c, &old, &m).unwrap();
        m["integrity"] = json!("swapped");
        assert!(verify(&c, &old, &m).is_err());
        m["permissions"] = json!(["usage:summary"]);
        record(&m, true);
        assert!(verify(&c, &old, &m).is_err());
        m["mode"] = json!("manual");
        verify(&c, &old, &m).unwrap();
        m["permissions"] = json!([]);
        m["mode"] = json!("auto");
        m["version"] = json!("1.2.0-beta.1");
        record(&m, true);
        assert!(verify(&c, &old, &m).is_err());
        for version in ["1.0.0", "0.9.0"] {
            m["version"] = json!(version);
            assert!(candidate(&old, &m).is_err());
        }
    }
}
