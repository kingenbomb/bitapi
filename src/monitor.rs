use crate::storage::Connection;
use crate::{db::*, *};
use futures_util::StreamExt;
use rusqlite::params;
use std::collections::{BTreeMap, BTreeSet};
pub(crate) mod board;
mod categories;
pub(crate) mod incidents;

type Pair = (String, String);

// A failed probe has no chosen account whose snapshot can be checked. Track
// changes to eligibility by channel. Wallet writes to last_used_at and other
// samples must not invalidate a whole round of independent observations.
pub(crate) fn install_inventory(c: &Connection) -> Result<()> {
    let fields =
        "id,channel,status,identity,secret,token,token_exp,proxy_id,meta,concurrency,base_rpm,
        temp_until,upstream_until,auto_pause_on_expired,account_expires_at,quota_reset_log_id,
        quota_limit,quota_daily_limit,quota_weekly_limit,window_cost_limit";
    // UPDATE OF checks the assignment list, even for status='active' on an
    // already active account. Compare only eligibility fields, including NULLs.
    let different = if c.is_postgres() {
        "IS DISTINCT FROM"
    } else {
        "IS NOT"
    };
    let changed = fields
        .split(',')
        .map(str::trim)
        .map(|field| format!("OLD.{field} {different} NEW.{field}"))
        .collect::<Vec<_>>()
        .join(" OR ");
    // Older installations already have the counters. Replace only their
    // unconditional update logic, once, inside the existing startup transaction.
    let installed = if c.is_postgres() {
        "SELECT EXISTS(SELECT 1 FROM pg_proc
            WHERE oid=to_regprocedure('bitapi.monitor_inventory_changed()') AND strpos(prosrc,?)>0)
            AND EXISTS(SELECT 1 FROM pg_trigger WHERE tgrelid='bitapi.usage_logs'::regclass
                AND tgname='monitor_cost_credit')
         FROM pg_tables WHERE schemaname='bitapi' AND tablename='monitor_inventory'"
    } else {
        "SELECT EXISTS(SELECT 1 FROM sqlite_schema WHERE type='trigger'
            AND name='monitor_account_changed' AND instr(sql,?)>0)
            AND EXISTS(SELECT 1 FROM sqlite_schema WHERE type='trigger' AND name='monitor_cost_credit')
         FROM sqlite_schema WHERE type='table' AND name='monitor_inventory'"
    };
    let existing = c.query_optional(installed, [&changed], |r| r.get::<bool>(0))?;
    if existing == Some(true) {
        return Ok(());
    }
    if existing.is_none() {
        c.execute_batch(
            "CREATE TABLE monitor_inventory(channel TEXT PRIMARY KEY, revision BIGINT NOT NULL);",
        )?;
    }
    let bump = |channel: &str| {
        format!(
            "INSERT INTO monitor_inventory(channel,revision) VALUES({channel},1)
         ON CONFLICT(channel) DO UPDATE SET revision=monitor_inventory.revision+1;"
        )
    };
    let old = bump("OLD.channel");
    let new = bump("NEW.channel");
    // Ordinary charges cannot restore quota. Only corrections, including
    // negative inserts, can make an exhausted account eligible again.
    let common = bump("''");
    if c.is_postgres() {
        // A standalone credential rotation or rejection must not lock B
        // while a group edit already owns A and the same channel revision.
        // Lock in the statement trigger before any account row is touched.
        let shared = crate::storage::SHARED_BUSINESS_LOCK;
        c.execute_batch(&format!(
            "CREATE OR REPLACE FUNCTION monitor_inventory_changed() RETURNS trigger LANGUAGE plpgsql
             SET search_path=pg_catalog,bitapi,pg_temp AS $$
             BEGIN
               IF TG_WHEN='BEFORE' THEN PERFORM {shared};
               ELSIF TG_TABLE_NAME <> 'accounts' THEN {common}
               ELSIF TG_OP='DELETE' THEN {old}
               ELSIF TG_OP='UPDATE' AND NOT ({changed}) THEN RETURN NULL;
               ELSE
                 IF TG_OP='UPDATE' AND OLD.channel<>NEW.channel THEN {old} END IF;
                 {new}
               END IF;
               RETURN NULL;
             END $$;
             CREATE OR REPLACE TRIGGER monitor_cost_credit AFTER INSERT ON usage_logs
                 FOR EACH ROW WHEN (NEW.account_cost < 0) EXECUTE FUNCTION monitor_inventory_changed();"
        ))?;
        if existing.is_some() {
            return Ok(());
        }
        return c.execute_batch(&format!(
            "CREATE TRIGGER monitor_account_start BEFORE INSERT OR UPDATE OF {fields} OR DELETE ON accounts
                 FOR EACH STATEMENT EXECUTE FUNCTION monitor_inventory_changed();
             CREATE TRIGGER monitor_account_changed AFTER INSERT OR UPDATE OF {fields} OR DELETE ON accounts
                 FOR EACH ROW EXECUTE FUNCTION monitor_inventory_changed();
             CREATE TRIGGER monitor_proxy_changed AFTER INSERT OR UPDATE OR DELETE ON pool_proxies
                 FOR EACH STATEMENT EXECUTE FUNCTION monitor_inventory_changed();
             CREATE TRIGGER monitor_cost_changed AFTER UPDATE OR DELETE ON usage_logs
                 FOR EACH STATEMENT EXECUTE FUNCTION monitor_inventory_changed();"
        ));
    }
    c.execute_batch(&format!(
        "CREATE TRIGGER IF NOT EXISTS monitor_cost_credit AFTER INSERT ON usage_logs
         WHEN NEW.account_cost < 0 BEGIN {common} END;"
    ))?;
    let update = format!(
        "CREATE TRIGGER monitor_account_changed AFTER UPDATE OF {fields} ON accounts
         WHEN {changed} BEGIN {new} END;"
    );
    if existing.is_some() {
        return c.execute_batch(&format!(
            "DROP TRIGGER IF EXISTS monitor_account_changed; {update}"
        ));
    }
    c.execute_batch(&format!(
        "CREATE TRIGGER monitor_account_added AFTER INSERT ON accounts BEGIN {new} END;
         {update}
         CREATE TRIGGER monitor_account_moved AFTER UPDATE OF channel ON accounts WHEN OLD.channel<>NEW.channel BEGIN {old} END;
         CREATE TRIGGER monitor_account_removed AFTER DELETE ON accounts BEGIN {old} END;
         CREATE TRIGGER monitor_proxy_added AFTER INSERT ON pool_proxies BEGIN {common} END;
         CREATE TRIGGER monitor_proxy_changed AFTER UPDATE ON pool_proxies BEGIN {common} END;
         CREATE TRIGGER monitor_proxy_removed AFTER DELETE ON pool_proxies BEGIN {common} END;
         CREATE TRIGGER monitor_cost_changed AFTER UPDATE ON usage_logs BEGIN {common} END;
         CREATE TRIGGER monitor_cost_removed AFTER DELETE ON usage_logs BEGIN {common} END;"
    ))
}
#[derive(Default)]
pub(crate) struct Monitor {
    state: Mutex<State>,
    pub cache: Mutex<Option<(String, Arc<Value>)>>,
    board: Mutex<board::Cache>,
}
#[derive(Default)]
struct State {
    progress: Option<Progress>,
    next: i64,
    last: HashMap<Pair, i64>,
}
#[derive(Clone, Copy, serde::Serialize)]
struct Progress {
    completed: usize,
    total: usize,
    manual: bool,
}
struct Round(Arc<Monitor>);
impl Round {
    fn completed(&self) {
        if let Some(progress) = &mut self.0.state.lock().unwrap().progress {
            progress.completed += 1;
        }
    }
}
impl Drop for Round {
    fn drop(&mut self) {
        self.0.state.lock().unwrap().progress = None;
    }
}
pub fn config(c: &Connection) -> Result<Value> {
    let flags = &portal::site(c)?["features"];
    let mut v = json!({"enabled":flags["probes"],"public":flags["public_status"],"visible":true,"days":90,
        "interval":opt("MODEL_STATUS_INTERVAL","3600").parse::<i64>().unwrap_or(3600).clamp(300,86400),
        "models":null,"model_intervals":{},"max_tokens":32,"prompt":"Reply with the single word: pong"});
    let s = setting(c, "plaza_monitor", Value::Null)?;
    for k in [
        "visible",
        "days",
        "models",
        "interval",
        "model_intervals",
        "max_tokens",
        "prompt",
    ] {
        if let Some(x) = s.get(k) {
            v[k] = x.clone()
        }
    }
    Ok(v)
}
fn target_channel(ch: &Value) -> bool {
    ch["disabled"] == false && ch["kind"] == "chat" && int(&ch["shared_key"]) == 0
}
fn channel_models(ch: &Value) -> impl Iterator<Item = &str> {
    let mut seen = BTreeSet::new();
    ch["models"]
        .as_array()
        .into_iter()
        .flatten()
        .filter_map(Value::as_str)
        .filter(move |&model| seen.insert(model))
}
fn target_model(ch: &Value, model: &str) -> bool {
    channels::chat_model(ch, model) && !channels::has(&ch["paused_models"], model)
}
fn targets(c: &Connection) -> Result<BTreeMap<String, Vec<String>>> {
    let mut options = BTreeMap::<String, Vec<String>>::new();
    for ch in channels::load(c)? {
        if !target_channel(&ch) {
            continue;
        }
        for m in channel_models(&ch) {
            if target_model(&ch, m) {
                options
                    .entry(m.to_owned())
                    .or_default()
                    .push(text(&ch["name"]).to_owned());
            }
        }
    }
    Ok(options)
}
fn included(cfg: &Value, model: &str) -> bool {
    cfg["models"].is_null() || channels::has(&cfg["models"], model)
}
fn interval_for(cfg: &Value, model: &str) -> i64 {
    cfg["model_intervals"][model]
        .as_i64()
        .unwrap_or_else(|| int(&cfg["interval"]))
        .clamp(300, 86400)
}
pub(super) fn annotate_interval(sample: &mut Value, cfg: &Value, model: &str, at: i64) {
    if !sample.is_object() {
        return;
    }
    let interval = interval_for(cfg, model);
    sample["interval"] = json!(interval);
    sample["stale"] = json!(
        sample["checked_at"]
            .as_i64()
            .is_some_and(|t| at - t > 2 * interval)
    );
}
pub(crate) fn tracks(c: &Connection, model: &str) -> Result<bool> {
    // Selection and commit both recheck these settings per sample. Match
    // portal::site's boolean override without reading unrelated site data.
    let published = setting(c, "published_site", Value::Null)?;
    let monitor = setting(c, "plaza_monitor", Value::Null)?;
    let enabled = published["features"]["probes"]
        .as_bool()
        .unwrap_or(edition::current().site_defaults);
    Ok(enabled && included(&monitor, model))
}
pub(crate) fn target(
    c: &Connection,
    channel: &str,
    model: &str,
) -> Result<Option<channels::ProbeChannel>> {
    Ok(
        channels::probe_channel(c, channel, model)?.filter(|target| {
            let ch = &target.channel;
            target_channel(ch) && channels::has(&ch["models"], model) && target_model(ch, model)
        }),
    )
}
fn selected(c: &Connection, cfg: &Value) -> Result<Vec<Pair>> {
    let mut pairs = vec![];
    for (model, items) in targets(c)? {
        if included(cfg, &model) {
            for ch in items {
                pairs.push((ch, model.clone()));
            }
        }
    }
    Ok(pairs)
}
fn save(c: &Connection, uid: i64, b: &Value) -> Result<Value> {
    let s = required(b, "prompt")?.trim();
    if !["enabled", "public", "visible"]
        .iter()
        .all(|k| b[*k].is_boolean())
        || !(300..=86400).contains(&int(&b["interval"]))
        || !(1..=1024).contains(&int(&b["max_tokens"]))
        || !(1..=90).contains(&int(&b["days"]))
        || !(1..=1000).contains(&s.chars().count())
    {
        return Err(Error::bad("监测参数无效"));
    }
    let mut spec = json!({"interval":b["interval"],"prompt":s,"max_tokens":b["max_tokens"],"visible":b["visible"],"days":b["days"],"models":null});
    let known = targets(c)?;
    if !b["models"].is_null() {
        let models = b["models"]
            .as_array()
            .filter(|a| (1..=1000).contains(&a.len()))
            .ok_or_else(|| Error::bad("请选择监测模型"))?;
        if models.iter().any(|v| !known.contains_key(text(v))) {
            return Err(Error::bad("所选模型已不可用，请重新选择"));
        }
        spec["models"] = json!(models.iter().map(text).collect::<BTreeSet<_>>());
    }
    // Clients predating per-model intervals omit this field. Preserve their
    // remaining overrides without carrying removed targets into the new scope.
    let mut intervals = if let Some(input) = b.get("model_intervals") {
        input
            .as_object()
            .ok_or_else(|| Error::bad("模型检测间隔格式无效"))?
            .clone()
    } else {
        config(c)?["model_intervals"]
            .as_object()
            .cloned()
            .unwrap_or_default()
    };
    let selected_model = |name: &str| known.contains_key(name) && included(&spec, name);
    if b.get("model_intervals").is_none() {
        intervals.retain(|name, _| selected_model(name));
    }
    for (name, seconds) in &intervals {
        if !selected_model(name) {
            return Err(Error::bad("单独设置间隔的模型须在当前监测范围内"));
        }
        if !matches!(seconds.as_i64(), Some(300..=86400)) {
            return Err(Error::bad("模型检测间隔须为 300 到 86400 之间的整数秒"));
        }
    }
    spec["model_intervals"] = Value::Object(intervals);
    let mut site = settings::current(c)?;
    if site["features"]["probes"] != b["enabled"]
        || site["features"]["public_status"] != b["public"]
    {
        site["features"]["probes"] = b["enabled"].clone();
        site["features"]["public_status"] = b["public"].clone();
        settings::publish(c, &site, uid)?;
    }
    put_setting(c, "plaza_monitor", &spec)?;
    Ok(json!({"settings":config(c)?}))
}
impl State {
    fn due(
        &mut self,
        c: &Connection,
        cfg: &Value,
        pairs: Vec<Pair>,
        at: i64,
        manual: bool,
    ) -> Result<Vec<Pair>> {
        // A deployment or settings edit must not charge for an extra round.
        // Seed unknown pairs from their own latest sample, never a sibling route.
        let unseen = pairs
            .iter()
            .filter(|p| !manual && !self.last.contains_key(*p))
            .cloned()
            .collect::<Vec<_>>();
        let recent = if unseen.is_empty() {
            HashMap::new()
        } else {
            latest_samples(c, &unseen, at)?
        };
        let mut last = HashMap::with_capacity(pairs.len());
        let mut due = Vec::new();
        self.next = if pairs.is_empty() {
            at + int(&cfg["interval"])
        } else {
            i64::MAX
        };
        for pair in pairs {
            let interval = interval_for(cfg, &pair.1);
            let previous = self
                .last
                .get(&pair)
                .copied()
                .or_else(|| recent.get(&pair)?.get("checked_at")?.as_i64());
            let start = match previous {
                Some(t) if !manual && t + interval > at => t,
                _ => {
                    due.push(pair.clone());
                    at
                }
            };
            self.next = self.next.min(start + interval);
            last.insert(pair, start);
        }
        self.last = last;
        Ok(due)
    }
}
pub async fn schedule(app: &App, manual: bool) -> Result<Value> {
    if let Err(e) = app.admit_growth() {
        return if manual {
            Err(e)
        } else {
            Ok(json!({"ok":true,"started":false}))
        };
    }
    let m = app.monitor.clone();
    let started = app
        .db
        .run(move |c| {
            let cfg = config(c)?;
            if cfg["enabled"] != true {
                if manual {
                    return Err(Error::forbidden("监测已关闭"));
                }
                m.state.lock().unwrap().next = 0;
                return Ok(None);
            }
            let mut s = m.state.lock().unwrap();
            let at = now();
            if s.progress.is_some() || (!manual && s.next > at) {
                return Ok(None);
            }
            let pairs = s.due(c, &cfg, selected(c, &cfg)?, at, manual)?;
            if pairs.is_empty() && !manual {
                return Ok(None);
            }
            s.progress = Some(Progress {
                completed: 0,
                total: pairs.len(),
                manual,
            });
            drop(s);
            Ok(Some((Round(m), pairs, cfg)))
        })
        .await?;
    let Some((guard, pairs, cfg)) = started else {
        return Ok(json!({"ok":true,"started":false}));
    };
    let worker = app.clone();
    tokio::spawn(async move {
        futures_util::stream::iter(pairs)
            .for_each_concurrent(4, |(ch, name)| async {
                if let Err(e) = gateway::probe(&worker, ch, name, &cfg).await {
                    eprintln!("Probe failed: {e}");
                }
                guard.completed();
            })
            .await;
        if let Err(e) = worker
            .db
            .run(|c| crate::disk::expired_status(c, now()))
            .await
        {
            eprintln!("Monitor maintenance failed: {e}");
        }
    });
    Ok(json!({"ok":true,"started":true}))
}
fn latency(v: &Value) -> i64 {
    v["ttft_ms"]
        .as_i64()
        .filter(|n| *n > 0)
        .unwrap_or(int(&v["latency_ms"]))
}
fn grade(v: &Value) -> i64 {
    if v["ok"] != 1 {
        return 0;
    }
    if latency(v)
        > opt("MODEL_STATUS_SLOW_MS", "10000")
            .parse()
            .unwrap_or(10000)
    {
        2
    } else {
        1
    }
}
fn rank(grade: i64) -> i64 {
    match grade {
        1 => 2,
        2 => 1,
        _ => 0,
    }
}
fn bars(points: &[(i64, i64)], at: i64, hour: bool, best: bool) -> Value {
    let size = if hour { 3600 } else { 86400 };
    let period = |t: i64| (t + 28800) / size * size - 28800;
    let mut data = HashMap::<i64, i64>::new();
    for &(t, grade) in points {
        data.entry(period(t))
            .and_modify(|g| {
                if (rank(grade) > rank(*g)) == best {
                    *g = grade
                }
            })
            .or_insert(grade);
    }
    let mut out = vec![];
    for n in (0..if hour { 24 } else { 7 }).rev() {
        let slot = period(at) - n * size;
        let date = reports::date(slot);
        let grade = data.get(&slot);
        if hour {
            let mut label = format!("{:02}:00", ((slot + 28800) / 3600) % 24);
            if date != reports::date(at) {
                label = format!("{} {label}", &date[5..]);
            }
            out.push(json!({"grade":grade,"label":label,"slot":slot}));
        } else {
            out.push(json!({"date":&date[5..],"grade":grade}));
        }
    }
    Value::Array(out)
}
// Seek once per selected pair with idx_model_status_key_time. Keep the
// channel and model in the lookup key, outside the public sample payload.
fn latest_samples(c: &Connection, pairs: &[Pair], at: i64) -> Result<HashMap<Pair, Value>> {
    let selection = pairs
        .iter()
        .map(|(channel, model)| json!({"channel":channel,"model":model}))
        .collect::<Vec<_>>();
    let mut stmt = c.prepare_cached(
        "SELECT s.channel,s.model,s.checked_at,s.ok,s.ttft_ms,s.latency_ms
         FROM json_each(?) p JOIN model_status s ON s.id=(
           SELECT id FROM model_status WHERE channel=json_extract(p.value,'$.channel')
             AND model=json_extract(p.value,'$.model') AND checked_at<=?
           ORDER BY checked_at DESC,id DESC LIMIT 1)",
    )?;
    let mut data = stmt.query(params![Value::Array(selection).to_string(), at])?;
    let mut samples = HashMap::new();
    while let Some(r) = data.next_row()? {
        let pair = (r.get::<String>(0)?, r.get::<String>(1)?);
        samples.insert(
            pair,
            json!({
                "checked_at":r.get::<i64>(2)?, "ok":r.get::<i64>(3)?,
                "ttft_ms":r.get::<Option<i64>>(4)?, "latency_ms":r.get::<Option<i64>>(5)?
            }),
        );
    }
    Ok(samples)
}
fn recent_points(c: &Connection, pair: &Pair, at: i64) -> Result<Vec<(i64, i64)>> {
    let mut stmt=c.prepare_cached("SELECT checked_at,ok,ttft_ms,latency_ms FROM model_status WHERE channel=? AND model=? AND checked_at>=? AND checked_at<=?")?;
    let mut data = stmt.query(params![pair.0, pair.1, at - 7 * 86400, at])?;
    let slow = opt("MODEL_STATUS_SLOW_MS", "10000")
        .parse::<i64>()
        .unwrap_or(10000);
    let mut points = vec![];
    while let Some(r) = data.next_row()? {
        let ms = r
            .get::<Option<i64>>(2)?
            .filter(|s| *s > 0)
            .or(r.get(3)?)
            .unwrap_or_default();
        let grade = if r.get::<i64>(1)? != 1 {
            0
        } else if ms > slow {
            2
        } else {
            1
        };
        points.push((r.get(0)?, grade));
    }
    Ok(points)
}
fn latest(mut item: Value, points: &[(i64, i64)], at: i64, best: bool) -> Value {
    if item.is_null() {
        item = json!({"ok":null,"ttft_ms":null,"latency_ms":0,"checked_at":null})
    }
    item["kind"] = json!("chat");
    item["heartbeats"] = bars(points, at, true, best);
    item["bars"] = bars(points, at, false, best);
    item
}

pub fn market(app: &App, c: &Connection, cfg: &Value) -> Result<Arc<Value>> {
    read_snapshot(c, |tx| {
        market_samples(
            &app.monitor,
            tx,
            selected(tx, cfg)?,
            int(&cfg["days"]).clamp(1, 90),
            now(),
        )
    })
}
fn market_samples(
    monitor: &Monitor,
    c: &Connection,
    pairs: Vec<Pair>,
    days: i64,
    at: i64,
) -> Result<Arc<Value>> {
    let key = json!([
        at / 60,
        scalar(c, "SELECT coalesce(max(id),0) FROM model_status", [])?,
        days,
        pairs
    ])
    .to_string();
    if let Some((k, val)) = monitor.cache.lock().unwrap().as_ref()
        && *k == key
    {
        return Ok(val.clone());
    }
    let since = ((at + 28800) / 86400 + 1 - days) * 86400 - 28800;
    let mut current = latest_samples(c, &pairs, at)?;
    let mut out = json!({});
    let mut models = BTreeMap::<String, Vec<Pair>>::new();
    for pair in pairs {
        models.entry(pair.1.clone()).or_default().push(pair);
    }
    let mut stmt=c.prepare_cached("SELECT checked_at/60,max(CASE WHEN ok!=1 THEN 0 WHEN (CASE WHEN ttft_ms>0 THEN ttft_ms ELSE coalesce(latency_ms,0) END)>?1 THEN 1 ELSE 2 END)
        FROM model_status WHERE channel=?2 AND model=?3 AND checked_at>=?4 AND checked_at<=?5 GROUP BY checked_at/60")?;
    let slow = opt("MODEL_STATUS_SLOW_MS", "10000")
        .parse::<i64>()
        .unwrap_or(10000);
    for (name, members) in models {
        let mut samples = BTreeMap::<i64, usize>::new();
        let mut points = vec![];
        let mut best = Value::Null;
        for pair in members {
            let Some(r) = current.remove(&pair) else {
                continue;
            };
            points.extend(recent_points(c, &pair, at)?);
            // Compare channels within the latest observed minute. Keep the
            // winning sample's time and latency together, as in the daily rollup.
            let priority = |x: &Value| {
                let time = int(&x["checked_at"]);
                (
                    time / 60,
                    int(&x["ok"]),
                    std::cmp::Reverse(latency(x)),
                    time,
                )
            };
            if best.is_null() || priority(&r) > priority(&best) {
                best = r;
            }
            let mut data = stmt.query(params![slow, pair.0, name, since, at])?;
            while let Some(row) = data.next_row()? {
                let grade: usize = row.get(1)?;
                let entry = samples.entry(row.get(0)?).or_default();
                *entry = (*entry).max(grade);
            }
        }
        let mut result = latest(best, &points, at, true);
        result["days"] = json!(days);
        result["through"] = json!(reports::date(at));
        if !samples.is_empty() {
            let count = samples.len();
            let mut daily = BTreeMap::<String, [usize; 3]>::new();
            let mut good = 0;
            for (minute, grade) in samples {
                if grade != 0 {
                    good += 1
                }
                daily.entry(reports::date(minute * 60)).or_default()[grade] += 1;
            }
            result["availability"] = json!((10000. * good as f64 / count as f64).round() / 100.);
            result["daily"] = json!(daily);
        }
        out[&name] = result;
    }
    let shared = Arc::new(out);
    *monitor.cache.lock().unwrap() = Some((key, shared.clone()));
    Ok(shared)
}
pub fn user(app: &App, c: &Connection, u: &Value) -> Result<Value> {
    let (cfg, labels, data) = read_snapshot(c, |tx| {
        let cfg = config(tx)?;
        let mut labels = BTreeMap::<String, BTreeSet<String>>::new();
        let mut pairs = BTreeSet::new();
        for (channel, model) in board::routes(tx, u, &cfg)?
            .into_iter()
            .flat_map(|r| r.pairs)
        {
            if !included(&cfg, &model) {
                continue;
            }
            labels
                .entry(model.clone())
                .or_default()
                .insert(board::label(&channel).to_owned());
            pairs.insert((channel, model));
        }
        let data = market_samples(
            &app.monitor,
            tx,
            pairs.into_iter().collect(),
            int(&cfg["days"]).clamp(1, 90),
            now(),
        )?;
        Ok((cfg, labels, data))
    })?;
    let mut summary = json!({"ok":0,"slow":0,"fail":0,"pending":0});
    let mut items = vec![];
    for (name, channels) in labels {
        let mut r = data[&name].clone();
        annotate_interval(&mut r, &cfg, &name, now());
        r["model"] = json!(name);
        r["channels"] = json!(channels);
        let bucket = if r["ok"].is_null() || r["stale"] == true {
            "pending"
        } else {
            match grade(&r) {
                1 => "ok",
                2 => "slow",
                _ => "fail",
            }
        };
        summary[bucket] = json!(int(&summary[bucket]) + 1);
        items.push(r);
    }
    items.sort_by_key(|r| match r["ok"].as_i64() {
        Some(0) => 0,
        Some(-1) => 1,
        None => 2,
        _ => 3,
    });
    Ok(json!({"interval":cfg["interval"],"rows":items,"summary":summary}))
}
pub fn handle(app: &App, c: &Connection, cx: &Call, uid: i64, path: &[&str]) -> Result<Value> {
    match (cx.method.as_str(), path) {
        ("GET", ["categories"]) => return categories::get(c),
        ("PUT", ["categories"]) => return categories::save(c, &cx.body),
        _ => {}
    }
    let progress = app.monitor.state.lock().unwrap().progress;
    match (cx.method.as_str(), path) {
        ("GET", ["settings"]) => read_snapshot(c, |c| {
            let cfg = config(c)?;
            let list = targets(c)?
                .into_iter()
                .map(|(name, chs)| json!({"model":name,"channels":chs,"default":true}))
                .collect::<Vec<_>>();
            Ok(
                json!({"settings":cfg,"running":progress.is_some(),"progress":progress,"targets":list}),
            )
        }),
        ("PUT", ["settings"]) => {
            let value = write(c, |tx| save(tx, uid, &cx.body))?;
            app.monitor.state.lock().unwrap().next = 0;
            Ok(value)
        }
        ("GET", []) => read_snapshot(c, |c| {
            let cfg = config(c)?;
            let mut items = vec![];
            let at = now();
            let pairs = selected(c, &cfg)?;
            let mut current = latest_samples(c, &pairs, at)?;
            for pair in pairs {
                let sample = current.remove(&pair);
                let points = if sample.is_some() {
                    recent_points(c, &pair, at)?
                } else {
                    Vec::new()
                };
                let mut row = latest(sample.unwrap_or_default(), &points, at, false);
                row["channel"] = json!(pair.0);
                row["model"] = json!(pair.1);
                row["interval"] = json!(interval_for(&cfg, &pair.1));
                row["error"] = match row["ok"].as_i64() {
                    Some(0) => json!("上游请求失败"),
                    Some(-1) => json!("暂无可用账号"),
                    _ => Value::Null,
                };
                items.push(row);
            }
            Ok(
                json!({"interval":cfg["interval"],"running":progress.is_some(),"progress":progress,"rows":items}),
            )
        }),
        _ => Err(Error::missing()),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn independent_intervals_keep_manual_runs_and_restarts_from_repeating_probes() -> Result<()> {
        let c = Connection::open_in_memory()?;
        c.execute_batch(include_str!("schema.sql"))?;
        c.execute_batch(
            "INSERT INTO model_status(channel,model,ok,latency_ms,checked_at) VALUES
             ('east','fast',1,10,900),('west','fast',0,12,700),('east','normal',1,10,800);",
        )?;
        let mut state = State::default();
        let mut cfg = json!({"interval":3600,"model_intervals":{"fast":300}});
        let pairs = vec![
            ("east".to_owned(), "fast".to_owned()),
            ("west".to_owned(), "fast".to_owned()),
            ("east".to_owned(), "normal".to_owned()),
        ];
        assert_eq!(
            state.due(&c, &cfg, pairs.clone(), 1000, false)?,
            pairs[1..2]
        );
        assert_eq!(state.next, 1200);
        assert_eq!(state.due(&c, &cfg, pairs.clone(), 1200, false)?, pairs[..1]);
        assert_eq!(state.next, 1300);
        assert!(state.due(&c, &cfg, pairs.clone(), 1200, false)?.is_empty());
        assert_eq!(state.due(&c, &cfg, pairs.clone(), 1250, true)?, pairs);
        cfg["model_intervals"] = json!({"fast":7200});
        assert!(state.due(&c, &cfg, pairs.clone(), 1550, false)?.is_empty());
        assert_eq!(state.next, 4850);
        assert_eq!(state.due(&c, &cfg, pairs.clone(), 4850, false)?, pairs[2..]);
        cfg["model_intervals"] = json!({});
        assert_eq!(state.due(&c, &cfg, pairs.clone(), 4851, false)?, pairs[..2]);
        Ok(())
    }

    #[test]
    fn market_keeps_latest_minute_and_its_best_response_together() -> Result<()> {
        let c = Connection::open_in_memory()?;
        c.execute_batch(include_str!("schema.sql"))?;
        c.execute_batch(
            "INSERT INTO model_status(channel,model,ok,latency_ms,ttft_ms,checked_at) VALUES
             ('east','demo',1,10,NULL,864119),
             ('west','demo',0,20,NULL,864121),
             ('west','demo',1,50,NULL,864300),
             ('east','chat',1,18000,500,864122),
             ('west','chat',1,12000,11500,864123);",
        )?;
        let pairs = ["demo", "chat"]
            .into_iter()
            .flat_map(|model| ["east", "west"].map(|ch| (ch.to_owned(), model.to_owned())))
            .collect();
        let report = market_samples(&Monitor::default(), &c, pairs, 1, 864150)?;
        assert_eq!(report["demo"]["ok"], 0);
        assert_eq!(report["demo"]["checked_at"], 864121);
        assert_eq!(report["demo"]["availability"], 50.0);
        assert!(report["demo"].get("channel").is_none());
        assert!(report["demo"].get("model").is_none());
        assert_eq!(report["chat"]["ttft_ms"], 500);
        assert_eq!(report["chat"]["latency_ms"], 18000);
        assert_eq!(report["chat"]["checked_at"], 864122);
        Ok(())
    }

    #[test]
    fn inventory_replaces_old_account_trigger_once_without_resetting_revisions() -> Result<()> {
        let c = Connection::open_in_memory()?;
        c.execute_batch(include_str!("schema.sql"))?;
        write(&c, install_inventory)?;
        c.execute_batch(
            "INSERT INTO accounts(channel,identity,status) VALUES('local','fixture','active');
             DROP TRIGGER monitor_account_changed;
             CREATE TRIGGER monitor_account_changed AFTER UPDATE OF status ON accounts BEGIN
                 UPDATE monitor_inventory SET revision=revision+1 WHERE channel=NEW.channel;
             END;
             UPDATE accounts SET status='active';",
        )?;
        let revision = || {
            scalar(
                &c,
                "SELECT revision FROM monitor_inventory WHERE channel='local'",
                [],
            )
        };
        assert_eq!(revision()?, 2);
        write(&c, install_inventory)?;
        c.execute("UPDATE accounts SET status='active',last_check=1", [])?;
        assert_eq!(revision()?, 2);
        c.execute("UPDATE accounts SET status='cooldown',last_check=1", [])?;
        assert_eq!(revision()?, 3);
        let schema = scalar(&c, "PRAGMA schema_version", [])?;
        write(&c, install_inventory)?;
        assert_eq!(scalar(&c, "PRAGMA schema_version", [])?, schema);
        Ok(())
    }

    #[test]
    fn tracking_reads_only_published_probes_and_model_selection() -> Result<()> {
        let c = Connection::open_in_memory()?;
        c.execute_batch("CREATE TABLE settings(key TEXT PRIMARY KEY,value TEXT)")?;
        let default = edition::current().site_defaults;
        assert_eq!(tracks(&c, "m")?, default);
        let publish = |probes: Value| {
            put_setting(&c, "published_site", &json!({"features":{"probes":probes}}))
        };
        publish(json!(1))?;
        assert_eq!(tracks(&c, "m")?, default);
        publish(json!(true))?;
        assert!(tracks(&c, "m")?);
        put_setting(&c, "plaza_monitor", &json!({"models":["m"]}))?;
        assert!(tracks(&c, "m")?);
        assert!(!tracks(&c, "other")?);
        publish(json!(false))?;
        assert!(!tracks(&c, "m")?);
        c.execute(
            "UPDATE settings SET value='invalid' WHERE key='plaza_monitor'",
            [],
        )?;
        assert!(tracks(&c, "m").is_err());
        Ok(())
    }

    #[test]
    fn empty_probe_rechecks_only_its_channel_and_model() -> Result<()> {
        use crate::market::tests::{PROBE_PROVIDER, set_probe_provider};

        let c = Connection::open_in_memory()?;
        // No account inventory. Unrelated catalog and plugin records must
        // never be decoded in the sample's write transaction.
        c.execute_batch(
            r#"CREATE TABLE settings(key TEXT PRIMARY KEY,value TEXT);
               CREATE TABLE channels(name TEXT PRIMARY KEY,type TEXT,models TEXT,model_map TEXT,shared_key INTEGER);
               CREATE TABLE catalog_changes(id INTEGER PRIMARY KEY,kind TEXT,target TEXT,after_json TEXT);
               INSERT INTO channels VALUES
                   ('local','openai','["m","picture","other"]','{"picture":"gpt-image-2"}',0),
                   ('shared','openai','["m"]','{}',1),
                   ('messages','anthropic-messages','["m"]','{}',0),
                   ('google','gemini','["m"]','{}',0);
               INSERT INTO settings VALUES('magpie_packages','invalid');
               INSERT INTO catalog_changes(kind,target,after_json) VALUES('model','other','invalid');"#,
        )?;
        let eligible = |name, model| write(&c, |tx| Ok(target(tx, name, model)?.is_some()));
        assert!(eligible("local", "m")?);
        assert!(!eligible("local", "picture")?);
        assert!(!eligible("local", "absent")?);
        assert!(!eligible("missing", "m")?);
        assert!(!eligible("shared", "m")?);
        assert!(eligible("messages", "m")?);
        assert!(eligible("google", "m")?);
        c.execute(
            r#"INSERT INTO channels VALUES('plugin',?,'["m"]','{}',0)"#,
            [PROBE_PROVIDER.as_str()],
        )?;
        set_probe_provider(&c, false)?;
        assert!(!eligible("plugin", "m")?);
        set_probe_provider(&c, true)?;
        assert!(eligible("plugin", "m")?);
        let before = target(&c, "plugin", "m")?.unwrap();
        set_probe_provider(&c, false)?;
        set_probe_provider(&c, true)?;
        let resumed = target(&c, "plugin", "m")?.unwrap();
        assert_eq!(before.channel, resumed.channel);
        assert!(before != resumed);
        put_setting(
            &c,
            "disabled_channels",
            &json!(["plugin", "messages", "google"]),
        )?;
        assert!(!eligible("plugin", "m")?);
        assert!(!eligible("messages", "m")?);
        assert!(!eligible("google", "m")?);
        for (policy, expected) in [
            (Some(r#"{"disabled_channels":["local"]}"#), false),
            (Some(r#"{"published":false}"#), false),
            (Some("{}"), true),
            (None, false),
        ] {
            c.execute(
                "INSERT INTO catalog_changes(kind,target,after_json) VALUES('model','m',?)",
                [policy],
            )?;
            assert_eq!(eligible("local", "m")?, expected);
        }
        Ok(())
    }
}
