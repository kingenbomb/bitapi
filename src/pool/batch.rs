use super::*;
use std::collections::HashSet;

fn ids(raw: &Value, max: usize) -> Result<Vec<i64>> {
    let entries = raw
        .as_array()
        .filter(|ids| ids.len() <= max)
        .ok_or_else(|| Error::bad("账号数量超出范围"))?;
    let mut seen = HashSet::new();
    let mut selected = Vec::with_capacity(entries.len());
    for value in entries {
        let id = api_fields::record_id(value)
            .filter(|id| *id > 0)
            .ok_or_else(|| Error::bad("账号 ID 无效"))?;
        if seen.insert(id) {
            selected.push(id);
        }
    }
    Ok(selected)
}
fn version(row: &Value, channel: Option<&Value>) -> String {
    let mut obj = row.clone();
    for k in [
        "last_used_at",
        "last_check",
        "updated_at",
        "balance",
        "token",
        "token_exp",
        "last_error",
        "kind",
        "native_delete",
        "pool_kind",
        "paused",
        "expired",
        "native_auth",
        "ready",
    ] {
        obj.as_object_mut().unwrap().remove(k);
    }
    let mut meta = decode(&row["meta"], json!({}));
    if let Some(m) = meta.as_object_mut() {
        for k in [
            "pool_upstream_usage",
            "pool_gpt_profile",
            "pool_gpt_sync",
            "pool_gpt_reset_credits",
            "pool_test_models",
            "gpt_rate_limits",
            "gpt_sessions",
            "gpt_auto_reset_state",
            "pool_gpt_referrals",
            "pool_gpt_manifest",
        ] {
            m.remove(k);
        }
    }
    obj["meta"] = meta;
    // A channel edit can change the inherited set without touching this row.
    if let Some(ch) = channel {
        obj["model_version"] = ch["model_version"].clone();
        obj["paused_version"] = ch["paused_version"].clone();
    }
    crate::sha256_hex(obj.to_string())
}
fn kind(row: &Value) -> &'static str {
    if row["kind"] == "apikey" {
        "key"
    } else {
        "account"
    }
}
fn check_kind(row: &Value, expected: &str) -> Result<()> {
    if !matches!(expected, "" | "all") && expected != kind(row) {
        return Err(Error::conflict("选择包含其他资源类型，请重新预览"));
    }
    Ok(())
}
const MAX_SELECTION: usize = 100_000;

fn filtered_query(tx: &Connection, cx: &Call, channels: &[Value]) -> Result<(String, Vec<Value>)> {
    let mut request = cx.clone();
    request.q.clear();
    if let Some(value) = cx.body.get("filters") {
        let filters = value
            .as_object()
            .ok_or_else(|| Error::bad("筛选条件应为对象"))?;
        for (k, v) in filters {
            if v.is_null() {
                continue;
            }
            if !matches!(
                k.as_str(),
                "channel"
                    | "pool_kind"
                    | "account_type"
                    | "status"
                    | "group_id"
                    | "schedulable"
                    | "privacy_mode"
                    | "proxy_id"
                    | "q"
            ) {
                return Err(Error::bad("筛选项无效，请刷新"));
            }
            let value = match v {
                Value::String(s) => s.clone(),
                Value::Number(_) | Value::Bool(_) => v.to_string(),
                _ => return Err(Error::bad("筛选值格式无效")),
            };
            if k == "schedulable"
                && !matches!(value.as_str(), "" | "all" | "true" | "1" | "false" | "0")
            {
                return Err(Error::bad("调度状态筛选无效"));
            }
            request.q.insert(k.clone(), value);
        }
    }
    query(tx, &request, channels, None, false, &Readiness::new())
}

// Selecting a filter scope needs only the ordered IDs. Resolve it once in
// one snapshot. The later confirmation still previews every target version.
fn filtered_ids(tx: &Connection, cx: &Call) -> Result<Value> {
    if !cx.body["ids"].is_null() || !cx.body["offset"].is_null() {
        return Err(Error::bad("全选筛选结果时不可指定账号或分页"));
    }
    let (sql, args) = filtered_query(tx, cx, &channels::load(tx)?)?;
    let mut stmt = tx.prepare_cached(&format!(
        "SELECT id FROM ({sql}) ORDER BY id DESC LIMIT {}",
        MAX_SELECTION + 1
    ))?;
    let mut selected = stmt.query(params_from_iter(args.iter().map(bind)))?;
    let mut ids = Vec::new();
    while let Some(r) = selected.next_row()? {
        if ids.len() == MAX_SELECTION {
            return Err(Error::bad("筛选结果超过 100000 个账号，请缩小范围"));
        }
        ids.push(r.get::<i64>(0)?);
    }
    let mut result = json!({"ids":ids,"count":ids.len()});
    api_fields::preserve_large_ids(&mut result, &["ids"]);
    Ok(result)
}

pub(super) enum Selection<'a> {
    Preview(&'a [Value]),
    Export(&'a [Value]),
}

pub(super) fn targets(
    tx: &Connection,
    cx: &Call,
    selection: Selection<'_>,
) -> Result<(i64, Vec<Value>)> {
    let input = &cx.body;
    let offset = input["offset"].as_i64().unwrap_or(0);
    if !(0..=i32::MAX as i64).contains(&offset) {
        return Err(Error::bad("分页参数无效"));
    }
    let (offset, limit, channels) = match selection {
        Selection::Preview(channels) => (offset, 500, channels),
        Selection::Export(channels) => (0, i64::MAX, channels),
    };
    let (sql, args, order) = if !input["ids"].is_null() {
        let selected = ids(&input["ids"], MAX_SELECTION)?;
        let list = json!(selected).to_string();
        let kind = text(&input["filters"]["pool_kind"]);
        let stmt = "FROM json_each(?1) j JOIN accounts a ON a.id=j.value";
        if !matches!(kind, "" | "all")
            && scalar(
                tx,
                &format!(
                    "SELECT count(*) {stmt} WHERE (CASE WHEN {TYPE}='apikey' THEN 'key' ELSE 'account' END)<>?2"
                ),
                params![list, kind],
            )? > 0
        {
            return Err(Error::conflict("选择包含其他资源类型，请重新预览"));
        }
        (
            format!("SELECT a.*,{TYPE} kind {stmt}"),
            vec![Value::String(list)],
            "j.key",
        )
    } else {
        let (sql, args) = filtered_query(tx, cx, channels)?;
        (sql, args, "id DESC")
    };
    let page = rows(
        tx,
        &format!("{sql} ORDER BY {order} LIMIT ? OFFSET ?"),
        params_from_iter(
            args.iter()
                .map(bind)
                .chain([bind(&json!(limit)), bind(&json!(offset))]),
        ),
    )?;
    // An export or a short final page already establishes the exact count.
    // A request beyond the last page still needs the actual number of rows.
    let size = page.len() as i64;
    let total = if size < limit && (offset == 0 || size > 0) {
        offset + size
    } else {
        scalar(
            tx,
            &format!("SELECT count(*) FROM ({sql})"),
            params_from_iter(args.iter().map(bind)),
        )?
    };
    Ok((total, page))
}
pub(super) fn preview(c: &Connection, cx: &Call) -> Result<Value> {
    if cx.body["ids_only"] == true {
        return read_snapshot(c, |tx| filtered_ids(tx, cx));
    }
    let offset = cx.body["offset"].as_i64().unwrap_or(0);
    let tx = c.unchecked_transaction()?;
    let testing = cx.body["action"] == "test";
    let channels = if testing || cx.body["ids"].is_null() {
        channels::load(&tx)?
    } else {
        vec![]
    };
    let (total, items) = targets(&tx, cx, Selection::Preview(&channels))?;
    let mut catalog = KeyCatalog::default();
    catalog.preload(&tx, &items)?;
    let delegated = if testing {
        page_delegations(&tx, &channels, &items)?
    } else {
        HashMap::new()
    };
    // Version the captured rows and channels after releasing the read snapshot.
    tx.commit()?;
    let by_name: HashMap<_, _> = channels.iter().map(|ch| (text(&ch["name"]), ch)).collect();
    let mut models = PageModels::default();
    let mut indexes = HashMap::new();
    let mut targets = Vec::with_capacity(items.len());
    for r in &items {
        let name = if text(&r["name"]).is_empty() {
            &r["identity"]
        } else {
            &r["name"]
        };
        let channel = catalog
            .channels
            .get(text(&r["channel"]))
            .ok_or_else(Error::internal)?
            .as_ref();
        let mut target = json!({"id":r["id"],"name":name,"channel":r["channel"],"pool_kind":kind(r),"version":version(r,channel)});
        if testing {
            // Use the same local model snapshot as the account picker. The
            // manual probe rechecks the account version and model at execution.
            let name = text(&r["channel"]);
            target["test_models"] = if let Some(&ch) = by_name.get(name) {
                let meta = account_meta(&r["meta"]);
                let configured = models.for_account(ch, &meta);
                let available = indexes.entry(name).or_insert_with(|| schedulable_ids(ch));
                test_models(
                    ch,
                    &configured,
                    &meta,
                    available,
                    delegated.get(&int(&r["id"])),
                )
            } else {
                json!([])
            };
        }
        api_fields::preserve_large_ids(&mut target, &["id"]);
        targets.push(target);
    }
    // LIMIT and OFFSET apply after the join has excluded missing accounts.
    let end = offset + targets.len() as i64;
    let next = (end < total).then_some(end);
    Ok(json!({"targets":targets,"count":total,"truncated":next.is_some(),"next_offset":next}))
}
fn account(c: &Connection, aid: i64) -> Result<Value> {
    let current = one(
        c,
        &format!("SELECT accounts.*,{TYPE} kind FROM accounts WHERE id=?"),
        [aid],
    )?;
    if current.is_null() {
        return Err(Error::missing());
    }
    Ok(current)
}
pub(super) fn duplicate(app: &App, c: &Connection, cx: &Call, aid: i64) -> Result<Value> {
    let row = account(c, aid)?;
    check_kind(&row, text(&cx.body["pool_kind"]))?;
    let meta = account_meta(&row["meta"]);
    let secret = decode(&row["secret"], json!({}));
    if !static_key(&row, &meta, &secret) {
        return Err(Error::conflict("只复制站点管理的静态 API Key"));
    }
    check_key_snapshot(&row, &meta, &cx.body)?;
    let mut catalog = KeyCatalog::default();
    let name = text(&row["channel"]);
    let ch = match catalog.channel(c, name)? {
        Some(ch) => ch,
        None => catalog.mounted_key(c, name)?.ok_or_else(Error::missing)?,
    };
    if !copyable_selection(ch, &meta) {
        return Err(Error::conflict("挂载渠道不支持复制独立模型映射"));
    }
    let mut payload = json!({"credentials":{"api_key":secret["api_key"]},"note":text(&meta["note"]),"paused":admin_paused(&meta)});
    for k in FIELDS {
        if k == "rate_multiplier"
            && account_multiplier(&row[k], meta["cost_rate_confirmed"] == 1).is_none()
        {
            continue;
        }
        payload[k] = row[k].clone()
    }
    payload["group_ids"] = decode(&row["group_ids"], json!([]));
    // A legacy proxy belongs to the source. A direct-only copy starts
    // unbound. Explicit overrides below still pass through save_account.
    if !payload["proxy_id"].is_null() && channels::magpie_channel(ch) {
        payload["proxy_id"] = Value::Null;
    }
    let copy_selection = meta["model_routes"].is_object() && cx.body.get("model_routes").is_none();
    if copy_selection {
        payload["model_routes"] = channels::selected_routes(ch, &meta["model_routes"]);
    }
    payload["account_type"] = json!("apikey");
    let source = if text(&row["name"]).is_empty() {
        text(&row["identity"])
    } else {
        text(&row["name"])
    };
    payload["name"] = json!(format!(
        "{}（副本）",
        source.chars().take(94).collect::<String>()
    ));
    payload.as_object_mut().unwrap().extend(
        cx.body
            .as_object()
            .ok_or_else(|| Error::bad("无效的账号配置"))?
            .clone(),
    );
    payload["channel"] = row["channel"].clone();
    // The row expectations apply to the source. The channel version
    // still applies when validating the new account in this transaction.
    for field in [
        "expected_group_ids",
        "expected_model_routes",
        "expected_status",
        "expected_paused",
    ] {
        payload.as_object_mut().unwrap().remove(field);
    }
    let new_id = save_account(c, &payload, None, copy_selection, &mut catalog)?;
    let mut data = list(app, c, cx, Some(new_id))?;
    data["ok"] = json!(true);
    Ok(data)
}
// A custom OpenAI channel can also be named gpt. Project just this flag for
// legacy purges so they never have to retain every account's credentials.
pub(super) const NATIVE_DELETE: &str = "CASE WHEN channel='gpt' AND
    (json_type(secret,'$.native')='text' OR json_type(meta,'$.parent_account_id')='integer')
    THEN 1 ELSE 0 END AS native_delete";

#[derive(Default)]
pub(super) struct Deletions {
    pending: HashSet<i64>,
    shadows: HashMap<i64, i64>,
    rebuild_native: bool,
}

fn check_delete_owner(meta: &Value) -> Result<()> {
    if !meta["shared_by"].is_null() {
        return Err(Error::bad("不能从号池删除用户贡献的共享账号"));
    }
    Ok(())
}

// The caller owns the transaction or savepoint containing both deletes.
fn delete_accounts(c: &Connection, ids: &[i64]) -> Result<()> {
    let marks = vec!["?"; ids.len()].join(",");
    c.execute(
        &format!("DELETE FROM pool_test_plans WHERE account_id IN ({marks})"),
        params_from_iter(ids.iter()),
    )?;
    let count = c.execute(
        &format!("DELETE FROM accounts WHERE id IN ({marks})"),
        params_from_iter(ids.iter()),
    )?;
    if count != ids.len() {
        return Err(Error::conflict("账号已变化，请重新预览"));
    }
    Ok(())
}

impl Deletions {
    // Resolve both constraints once per write transaction, including shadows
    // outside the selection. Apply the deletes in the caller's original order.
    pub(super) fn prepare<'a>(
        c: &Connection,
        targets: impl Iterator<Item = &'a Value>,
    ) -> Result<Self> {
        let mut state = Self::default();
        // Legacy logins can also own Spark shadows and pending operations.
        // Keep their existing deletion policy after checking the dependencies.
        let managed: Vec<_> = targets
            .filter(|r| r["channel"] == "gpt" && (kind(r) != "key" || r["native_delete"] == 1))
            .map(|r| int(&r["id"]))
            .collect();
        if managed.is_empty() {
            return Ok(state);
        }
        let ids = json!(managed).to_string();
        for row in rows(
            c,
            "SELECT DISTINCT account_id FROM gpt_actions WHERE state IN ('unknown','running')
             AND account_id IN (SELECT CAST(value AS BIGINT) FROM json_each(?))",
            [&ids],
        )? {
            state.pending.insert(int(&row["account_id"]));
        }
        use crate::storage::account_ids::{SHADOW_PARENT, SHADOW_SCOPE};
        for row in rows(
            c,
            &format!(
                "SELECT CAST({SHADOW_PARENT} AS BIGINT) parent_id,count(*) n FROM accounts
             WHERE {SHADOW_SCOPE} AND {SHADOW_PARENT} IN
             (SELECT CAST(value AS TEXT) FROM json_each(?)) GROUP BY 1"
            ),
            [&ids],
        )? {
            state.shadows.insert(int(&row["parent_id"]), int(&row["n"]));
        }
        Ok(state)
    }

    pub(super) fn remove(&mut self, c: &Connection, row: &Value, b: &Value) -> Result<()> {
        let aid = int(&row["id"]);
        if self.pending.contains(&aid) {
            return Err(Error::conflict("此账号仍有待核对的上游操作"));
        }
        let meta = decode(&row["meta"], json!({}));
        let parent = meta["parent_account_id"].as_i64();
        let native = row["native_delete"] == 1;
        if self.shadows.get(&aid).is_some_and(|n| *n > 0) {
            return Err(Error::conflict("请先删除关联的 Spark 影子账号"));
        }
        check_delete_owner(&meta)?;
        // A legacy purge has no per-account preview. Only the reviewed
        // admin batch can retire a managed login without a static Key.
        if !native && kind(row) != "key" {
            if row["channel"] == "gpt" {
                return Err(Error::bad("请通过 GPT 授权入口管理此账号"));
            }
            if !b["versions"][aid.to_string()].is_string() {
                return Err(Error::conflict("删除登录账号前请先预览"));
            }
        }
        delete_accounts(c, &[aid])?;
        if native && let Some(n) = parent.and_then(|id| self.shadows.get_mut(&id)) {
            *n -= 1;
        }
        self.rebuild_native |= native;
        Ok(())
    }
    // Rebuild from all surviving parents and shadows in this write transaction.
    // On failure the caller rolls back the entire chunk including its deletions.
    pub(super) fn finish(self, c: &Connection) -> Result<()> {
        if self.rebuild_native {
            native::rebuild(c)?;
        }
        Ok(())
    }
}
pub(super) fn single(
    app: &App,
    c: &Connection,
    cx: &Call,
    aid: i64,
    action: &str,
) -> Result<Value> {
    if !matches!(action, "recover" | "reset_quota") {
        return Err(Error::bad("该渠道不支持此项上游操作"));
    }
    write(c, |tx| {
        checked(tx, aid, &cx.body, &mut KeyCatalog::default())?;
        write_selection(tx, &[aid], action, None)?;
        let mut data = list(app, tx, cx, Some(aid))?;
        data["ok"] = json!(true);
        Ok(data)
    })
}
fn outcome(id: i64, result: Result<()>) -> Value {
    match result {
        Ok(()) => json!({"id":id,"ok":true,"message":"完成"}),
        Err(e) => json!({"id":id,"ok":false,"message":e.1}),
    }
}

// Only these columns and the validated metadata fields can be changed by
// one common edit. No credentials, model mappings or unrelated state are rewritten.
fn write_selection(
    c: &Connection,
    ids: &[i64],
    action: &str,
    edit: Option<&AccountFields>,
) -> Result<()> {
    let mut set = vec!["updated_at=?".to_owned()];
    let mut args = vec![bind(&json!(now()))];
    match action {
        "reset" | "recover" => {
            set.push(format!("status='unchecked',temp_until=0,temp_reason='',last_error='',upstream_until=0,upstream_reason='',
                meta=CASE WHEN channel='gpt' AND {TYPE}<>'apikey' THEN json_set(coalesce(meta,'{{}}'),'$.gpt_rate_limits',json('{{}}')) ELSE meta END"));
        }
        "reset_quota" => {
            set.push("quota_reset_at=?1,quota_reset_log_id=coalesce((SELECT max(id) FROM usage_logs WHERE upstream_account_id=accounts.id),0)".into());
        }
        _ => {
            let edit = edit.ok_or_else(Error::internal)?;
            for (key, value) in &edit.columns {
                set.push(format!("{key}=?"));
                args.push(bind(value));
            }
            if edit.metadata.as_object().is_some_and(|m| !m.is_empty()) {
                set.push("meta=json_patch(coalesce(meta,'{}'),?)".into());
                args.push(bind(&edit.metadata));
            }
        }
    }
    args.push(bind(&json!(ids)));
    let count = c.execute(
        &format!(
            "UPDATE accounts SET {} WHERE id IN (SELECT CAST(value AS BIGINT) FROM json_each(?))",
            set.join(",")
        ),
        params_from_iter(args),
    )?;
    if count != ids.len() {
        return Err(Error::conflict("账号已变化，请重新预览"));
    }
    Ok(())
}

// A statement error must not invalidate unrelated rows in the same chunk.
// Only retry rows separately if the validated set could not be written together.
fn isolated(c: &Connection, apply: impl FnOnce() -> Result<()>) -> Result<Result<()>> {
    c.execute_batch("SAVEPOINT batch_item")?;
    let result = apply();
    if result.is_err() {
        c.execute_batch("ROLLBACK TO batch_item")?;
    }
    c.execute_batch("RELEASE batch_item")?;
    Ok(result)
}

pub(super) fn accounts_by_id(
    c: &Connection,
    ids: &[i64],
    deleting: bool,
) -> Result<HashMap<i64, Value>> {
    let flags = if deleting {
        format!(",{NATIVE_DELETE}")
    } else {
        String::new()
    };
    let sql = format!(
        "SELECT accounts.*,{TYPE} kind{flags} FROM accounts WHERE id IN (SELECT CAST(value AS BIGINT) FROM json_each(?))"
    );
    Ok(rows(c, &sql, [json!(ids).to_string()])?
        .into_iter()
        .map(|row| (int(&row["id"]), row))
        .collect())
}

fn apply_chunk(
    tx: &Connection,
    ids: &[i64],
    body: &Value,
    previous: BatchChannels,
) -> Result<(Vec<Value>, BatchChannels)> {
    let action = text(&body["action"]);
    let pause = json!({"paused":action=="pause"});
    let patch = match action {
        "pause" | "resume" => Some(&pause),
        "edit" => {
            let fields = &body["changes"];
            if fields.as_object().is_none_or(|m| {
                m.is_empty()
                    || m.keys().any(|k| {
                        !FIELDS.contains(&k.as_str()) && !matches!(k.as_str(), "paused" | "note")
                    })
            }) {
                return Err(Error::bad("请选择可批量修改的字段"));
            }
            Some(fields)
        }
        "reset" | "recover" | "reset_quota" | "delete" => None,
        _ => return Err(Error::bad("该渠道不支持此项上游操作")),
    };
    let edit = patch.map(|b| AccountFields::parse(tx, b)).transpose()?;
    let mut accounts = accounts_by_id(tx, ids, action == "delete")?;
    let mut catalog = KeyCatalog::default();
    let inputs = if body["versions"].is_object()
        || body["changes"].get("proxy_id").is_some()
        || body["changes"]["status"] == "active"
    {
        catalog.load_channels(tx, accounts.values(), Some(previous))?
    } else {
        HashMap::new()
    };
    // Only independent static Keys can share a delete. Preserve caller order
    // for mixed chunks and for login accounts with pending or parent checks.
    let delete_keys = action == "delete"
        && accounts
            .values()
            .all(|r| kind(r) == "key" && r["native_delete"] != 1);
    let mut deletions = if action == "delete" {
        Deletions::prepare(tx, accounts.values())?
    } else {
        Deletions::default()
    };
    let mut results = Vec::with_capacity(ids.len());
    let mut accepted = Vec::with_capacity(ids.len());
    for &id in ids {
        let Some(row) = accounts.remove(&id) else {
            results.push(outcome(id, Err(Error::missing())));
            continue;
        };
        let validation = verify(tx, &row, body, &mut catalog).and_then(|_| {
            if delete_keys {
                check_delete_owner(&decode(&row["meta"], Value::Null))?;
            }
            if let (Some(fields), Some(b)) = (&edit, patch) {
                let (sec, meta, native) = editable_account(tx, &row, b, &mut catalog)?;
                fields.check(tx, &row, &sec, native, &mut catalog)?;
                if !native {
                    catalog.check_activation(tx, &row, &sec, &meta, b)?;
                }
            }
            Ok(())
        });
        let result = match validation {
            Err(e) => Err(e),
            Ok(()) if action == "delete" && !delete_keys => {
                isolated(tx, || deletions.remove(tx, &row, body))?
            }
            Ok(()) => {
                accepted.push(id);
                Ok(())
            }
        };
        results.push(outcome(id, result));
    }
    if !accepted.is_empty() {
        let apply = |ids: &[i64]| {
            if delete_keys {
                delete_accounts(tx, ids)
            } else {
                write_selection(tx, ids, action, edit.as_ref())
            }
        };
        if let Err(error) = isolated(tx, || apply(&accepted))? {
            for result in results.iter_mut().filter(|r| r["ok"] == true) {
                let id = int(&result["id"]);
                if accepted.len() == 1 {
                    *result = outcome(id, Err(error));
                    break;
                }
                *result = outcome(id, isolated(tx, || apply(&[id]))?);
            }
        }
    }
    deletions.finish(tx)?;
    let current = BatchChannels {
        inputs,
        resolved: catalog.channels,
        #[cfg(test)]
        builds: catalog.builds,
    };
    Ok((results, current))
}

pub(crate) async fn bulk(app: &App, call: Arc<Call>) -> Result<Value> {
    let selected = ids(&call.body["ids"], 500)?;
    if selected.is_empty() {
        return Err(Error::bad("没有选中账号"));
    }
    let action = required(&call.body, "action")?;
    let mut results = Vec::with_capacity(selected.len());
    if action == "test" {
        // Omitting the model keeps automatic selection. A malformed explicit
        // choice must never turn into a probe of a different model.
        if let Some(model) = call.body.get("model")
            && !channels::valid_model(text(model))
        {
            return Err(Error::bad("请选择有效的测试模型"));
        }
        for aid in selected {
            let result = gateway::diagnostics::manual(app, None, Some(aid), &call.body)
                .await
                .and_then(|v| {
                    if v["ok"] == true {
                        Ok(())
                    } else {
                        Err(Error::bad(v["error"].as_str().unwrap_or("测试未通过")))
                    }
                });
            results.push(outcome(aid, result));
        }
    } else {
        // Bound the duration of the write lock. Every chunk verifies its
        // own versions and publishes results only after the commit succeeds.
        // Retain at most the previous chunk's definitions for this request.
        // A failed commit drops them along with the unpublished results.
        let mut channels = BatchChannels::default();
        for chunk in selected.chunks(32) {
            let cx = call.clone();
            let ids = chunk.to_vec();
            let previous = std::mem::take(&mut channels);
            let changed = app
                .db
                .run(move |c| write(c, |tx| apply_chunk(tx, &ids, &cx.body, previous)))
                .await;
            match changed {
                Ok((items, current)) => {
                    channels = current;
                    results.extend(items);
                }
                Err(e) => results.extend(
                    chunk
                        .iter()
                        .map(|id| json!({"id":id,"ok":false,"message":e.1})),
                ),
            }
        }
    }
    for result in &mut results {
        api_fields::preserve_large_ids(result, &["id"]);
    }
    let ok = results.iter().filter(|r| r["ok"] == true).count();
    Ok(json!({"ok":true,"action":action,"success":ok,"failed":results.len()-ok,"results":results}))
}
pub(super) fn checked(
    c: &Connection,
    aid: i64,
    b: &Value,
    catalog: &mut KeyCatalog,
) -> Result<Value> {
    let row = account(c, aid)?;
    verify(c, &row, b, catalog)?;
    Ok(row)
}
fn verify(c: &Connection, row: &Value, b: &Value, catalog: &mut KeyCatalog) -> Result<()> {
    check_kind(row, text(&b["pool_kind"]))?;
    let aid = int(&row["id"]);
    if let Some(hash) = b["versions"].get(aid.to_string())
        && hash != &version(row, catalog.channel(c, text(&row["channel"]))?)
    {
        return Err(Error::conflict("账号在预览后发生变化，请重新预览"));
    }
    Ok(())
}

#[cfg(test)]
fn preview_call(body: Value) -> Call {
    Call {
        method: "POST".into(),
        path: "/api/admin/pool/preview".into(),
        q: Default::default(),
        headers: Default::default(),
        ip: [127, 0, 0, 1].into(),
        body,
        models: vec![],
        session_uid: None,
        audio: None,
        image_edit: None,
        upstream_ws: None,
    }
}

#[cfg(test)]
#[test]
fn test_preview_uses_only_each_accounts_available_chat_models() -> Result<()> {
    let c = Connection::open_in_memory()?;
    c.execute_batch(include_str!("../schema.sql"))?;
    c.execute_batch(
        r#"INSERT INTO channels(name,type,base_url,models)
           VALUES('gpt','gpt','','["alpha","beta","gamma"]'),
                 ('video','video','','["film"]');
           INSERT INTO accounts(id,channel,identity,meta) VALUES
             (1,'gpt','parent','{"pool_gpt_manifest":{"models":["alpha","beta","gamma"]}}'),
             (2,'gpt','child','{"parent_account_id":1,"gpt_settings":{"model_whitelist":["beta"]}}'),
             (3,'video','films','{}'),(4,'removed','orphan','{}');
           INSERT INTO catalog_changes(kind,target,actor_id,after_json,created_at)
           VALUES('model','gamma',1,'{"disabled_channels":["gpt"]}',1)"#,
    )?;
    let cx = preview_call(json!({"action":"test","ids":[1,2,3,4]}));
    let page = preview(&c, &cx)?;
    let targets = page["targets"].as_array().unwrap();
    assert_eq!(targets.len(), 4);
    assert_eq!(targets[0]["test_models"], json!(["alpha"]));
    assert_eq!(targets[1]["test_models"], json!(["beta"]));
    assert_eq!(targets[2]["test_models"], json!([]));
    assert_eq!(targets[3]["test_models"], json!([]));
    for target in &targets[..3] {
        let ch = test_channel(&c, int(&target["id"]), &Value::Null)?;
        assert_eq!(target["test_models"], ch["models"]);
    }
    Ok(())
}

#[cfg(test)]
#[test]
fn preview_paginates_only_existing_accounts() -> Result<()> {
    let c = Connection::open_in_memory()?;
    c.execute_batch(include_str!("../schema.sql"))?;
    c.execute_batch(
        "WITH RECURSIVE ids(id) AS (SELECT 1 UNION ALL SELECT id+1 FROM ids WHERE id<501)
         INSERT INTO accounts(id,channel,identity) SELECT id,'demo',id FROM ids;",
    )?;
    let mut cx = preview_call(json!({"ids":(1..=502).rev().collect::<Vec<_>>()}));
    let first = preview(&c, &cx)?;
    assert_eq!(first["count"], 501);
    assert_eq!(first["targets"][0]["id"], 501);
    assert_eq!(first["next_offset"], 500);
    cx.body["offset"] = first["next_offset"].clone();
    let last = preview(&c, &cx)?;
    assert_eq!(last["targets"][0]["id"], 1);
    assert_eq!(last["truncated"], false);

    cx.body["ids"].as_array_mut().unwrap().pop();
    cx.body["offset"] = json!(0);
    let exact = preview(&c, &cx)?;
    assert_eq!(exact["count"], 500);
    assert_eq!(exact["targets"].as_array().unwrap().len(), 500);
    assert_eq!(exact["truncated"], false);
    assert!(exact["next_offset"].is_null());
    cx.body["offset"] = json!(501);
    let beyond = preview(&c, &cx)?;
    assert_eq!(beyond["count"], 500);
    assert_eq!(beyond["targets"], json!([]));
    assert!(beyond["next_offset"].is_null());
    Ok(())
}

#[cfg(test)]
#[test]
fn bulk_reuses_unchanged_channels_and_rechecks_models_and_pauses() -> Result<()> {
    let c = Connection::open_in_memory()?;
    c.execute_batch(include_str!("../schema.sql"))?;
    c.execute_batch(
        r#"INSERT INTO channels(name,base_url,models,model_map,updated_at)
           VALUES('demo','', '["alpha"]','{"alpha":"first"}',1),
                 ('other','', '["alpha"]','{}',1);
           WITH RECURSIVE ids(id) AS (SELECT 1 UNION ALL SELECT id+1 FROM ids WHERE id<104)
           INSERT INTO accounts(id,channel,identity,secret)
           SELECT id,CASE WHEN id=103 THEN 'other' ELSE 'demo' END,id,'{"api_key":"fixture"}' FROM ids;"#,
    )?;
    let pause = |ids: &[i64]| -> Result<Value> {
        let rows = accounts_by_id(&c, ids, false)?;
        let mut catalog = KeyCatalog::default();
        catalog.preload(&c, rows.values())?;
        let mut body = json!({"action":"pause","pool_kind":"key","versions":{}});
        for (id, row) in rows {
            let ch = catalog.channel(&c, text(&row["channel"]))?;
            body["versions"][id.to_string()] = json!(version(&row, ch));
        }
        Ok(body)
    };
    let ids = (1..=101).collect::<Vec<_>>();
    let request = pause(&ids)?;
    let mut previous = BatchChannels::default();
    let mut builds = 0;
    for chunk in ids[..100].chunks(32) {
        let (results, current) = write(&c, |tx| apply_chunk(tx, chunk, &request, previous))?;
        assert!(results.iter().all(|r| r["ok"] == true), "{results:?}");
        builds += current.builds;
        previous = current;
    }
    assert_eq!(builds, 1);

    // Same timestamp, same public ID, different upstream mapping.
    c.execute(
        r#"UPDATE channels SET model_map='{"alpha":"second"}' WHERE name='demo'"#,
        [],
    )?;
    let (results, previous) = write(&c, |tx| apply_chunk(tx, &[101], &request, previous))?;
    assert_eq!(results[0]["ok"], false);
    assert_eq!(previous.builds, 1);

    let request = pause(&[102, 103])?;
    c.execute(
        r#"INSERT INTO catalog_changes(kind,target,actor_id,after_json,created_at)
           VALUES('model','alpha',1,'{"disabled_channels":["demo"]}',1)"#,
        [],
    )?;
    let (results, previous) = write(&c, |tx| apply_chunk(tx, &[102, 103], &request, previous))?;
    assert_eq!(results[0]["ok"], false);
    assert_eq!(results[1]["ok"], true);

    let request = pause(&[104])?;
    c.execute(
        "INSERT INTO catalog_changes(kind,target,actor_id,created_at) VALUES('model','alpha',1,1)",
        [],
    )?;
    let (results, _) = write(&c, |tx| apply_chunk(tx, &[104], &request, previous))?;
    assert_eq!(results[0]["ok"], false);
    assert_eq!(
        scalar(
            &c,
            "SELECT count(*) FROM accounts WHERE json_extract(meta,'$.admin_paused')=1",
            []
        )?,
        101
    );
    Ok(())
}
