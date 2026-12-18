use crate::storage::Connection;
use crate::{db::*, *};
use futures_util::StreamExt;
use rusqlite::params;
use std::collections::{BTreeMap, BTreeSet};
pub(crate) mod incidents;

type Pair = (String, String);
#[derive(Default)]
pub(crate) struct Monitor {
    state: Mutex<State>,
    pub cache: Mutex<Option<(String, Arc<Value>)>>,
}
#[derive(Default)]
struct State {
    running: bool,
    next: i64,
}
struct Round(Arc<Monitor>);
impl Drop for Round {
    fn drop(&mut self) {
        self.0.state.lock().unwrap().running = false;
    }
}
pub fn config(c: &Connection) -> Result<Value> {
    let flags = &portal::site(c)?["features"];
    let mut v = json!({"enabled":flags["probes"],"public":flags["public_status"],"visible":true,"days":90,
        "interval":opt("MODEL_STATUS_INTERVAL","3600").parse::<i64>().unwrap_or(3600).clamp(300,86400),
        "models":null,"max_tokens":32,"prompt":"Reply with the single word: pong"});
    let s = setting(c, "plaza_monitor", Value::Null)?;
    for k in [
        "visible",
        "days",
        "models",
        "interval",
        "max_tokens",
        "prompt",
    ] {
        if let Some(x) = s.get(k) {
            v[k] = x.clone()
        }
    }
    Ok(v)
}
fn targets(c: &Connection) -> Result<BTreeMap<String, Vec<String>>> {
    let mut options = BTreeMap::<String, Vec<String>>::new();
    for ch in channels::load(c)? {
        if ch["disabled"] != false || ch["kind"] != "chat" || int(&ch["shared_key"]) != 0 {
            continue;
        }
        for m in ch["models"]
            .as_array()
            .into_iter()
            .flatten()
            .filter_map(Value::as_str)
        {
            if channels::chat_model(&ch, m) && !channels::has(&ch["paused_models"], m) {
                options
                    .entry(m.to_owned())
                    .or_default()
                    .push(text(&ch["name"]).to_owned());
            }
        }
    }
    Ok(options)
}
fn selected(c: &Connection, cfg: &Value) -> Result<Vec<Pair>> {
    let mut pairs = vec![];
    for (model, items) in targets(c)? {
        if cfg["models"].is_null() || channels::has(&cfg["models"], &model) {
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
    if !b["models"].is_null() {
        let models = b["models"]
            .as_array()
            .filter(|a| (1..=1000).contains(&a.len()))
            .ok_or_else(|| Error::bad("请选择监测模型"))?;
        let known = targets(c)?;
        if models.iter().any(|v| !known.contains_key(text(v))) {
            return Err(Error::bad("所选模型已不可用，请重新选择"));
        }
        spec["models"] = json!(models.iter().map(text).collect::<BTreeSet<_>>());
    }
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
pub async fn schedule(app: &App, manual: bool) -> Result<Value> {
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
            if s.running || (!manual && s.next > now()) {
                return Ok(None);
            }
            let pairs = selected(c, &cfg)?;
            s.next = now() + int(&cfg["interval"]).max(300);
            s.running = true;
            drop(s);
            Ok(Some((Round(m), pairs, cfg)))
        })
        .await?;
    let Some((guard, pairs, cfg)) = started else {
        return Ok(json!({"ok":true,"started":false}));
    };
    let worker = app.clone();
    tokio::spawn(async move {
        let _guard = guard;
        futures_util::stream::iter(pairs)
            .for_each_concurrent(4, |(ch, name)| async {
                if let Err(e) = gateway::probe(&worker, ch, name, &cfg).await {
                    eprintln!("Probe failed: {e}");
                }
            })
            .await;
        if let Err(e) = worker
            .db
            .run(|c| {
                c.execute(
                    "DELETE FROM model_status WHERE checked_at<?",
                    [now() - 90 * 86400],
                )?;
                Ok(())
            })
            .await
        {
            eprintln!("Monitor maintenance failed: {e}");
        }
    });
    Ok(json!({"ok":true,"started":true}))
}
fn grade(v: &Value) -> i64 {
    if v["ok"] != 1 {
        return 0;
    }
    let latency = v["ttft_ms"]
        .as_i64()
        .filter(|n| *n > 0)
        .unwrap_or(int(&v["latency_ms"]));
    if latency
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
struct Sample {
    latest: Value,
    points: Vec<(i64, i64)>,
}
fn read(c: &Connection, pair: &Pair, at: i64) -> Result<Sample> {
    let latest = one(
        c,
        "SELECT ok,latency_ms,ttft_ms,checked_at FROM model_status WHERE channel=? AND model=? ORDER BY checked_at DESC,id DESC LIMIT 1",
        params![pair.0, pair.1],
    )?;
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
    Ok(Sample { latest, points })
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
    let at = now();
    let days = int(&cfg["days"]).clamp(1, 90);
    let pairs = selected(c, cfg)?;
    let key = json!([
        at / 60,
        scalar(c, "SELECT coalesce(max(id),0) FROM model_status", [])?,
        days,
        pairs
    ])
    .to_string();
    if let Some((k, val)) = app.monitor.cache.lock().unwrap().as_ref()
        && *k == key
    {
        return Ok(val.clone());
    }
    let since = ((at + 28800) / 86400 + 1 - days) * 86400 - 28800;
    let mut out = json!({});
    let mut models = BTreeMap::<String, Vec<Pair>>::new();
    for pair in pairs {
        models.entry(pair.1.clone()).or_default().push(pair);
    }
    let mut stmt=c.prepare_cached("SELECT checked_at/60,max(CASE WHEN ok!=1 THEN 0 WHEN coalesce(nullif(ttft_ms,0),latency_ms,0)>?1 THEN 1 ELSE 2 END)
        FROM model_status WHERE channel=?2 AND model=?3 AND checked_at>=?4 AND checked_at<=?5 GROUP BY checked_at/60")?;
    let slow = opt("MODEL_STATUS_SLOW_MS", "10000")
        .parse::<i64>()
        .unwrap_or(10000);
    for (name, members) in models {
        let mut samples = BTreeMap::<i64, usize>::new();
        let mut points = vec![];
        let mut best = Value::Null;
        let mut checked = None;
        for pair in members {
            let sample = read(c, &pair, at)?;
            points.extend(sample.points);
            let r = sample.latest;
            if r.is_null() {
                continue;
            }
            checked = checked.max(r["checked_at"].as_i64());
            let priority = |x: &Value| (int(&x["ok"]), std::cmp::Reverse(int(&x["latency_ms"])));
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
        result["checked_at"] = json!(checked);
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
    *app.monitor.cache.lock().unwrap() = Some((key, shared.clone()));
    Ok(shared)
}
pub fn user(app: &App, c: &Connection, u: &Value) -> Result<Value> {
    let cfg = config(c)?;
    let labels = targets(c)?;
    let g = group(c, u)?;
    let access = pool::ModelAccess::load(c, &channels::load(c)?)?;
    let data = market(app, c, &cfg)?;
    let mut summary = json!({"ok":0,"slow":0,"fail":0,"pending":0});
    let mut items = vec![];
    for (name, mut channels) in labels {
        channels.retain(|ch| access.allows(&g, ch, &name));
        if channels.is_empty()
            || data[&name].is_null()
            || !keys::matches_name(&g["supported_models"], &name)
        {
            continue;
        }
        let mut r = data[&name].clone();
        r["model"] = json!(name);
        r["channels"] = json!(channels);
        let bucket = if r["ok"].is_null() {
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
    let cfg = config(c)?;
    let running = app.monitor.state.lock().unwrap().running;
    match (cx.method.as_str(), path) {
        ("GET", ["settings"]) => {
            let list = targets(c)?
                .into_iter()
                .map(|(name, chs)| json!({"model":name,"channels":chs,"default":true}))
                .collect::<Vec<_>>();
            Ok(json!({"settings":cfg,"running":running,"targets":list}))
        }
        ("PUT", ["settings"]) => {
            let value = write(c, |tx| save(tx, uid, &cx.body))?;
            app.monitor.state.lock().unwrap().next = 0;
            Ok(value)
        }
        ("GET", []) => {
            let mut items = vec![];
            let at = now();
            for pair in selected(c, &cfg)? {
                let s = read(c, &pair, at)?;
                let mut row = latest(s.latest, &s.points, at, false);
                row["channel"] = json!(pair.0);
                row["model"] = json!(pair.1);
                row["error"] = match row["ok"].as_i64() {
                    Some(0) => json!("上游请求失败"),
                    Some(-1) => json!("暂无可用账号"),
                    _ => Value::Null,
                };
                items.push(row);
            }
            Ok(json!({"interval":cfg["interval"],"running":running,"rows":items}))
        }
        _ => Err(Error::missing()),
    }
}
