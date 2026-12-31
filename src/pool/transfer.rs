//! Administrative account transfer. Preview exercises the identical writes inside a rolled-back transaction.
use super::*;
use url::Url;

fn nested(
    v: Value,
    accounts: &mut Vec<Value>,
    proxies: &mut BTreeMap<String, Value>,
) -> Result<()> {
    match v {
        Value::Array(items) => {
            for item in items {
                nested(item, accounts, proxies)?;
            }
        }
        mut v if v.get("accounts").is_some() => {
            if !v["accounts"].is_array() {
                return Err(Error::bad("账号列表格式无效"));
            }
            for p in v["proxies"].as_array().into_iter().flatten() {
                let key = required(p, "proxy_key")?.to_owned();
                if let Some(old) = proxies.insert(key, p.clone())
                    && old != *p
                {
                    return Err(Error::bad("导入文件含冲突的代理编号"));
                }
            }
            nested(v["accounts"].take(), accounts, proxies)?;
        }
        item => accounts.push(item),
    }
    Ok(())
}
fn attach(c: &Connection, proxy: &Value) -> Result<i64> {
    let host = required(proxy, "host")?;
    let scheme = required(proxy, "protocol")?;
    if !proxies::supported_scheme(scheme) || host.contains(['@', '/', '?', '#', '\\']) {
        return Err(Error::bad("无效的代理地址"));
    }
    let host = if host.contains(':') {
        format!("[{host}]")
    } else {
        host.to_string()
    };
    let port = u16::try_from(int(&proxy["port"]))
        .ok()
        .filter(|p| *p != 0)
        .ok_or_else(|| Error::bad("代理端口无效"))?;
    let err = || Error::bad("代理格式无效");
    let mut url = Url::parse(&format!("{scheme}://{host}:{port}")).map_err(|_| err())?;
    if !text(&proxy["username"]).is_empty() {
        // Account files contain decoded strings. URL setters escape delimiters but keep '%'.
        url.set_username(&text(&proxy["username"]).replace('%', "%25"))
            .map_err(|_| err())?;
        url.set_password(Some(&text(&proxy["password"]).replace('%', "%25")))
            .map_err(|_| err())?;
    }
    let s = proxies::normalize(url.as_str()).ok_or_else(err)?;
    let old = one(c, "SELECT id FROM pool_proxies WHERE url=?", [&s])?;
    if let Some(id) = old["id"].as_i64() {
        return Ok(id);
    }
    let data = proxies::save(
        c,
        &json!({"urls":[s],"name":proxy["name"],"enabled":proxy["status"]!="inactive"}),
    )?;
    Ok(int(&data["ids"][0]))
}

#[test]
fn proxy_transfer_preserves_literal_percent_sequences() -> Result<()> {
    let c = Connection::open_in_memory()?;
    c.execute_batch(include_str!("../schema.sql"))?;
    let id = attach(
        &c,
        &json!({"protocol":"socks5h","host":"proxy.test","port":1080,
            "username":"user%40","password":"%25:@+&"}),
    )?;
    let row = one(&c, "SELECT url FROM pool_proxies WHERE id=?", [id])?;
    let url = Url::parse(text(&row["url"])).unwrap();
    assert_eq!(url.scheme(), "socks5h");
    assert_eq!(unescape(url.username()), "user%40");
    assert_eq!(unescape(url.password().unwrap()), "%25:@+&");
    Ok(())
}

fn import_one(
    c: &Connection,
    input: &Value,
    mut v: Value,
    proxies: &BTreeMap<String, Value>,
    catalog: &mut KeyCatalog,
) -> Result<(&'static str, Option<i64>)> {
    if v.is_string() {
        v = json!({"api_key":v})
    }
    if !v.is_object() {
        return Err(Error::bad("缺少账号数据"));
    }
    let ch = [&v["channel"], &input["channel"], &v["platform"]]
        .into_iter()
        .map(text)
        .find(|x| !x.is_empty())
        .ok_or_else(|| Error::bad("请选择渠道"))?
        .to_owned();
    if !matches!(text(&input["pool_kind"]), "all" | "key" | "")
        || !matches!(text(&v["type"]), "" | "api_key" | "apikey" | "upstream")
    {
        return Err(Error::bad("只支持静态 API Key，其他类型请在对应渠道授权"));
    }
    let key = [
        &v["credentials"]["api_key"],
        &v["secret"]["api_key"],
        &v["api_key"],
        &v["token"],
    ]
    .into_iter()
    .map(text)
    .find(|x| !x.is_empty())
    .ok_or_else(|| Error::bad("缺少 API Key"))?
    .to_owned();
    let identity = [&v["identity"], &v["credentials"]["email"], &v["email"]]
        .into_iter()
        .map(text)
        .find(|x| !x.is_empty())
        .map_or_else(
            || channels::import_identity(c, &ch, &key, true),
            |id| Ok(id.to_owned()),
        )?;
    let previous = one(
        c,
        "SELECT id,account_type,secret,meta FROM accounts WHERE channel=? AND identity=?",
        params![ch, identity],
    )?;
    let id = previous["id"].as_i64();
    if id.is_some() {
        if input["update_existing"] != true {
            return Ok(("skipped", None));
        }
        if !decode(&previous["secret"], json!({}))["api_key"].is_string()
            || !matches!(text(&previous["account_type"]), "" | "apikey")
        {
            return Err(Error::conflict("不能覆盖其他类型的账号"));
        }
    }
    if identity.contains(&key) || text(&v["name"]).contains(&key) {
        return Err(Error::bad("账号名称不能包含密钥"));
    }
    v["channel"] = json!(ch);
    v["identity"] = json!(identity);
    v["credentials"] = json!({"api_key":key});
    // Older exports of channel-imported keys carried the empty storage
    // default instead of the API-key type inferred by the account list.
    if v["account_type"] == "" {
        v["account_type"] = json!("apikey");
    }
    if v["note"].is_null() {
        v["note"] = v["notes"].clone();
    }
    if let Some(pk) = v["proxy_key"].as_str() {
        v["proxy_id"] = json!(attach(
            c,
            proxies
                .get(pk)
                .ok_or_else(|| Error::bad("文件中缺少关联的代理"))?
        )?);
    }
    if id.is_none() && input["setup_models"] == true {
        v["status"] = json!("unchecked");
    }
    let aid = save_account(c, &v, id, true, catalog)?;
    Ok((if id.is_some() { "updated" } else { "imported" }, Some(aid)))
}
pub(super) fn import(c: &Connection, input: &Value, preview: bool) -> Result<Value> {
    let mut entries = vec![];
    let mut proxies = BTreeMap::new();
    let mut total = 0;
    for source in
        std::iter::once(&input["content"]).chain(input["contents"].as_array().into_iter().flatten())
    {
        let raw = text(source).trim_start_matches('\u{feff}').trim();
        total += raw.len();
        if total > 10 << 20 {
            return Err(Error::bad("导入文件合计不能超过 10 MB"));
        }
        if raw.starts_with(['[', '{', '"']) {
            for doc in serde_json::Deserializer::from_str(raw).into_iter::<Value>() {
                nested(
                    doc.map_err(|_| Error::bad("导入文件 JSON 格式错误"))?,
                    &mut entries,
                    &mut proxies,
                )?;
            }
        } else {
            entries.extend(
                raw.lines()
                    .map(str::trim)
                    .filter(|s| !s.is_empty() && !s.starts_with('#'))
                    .map(|s| json!(s)),
            );
        }
    }
    if entries.is_empty() || entries.len() > 100000 {
        return Err(Error::bad("请选择 1 到 100000 个账号"));
    }
    let mut result = json!({"total":entries.len(),"imported":0,"updated":0,"skipped":0,"failed":0,"preview":preview});
    let mut items = Vec::with_capacity(entries.len());
    let mut account_ids = Vec::new();
    let tx = c.write_transaction()?;
    let mut catalog = KeyCatalog::default();
    for (i, item) in entries.into_iter().enumerate() {
        tx.execute_batch("SAVEPOINT transfer_item")?;
        let (action, aid, message) = match import_one(&tx, input, item, &proxies, &mut catalog) {
            Ok((k, id)) => (k, id, String::new()),
            Err(e) if e.0.is_client_error() => {
                tx.execute_batch("ROLLBACK TO transfer_item")?;
                ("failed", None, e.1)
            }
            Err(e) => return Err(e),
        };
        tx.execute_batch("RELEASE transfer_item")?;
        result[action] = json!(int(&result[action]) + 1);
        items.push(json!({"index":i+1,"action":action,"message":message}));
        if let Some(id) = aid {
            account_ids.push(id);
        }
    }
    if preview {
        tx.rollback()?
    } else {
        tx.commit()?;
        result["account_ids"] = json!(account_ids);
        api_fields::preserve_large_ids(&mut result, &["account_ids"]);
    }
    result["items"] = json!(items);
    Ok(result)
}
fn unescape(s: &str) -> String {
    url::form_urlencoded::parse(
        format!("v={}", s.replace('+', "%2B").replace('&', "%26")).as_bytes(),
    )
    .next()
    .unwrap()
    .1
    .into_owned()
}
// An explicit selection already identifies the channel names. Ordinary
// keys only need their mappings. Mounted and shared channels still require
// the full resolver, which also distinguishes a mount from a missing row.
fn selected_channels(c: &Connection, members: &[Value]) -> Result<Vec<Value>> {
    let mut catalog = KeyCatalog::default();
    catalog.preload(c, members)?;
    if catalog.channels.values().any(Option::is_none) {
        return channels::load(c);
    }
    Ok(catalog.channels.into_values().flatten().collect())
}

pub(super) fn export(c: &Connection, cx: &Call) -> Result<Value> {
    let tx = c.unchecked_transaction()?;
    let explicit = !cx.body["ids"].is_null();
    let mut channels = if explicit {
        Vec::new()
    } else {
        channels::load(&tx)?
    };
    let (_, members) = batch::targets(&tx, cx, batch::Selection::Export(&channels))?;
    if explicit {
        channels = selected_channels(&tx, &members)?;
    }
    let by_name: BTreeMap<_, _> = channels.iter().map(|ch| (text(&ch["name"]), ch)).collect();
    let mut models = HashMap::new();
    let mut accounts = Vec::with_capacity(members.len());
    let mut proxies = BTreeMap::new();
    for member in members {
        let meta = account_meta(&member["meta"]);
        let sec = decode(&member["secret"], json!({}));
        if !static_key(&member, &meta, &sec) {
            return Err(Error::conflict("请仅选择普通 API Key 账号导出"));
        }
        let mut entry = json!({"identity":member["identity"],"channel":member["channel"],"platform":member["channel"],"type":"apikey","credentials":{"api_key":sec["api_key"]},"notes":meta["note"].as_str().unwrap_or(""),"paused":admin_paused(&meta)});
        for k in FIELDS {
            if k == "account_type" {
                entry[k] = member["kind"].clone();
            } else if k != "proxy_id" && !member[k].is_null() {
                entry[k] = member[k].clone()
            }
        }
        entry["group_ids"] = decode(&member["group_ids"], json!([]));
        api_fields::preserve_large_ids(&mut entry, &["group_ids"]);
        let channel = by_name.get_key_value(text(&member["channel"]));
        if let Some(selection) = meta["model_routes"].as_object() {
            // Historical accounts can outlive their channel. No explicit
            // target can be verified then, and an empty selection stays empty.
            entry["model_routes"] = if let Some((&name, ch)) = channel {
                let ids = models.entry(name).or_insert_with(|| model_ids(ch));
                Value::Object(
                    matching_models(ch, &meta["model_routes"], ids)
                        .map(|id| (id.clone(), selection[id].clone()))
                        .collect(),
                )
            } else {
                json!({})
            };
        } else if channel.is_none_or(|(_, ch)| channels::ordinary_channel(ch)) {
            // Re-importing over an existing subset must restore inheritance.
            entry["model_routes"] = Value::Null;
        }
        // Match direct duplication. An obsolete proxy on a direct-only
        // provider cannot be attached to a new account during re-import.
        if let Some(pid) = member["proxy_id"].as_i64()
            && !channel.is_some_and(|(_, ch)| channels::magpie_channel(ch))
        {
            let key = format!("pool:{pid}");
            entry["proxy_key"] = json!(key);
            if let std::collections::btree_map::Entry::Vacant(e) = proxies.entry(pid) {
                let p = one(&tx, "SELECT * FROM pool_proxies WHERE id=?", [pid])?;
                let url = Url::parse(text(&p["url"]))
                    .map_err(|_| Error::conflict("找不到已绑定的代理"))?;
                e.insert(json!({"proxy_key":key,"name":p["name"],"protocol":url.scheme(),"port":url.port_or_known_default(),"host":url.host_str().unwrap_or("").trim_matches(['[',']']),"username":unescape(url.username()),"password":unescape(url.password().unwrap_or("")),"status":if int(&p["enabled"])==1{"active"}else{"inactive"}}));
            }
        }
        accounts.push(entry);
    }
    let stamp: String = tx.query_row("SELECT strftime('%Y-%m-%dT%H:%M:%SZ','now')", [], |r| {
        r.get(0)
    })?;
    tx.commit()?;
    Ok(
        json!({"type":"bit-api-accounts","version":1,"exported_at":stamp,"accounts":accounts,"proxies":proxies.into_values().collect::<Vec<_>>() }),
    )
}
