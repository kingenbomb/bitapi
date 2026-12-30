//! Opt-in Qwen3Guard. New prompt text lives only in memory until classification.
mod events;
mod queue;
mod scan;
mod worker;
use crate::storage::Connection;
use crate::{
    db::*,
    privacy::{self, identity, zero},
    *,
};
use rusqlite::params;
pub use scan::probe;
use serde::{Deserialize, Serialize};
use url::Url;
pub use worker::{inspect, prepare, serve};
const KEY: &str = "prompt_audit";
const CIPHER: &str = "guard-events";
fn scanners() -> Value {
    json!({"violent":"暴力","non_violent_illegal_acts":"非暴力违法行为","sexual_content_or_sexual_acts":"色情内容或性行为",
    "pii":"个人身份信息","suicide_and_self_harm":"自杀与自残","unethical_acts":"不道德行为",
    "politically_sensitive_topics":"政治敏感话题","copyright_violation":"版权侵犯","jailbreak":"越狱"})
}
#[derive(Default)]
pub struct Runtime {
    metrics: Mutex<HashMap<&'static str, i64>>,
    nodes: Mutex<NodeStatus>,
    pending: Mutex<queue::Queue>,
    ready: tokio::sync::Notify,
}
#[derive(Default)]
struct NodeStatus {
    revision: i64,
    entries: HashMap<String, Value>,
}
impl NodeStatus {
    fn record(&mut self, revision: i64, id: &str, status: Value) {
        if revision < self.revision {
            return;
        }
        if revision > self.revision {
            self.entries.clear();
            self.revision = revision;
        }
        self.entries.insert(id.to_owned(), status);
    }
    fn view(&self, revision: i64) -> Value {
        if revision == self.revision {
            json!(self.entries)
        } else {
            json!({})
        }
    }
}
impl Runtime {
    pub(crate) fn forget(&self, owner: &str) {
        self.pending.lock().unwrap().forget(owner);
    }
    fn count(&self, key: &'static str) {
        *self.metrics.lock().unwrap().entry(key).or_default() += 1;
    }
    fn state(&self, app: &App, revision: i64) -> Result<Value> {
        let mut queue = json!({});
        for row in app.vault.run(|v| {
            rows(
                v,
                "SELECT state,count(*) n FROM guard_queue GROUP BY state",
                [],
            )
        })? {
            queue[text(&row["state"])] = row["n"].clone();
        }
        self.pending.lock().unwrap().add_counts(&mut queue);
        Ok(
            json!({"metrics":*self.metrics.lock().unwrap(),"nodes":self.nodes.lock().unwrap().view(revision),"queue":queue}),
        )
    }
}
#[derive(Deserialize, Serialize)]
struct Node {
    id: String,
    name: String,
    enabled: bool,
    base_url: String,
    model: String,
    timeout: u64,
    limit: usize,
    #[serde(default)]
    key: String,
    #[serde(default, skip_serializing)]
    api_key: String,
    #[serde(default, skip_serializing)]
    clear_key: bool,
}
#[derive(Deserialize, Serialize)]
struct Policy {
    revision: i64,
    enabled: bool,
    blocking: bool,
    latest: bool,
    store_pass: bool,
    all_groups: bool,
    groups: Vec<i64>,
    scanners: HashMap<String, String>,
    workers: usize,
    capacity: i64,
    hours: i64,
    nodes: Vec<Node>,
}
impl Node {
    fn secret(&self, app: &App) -> Result<String> {
        if self.key.is_empty() {
            return Ok(String::new());
        }
        verification::cipher(app, &format!("guard-{}", self.id))
            .decrypt(&self.key)
            .ok()
            .and_then(|s| String::from_utf8(s).ok())
            .ok_or_else(|| Error::conflict("审计节点密钥无效"))
    }
    fn configure(&mut self, app: &App, prev: &Policy) -> Result<()> {
        self.base_url = self.base_url.trim().trim_end_matches('/').into();
        if self.id.is_empty()
            || self.id.len() > 64
            || !self
                .id
                .bytes()
                .all(|b| b.is_ascii_alphanumeric() || matches!(b, b'-' | b'_'))
            || self.model.trim().is_empty()
            || self.model.chars().count() > 120
            || self.name.trim().is_empty()
            || self.name.chars().count() > 80
            || !(250..=60000).contains(&self.timeout)
            || !(128..=131072).contains(&self.limit)
        {
            return Err(Error::bad("请核对节点名称、标识、模型、超时与分段长度"));
        }
        let url = Url::parse(&self.base_url).map_err(|_| Error::bad("审计节点地址无效"))?;
        if self.base_url.len() > 500
            || url.scheme() != "https"
            || url.host().is_none()
            || !url.username().is_empty()
            || url.password().is_some()
            || url.query().is_some()
            || url.fragment().is_some()
        {
            return Err(Error::bad(
                "节点地址须为不含凭据或查询参数的 HTTPS Base URL",
            ));
        }
        let k = self.api_key.trim();
        if k.len() > 4096 || k.contains(['\r', '\n']) || (!k.is_empty() && self.clear_key) {
            return Err(Error::bad("请核对节点凭据"));
        }
        self.key = if !k.is_empty() {
            verification::cipher(app, &format!("guard-{}", self.id)).encrypt(k.as_bytes())
        } else if let Some(old) = prev
            .nodes
            .iter()
            .find(|n| n.id == self.id && !n.key.is_empty() && !self.clear_key)
        {
            if old.base_url != self.base_url {
                return Err(Error::bad("地址变更，请重新输入或明确清除节点密钥"));
            }
            old.key.clone()
        } else {
            String::new()
        };
        self.api_key.clear();
        Ok(())
    }
}
impl Policy {
    fn load(c: &Connection) -> Result<Self> {
        let saved = setting(c, KEY, Value::Null)?;
        if !saved.is_null() {
            return serde_json::from_value(saved).map_err(|_| Error::conflict("审计配置无法读取"));
        }
        Ok(Self {
            revision: 0,
            enabled: false,
            blocking: false,
            latest: false,
            store_pass: false,
            all_groups: true,
            groups: vec![],
            scanners: scanners()
                .as_object()
                .unwrap()
                .keys()
                .map(|k| (k.clone(), "block".into()))
                .collect(),
            workers: 2,
            capacity: 256,
            hours: 24,
            nodes: vec![],
        })
    }
    fn view(&self, app: &App) -> Value {
        let mut v = json!(self);
        for (n, row) in self.nodes.iter().zip(v["nodes"].as_array_mut().unwrap()) {
            row.as_object_mut().unwrap().remove("key");
            match n.secret(app) {
                Ok(key) => row["configured"] = json!(!key.is_empty()),
                Err(_) => row["invalid"] = json!(true),
            }
        }
        v
    }
}
fn save(app: &App, c: &Connection, user: i64, input: &Value) -> Result<Value> {
    let mut cfg: Policy =
        serde_json::from_value(input.clone()).map_err(|_| Error::bad("审计配置格式无效"))?;
    let prev = Policy::load(c)?;
    if cfg.revision != prev.revision {
        return Err(Error::conflict("配置已更新，请重新载入"));
    }
    if cfg.nodes.len() > 12
        || cfg.groups.len() > 500
        || !(1..=16).contains(&cfg.workers)
        || !(1..=10000).contains(&cfg.capacity)
        || !(1..=168).contains(&cfg.hours)
    {
        return Err(Error::bad("审计容量、时长、并发或节点数量超出范围"));
    }
    let mut ids = std::collections::HashSet::new();
    for n in &mut cfg.nodes {
        n.configure(app, &prev)?;
        if !ids.insert(n.id.clone()) {
            return Err(Error::bad("节点 ID 不能重复"));
        }
    }
    let known = scanners();
    if cfg.scanners.len() != known.as_object().unwrap().len()
        || cfg
            .scanners
            .iter()
            .any(|(k, a)| known[k].is_null() || !matches!(a.as_str(), "allow" | "warn" | "block"))
    {
        return Err(Error::bad("请核对九类风险配置"));
    }
    if cfg.enabled {
        if !cfg.nodes.iter().any(|n| n.enabled) {
            return Err(Error::bad("请至少启用一个审计节点"));
        }
        if cfg.scanners.values().all(|a| a == "allow") {
            return Err(Error::bad("至少开启一类风险检查"));
        }
        if !cfg.all_groups {
            if cfg.groups.is_empty() {
                return Err(Error::bad("请选择适用分组"));
            }
            for g in &cfg.groups {
                if scalar(c, "SELECT count(*) FROM groups WHERE id=?", [g])? == 0 {
                    return Err(Error::bad("检测分组无效"));
                }
            }
        }
    } else if cfg.blocking {
        return Err(Error::bad("同步阻止需要先开启审计"));
    }
    cfg.revision += 1;
    let mut legacy = setting(c, "inspection", Value::Null)?;
    if legacy["enabled"] == true {
        legacy["enabled"] = json!(false);
        legacy["revision"] = json!(int(&legacy["revision"]) + 1);
        put_setting(c, "inspection", &legacy)?;
    }
    put_setting(c, KEY, &json!(cfg))?;
    let view = cfg.view(app);
    event(c, user, "prompt_audit", &cfg.revision.to_string())?;
    Ok(view)
}
pub fn handle(app: &App, c: &Connection, cx: &Call, uid: i64, path: &[&str]) -> Result<Value> {
    match (cx.method.as_str(), path) {
        ("GET", []) => {
            let cfg = Policy::load(c)?;
            Ok(
                json!({"current":cfg.view(app),"runtime":app.guard.state(app, cfg.revision)?,"scanners":scanners()}),
            )
        }
        ("PUT", []) => {
            let result = write(c, |tx| save(app, tx, uid, &cx.body))?;
            app.guard
                .pending
                .lock()
                .unwrap()
                .discard_before(int(&result["revision"]));
            app.guard.ready.notify_one();
            Ok(result)
        }
        _ => events::handle(app, c, cx, uid, path),
    }
}

#[cfg(test)]
#[test]
fn previous_guard_revision_cannot_degrade_current_nodes() {
    let mut status = NodeStatus::default();
    status.record(1, "removed", json!({"ok":false}));
    assert_eq!(status.view(2), json!({}));
    status.record(2, "active", json!({"ok":true}));
    status.record(1, "active", json!({"ok":false}));
    assert_eq!(status.view(2), json!({"active":{"ok":true}}));
}
