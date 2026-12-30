//! Opt-in local prompt checks. Only event metadata is persisted.
mod events;
mod extract;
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
use serde::{Deserialize, Serialize};
pub use worker::{inspect, prepare, serve};
const KEY: &str = "prompt_audit";
const CIPHER: &str = "guard-events";
#[derive(Default)]
pub struct Runtime {
    metrics: Mutex<HashMap<&'static str, i64>>,
    pending: Mutex<queue::Queue>,
    ready: tokio::sync::Notify,
}
impl Runtime {
    pub(crate) fn forget(&self, owner: &str) {
        self.pending.lock().unwrap().forget(owner);
    }
    fn count(&self, key: &'static str) {
        *self.metrics.lock().unwrap().entry(key).or_default() += 1;
    }
    fn state(&self, app: &App) -> Result<Value> {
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
        Ok(json!({"metrics":*self.metrics.lock().unwrap(),"queue":queue}))
    }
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
}
impl Policy {
    fn from_saved(saved: Value) -> Result<Self> {
        // The first nine-category format had no separate credential action.
        // Its node settings never enter the executable policy.
        let legacy = saved.get("engine").is_none();
        let mut cfg: Self =
            serde_json::from_value(saved).map_err(|_| Error::conflict("审计配置无法读取"))?;
        if legacy {
            cfg.scanners
                .entry("credential".into())
                .or_insert_with(|| "warn".into());
        }
        // Both the original node policies and the first local policies predate
        // this rule. Never introduce a new blocking decision on upgrade.
        cfg.scanners
            .entry("cyber_abuse".into())
            .or_insert_with(|| "warn".into());
        Ok(cfg)
    }

    fn load(c: &Connection) -> Result<Self> {
        let saved = setting(c, KEY, Value::Null)?;
        if !saved.is_null() {
            return Self::from_saved(saved);
        }
        Ok(Self {
            revision: 0,
            enabled: false,
            blocking: false,
            latest: false,
            store_pass: false,
            all_groups: true,
            groups: vec![],
            scanners: scan::defaults(),
            workers: 2,
            capacity: 256,
            hours: 24,
        })
    }
    fn view(&self) -> Value {
        let mut v = json!(self);
        v["engine"] = json!("local");
        v["nodes"] = json!([]);
        v
    }
}
fn save(c: &Connection, user: i64, input: &Value) -> Result<Value> {
    let mut cfg: Policy =
        serde_json::from_value(input.clone()).map_err(|_| Error::bad("审计配置格式无效"))?;
    let saved = setting(c, KEY, Value::Null)?;
    if cfg.revision != int(&saved["revision"]) {
        return Err(Error::conflict("配置已更新，请重新载入"));
    }
    if input.get("engine").is_some_and(|v| v != "local")
        || input
            .get("nodes")
            .is_some_and(|v| v.as_array().is_none_or(|a| !a.is_empty()))
    {
        return Err(Error::bad("提示词审计只支持本地规则，请重新载入配置"));
    }
    if cfg.groups.len() > 500
        || !(1..=16).contains(&cfg.workers)
        || !(1..=10000).contains(&cfg.capacity)
        || !(1..=168).contains(&cfg.hours)
    {
        return Err(Error::bad("审计容量、时长、并发或分组数量超出范围"));
    }
    let known = scan::labels();
    if cfg.scanners.len() != known.as_object().unwrap().len()
        || cfg
            .scanners
            .iter()
            .any(|(k, a)| known[k].is_null() || !matches!(a.as_str(), "allow" | "warn" | "block"))
    {
        return Err(Error::bad("请核对本地审计规则及处理方式"));
    }
    if cfg.enabled {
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
    let view = cfg.view();
    let mut stored = view.clone();
    // Preserve dormant legacy settings without accepting node updates or
    // returning addresses or secrets in the admin response.
    if let Some(nodes) = saved.get("nodes") {
        stored["nodes"] = nodes.clone();
    }
    put_setting(c, KEY, &stored)?;
    event(c, user, "prompt_audit", &cfg.revision.to_string())?;
    Ok(view)
}
pub fn handle(app: &App, c: &Connection, cx: &Call, uid: i64, path: &[&str]) -> Result<Value> {
    match (cx.method.as_str(), path) {
        ("GET", []) => {
            let cfg = Policy::load(c)?;
            Ok(
                json!({"current":cfg.view(),"runtime":app.guard.state(app)?,"scanners":scan::labels(),"rule_hints":scan::hints()}),
            )
        }
        ("PUT", []) => {
            let result = write(c, |tx| save(tx, uid, &cx.body))?;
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
