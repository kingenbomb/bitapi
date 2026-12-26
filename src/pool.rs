use crate::storage::{Connection, params_from_iter};
use crate::{db::*, *};
use rusqlite::params;
use std::cell::OnceCell;
use std::collections::{BTreeMap, HashSet};
use std::sync::LazyLock;
pub(crate) mod batch;
pub(crate) mod legacy;
pub(crate) mod native;

fn native_parent(row: &Value, secret: &Value) -> bool {
    secret["native"].is_string()
        || edition::current().legacy_accounts
            && (secret["access_token"].is_string() || !text(&row["token"]).is_empty())
}
mod transfer;

pub(crate) fn permits(group: &Value, ids: &Value) -> bool {
    ids.as_array()
        .is_some_and(|list| list.contains(&group["id"]) || (list.is_empty() && group["id"] == 0))
}

// Both SQL NULL and the JSON literal null represent absent metadata on
// historical accounts. Keep other values intact for write-time checks.
fn stored_meta(encoded: &Value) -> Value {
    let meta = decode(encoded, Value::Null);
    if meta.is_null() { json!({}) } else { meta }
}

// Historical script reports sometimes encoded the selection itself as JSON
// text. Use the same decoder as SQL projections without rewriting the source.
pub(crate) fn account_meta(encoded: &Value) -> Value {
    let mut meta = stored_meta(encoded);
    let routes = &meta["model_routes"];
    if !routes.is_null() && !routes.is_object() {
        meta["model_routes"] = channels::key_routes(routes);
    }
    meta
}

fn model_version(ch: &Value) -> String {
    use sha2::{Digest, Sha256};
    let mut hash = Sha256::new();
    serde_json::to_writer(&mut hash, &(&ch["models"], &ch["model_map"]))
        .expect("serializing model JSON into a digest cannot fail");
    hex::encode(hash.finalize())
}

// Reuse channel rules and target indexes only within one transaction, e.g.
// a file transfer or a batch of account updates with per-row savepoints.
#[derive(Default)]
struct KeyCatalog {
    channels: HashMap<String, Option<Value>>,
    targets: HashMap<String, HashSet<String>>,
    channel_names: Option<HashSet<String>>,
    private_keys: Option<HashMap<String, Value>>,
    groups: Option<Value>,
}

impl KeyCatalog {
    fn allowed_groups(&mut self, c: &Connection, name: &str) -> Result<&Value> {
        if self.groups.is_none() {
            self.groups = Some(channels::key_groups(c)?);
        }
        Ok(&self.groups.as_ref().ok_or_else(Error::internal)?[name])
    }

    fn remember(&mut self, c: &Connection, mut items: Vec<(String, Value)>) -> Result<()> {
        items.retain_mut(|(name, ch)| {
            if ch["type"].is_null() || !channels::ordinary_channel(ch) {
                self.channels.insert(name.clone(), None);
                return false;
            }
            ch["models"] = decode(&ch["models"], json!([]));
            ch["model_map"] = decode(&ch["model_map"], json!({}));
            true
        });
        let models = items
            .iter()
            .flat_map(|(_, ch)| {
                ch["models"]
                    .as_array()
                    .into_iter()
                    .flatten()
                    .filter_map(Value::as_str)
                    .chain(
                        ch["model_map"]
                            .as_object()
                            .into_iter()
                            .flat_map(|m| m.keys().map(String::as_str)),
                    )
            })
            .collect::<HashSet<_>>();
        let rules = channels::policies_for(c, &models.into_iter().collect::<Vec<_>>())?;
        for (name, mut ch) in items {
            channels::filter_deleted(&mut ch, &rules);
            ch["model_version"] = json!(model_version(&ch));
            let paused = channels::paused_models(&ch, &rules, &name);
            ch["paused_version"] = json!(privacy::digest(&paused.to_string()));
            self.channels.insert(name, Some(ch));
        }
        Ok(())
    }

    // Load the referenced channel definitions once per preview or write batch.
    // Keep misses as well, including legacy rows whose channel has been removed.
    fn preload<'a>(
        &mut self,
        c: &Connection,
        accounts: impl IntoIterator<Item = &'a Value>,
    ) -> Result<()> {
        let names: HashSet<_> = accounts.into_iter().map(|r| text(&r["channel"])).collect();
        if names.is_empty() {
            return Ok(());
        }
        let items = rows(
            c,
            "SELECT name,type,shared_key,models,model_map FROM channels WHERE name IN (SELECT value FROM json_each(?))",
            [json!(names).to_string()],
        )?
        .into_iter()
        .map(|ch| (text(&ch["name"]).to_owned(), ch))
        .collect();
        self.remember(c, items)?;
        for name in names {
            self.channels.entry(name.to_owned()).or_default();
        }
        Ok(())
    }

    fn channel(&mut self, c: &Connection, name: &str) -> Result<Option<&Value>> {
        if !self.channels.contains_key(name) {
            let ch = one(
                c,
                "SELECT type,shared_key,models,model_map FROM channels WHERE name=?",
                [name],
            )?;
            self.remember(c, vec![(name.to_owned(), ch)])?;
        }
        Ok(self.channels[name].as_ref())
    }

    fn mounted_key(&mut self, c: &Connection, name: &str) -> Result<Option<&Value>> {
        if self.private_keys.is_none() {
            self.private_keys = Some(
                channels::load(c)?
                    .into_iter()
                    .filter(|ch| ch["private"] == true && ch["stateless_keys"] == true)
                    .map(|ch| (text(&ch["name"]).to_owned(), ch))
                    .collect(),
            );
        }
        Ok(self.private_keys.as_ref().unwrap().get(name))
    }

    fn accepts_key(&mut self, c: &Connection, name: &str) -> Result<bool> {
        Ok(self.channel(c, name)?.is_some() || self.mounted_key(c, name)?.is_some())
    }

    // Validate the resulting selection, including an omitted field on a
    // status-only edit. Pausing a model doesn't remove its configured binding.
    fn check_activation(
        &mut self,
        c: &Connection,
        row: &Value,
        secret: &Value,
        meta: &Value,
        b: &Value,
    ) -> Result<()> {
        if row["status"] != "unchecked" || b["status"] != "active" {
            return Ok(());
        }
        let name = text(&row["channel"]);
        // A missing credential must not turn an ordinary Key into a provider
        // login. Only a static mount accepts the legacy token as a fallback.
        if text(&secret["api_key"]).is_empty() {
            let ordinary = self.channel(c, name)?;
            if ordinary.is_some_and(channels::magpie_channel) && !text(&secret["magpie"]).is_empty()
            {
                return Ok(());
            }
            let ordinary = ordinary.is_some();
            let mounted = !ordinary
                && self
                    .mounted_key(c, name)?
                    .is_some_and(channels::key_inventory_channel);
            if !ordinary && !mounted && !secret["api_key"].is_string() {
                return Ok(());
            }
            if !mounted || text(&row["token"]).is_empty() {
                return Err(Error::bad("启用待检 Key 前请补充有效凭据"));
            }
        }
        if !self.can_activate(c, name, &meta["model_routes"])? {
            return Err(Error::bad("启用待检 Key 前请选择有效模型或恢复跟随渠道"));
        }
        Ok(())
    }

    fn can_activate(&mut self, c: &Connection, name: &str, selection: &Value) -> Result<bool> {
        if !self.accepts_key(c, name)? {
            return Err(Error::conflict("渠道已变化，请重新读取"));
        }
        let ch = self.channels[name]
            .as_ref()
            .or_else(|| self.private_keys.as_ref()?.get(name))
            .ok_or_else(Error::internal)?;
        if !channels::key_inventory_channel(ch) {
            return Ok(true);
        }
        let routes = channels::key_routes(selection);
        if routes.is_null() {
            return Ok(ch["models"].as_array().is_some_and(|ids| !ids.is_empty()));
        }
        let ids = self
            .targets
            .entry(name.to_owned())
            .or_insert_with(|| model_ids(ch));
        Ok(matching_models(ch, &routes, ids).next().is_some())
    }

    fn check_selection(
        &mut self,
        c: &Connection,
        name: &str,
        body: &Value,
        allow_empty: bool,
    ) -> Result<()> {
        let Some(ch) = self.channel(c, name)? else {
            // A file exported without its mount can explicitly restore
            // inheritance. Preserve null through save_account so it also
            // clears a stale selection on an existing mounted static Key.
            if allow_empty
                && body.get("model_routes") == Some(&Value::Null)
                && body.get("expected_model_version").is_none()
                && self.accepts_key(c, name)?
            {
                return Ok(());
            }
            return Err(Error::bad("仅自建渠道的普通 API Key 可以选择渠道模型"));
        };
        if let Some(expected) = body.get("expected_model_version")
            && expected != &ch["model_version"]
        {
            return Err(Error::conflict("渠道模型已变化，请重新读取"));
        }
        let routes = &body["model_routes"];
        if routes.is_null() {
            return Ok(());
        }
        let map = routes
            .as_object()
            .ok_or_else(|| Error::bad("请检查模型映射"))?;
        channels::check_public_models(map.keys().map(String::as_str))?;
        if self.channel_names.is_none() {
            self.channel_names = Some(
                rows(c, "SELECT name FROM channels", [])?
                    .into_iter()
                    .map(|r| text(&r["name"]).to_owned())
                    .collect(),
            );
        }
        let channel_names = self.channel_names.as_ref().unwrap();
        if (map.is_empty() && !allow_empty)
            || map
                .iter()
                .any(|(k, v)| !channels::valid_model(text(v)) || channel_names.contains(k))
        {
            return Err(Error::bad(
                "请设置 1 至 1000 项有效映射，对外模型不能重复或与渠道同名",
            ));
        }
        let ch = self.channels[name].as_ref().unwrap();
        let ids = self
            .targets
            .entry(name.to_owned())
            .or_insert_with(|| model_ids(ch));
        if map
            .keys()
            .any(|id| !ids.contains(id) || channels::key_target(ch, routes, id).is_none())
        {
            // A deleted model, including one no longer present in the raw
            // channel, must still report a stale selection rather than a typo.
            channels::ensure_models(c, map.keys().filter(|id| !ids.contains(*id)))?;
            return Err(Error::bad("只能选择该渠道已配置的模型和对应上游 ID"));
        }
        Ok(())
    }
}

// A catalog toggle validates just the one new target, preserving unrelated
// historical aliases. It uses the same stored-channel namespace as Key edits.
pub(crate) fn check_key_target(
    c: &Connection,
    channel: &str,
    name: &str,
    target: &str,
) -> Result<()> {
    KeyCatalog::default().check_selection(
        c,
        channel,
        &json!({"model_routes":{(name):target}}),
        false,
    )
}

fn model_ids(ch: &Value) -> HashSet<String> {
    ch["models"]
        .as_array()
        .into_iter()
        .flatten()
        .filter_map(Value::as_str)
        .map(str::to_owned)
        .collect()
}

fn schedulable_ids(ch: &Value) -> HashSet<String> {
    let mut ids = model_ids(ch);
    for paused in ch["paused_models"].as_array().into_iter().flatten() {
        ids.remove(text(paused));
    }
    ids
}

// Key choice and the target must both still match the channel. Consumers
// choose an index with the configured or the currently schedulable models.
fn matching_models<'a>(
    ch: &'a Value,
    routes: &'a Value,
    ids: &'a HashSet<String>,
) -> impl Iterator<Item = &'a String> {
    routes
        .as_object()
        .into_iter()
        .flat_map(|map| map.keys())
        .filter(|id| ids.contains(*id) && channels::key_target(ch, routes, id).is_some())
}

// Provider logins can also have kind=apikey. Only a site-managed static
// credential can be the source of a copy or a file export.
fn static_key(row: &Value, meta: &Value, secret: &Value) -> bool {
    row["kind"] == "apikey"
        && !text(&secret["api_key"]).is_empty()
        && secret["magpie"].is_null()
        && meta["shared_by"].is_null()
}

// An inherited static Key can be copied on a mount. A historical explicit
// restriction cannot be written to that mount or silently dropped on copy.
fn copyable_selection(ch: &Value, meta: &Value) -> bool {
    channels::ordinary_channel(ch)
        || (ch["private"] == true && ch["stateless_keys"] == true && meta["model_routes"].is_null())
}

fn admin_paused(meta: &Value) -> bool {
    meta["admin_paused"] == true || meta["admin_paused"] == 1
}

fn check_key_snapshot(row: &Value, meta: &Value, body: &Value) -> Result<()> {
    if body
        .get("expected_status")
        .is_some_and(|v| v != &row["status"])
        || body
            .get("expected_paused")
            .is_some_and(|v| v.as_bool() != Some(admin_paused(meta)))
    {
        return Err(Error::conflict(
            "账号状态或调度开关已变化，请重新读取后再保存",
        ));
    }
    if let Some(before) = body.get("expected_group_ids")
        && channels::group_ids(before)? != decode(&row["group_ids"], json!([]))
    {
        return Err(Error::conflict("账号的分组已变化，请重新读取后再保存"));
    }
    if let Some(expected) = body.get("expected_model_routes")
        && expected != &channels::key_routes(&meta["model_routes"])
    {
        return Err(Error::conflict("Key 的模型映射已变化，请重新读取"));
    }
    Ok(())
}

fn account_models(ch: &Value, meta: &Value) -> Value {
    if meta["model_routes"].is_null() {
        ch.get("default_models").unwrap_or(&ch["models"]).clone()
    } else {
        Value::Array(
            ch["models"]
                .as_array()
                .into_iter()
                .flatten()
                .filter(|m| channels::key_target(ch, &meta["model_routes"], text(m)).is_some())
                .cloned()
                .collect(),
        )
    }
}

// A page can contain hundreds of Keys with only one selected model in a
// large catalog. Preserve channel order while visiting just those selections.
#[derive(Default)]
struct PageModels<'a> {
    positions: HashMap<&'a str, HashMap<&'a str, usize>>,
    native_ids: OnceCell<HashSet<String>>,
}

impl<'a> PageModels<'a> {
    fn for_account(&mut self, ch: &'a Value, meta: &Value) -> Value {
        let routes = &meta["model_routes"];
        if ch["type"] == "gpt" {
            // There is one native catalog per snapshot. Preserve the manifest
            // order while checking membership once per name.
            let ids = self.native_ids.get_or_init(|| model_ids(ch));
            return json!(
                native::visible(meta)
                    .into_iter()
                    .filter(|id| ids.contains(id) && channels::key_target(ch, routes, id).is_some())
                    .collect::<Vec<_>>()
            );
        }
        let (Some(map), Some(models)) = (routes.as_object(), ch["models"].as_array()) else {
            return account_models(ch, meta);
        };
        if map.len() >= models.len() {
            return account_models(ch, meta);
        }
        if map.is_empty() {
            return json!([]);
        }
        let index = self.positions.entry(text(&ch["name"])).or_insert_with(|| {
            models
                .iter()
                .enumerate()
                .map(|(i, m)| (text(m), i))
                .collect()
        });
        let mut selected: Vec<_> = map
            .keys()
            .filter(|id| channels::key_target(ch, routes, id).is_some())
            .filter_map(|id| index.get(id.as_str()).copied())
            .collect();
        selected.sort_unstable();
        Value::Array(selected.into_iter().map(|i| models[i].clone()).collect())
    }
}

// A single pass over configured account scopes serves all key choices and
// catalog groups. Load and transient cooldowns do not change membership.
#[derive(Default)]
pub(crate) struct ModelAccess {
    scopes: BTreeMap<String, Vec<(Value, std::collections::BTreeSet<String>)>>,
    excluded: BTreeMap<String, Value>,
}

impl ModelAccess {
    pub(crate) fn snapshot(c: &Connection) -> Result<(Vec<Value>, Self)> {
        read_snapshot(c, |tx| {
            let channels = channels::load(tx)?;
            let access = Self::load(tx, &channels)?;
            Ok((channels, access))
        })
    }

    fn load(c: &Connection, channels: &[Value]) -> Result<Self> {
        let mut access = Self::default();
        let by_name: HashMap<_, _> = channels.iter().map(|ch| (text(&ch["name"]), ch)).collect();
        let mut indexes = HashMap::new();
        for ch in channels {
            if let Some(map) = ch["model_exclusions"].as_object() {
                access.excluded.extend(map.clone());
            }
        }
        // Visibility depends on the shadow flag and the delegated names, not
        // the account IDs. Group identical scopes before decoding manifests.
        let delegated = native::delegation_sql("?1=1");
        let mut models = PageModels::default();
        let mut stmt = c.prepare_cached(&format!(
            "SELECT DISTINCT channel,group_ids,json_extract(meta,'$.model_routes') routes,
            CASE WHEN ?1=1 AND channel='gpt' AND json_type(meta,'$.parent_account_id')='integer'
                THEN 1 END native_shadow,
            CASE WHEN ?1=1 AND channel='gpt' AND json_type(meta,'$.gpt_settings')='object'
                THEN json_extract(meta,'$.gpt_settings') END native_settings,
            CASE WHEN ?1=1 AND channel='gpt' AND json_type(meta,'$.pool_gpt_manifest.models')='array'
                THEN json_extract(meta,'$.pool_gpt_manifest.models') END native_models,
            model_lists,
            CASE WHEN coalesce(json_extract(meta,'$.shared_by'),0)<>0 THEN 1 END donated,
            CASE WHEN status='unchecked' OR coalesce(json_extract(meta,'$.admin_paused'),0)<>0 THEN 1 ELSE 0 END pending
            FROM accounts LEFT JOIN ({delegated}) d ON channel='gpt' AND d.parent_id=CAST(id AS TEXT)"
        ))?;
        let mut accounts = stmt.query([i64::from(has_native_gpt(channels))])?;
        while let Some(record) = accounts.next_row()? {
            let row = crate::db::row(&record)?;
            let name = text(&row["channel"]);
            let Some((&name, &ch)) = by_name.get_key_value(name) else {
                continue;
            };
            let scopes = access.scopes.entry(name.into()).or_default();
            if row["pending"] == 1 {
                continue;
            }
            let names = if row["donated"] == 1 && !sharing::supports_protocol(ch) {
                // Keep the account's group scope, but no eligible models.
                Vec::new()
            } else if ch["type"] == "gpt" {
                // Only project the fields used by native::visible and Key selection.
                // Notes, usage snapshots and refresh times must not split a scope.
                let policy = json!({
                    "parent_account_id":row["native_shadow"],
                    "gpt_settings":decode(&row["native_settings"],Value::Null),
                    "pool_gpt_manifest":{"models":decode(&row["native_models"],Value::Null)},
                    "model_routes":channels::key_routes(&row["routes"])
                });
                let mut names = keys::list_values(&models.for_account(ch, &policy))?;
                if !row["model_lists"].is_null() {
                    let assigned = native::delegated_names(&row["model_lists"]);
                    names.retain(|model| !assigned.contains(model));
                }
                names
            } else if row["routes"].is_null() {
                keys::list_values(ch.get("default_models").unwrap_or(&ch["models"]))?
            } else {
                let routes = channels::key_routes(&row["routes"]);
                let available = indexes.entry(name).or_insert_with(|| model_ids(ch));
                matching_models(ch, &routes, available).cloned().collect()
            };
            let ids = decode(&row["group_ids"], Value::Null);
            if let Some((_, models)) = scopes.iter_mut().find(|(groups, _)| groups == &ids) {
                models.extend(names);
            } else {
                scopes.push((ids, names.into_iter().collect()));
            }
        }
        Ok(access)
    }

    pub(crate) fn all_pending(&self, channel: &str) -> bool {
        self.scopes.get(channel).is_some_and(Vec::is_empty)
    }

    pub(crate) fn allows(&self, group: &Value, channel: &str, model: &str) -> bool {
        if self
            .excluded
            .get(model)
            .is_some_and(|ids| channels::excluded(ids, group))
        {
            return false;
        }
        match self.scopes.get(channel) {
            None => group["id"] == 0,
            Some(entries) => entries
                .iter()
                .any(|(ids, models)| permits(group, ids) && models.contains(model)),
        }
    }
}

const USAGE:&str="coalesce(sum(requests),0) requests,coalesce(sum(pool_tokens),0) tokens,
    coalesce(sum(costed),0) costed,coalesce(sum(account_cost),0) cost,coalesce(sum(actual_cost),0) user_cost,coalesce(sum(cost),0) standard_cost";
// A custom OpenAI channel can also be named gpt. Its protocol takes priority
// over legacy token columns. On a native channel a leftover api_key field
// must never put a parent or shadow into the independent Key delete path.
const TYPE:&str="CASE WHEN channel='gpt' AND coalesce(
    (SELECT type FROM channels WHERE name='gpt'),
    CASE WHEN json_type(secret,'$.native')='text' OR json_type(meta,'$.parent_account_id')='integer'
        OR coalesce(token,'')!='' OR json_type(secret,'$.access_token')='text'
        OR json_type(secret,'$.refresh_token')='text' THEN 'gpt' END)='gpt'
    THEN coalesce(nullif(nullif(account_type,''),'apikey'),'oauth')
    ELSE coalesce(nullif(account_type,''),CASE WHEN json_extract(secret,'$.refresh_token') IS NOT NULL THEN 'oauth'
    WHEN json_extract(secret,'$.api_key') IS NOT NULL THEN 'apikey' WHEN channel='gpt' THEN 'oauth'
    WHEN json_extract(secret,'$.password') IS NOT NULL THEN 'password' ELSE 'token' END) END";
const FIELDS: [&str; 17] = [
    "name",
    "priority",
    "concurrency",
    "rate_multiplier",
    "group_ids",
    "account_expires_at",
    "auto_pause_on_expired",
    "temp_until",
    "temp_reason",
    "proxy_id",
    "quota_limit",
    "quota_daily_limit",
    "quota_weekly_limit",
    "base_rpm",
    "window_cost_limit",
    "status",
    "account_type",
];
type QuotaWindow = (&'static str, fn() -> i64);
const QUOTA_WINDOWS: [QuotaWindow; 4] = [
    ("quota_limit", || 0),
    ("quota_daily_limit", reports::today),
    ("quota_weekly_limit", || now() - 7 * 86400),
    ("window_cost_limit", || now() - 18000),
];
pub(crate) static QUOTA_COLUMNS: LazyLock<String> =
    LazyLock::new(|| QUOTA_WINDOWS.map(|(field, _)| field).join(","));
pub(crate) static HAS_LIMITS: LazyLock<String> = LazyLock::new(|| {
    QUOTA_WINDOWS
        .map(|(field, _)| format!("{field}>0"))
        .join(" OR ")
});

pub(crate) fn has_limits(account: &Value) -> bool {
    QUOTA_WINDOWS
        .iter()
        .any(|&(field, _)| num(&account[field]) > 0.)
}

pub fn over_limit(c: &Connection, v: &Value) -> Result<bool> {
    for (field, since) in QUOTA_WINDOWS {
        let limit = num(&v[field]);
        if limit <= 0. {
            continue;
        }
        let spent = one(
            c,
            "SELECT sum(account_cost) cost FROM usage_logs WHERE upstream_account_id=? AND id>? AND created_at>=? AND account_cost IS NOT NULL",
            params![int(&v["id"]), int(&v["quota_reset_log_id"]), since()],
        )?;
        if num(&spent["cost"]) >= limit {
            return Ok(true);
        }
    }
    Ok(false)
}
fn windows(c: &Connection, ids: &[i64], start: i64) -> Result<HashMap<i64, Value>> {
    let source = reports::daily::window(None, start, None);
    let data = rows(
        c,
        &format!(
            "SELECT upstream_account_id,{USAGE} FROM {source} WHERE upstream_account_id IN (SELECT value FROM json_each(?)) AND first_at>=0 GROUP BY upstream_account_id"
        ),
        [json!(ids).to_string()],
    )?;
    Ok(data
        .into_iter()
        .map(|r| (int(&r["upstream_account_id"]), r))
        .collect())
}
fn options(c: &Connection) -> Result<Value> {
    let limits = channels::key_groups(c)?;
    let mut channels = BTreeMap::new();
    for ch in channels::load(c)? {
        let name = text(&ch["name"]);
        if ch["type"] == "gpt" {
            let mut option = native::option();
            option["loaded"] = json!(ch["disabled"] == false);
            option["models"] = ch["models"].clone();
            channels.insert(name.to_owned(), option);
            continue;
        }
        channels.insert(
            name.to_owned(),
            json!({"name":name,"channel_type":ch["type"],"loaded":ch["disabled"]==false,"models":ch["models"],"group_ids":limits[name],
            "default_models":ch.get("default_models").unwrap_or(&ch["models"]),"model_map":ch["model_map"],"model_version":model_version(&ch),
            "discoverable":channels::ordinary_channel(&ch) && matches!(text(&ch["type"]),"openai"|"image"|"video"|"speech"),
            "capabilities":ch.get("capabilities").cloned().unwrap_or_else(||json!([ch["kind"]])),"can_proxy":int(&ch["shared_key"])==0 && !channels::magpie_channel(&ch),"pool_kinds":[if ch["stateless_keys"]==false{"account"}else{"key"}]}),
        );
    }
    channels
        .entry("gpt".to_owned())
        .or_insert_with(native::option);
    for row in rows(
        c,
        &format!("SELECT channel,{TYPE} kind FROM accounts GROUP BY channel,kind"),
        [],
    )? {
        let name = text(&row["channel"]);
        let kind = if row["kind"] == "apikey" {
            "key"
        } else {
            "account"
        };
        let opt=channels.entry(name.to_owned()).or_insert_with(||json!({"name":name,"loaded":false,"models":[],"capabilities":[],"can_proxy":false,"pool_kinds":[]}));
        if !channels::has(&opt["pool_kinds"], kind) {
            opt["pool_kinds"].as_array_mut().unwrap().push(json!(kind));
        }
    }
    for channel in channels.values_mut() {
        portal::preserve_large_ids(channel, &["group_ids"]);
    }
    let mut groups = rows(
        c,
        "SELECT id,name,key_access,status FROM groups ORDER BY id",
        [],
    )?;
    for group in &mut groups {
        portal::preserve_large_ids(group, &["id"]);
    }
    Ok(
        json!({"channels":channels.into_values().collect::<Vec<_>>(),"groups":groups,
        "proxies":rows(c,"SELECT id,name,enabled FROM pool_proxies ORDER BY id",[])?}),
    )
}
// Use the same fields and time boundary for the account filters and for
// limiting which explicit selections need to be decoded before pagination.
fn filter_fields() -> String {
    format!(
        "{TYPE} kind,coalesce(json_extract(meta,'$.admin_paused'),0) paused,
        account_expires_at>0 AND account_expires_at<=?1 expired"
    )
}
const POOL_KIND: &str = "CASE WHEN kind='apikey' THEN 'key' ELSE 'account' END";

// Filtering must happen before pagination. Only a summary or an explicit
// schedulable filter needs to inspect off-page selections. Use the gateway's
// decoder for historical text values, including malformed or empty subsets.
fn has_unpaused_models(ch: &Value) -> bool {
    ch["models"]
        .as_array()
        .is_some_and(|m| m.len() > ch["paused_models"].as_array().map_or(0, Vec::len))
}

fn unmatched_keys(
    c: &Connection,
    channels: &[Value],
    cx: &Call,
    at: i64,
    condition: &str,
    filters: &[Value],
) -> Result<Vec<i64>> {
    let filter = cx.query("channel");
    // The SQL conditions below select the requested pool kind. An ordinary
    // channel can route an account with a historical OAuth label via api_key.
    let key_channels: HashMap<_, _> = channels
        .iter()
        .filter(|ch| {
            channels::key_inventory_channel(ch)
                && ch["disabled"] == false
                && has_unpaused_models(ch)
        })
        .filter(|ch| matches!(filter, "" | "all") || ch["name"] == filter)
        .map(|ch| (text(&ch["name"]), ch))
        .collect();
    unmatched_in_scope(
        c,
        &key_channels,
        at,
        condition,
        filters,
        &mut Matches::default(),
    )
}

#[derive(Default)]
struct ModelMatch {
    matched: bool,
    // Only merge the selection into the stock after a member is ready.
    pending: Option<Value>,
}

impl ModelMatch {
    fn new(ch: &Value, routes: Value, ids: &HashSet<String>) -> Self {
        let matched = if routes.is_null() {
            !ids.is_empty()
        } else {
            matching_models(ch, &routes, ids).next().is_some()
        };
        Self {
            matched,
            pending: matched.then_some(routes),
        }
    }

    fn add_models(&mut self, ch: &Value, ids: &HashSet<String>, stock: &mut KeyStock) {
        if let Some(routes) = self.pending.take()
            && stock.models.len() < ids.len()
        {
            if routes.is_null() {
                stock.models.extend(ids.iter().cloned());
            } else {
                stock
                    .models
                    .extend(matching_models(ch, &routes, ids).cloned());
            }
        }
    }
}

type Matches = channels::selections::SelectionCache<ModelMatch>;

fn unmatched_in_scope(
    c: &Connection,
    key_channels: &HashMap<&str, &Value>,
    at: i64,
    condition: &str,
    filters: &[Value],
    matches: &mut Matches,
) -> Result<Vec<i64>> {
    if key_channels.is_empty() {
        return Ok(Vec::new());
    }
    let mut indexes = HashMap::new();
    let mut unmatched = Vec::new();
    let fields = filter_fields();
    let source = format!(
        "WITH base AS (SELECT accounts.*,{fields} FROM accounts
           WHERE status='active' AND channel IN (SELECT value FROM json_each(?2))),
         candidates AS (SELECT *,{POOL_KIND} pool_kind FROM base)
         SELECT id,channel,meta FROM candidates WHERE ({condition})"
    );
    let mut args = vec![json!(at), json!(key_channels.keys().collect::<Vec<_>>())];
    args.extend_from_slice(filters);
    channels::selections::visit_explicit(c, &source, &args, |channel, raw, members| {
        let (&name, ch) = key_channels
            .get_key_value(channel)
            .ok_or_else(Error::internal)?;
        let result = matches.resolve(name, raw, |routes| {
            let ids = indexes.entry(name).or_insert_with(|| schedulable_ids(ch));
            ModelMatch::new(ch, routes, ids)
        });
        if !result.matched {
            channels::selections::visit_ids(members, |id| unmatched.push(id))?;
        }
        Ok(())
    })?;
    Ok(unmatched)
}

// Both account inventory and routing use the same "base" account alias.
// Bind window boundaries with the other query parameters in their SQL order.
pub(crate) fn quota_conditions(p: &mut Vec<Value>) -> String {
    let mut limits = String::new();
    for (field, since) in QUOTA_WINDOWS {
        p.push(json!(since()));
        limits.push_str(&format!(" AND CASE WHEN base.{field}>0 THEN coalesce((SELECT sum(account_cost) FROM usage_logs
            WHERE upstream_account_id=base.id AND id>coalesce(base.quota_reset_log_id,0) AND created_at>=?{} AND account_cost IS NOT NULL),0)<base.{field} ELSE TRUE END",p.len()));
    }
    limits
}

// PostgreSQL cannot query usage while streaming the account cursor. Restrict
// the aggregate input to eligible accounts even if the planner prefers a scan.
pub(crate) fn over_limit_ids(c: &Connection, ids: &[i64]) -> Result<HashSet<i64>> {
    let mut args = vec![json!(ids)];
    let limits = quota_conditions(&mut args);
    let sql = format!(
        "WITH eligible AS MATERIALIZED (
        SELECT id,quota_reset_log_id,{} FROM accounts
        WHERE id IN (SELECT CAST(value AS BIGINT) FROM json_each(?1)))
        SELECT id FROM eligible base WHERE NOT (TRUE {limits})",
        *QUOTA_COLUMNS
    );
    Ok(rows(c, &sql, params_from_iter(args.iter().map(bind)))?
        .into_iter()
        .map(|row| int(&row["id"]))
        .collect())
}

// Shared only inside one read transaction. A dashboard uses the same
// eligibility cut-off, model selections and usage windows for all three
// projections. Key channels can be probed even while offline.
pub(crate) struct Readiness {
    at: i64,
    blocked: Option<Vec<i64>>,
    encoded: OnceCell<String>,
}

impl Readiness {
    pub(crate) fn new() -> Self {
        Self {
            at: now(),
            blocked: None,
            encoded: OnceCell::new(),
        }
    }

    fn for_page(
        c: &Connection,
        cx: &Call,
        channels: &[Value],
        cards: bool,
    ) -> Result<(Self, Option<KeyInventory>)> {
        let mut view = Self::new();
        let mut matches = Matches::default();
        // Both totals and the page use the same status-independent scope.
        // Only the dashboard needs off-filter keys for its channel cards.
        let (mut scope, mut filters) = account_scope(cx, None);
        let mut blocked = if cards {
            let key_channels: HashMap<_, _> = channels
                .iter()
                .filter(|ch| {
                    channels::key_inventory_channel(ch)
                        && ch["plugin_blocked"] != true
                        && has_unpaused_models(ch)
                })
                .map(|ch| (text(&ch["name"]), ch))
                .collect();
            scope = format!("channel IN (SELECT value FROM json_each(?)) OR ({scope})");
            filters.insert(0, json!(key_channels.keys().collect::<Vec<_>>()));
            // The stock pass will classify the selections without limits.
            unmatched_in_scope(c, &key_channels, view.at, &HAS_LIMITS, &[], &mut matches)?
        } else {
            unmatched_keys(c, channels, cx, view.at, &scope, &filters)?
        };
        let (enabled, native) = enabled_channels(channels, cards);
        // Filter the input: PostgreSQL can materialize the whole projection
        // before applying an outer predicate.
        let mut source = format!("WHERE status='active' AND ({}) AND ({scope})", *HAS_LIMITS);
        if !blocked.is_empty() {
            // Known mismatches already belong to the result. Returning them
            // through NOT ready would repeat both quota work and ID transfer.
            source.push_str(" AND base.id NOT IN (SELECT CAST(value AS BIGINT) FROM json_each(?))");
            filters.push(Value::String(
                serde_json::to_string(&blocked).expect("serializing account IDs"),
            ));
        }
        let (sql, mut args) = inventory(
            channels,
            enabled,
            native,
            &[],
            &view,
            InventorySource::Accounts(&source),
        );
        args.extend(filters);
        let mut stmt = c.prepare_cached(&format!("SELECT id FROM ({sql}) WHERE NOT ready"))?;
        let mut selected = stmt.query(params_from_iter(args.iter().map(bind)))?;
        while let Some(r) = selected.next_row()? {
            blocked.push(int(&row(&r)?["id"]));
        }
        drop(selected);
        view.blocked = Some(blocked);
        // The stock pass finishes classifying unlimited selections. Keep the
        // intermediate list private until the page and its summary can use it.
        let stock = cards
            .then(|| collect_key_stock(c, channels, &mut view, true, &mut matches))
            .transpose()?;
        Ok((view, stock))
    }
}

// SQLite may return an integer or JSON text, while PostgreSQL projects
// every scalar as text. Check the JSON type before selecting a static Key.
pub(crate) const STATIC_KEY_SQL: &str = "CASE WHEN json_type(secret,'$.api_key')='text' THEN nullif(json_extract(secret,'$.api_key'),'') END";

const SHARING_READY: &str = "(coalesce(json_extract(meta,'$.shared_by'),0)=0 OR channel IN (SELECT name FROM channels WHERE type='openai')) AND
    coalesce(json_extract(meta,'$.shared_key'),0)=coalesce((SELECT shared_key FROM channels WHERE name=base.channel),0)";

enum InventorySource<'a> {
    Accounts(&'a str),
    // PostgreSQL stores metadata as text. Decode repeated documents after
    // checking each account's own credentials, quota, proxy and time limits.
    StockByMetadata,
}

fn inventory(
    channels: &[Value],
    enabled: Value,
    native: bool,
    unmatched: &[i64],
    view: &Readiness,
    source: InventorySource<'_>,
) -> (String, Vec<Value>) {
    let mut p = vec![
        json!(view.at),
        enabled,
        json!(native),
        json!(edition::current().legacy_accounts),
        json!(
            channels
                .iter()
                .filter(|ch| channels::magpie_channel(ch))
                .map(|ch| &ch["name"])
                .collect::<Vec<_>>()
        ),
        json!(
            channels
                .iter()
                .filter(|ch| ch["private"] == true && channels::key_inventory_channel(ch))
                .map(|ch| &ch["name"])
                .collect::<Vec<_>>()
        ),
        // Inventory follows the actual route credential. Historical pool
        // labels still control editing, copying, export and deletion.
        json!(
            channels
                .iter()
                .filter(|ch| channels::ordinary_channel(ch))
                .map(|ch| &ch["name"])
                .collect::<Vec<_>>()
        ),
    ];
    // Apply the same limits before filtering and pagination as in the per-account view.
    let mut limits = String::new();
    let ids = view.blocked.as_deref().unwrap_or(unmatched);
    if !ids.is_empty() {
        let encode = || serde_json::to_string(ids).expect("serializing account IDs");
        // The count, page and summary share one snapshot. A standalone query
        // has its own scope and must not reuse another query's exclusions.
        let encoded = if view.blocked.is_some() {
            view.encoded.get_or_init(encode).clone()
        } else {
            encode()
        };
        p.push(Value::String(encoded));
        limits.push_str(&format!(
            " AND base.id NOT IN (SELECT CAST(value AS BIGINT) FROM json_each(?{}))",
            p.len()
        ));
    }
    if view.blocked.is_none() {
        limits.push_str(&quota_conditions(&mut p));
    }
    let (source_filter, metadata) = match source {
        InventorySource::Accounts(filter) => (filter, format!("AND paused=0 AND {SHARING_READY}")),
        InventorySource::StockByMetadata => ("", String::new()),
    };
    let fields = filter_fields();
    // The parent lookup must see accounts outside the current filter. Inline
    // both references so a narrow page doesn't spool the full account table.
    let sql=format!("WITH base AS NOT MATERIALIZED (SELECT accounts.*,{fields},
        channel='gpt' AND ?3=1 AND (coalesce(json_extract(secret,'$.native'),'')!='' OR
            (?4=1 AND json_extract(secret,'$.native') IS NULL AND (coalesce(token,'')!='' OR
             coalesce(json_extract(secret,'$.access_token'),'')!='' OR coalesce(json_extract(secret,'$.refresh_token'),'')!=''))) native_auth
        FROM accounts),
        list AS (SELECT *,{POOL_KIND} pool_kind,
        status='active' AND temp_until<=?1 AND upstream_until<=?1 AND (auto_pause_on_expired=0 OR NOT expired) AND
        CASE WHEN channel='gpt' AND ?3=1 THEN
          CASE WHEN json_type(meta,'$.parent_account_id')='integer' THEN EXISTS (
            SELECT 1 FROM base parent WHERE parent.id=json_extract(base.meta,'$.parent_account_id')
            AND parent.native_auth AND parent.status='active' AND parent.paused=0 AND parent.temp_until<=?1
            AND (parent.auto_pause_on_expired=0 OR NOT parent.expired))
          ELSE native_auth END
        WHEN json_type(secret,'$.magpie')='text' THEN channel IN (SELECT value FROM json_each(?5)) AND json_extract(secret,'$.magpie')!=''
        WHEN channel IN (SELECT value FROM json_each(?6)) THEN coalesce({STATIC_KEY_SQL},token,'')!=''
        ELSE (kind='apikey' OR channel IN (SELECT value FROM json_each(?7)))
             AND {STATIC_KEY_SQL} IS NOT NULL END AND
        (coalesce(proxy_id,0)=0 OR (channel NOT IN (SELECT value FROM json_each(?5))
            AND proxy_id IN (SELECT id FROM pool_proxies WHERE enabled=1 AND url!=''))) AND
        channel IN (SELECT value FROM json_each(?2)) {metadata} {limits} ready FROM base {source_filter})
        SELECT * FROM list");
    (sql, p)
}

#[derive(Default)]
pub(crate) struct KeyStock {
    pub count: i64,
    pub models: HashSet<String>,
}
pub(crate) type KeyInventory = HashMap<String, KeyStock>;

pub(crate) fn key_stock(
    c: &Connection,
    channels: &[Value],
    include_models: bool,
) -> Result<KeyInventory> {
    collect_key_stock(
        c,
        channels,
        &mut Readiness::new(),
        include_models,
        &mut Matches::default(),
    )
}

// Channel health is independent of whether the channel is online. Explicit
// admin probes may test an offline channel. Keep the same account, proxy and
// quota limits as the pool, then intersect each distinct selection only once.
fn collect_key_stock(
    c: &Connection,
    channels: &[Value],
    view: &mut Readiness,
    include_models: bool,
    matches: &mut Matches,
) -> Result<KeyInventory> {
    let key_channels: HashMap<_, _> = channels
        .iter()
        .filter(|ch| channels::key_inventory_channel(ch))
        .map(|ch| (text(&ch["name"]), (ch, schedulable_ids(ch))))
        .collect();
    let mut stock: HashMap<_, _> = key_channels
        .keys()
        .map(|name| (name.to_string(), KeyStock::default()))
        .collect();
    let testable: HashMap<_, _> = key_channels
        .values()
        .filter(|(ch, ids)| !ids.is_empty() && ch["plugin_blocked"] != true)
        .map(|(ch, _)| (text(&ch["name"]), *ch))
        .collect();
    if testable.is_empty() {
        return Ok(stock);
    }
    // Avoid scanning usage windows for explicit selections with no match.
    // Rows without limits are already grouped by selection below.
    let unmatched = if view.blocked.is_none() {
        unmatched_in_scope(c, &testable, view.at, &HAS_LIMITS, &[], matches)?
    } else {
        Vec::new()
    };
    let names = testable.keys().collect::<Vec<_>>();
    let by_document = c.is_postgres();
    let source = if by_document {
        InventorySource::StockByMetadata
    } else {
        InventorySource::Accounts("")
    };
    let (sql, mut args) = inventory(channels, json!(names), false, &unmatched, view, source);
    let scope = if names.len() == 1 {
        args.push(json!(names[0]));
        " AND channel=?"
    } else {
        ""
    };
    let collect_ids = view.blocked.is_some();
    let query = if by_document {
        let ids = if collect_ids {
            ",group_concat(CAST(id AS TEXT),',') ids"
        } else {
            ""
        };
        let members = if collect_ids {
            ",group_concat(ids,',') FILTER (WHERE routes IS NOT NULL) ids"
        } else {
            ""
        };
        let documents = channels::pg_key_documents(
            &format!("channel,count(*) n{ids}"),
            &format!("({sql}) WHERE ready{scope}"),
            "channel",
        );
        format!("SELECT channel,routes,CAST(sum(n) AS BIGINT) n{members}
            FROM ({documents}) base WHERE coalesce(json_extract(meta,'$.admin_paused'),0)=0 AND {SHARING_READY}
            GROUP BY 1,2")
    } else {
        format!(
            "SELECT channel,json_extract(meta,'$.model_routes'),1,id FROM ({sql}) WHERE ready{scope}"
        )
    };
    let mut stmt = c.prepare_cached(&query)?;
    let mut selected = stmt.query(params_from_iter(args.iter().map(bind)))?;
    while let Some(r) = selected.next_row()? {
        let name = r.get::<String>(0)?;
        let (ch, ids) = key_channels
            .get(name.as_str())
            .ok_or_else(Error::internal)?;
        let current = stock.get_mut(name.as_str()).ok_or_else(Error::internal)?;
        let result = matches.resolve(&name, r.get_ref(1)?, |routes| {
            ModelMatch::new(ch, routes, ids)
        });
        if result.matched {
            current.count += r.get::<i64>(2)?;
            if include_models {
                result.add_models(ch, ids, current);
            }
        } else if let Some(blocked) = &mut view.blocked {
            channels::selections::visit_ids(r.get_ref(3)?, |id| blocked.push(id))?;
            view.encoded.take();
        }
    }
    Ok(stock)
}

fn has_native_gpt(channels: &[Value]) -> bool {
    channels
        .iter()
        .any(|ch| ch["name"] == "gpt" && ch["type"] == "gpt")
}

fn enabled_channels(channels: &[Value], offline_probes: bool) -> (Value, bool) {
    let native = has_native_gpt(channels);
    let enabled: Vec<_> = channels
        .iter()
        .filter(|ch| {
            ch["disabled"] == false
                || offline_probes
                    && channels::key_inventory_channel(ch)
                    && ch["plugin_blocked"] != true
        })
        .filter(|ch| !channels::key_inventory_channel(ch) || has_unpaused_models(ch))
        .map(|ch| ch["name"].clone())
        .collect();
    (Value::Array(enabled), native)
}

fn account_scope(cx: &Call, field: Option<i64>) -> (String, Vec<Value>) {
    let mut p = Vec::new();
    let mut w = String::from("1=1");
    if let Some(id) = field {
        w.push_str(" AND id=?");
        p.push(json!(id));
    }
    for (k, col) in [
        ("channel", "channel"),
        ("account_type", "kind"),
        ("proxy_id", "proxy_id"),
        ("pool_kind", POOL_KIND),
    ] {
        if !matches!(cx.query(k), "" | "all") {
            w.push_str(&format!(" AND {col}=?"));
            p.push(json!(cx.query(k)));
        }
    }
    match cx.query("privacy_mode") {
        "" | "all" => (),
        "__unset__" => w.push_str(" AND json_extract(meta,'$.pool_privacy_mode') IS NULL"),
        s => {
            w.push_str(" AND json_extract(meta,'$.pool_privacy_mode')=?");
            p.push(json!(s));
        }
    }
    match cx.query("group_id") {
        "" | "all" => (),
        "ungrouped" => w.push_str(" AND json_array_length(group_ids)=0"),
        _ => {
            w.push_str(" AND ? IN (SELECT value FROM json_each(group_ids))");
            p.push(json!(cx.n("group_id", -1)));
        }
    }
    let s = cx.query("q").trim();
    if !s.is_empty() {
        w.push_str(" AND (instr(lower(name),lower(?))>0 OR instr(lower(identity),lower(?))>0 OR CAST(id AS TEXT)=? OR instr(lower(json_extract(meta,'$.note')),lower(?))>0)");
        p.extend(vec![json!(s); 4]);
    }
    (w, p)
}

fn status_scope(cx: &Call, field: Option<i64>) -> (String, Vec<Value>, bool) {
    let (mut w, mut p) = account_scope(cx, field);
    let mut includes_active = true;
    match cx.query("status") {
        "" | "all" => (),
        "paused" => w.push_str(" AND paused<>0"),
        "temporary" => w.push_str(" AND temp_until>?1"),
        "expired" => w.push_str(" AND expired"),
        "expiring" => w.push_str(" AND token_exp>?1 AND token_exp<=?1+3600"),
        s => {
            includes_active = s == "active";
            w.push_str(" AND status=?");
            p.push(json!(s));
        }
    }
    (w, p, includes_active)
}

fn ready_filter(cx: &Call) -> &'static str {
    match cx.query("schedulable") {
        "true" | "1" => " AND ready",
        "false" | "0" => " AND NOT ready",
        _ => "",
    }
}

fn query(
    c: &Connection,
    cx: &Call,
    channels: &[Value],
    field: Option<i64>,
    summary: bool,
    view: &Readiness,
) -> Result<(String, Vec<Value>)> {
    let (enabled, native) = enabled_channels(channels, false);
    let (w, p, includes_active) = status_scope(cx, field);
    let ready = ready_filter(cx);
    let unmatched = if view.blocked.is_none() && includes_active && (summary || !ready.is_empty()) {
        unmatched_keys(c, channels, cx, view.at, &w, &p)?
    } else {
        Vec::new()
    };
    let (sql, mut args) = inventory(
        channels,
        enabled,
        native,
        &unmatched,
        view,
        InventorySource::Accounts(""),
    );
    args.extend(p);
    Ok((format!("{sql} WHERE {w}{ready}"), args))
}
fn summary(c: &Connection, cx: &Call, channels: &[Value], view: &Readiness) -> Result<Value> {
    let (sql, p) = query(c, cx, channels, None, true, view)?;
    let data = rows(
        c,
        &format!(
            "SELECT channel,status,count(*) total,sum(paused) paused,sum(token_exp>?1 AND token_exp<=?1+3600) expiring,sum(ready) schedulable FROM ({sql}) GROUP BY channel,status"
        ),
        params_from_iter(p.iter().map(bind)),
    )?;
    let mut grouped = BTreeMap::new();
    let mut total = json!({"total":0,"active":0,"dead":0,"cooldown":0,"exhausted":0,"unchecked":0,"paused":0,"expiring":0,"schedulable":0});
    for v in data {
        let ch = text(&v["channel"]);
        let s = text(&v["status"]);
        let r=grouped.entry(ch.to_string()).or_insert_with(||json!({"channel":ch,"by_status":{"active":0,"dead":0,"cooldown":0,"exhausted":0,"unchecked":0}}));
        for k in ["total", "paused", "expiring", "schedulable"] {
            r[k] = json!(int(&r[k]) + int(&v[k]));
            total[k] = json!(int(&total[k]) + int(&v[k]));
        }
        r["by_status"][s] = v["total"].clone();
        total[s] = json!(int(&total[s]) + int(&v["total"]));
    }
    let cats = one(
        c,
        &format!(
            "SELECT count(CASE WHEN {TYPE}='apikey' THEN 1 END) key,count(CASE WHEN {TYPE}<>'apikey' THEN 1 END) account FROM accounts"
        ),
        [],
    )?;
    Ok(
        json!({"totals":total,"channels":grouped.into_values().collect::<Vec<_>>(),"categories":cats,"generated_at":view.at,
        "unassigned_today":scalar(c,"SELECT count(*) FROM usage_logs WHERE upstream_account_id IS NULL AND created_at>=? AND coalesce(billing_mode,'')<>'unmetered'",[reports::today()])?,
        "tracking_since":setting(c,"pool_usage_tracking_since",Value::Null)?}),
    )
}
fn list(app: &App, c: &Connection, cx: &Call, id: Option<i64>) -> Result<Value> {
    read_snapshot(c, |tx| list_in(app, tx, cx, id))
}

fn list_in(app: &App, c: &Connection, cx: &Call, id: Option<i64>) -> Result<Value> {
    let (limit, offset) = if id.is_some() { (1, 0) } else { cx.page() };
    let channels = channels::load(c)?;
    let combined = cx.path == "/api/admin/pool"
        && id.is_none()
        && matches!(cx.query("view"), "page" | "dashboard");
    let cards = combined && cx.query("view") == "dashboard";
    let (view, stock) = if combined {
        Readiness::for_page(c, cx, &channels, cards)?
    } else {
        (Readiness::new(), None)
    };
    let (sql, mut p) = query(c, cx, &channels, id, false, &view)?;
    // A count without a readiness predicate needs no inventory or blocked IDs.
    let total = if ready_filter(cx).is_empty() {
        let (condition, filters, _) = status_scope(cx, id);
        let fields = filter_fields();
        scalar(
            c,
            &format!(
                "SELECT count(*) FROM (SELECT accounts.*,{fields} FROM accounts) scoped WHERE {condition}"
            ),
            params_from_iter([json!(view.at)].iter().chain(&filters).map(bind)),
        )?
    } else {
        scalar(
            c,
            &format!("SELECT count(*) FROM ({sql})"),
            params_from_iter(p.iter().map(bind)),
        )?
    };
    p.extend([json!(limit), json!(offset)]);
    let field = match cx.query("sort") {
        s @ ("priority" | "last_used_at" | "created_at" | "updated_at" | "last_check" | "name"
        | "balance" | "account_expires_at" | "token_exp") => s,
        _ => "id",
    };
    let order = if cx.query("order") == "asc" {
        "ASC"
    } else {
        "DESC"
    };
    let rows = rows(
        c,
        &format!("{sql} ORDER BY {field} {order},id DESC LIMIT ? OFFSET ?"),
        params_from_iter(p.iter().map(bind)),
    )?;
    let ids = rows.iter().map(|v| int(&v["id"])).collect::<Vec<_>>();
    let at = view.at;
    let mut costs = [
        ("today", windows(c, &ids, reports::today())?),
        ("week", windows(c, &ids, at - 604800)?),
        ("total_usage", windows(c, &ids, 0)?),
    ];
    let mut accounts = vec![];
    let mut versions = HashMap::new();
    let mut indexes = HashMap::new();
    let native_gpt = has_native_gpt(&channels);
    let parents = rows
        .iter()
        .filter(|row| native_gpt && row["channel"] == "gpt")
        .map(|row| int(&row["id"]))
        .collect::<Vec<_>>();
    let delegated = native::delegated_models(c, &parents)?;
    let mut models = PageModels::default();
    let by_name: HashMap<_, _> = channels.iter().map(|ch| (text(&ch["name"]), ch)).collect();
    for row in rows {
        let aid = int(&row["id"]);
        let mut item = json!({});
        for k in FIELDS.into_iter().chain([
            "id",
            "channel",
            "identity",
            "last_used_at",
            "last_check",
            "last_error",
            "balance",
            "updated_at",
            "created_at",
            "pool_kind",
            "upstream_until",
            "upstream_reason",
        ]) {
            item[k] = row[k].clone();
        }
        let sec = decode(&row["secret"], json!({}));
        let meta = account_meta(&row["meta"]);
        if text(&item["name"]).is_empty() {
            item["name"] = row["identity"].clone();
        }
        item["note"] = json!(text(&meta["note"]));
        item["account_type"] = row["kind"].clone();
        item["group_ids"] = decode(&row["group_ids"], json!([]));
        item["privacy_mode"] = meta["pool_privacy_mode"].clone();
        item["credential_fields"] = json!(
            sec.as_object()
                .into_iter()
                .flat_map(|m| m.keys())
                .collect::<Vec<_>>()
        );
        item["has_api_key"] = json!(!text(&sec["api_key"]).is_empty());
        item["has_refresh_token"] =
            json!(sec["refreshable"] == true || !text(&sec["refresh_token"]).is_empty());
        item["paused"] = json!(row["paused"] == 1);
        item["expired"] = json!(row["expired"] == 1);
        let label = if item["paused"] == true {
            "已停用"
        } else if int(&row["temp_until"]) > at {
            "临时暂停"
        } else if item["expired"] == true {
            "已到期"
        } else if int(&row["upstream_until"]) > at {
            "上游限流"
        } else {
            match text(&row["status"]) {
                "active" => "可用",
                "cooldown" => "冷却",
                "dead" => "失效",
                "exhausted" => "耗尽",
                _ => "待检",
            }
        };
        item["status_label"] = json!(label);
        let exp = int(&row["token_exp"]);
        item["expires_at"] = json!((exp > 0).then_some(exp));
        item["expires_in"] = json!((exp > 0).then_some(exp - at));
        item["token_expired"] = json!(exp > 0 && exp <= at);
        item["expiry_warning"] = json!(exp > at && exp <= at + 3600);
        let ch = by_name.get(text(&row["channel"])).copied();
        item["can_duplicate"] = json!(
            static_key(&row, &meta, &sec) && ch.is_some_and(|v| copyable_selection(v, &meta))
        );
        item["channel_loaded"] = json!(ch.is_some());
        item["channel_type"] = ch.map(|v| v["type"].clone()).unwrap_or_default();
        item["can_proxy"] = json!(
            ch.is_some_and(|r| int(&r["shared_key"]) == 0 && !channels::magpie_channel(r))
                && row["kind"] == "apikey"
        );
        item["capabilities"] = ch.map(|v| json!([v["kind"]])).unwrap_or(json!([]));
        item["models"] = ch
            .map(|v| models.for_account(v, &meta))
            .unwrap_or(json!([]));
        item["schedulable"] = json!(row["ready"] == 1);
        item["model_routes"] = meta["model_routes"].clone();
        let managed = ch.filter(|v| {
            channels::ordinary_channel(v)
                && meta["shared_by"].is_null()
                && sec["api_key"].is_string()
        });
        let gpt = ch.is_some_and(|v| {
            v["type"] == "gpt"
                && int(&v["shared_key"]) == 0
                && meta["shared_by"].is_null()
                && !meta["parent_account_id"].is_i64()
        });
        item["can_map_models"] = json!((managed.is_some() || gpt) && supports_account_edits(&sec));
        if let Some(ch) = managed {
            // Even a read-only Key follows channel groups. Restoring a direct
            // connection must still check the model snapshot shown on open.
            item["managed"] = json!(true);
            item["model_version"] = json!(
                versions
                    .entry(text(&ch["name"]))
                    .or_insert_with(|| model_version(ch))
            );
        }
        if native_account(&row, &sec, &meta, ch) {
            let gpt = native_parent(&row, &sec);
            item["channel_type"] = json!("gpt");
            item["can_usage"] = json!(true);
            item["can_privacy"] = json!(gpt);
            if sec["refreshable"] == true
                || edition::current().legacy_accounts && sec["refresh_token"].is_string()
            {
                item["capabilities"] = json!(["chat", "refresh_token"]);
            }
            item["parent_account_id"] = meta["parent_account_id"].clone();
            item["gpt_auto_reset_state"] = meta["gpt_auto_reset_state"].clone();
            item["can_proxy"] = json!(meta["parent_account_id"].is_null());
            item["gpt_sync"] = meta["pool_gpt_sync"].clone();
            item["gpt_settings"] = meta["gpt_settings"].clone();
            let profile = &meta["pool_gpt_profile"];
            for key in ["email", "workspace_name", "subscription_expires_at"] {
                item[key] = profile[key].clone();
            }
            item["chatgpt_account_id"] = profile["account_id"].clone();
            item["plan_type"] = [
                &meta["gpt_settings"]["plan_override"],
                &profile["plan_type"],
                &meta["pool_upstream_usage"]["plan_type"],
            ]
            .into_iter()
            .find(|v| !text(v).trim().is_empty())
            .cloned()
            .unwrap_or_default();
            item["auth_mode"] = sec.get("auth_mode").cloned().unwrap_or(json!("oauth"));
            for k in [
                "gpt_profile",
                "gpt_reset_credits",
                "upstream_usage",
                "gpt_referrals",
            ] {
                item[k] = meta[format!("pool_{k}")].clone();
            }
        }
        item["shared_key"] =
            json!(int(&meta["shared_by"]) > 0 || ch.is_some_and(|v| int(&v["shared_key"]) != 0));
        if let Some(ch) = ch {
            let available = indexes
                .entry(text(&ch["name"]))
                .or_insert_with(|| schedulable_ids(ch));
            if channels::key_inventory_channel(ch)
                && !item["models"]
                    .as_array()
                    .is_some_and(|models| models.iter().any(|id| available.contains(text(id))))
            {
                item["schedulable"] = json!(false);
            }
            let models = test_models(ch, &item["models"], &meta, available, delegated.get(&aid));
            // Keep the configured catalog intact. Only send an override if the
            // probe picker needs a subset of that catalog.
            if models != item["models"] {
                item["test_models"] = models;
            }
        }
        item["inflight"] = json!(
            app.active
                .lock()
                .unwrap()
                .get(&format!("account:{aid}"))
                .copied()
                .unwrap_or(0)
        );
        item["current_rpm"] = json!(
            app.throttle
                .lock()
                .unwrap()
                .get(&format!("pool:{aid}"))
                .map_or(0, |v| v.iter().filter(|e| **e > at - 60).count())
        );
        for (key, map) in &mut costs {
            item[*key]=map.remove(&aid).unwrap_or(json!({"requests":0,"tokens":0,"cost":0,"user_cost":0,"standard_cost":0,"costed":0}));
        }
        portal::preserve_large_ids(&mut item, &["id", "parent_account_id", "group_ids"]);
        accounts.push(item);
    }
    if id.is_some() {
        return Ok(json!({"account":accounts.first().ok_or_else(Error::missing)?}));
    }
    let mut result = json!({"total":total,"limit":limit,"offset":offset,"generated_at":at});
    result["accounts"] = Value::Array(accounts);
    if combined {
        let mut filters = cx.clone();
        filters.q.remove("status");
        result["summary"] = summary(c, &filters, &channels, &view)?;
    }
    if let Some(stock) = stock {
        result["channel_report"] = channels::list_in(c, channels, stock)?;
    }
    Ok(result)
}

pub(crate) fn save(c: &Connection, b: &Value, existing: Option<i64>) -> Result<i64> {
    save_account(c, b, existing, false, &mut KeyCatalog::default())
}

fn native_account(row: &Value, sec: &Value, meta: &Value, channel: Option<&Value>) -> bool {
    row["channel"] == "gpt"
        && channel.is_none_or(|ch| ch["type"] == "gpt")
        && (native_parent(row, sec) || meta["parent_account_id"].is_i64())
}

// Both account forms and incremental catalog edits use the edition's
// existing rules for imported refresh-token accounts.
pub(crate) fn supports_account_edits(secret: &Value) -> bool {
    edition::current().legacy_accounts || !secret["refresh_token"].is_string()
}

// Direct-only providers still need to clear a historical proxy.
fn restoring_direct_connection(
    c: &Connection,
    row: &Value,
    body: &Value,
    catalog: &mut KeyCatalog,
) -> Result<bool> {
    if row["proxy_id"].is_null()
        || body.get("proxy_id") != Some(&Value::Null)
        || body.as_object().is_none_or(|fields| {
            fields.keys().any(|k| {
                !matches!(
                    k.as_str(),
                    "proxy_id"
                        | "expected_group_ids"
                        | "expected_paused"
                        | "expected_status"
                        | "expected_model_routes"
                        | "expected_model_version"
                )
            })
        })
    {
        return Ok(false);
    }
    Ok(catalog
        .channel(c, text(&row["channel"]))?
        .is_some_and(channels::magpie_channel))
}

fn editable_account(
    c: &Connection,
    row: &Value,
    b: &Value,
    catalog: &mut KeyCatalog,
) -> Result<(Value, Value, bool)> {
    let sec = decode(&row["secret"], json!({}));
    let meta = stored_meta(&row["meta"]);
    check_key_snapshot(row, &meta, b)?;
    let channel = if row["channel"] == "gpt" {
        catalog.channel(c, "gpt")?
    } else {
        None
    };
    let native = native_account(row, &sec, &meta, channel);
    if !sec.is_object()
        || !meta.is_object()
        || !meta["shared_by"].is_null()
        || (!supports_account_edits(&sec) && !restoring_direct_connection(c, row, b, catalog)?)
        || (sec["refresh_token"].is_string() && !native && b["credentials"].is_object())
    {
        return Err(Error::conflict("仅支持普通 API Key 账号"));
    }
    Ok((sec, meta, native))
}

// A batch shares field values, group existence and proxy state. Account type,
// channel membership and provider restrictions still depend on each row.
struct AccountFields {
    columns: Vec<(&'static str, Value)>,
    metadata: Value,
    proxy_available: bool,
}
impl AccountFields {
    fn parse(c: &Connection, b: &Value) -> Result<Self> {
        let mut meta = json!({});
        if !b["paused"].is_null() {
            meta["admin_paused"] = json!(
                b["paused"]
                    .as_bool()
                    .ok_or_else(|| Error::bad("暂停参数无效"))?
            );
        }
        if let Some(note) = b["note"].as_str() {
            meta["note"] = json!(note);
        }
        let mut columns = Vec::new();
        let mut proxy_available = false;
        for k in FIELDS {
            let Some(value) = b.get(k) else { continue };
            match k {
                "priority" | "base_rpm" | "concurrency" | "account_expires_at" | "temp_until" => {
                    let max = match k {
                        "concurrency" => 10000,
                        "priority" | "base_rpm" => 100000,
                        _ => i64::MAX,
                    };
                    if value.as_i64().is_none_or(|n| !(0..=max).contains(&n)) {
                        return Err(Error::bad("账号参数超出范围"));
                    }
                }
                "window_cost_limit" | "quota_limit" | "quota_daily_limit"
                | "quota_weekly_limit" | "rate_multiplier" => {
                    if value
                        .as_f64()
                        .is_none_or(|n| n < 0. || k == "rate_multiplier" && n > 10000.)
                    {
                        return Err(Error::bad("倍率或额度不正确"));
                    }
                }
                "status"
                    if !matches!(
                        text(value),
                        "active" | "unchecked" | "dead" | "cooldown" | "exhausted"
                    ) =>
                {
                    return Err(Error::bad("账号状态无效"));
                }
                "auto_pause_on_expired" if !value.is_boolean() && value != 0 && value != 1 => {
                    return Err(Error::bad("到期设置无效"));
                }
                "name" | "temp_reason"
                    if !value.is_string() || text(value).chars().count() > 500 =>
                {
                    return Err(Error::bad("名称或备注无效"));
                }
                "proxy_id" if !value.is_null() => {
                    proxy_available = scalar(
                        c,
                        "SELECT count(*) FROM pool_proxies WHERE id=? AND enabled=1",
                        [int(value)],
                    )? > 0;
                }
                "group_ids" => {
                    columns.push((k, channels::checked_groups(c, value)?));
                    continue;
                }
                _ => (),
            }
            columns.push((k, value.clone()));
        }
        Ok(Self {
            columns,
            metadata: meta,
            proxy_available,
        })
    }

    fn check(
        &self,
        c: &Connection,
        row: &Value,
        sec: &Value,
        native: bool,
        catalog: &mut KeyCatalog,
    ) -> Result<()> {
        for &(k, ref value) in &self.columns {
            match k {
                "account_type"
                    if value != &row["account_type"]
                        && (value != "apikey" || native || sec["magpie"].is_string()) =>
                {
                    return Err(Error::bad("不能更改账号凭据类型"));
                }
                "proxy_id"
                    if !value.is_null()
                        && value != &row["proxy_id"]
                        && catalog
                            .channel(c, text(&row["channel"]))?
                            .is_some_and(channels::magpie_channel) =>
                {
                    return Err(Error::bad("喜鹊插件账号不支持代理，请使用直连"));
                }
                "proxy_id"
                    if !value.is_null() && value != &row["proxy_id"] && !self.proxy_available =>
                {
                    return Err(Error::bad("请选择已启用的代理"));
                }
                "group_ids" if sec["api_key"].is_string() => {
                    let allowed = catalog.allowed_groups(c, text(&row["channel"]))?;
                    channels::check_key_groups(
                        allowed,
                        value.as_array().ok_or_else(Error::internal)?,
                    )?;
                }
                _ => (),
            }
        }
        Ok(())
    }
}

// Copies and file round trips can carry an explicit opt-out of all models.
// The interactive account editor still requires a nonempty subset or null.
fn save_account(
    c: &Connection,
    b: &Value,
    existing: Option<i64>,
    allow_empty: bool,
    catalog: &mut KeyCatalog,
) -> Result<i64> {
    let mut row = if let Some(id) = existing {
        let row = one(c, "SELECT * FROM accounts WHERE id=?", [id])?;
        if row.is_null() {
            return Err(Error::missing());
        }
        row
    } else {
        let ch = required(b, "channel")?;
        let key = required(&b["credentials"], "api_key")?;
        let generated;
        let identity = if b["identity"] == "" {
            generated = channels::import_identity(c, ch, key, true)?;
            if scalar(
                c,
                "SELECT count(*) FROM accounts WHERE channel=? AND identity=?",
                params![ch, generated],
            )? > 0
            {
                return Err(Error::conflict("该 Key 已在号池中，请编辑已有账号"));
            }
            generated.as_str()
        } else {
            required(b, "identity")?
        };
        if identity.len() > 300 || !catalog.accepts_key(c, ch)? {
            return Err(Error::bad("无效的渠道或标识"));
        }
        if identity.contains(key) || text(&b["name"]).contains(key) {
            return Err(Error::bad("账号标识不可包含凭据"));
        }
        c.execute("INSERT INTO accounts(channel,identity,secret,meta,account_type,status,created_at,updated_at) VALUES(?,?,'{}','{}','apikey','unchecked',?,?)",params![ch,identity,now(),now()])?;
        one(
            c,
            "SELECT * FROM accounts WHERE id=?",
            [c.last_insert_rowid()],
        )?
    };
    let aid = int(&row["id"]);
    let (mut sec, mut meta, native) = editable_account(c, &row, b, catalog)?;
    if b["credentials"].is_object() {
        if native || sec["magpie"].is_string() {
            return Err(Error::conflict("请使用对应渠道的授权入口"));
        }
        let key = required(&b["credentials"], "api_key")?;
        if key.len() > 4096 || !key.bytes().all(|x| x.is_ascii_graphic() && x != b',') {
            return Err(Error::bad("无效的上游密钥"));
        }
        sec["api_key"] = json!(key);
    }
    let fields = AccountFields::parse(c, b)?;
    fields.check(c, &row, &sec, native, catalog)?;
    if b["credentials"].is_object() && b.get("group_ids").is_none() {
        let allowed = catalog.allowed_groups(c, text(&row["channel"]))?;
        if existing.is_none() && allowed.is_array() {
            row["group_ids"] = allowed.clone();
        } else if allowed.is_array() {
            // Historical accounts without a Key may have missed an earlier
            // reset. A credential-only update must honor the current groups.
            let retained = decode(&row["group_ids"], Value::Null);
            channels::check_key_groups(
                allowed,
                retained
                    .as_array()
                    .ok_or_else(|| Error::bad("分组格式无效"))?,
            )?;
        }
    }
    if let Value::Object(patch) = fields.metadata {
        meta.as_object_mut()
            .ok_or_else(Error::internal)?
            .extend(patch);
    }
    if b.get("model_routes").is_some() || b.get("expected_model_version").is_some() {
        if native || !sec["api_key"].is_string() {
            return Err(Error::bad("仅自建渠道的普通 API Key 可以选择渠道模型"));
        }
        catalog.check_selection(c, text(&row["channel"]), b, allow_empty)?;
        if let Some(routes) = b.get("model_routes") {
            if routes.is_null() {
                meta.as_object_mut().unwrap().remove("model_routes");
            } else {
                meta["model_routes"] = routes.clone();
            }
        }
    }
    if existing.is_some() && !native {
        catalog.check_activation(c, &row, &sec, &meta, b)?;
    }
    if native && b["gpt_settings"].is_object() {
        meta["gpt_settings"] = native::policy(&b["gpt_settings"])?;
        if meta["parent_account_id"].is_i64() && meta["gpt_settings"]["auto_reset"] == true {
            return Err(Error::bad("影子账号不能独立自动重置"));
        }
        if meta["parent_account_id"].is_i64() && native::visible(&meta).is_empty() {
            return Err(Error::bad("影子账号必须保留模型白名单"));
        }
    }
    for (k, value) in fields.columns {
        row[k] = value;
    }
    let set = FIELDS.map(|s| format!("{s}=?")).join(",");
    let mut args = FIELDS.iter().map(|k| bind(&row[*k])).collect::<Vec<_>>();
    args.extend([
        bind(&sec),
        bind(&meta),
        bind(&json!(now())),
        bind(&json!(aid)),
    ]);
    c.execute(
        &format!("UPDATE accounts SET {set},secret=?,meta=?,updated_at=? WHERE id=?"),
        params_from_iter(args),
    )?;
    if native && b["gpt_settings"].is_object() {
        native::rebuild(c)?
    }
    Ok(aid)
}
fn stats(c: &Connection, id: i64, days: i64) -> Result<Value> {
    let periods = |start| {
        let source = reports::daily::window(None, start, None);
        one(
            c,
            &format!("SELECT {USAGE} FROM {source} WHERE upstream_account_id=?"),
            [id],
        )
    };
    let since = now() - days * 86400;
    let source = reports::daily::window(None, since, None);
    let series = rows(
        c,
        &format!(
            "SELECT date(day,'unixepoch','+8 hours') AS day,{USAGE} FROM {source} WHERE upstream_account_id=? GROUP BY day ORDER BY day"
        ),
        [id],
    )?;
    let models = rows(
        c,
        &format!(
            "SELECT model,{USAGE} FROM {source} WHERE upstream_account_id=? GROUP BY model ORDER BY requests DESC"
        ),
        [id],
    )?;
    let recent = rows(
        c,
        "SELECT id,model,input_tokens,output_tokens,cost,actual_cost,account_cost,duration_ms,created_at FROM usage_logs WHERE upstream_account_id=? ORDER BY id DESC LIMIT 30",
        [id],
    )?;
    Ok(
        json!({"summary":periods(since)?,"days":days,"series":series,"models":models,"recent":recent,
        "tracking_since":setting(c,"pool_usage_tracking_since",Value::Null)?,"windows":{"5h":periods(now()-18000)?,"7d":periods(now()-604800)?}}),
    )
}

// Compare the fields that decide which credential can run the probe. A note
// can change updated_at and a same-second pause can leave it unchanged.
// Only for the local decision to write results. Never return this row.
pub(crate) fn key_probe_snapshot(c: &Connection, id: i64, detecting: bool) -> Result<Value> {
    let mut snapshot = one(c, "SELECT a.channel,a.identity,a.status,a.group_ids,a.secret,a.proxy_id,
        CASE WHEN ch.name IS NULL THEN a.token END mounted_token,
        CASE WHEN ch.name IS NULL THEN a.token_exp END mounted_expiry,
        a.temp_until,a.upstream_until,a.account_expires_at,a.auto_pause_on_expired,
        CASE WHEN ? THEN json_extract(a.meta,'$.detected_models.revision') END detection_revision,
        json_extract(a.meta,'$.model_routes') routes,coalesce(json_extract(a.meta,'$.admin_paused'),0) paused,
        coalesce(json_extract(a.meta,'$.shared_by'),0) donor,ch.shared_key,ch.type,ch.base_url,ch.chat_path,
        ch.headers,ch.models,ch.model_map,ch.param_override,ch.timeout,p.url AS proxy
        FROM accounts a LEFT JOIN channels ch ON ch.name=a.channel
        LEFT JOIN pool_proxies p ON p.id=a.proxy_id AND p.enabled=1 WHERE a.id=?", params![detecting,id])?;
    if snapshot.is_object() {
        snapshot["secret"] = decode(&snapshot["secret"], Value::Null);
        snapshot["routes"] = channels::key_routes(&snapshot["routes"]);
        // Disabling or upgrading a provider changes its settings independently
        // of the channel and account. Compare the selected provider only.
        if snapshot["type"].is_null() {
            snapshot["mount"] = channels::mounted_definition(c, text(&snapshot["channel"]))?;
        } else if channels::requires_provider(&snapshot) {
            snapshot["provider_state"] = market::provider_state(c, text(&snapshot["type"]))?;
        }
    }
    Ok(snapshot)
}

fn test_models(
    ch: &Value,
    models: &Value,
    meta: &Value,
    available: &HashSet<String>,
    delegated: Option<&HashSet<String>>,
) -> Value {
    if ch["plugin_blocked"] == true
        || (int(&meta["shared_by"]) != 0 && !sharing::supports_protocol(ch))
    {
        return json!([]);
    }
    Value::Array(
        models
            .as_array()
            .into_iter()
            .flatten()
            .filter(|m| {
                channels::chat_model(ch, text(m))
                    && available.contains(text(m))
                    && !delegated.is_some_and(|ids| ids.contains(text(m)))
                    && (int(&ch["shared_key"]) == 0
                        || sharing::verified_for_test(ch, meta, text(m)))
            })
            .cloned()
            .collect(),
    )
}

pub(crate) fn test_channel(c: &Connection, aid: i64, selection: &Value) -> Result<Value> {
    let acct = batch::checked(c, aid, selection, &mut KeyCatalog::default())?;
    let mut ch = channels::load(c)?
        .into_iter()
        .find(|v| v["name"] == acct["channel"])
        .ok_or_else(Error::missing)?;
    if ch["plugin_blocked"] == true {
        return Err(Error::bad("渠道插件未启用"));
    }
    let meta = account_meta(&acct["meta"]);
    ch["models"] = PageModels::default().for_account(&ch, &meta);
    let delegated = if ch["type"] == "gpt" {
        native::delegated_models(c, &[aid])?.remove(&aid)
    } else {
        None
    };
    ch["models"] = test_models(
        &ch,
        &ch["models"],
        &meta,
        &schedulable_ids(&ch),
        delegated.as_ref(),
    );
    Ok(ch)
}

pub(crate) fn handle(
    app: &App,
    c: &Connection,
    cx: &Call,
    tail: &[&str],
    uid: i64,
) -> Result<Value> {
    let id = || {
        tail.get(1)
            .and_then(|s| s.parse::<i64>().ok())
            .ok_or_else(Error::missing)
    };
    match (cx.method.as_str(), tail) {
        ("GET", ["options"]) => read_snapshot(c, options),
        ("POST", ["accounts", _, "spark"]) => write(c, |tx| native::shadow(app, tx, id()?, cx)),
        ("POST", ["import", "preview"] | ["import"])
            if cx.body["channel"] == "gpt"
                && cx.body["pool_kind"] != "key"
                && scalar(
                    c,
                    "SELECT count(*) FROM channels WHERE name='gpt' AND type<>'gpt'",
                    [],
                )? == 0 =>
        {
            native::import(app, c, &cx.body, tail.len() == 2)
        }
        ("POST", ["import", "preview"]) => transfer::import(c, &cx.body, true),
        ("POST", ["import"]) => transfer::import(c, &cx.body, false),
        ("POST", ["export"]) => transfer::export(c, cx),
        (_, ["proxies", p @ ..]) => proxies::legacy(c, cx, p),
        ("GET", ["summary"]) => read_snapshot(c, |tx| {
            summary(tx, cx, &channels::load(tx)?, &Readiness::new())
        }),
        ("GET", []) => list(app, c, cx, None),
        ("GET", ["accounts", _]) => list(app, c, cx, Some(id()?)),
        ("GET", ["accounts", _, "stats"]) => stats(c, id()?, cx.n("days", 30).clamp(1, 90)),
        ("GET", ["accounts", _, "models"]) => read_snapshot(c, |c| {
            let ch = test_channel(c, id()?, &Value::Null)?;
            if ch["type"] == "gpt" {
                let mut catalog = native::catalog(c, id()?)?;
                if let Some(items) = catalog["models"].as_array_mut() {
                    items.retain(|item| channels::has(&ch["models"], text(&item["id"])));
                }
                return Ok(catalog);
            }
            let models: Vec<_> = ch["models"]
                .as_array()
                .into_iter()
                .flatten()
                .map(|v| json!({"id":v,"name":v,"description":""}))
                .collect();
            Ok(json!({"models":models,"allow_custom":false,"source":"configured"}))
        }),
        ("PUT", ["accounts", _, "plan"]) => write(c, |tx| {
            let aid = id()?;
            let enabled = cx
                .body
                .get("enabled")
                .map_or(Some(true), Value::as_bool)
                .ok_or_else(|| Error::bad("开关无效"))?;
            // Stopping a previously saved plan must remain possible even
            // after its channel, provider or model is no longer testable.
            let expected = cx.body.get("expected_plan");
            if !enabled || expected.is_some() {
                let previous = one(
                    tx,
                    "SELECT p.model,p.interval_seconds,p.enabled FROM pool_test_plans p
                    JOIN accounts a ON a.id=p.account_id WHERE p.account_id=?",
                    [aid],
                )?;
                // A scheduled run can move next_run while this form is open.
                // Compare only the fields another editor can change.
                if let Some(plan) = expected
                    && (plan.is_null() != previous.is_null()
                        || ["model", "interval_seconds", "enabled"]
                            .iter()
                            .any(|key| plan[*key] != previous[*key]))
                {
                    return Err(Error::conflict("测试计划已变化，请重新打开后再保存"));
                }
                if !enabled
                    && !previous.is_null()
                    && ["model", "interval_seconds"]
                        .iter()
                        .all(|k| cx.body.get(*k).is_none_or(|v| v == &previous[*k]))
                {
                    tx.execute(
                        "UPDATE pool_test_plans SET enabled=0 WHERE account_id=?",
                        [aid],
                    )?;
                    return Ok(json!({"ok":true}));
                }
            }
            let ch = test_channel(tx, aid, &Value::Null)?;
            let model = required(&cx.body, "model")?;
            let interval = int(&cx.body["interval_seconds"]);
            if !channels::has(&ch["models"], model) || !(300..=2592000).contains(&interval) {
                return Err(Error::bad("请检查测试模型和间隔"));
            }
            tx.execute("INSERT INTO pool_test_plans(account_id,model,interval_seconds,enabled,next_run) VALUES(?,?,?,?,?)
                ON CONFLICT(account_id) DO UPDATE SET model=excluded.model,interval_seconds=excluded.interval_seconds,enabled=excluded.enabled,next_run=excluded.next_run",
                params![aid,model,interval,enabled,now()+interval])?;
            Ok(json!({"ok":true}))
        }),
        ("GET", ["accounts", _, "tests"]) => {
            let aid = id()?;
            if scalar(c, "SELECT count(*) FROM accounts WHERE id=?", [aid])? == 0 {
                return Err(Error::missing());
            }
            let plan = one(c, "SELECT * FROM pool_test_plans WHERE account_id=?", [aid])?;
            let mut history = rows(
                c,
                "SELECT id,created_at,result FROM pool_test_results WHERE account_id=? ORDER BY id DESC LIMIT 30",
                [aid],
            )?;
            for item in &mut history {
                let result = decode(&item["result"], json!({}));
                item.as_object_mut().unwrap().remove("result");
                if let Some(map) = result.as_object() {
                    item.as_object_mut().unwrap().extend(map.clone());
                }
            }
            Ok(json!({"plan":plan,"history":history}))
        }
        ("POST", ["accounts"]) | ("PATCH", ["accounts", _]) => write(c, |tx| {
            let routes = cx
                .body
                .get("model_routes")
                .unwrap_or(&cx.body["gpt_settings"]["model_mapping"]);
            crate::catalog::admin::restore_mappings(tx, &cx.body, routes, uid)?;
            let aid = save(
                tx,
                &cx.body,
                if cx.method == "PATCH" {
                    Some(id()?)
                } else {
                    None
                },
            )?;
            let mut data = list(app, tx, cx, Some(aid))?;
            if let Some(restored) = cx.body["restore_models"].as_object()
                && restored
                    .keys()
                    .any(|name| !channels::has(&data["account"]["models"], name))
            {
                return Err(Error::bad("重新添加的型号必须在本次账号映射中"));
            }
            crate::pricing::apply_links(tx, &cx.body, &data["account"]["models"], uid)?;
            data["ok"] = json!(true);
            Ok(data)
        }),
        ("POST", ["preview"]) => batch::preview(c, cx),
        ("POST", ["accounts", _, "duplicate"]) => {
            write(c, |tx| batch::duplicate(app, tx, cx, id()?))
        }
        ("POST", ["accounts", _, "action", action]) => batch::single(app, c, cx, id()?, action),
        _ => Err(Error::missing()),
    }
}

#[cfg(test)]
#[test]
fn delegated_catalog_groups_lists_per_parent_without_merging_access() -> Result<()> {
    let c = Connection::open_in_memory()?;
    c.execute_batch(include_str!("schema.sql"))?;
    native::install_shadow_index(&c)?;
    let first = 9_007_199_254_740_992_i64;
    let second = first + 1;
    let manifest = json!({"pool_gpt_manifest":{"models":["alpha","beta","gamma"]}});
    let shadow = |parent: i64, names: &[&str], paused: bool| json!({"parent_account_id":parent,"admin_paused":paused,"gpt_settings":{"model_whitelist":names}});
    for (id, group, meta) in [
        (first, 1, manifest.clone()),
        (second, 3, manifest),
        (1, 2, shadow(first, &["alpha", "beta"], true)),
        (2, 2, shadow(first, &["gamma"], false)),
        (3, 2, shadow(second, &["gamma"], false)),
    ] {
        c.execute("INSERT INTO accounts(id,channel,identity,meta,status,group_ids) VALUES(?,'gpt',?,?,'active',?)",
            params![id,id.to_string(),meta.to_string(),json!([group]).to_string()])?;
    }
    let sql = format!("SELECT count(*) FROM ({})", native::delegation_sql("1=1"));
    assert_eq!(scalar(&c, &sql, [])?, 2);
    let page = native::delegated_models(&c, &[second])?;
    assert_eq!(page.len(), 1);
    assert_eq!(page[&second], HashSet::from(["gamma".to_owned()]));
    let channels = [json!({"name":"gpt","type":"gpt","models":["alpha","beta","gamma"]})];
    let access = ModelAccess::load(&c, &channels)?;
    for (group, expected) in [(1, vec![]), (2, vec!["gamma"]), (3, vec!["alpha", "beta"])] {
        let visible = ["alpha", "beta", "gamma"]
            .into_iter()
            .filter(|name| access.allows(&json!({"id":group}), "gpt", name))
            .collect::<Vec<_>>();
        assert_eq!(visible, expected);
    }
    Ok(())
}
