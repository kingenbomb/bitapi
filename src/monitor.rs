use crate::storage::Connection;
use crate::{db::*, *};
use futures_util::StreamExt;
use rusqlite::params;
use std::collections::{BTreeMap, BTreeSet};
pub(crate) mod board;
mod categories;
pub(crate) mod incidents;

type Pair = (String, String);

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
    cache_last: HashMap<Pair, i64>,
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
    let flags = &site::published(c)?["features"];
    let mut v = json!({"enabled":flags["probes"],"public":flags["public_status"],"visible":true,"days":90,
        "interval":opt("MODEL_STATUS_INTERVAL","3600").parse::<i64>().unwrap_or(3600).clamp(300,86400),
        "models":null,"model_intervals":{},"model_cache_probes":{},"max_tokens":32,"prompt":"Reply with the single word: pong"});
    let s = setting(c, "plaza_monitor", Value::Null)?;
    for k in [
        "visible",
        "days",
        "models",
        "interval",
        "model_intervals",
        "model_cache_probes",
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
    channels::chat_model(ch, model) && !api_fields::has(&ch["paused_models"], model)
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
    cfg["models"].is_null() || api_fields::has(&cfg["models"], model)
}
fn interval_for(cfg: &Value, model: &str) -> i64 {
    cfg["model_intervals"][model]
        .as_i64()
        .unwrap_or_else(|| int(&cfg["interval"]))
        .clamp(300, 86400)
}
fn cache_interval(cfg: &Value, model: &str) -> Option<i64> {
    cfg["model_cache_probes"][model]["interval"].as_i64()
}
fn probe_options(cfg: &Value, model: &str, cache: bool) -> Value {
    let prompt = cache
        .then(|| cfg["model_cache_probes"][model]["prompt"].as_str())
        .flatten()
        .unwrap_or_else(|| text(&cfg["prompt"]));
    json!({"prompt":prompt,"max_tokens":cfg["max_tokens"],"cache_probe":cache})
}
pub(crate) fn cache_probe_current(c: &Connection, model: &str, options: &Value) -> Result<bool> {
    let cfg = config(c)?;
    Ok(cfg["enabled"] == true
        && included(&cfg, model)
        && cache_interval(&cfg, model).is_some()
        && probe_options(&cfg, model, true) == *options)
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
    let enabled = site::probes_enabled(c)?;
    let monitor = setting(c, "plaza_monitor", Value::Null)?;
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
            target_channel(ch) && api_fields::has(&ch["models"], model) && target_model(ch, model)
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
    let existing;
    let input = match b.get("model_cache_probes") {
        Some(input) => input,
        None => {
            existing = config(c)?;
            &existing["model_cache_probes"]
        }
    };
    let mut cache_probes = json!({});
    for (model, entry) in input
        .as_object()
        .ok_or_else(|| Error::bad("缓存检测设置格式无效"))?
    {
        if !known.contains_key(model) || !included(&spec, model) {
            if b.get("model_cache_probes").is_none() {
                continue;
            }
            return Err(Error::bad("只能为当前监测范围内的模型设置缓存检测"));
        }
        let Some(interval @ 300..=86400) = entry["interval"].as_i64() else {
            return Err(Error::bad("缓存检测间隔须为 300 到 86400 之间的整数秒"));
        };
        let mut item = json!({"interval":interval});
        if let Some(value) = entry.get("prompt") {
            let prompt = value
                .as_str()
                .ok_or_else(|| Error::bad("缓存检测提示词须为文本"))?
                .trim();
            if prompt.chars().count() > 1000 {
                return Err(Error::bad("缓存检测提示词不能超过 1000 个字符"));
            }
            if !prompt.is_empty() {
                item["prompt"] = json!(prompt);
            }
        }
        cache_probes[model] = item;
    }
    spec["model_cache_probes"] = cache_probes;
    let mut site = site::current(c)?;
    if site["features"]["probes"] != b["enabled"]
        || site["features"]["public_status"] != b["public"]
    {
        site["features"]["probes"] = b["enabled"].clone();
        site["features"]["public_status"] = b["public"].clone();
        site::publish(c, &site, uid)?;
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
        // A normal sample and a cache sample have the same public shape. Keep
        // the last paired run separately so restarts cannot replay the pair.
        let saved = if self.cache_last.is_empty()
            && pairs.iter().any(|p| cache_interval(cfg, &p.1).is_some())
        {
            let saved = setting(c, "plaza_monitor_cache_runs", json!([]))?;
            serde_json::from_value::<Vec<(Pair, i64)>>(saved)
                .map_err(|_| Error::internal())?
                .into_iter()
                .collect::<HashMap<_, _>>()
        } else {
            HashMap::new()
        };
        let mut last = HashMap::with_capacity(pairs.len());
        let mut cache_last = HashMap::new();
        let mut cache_started = false;
        let mut due = Vec::new();
        let mut next = if pairs.is_empty() {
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
            let regular_due = manual || previous.is_none_or(|t| t + interval <= at);
            let mut cache_due = false;
            if let Some(period) = cache_interval(cfg, &pair.1) {
                let prior = self
                    .cache_last
                    .get(&pair)
                    .or_else(|| saved.get(&pair))
                    .copied();
                // Start a new override at the next scheduled check, including
                // an earlier cache deadline if the regular cadence is slower.
                let deadline = prior
                    .map(|t| t + period)
                    .or_else(|| previous.map(|t| t + period.min(interval)))
                    .unwrap_or(at);
                cache_due = manual || deadline <= at;
                next = next.min(if cache_due { at + period } else { deadline });
                if cache_due {
                    cache_last.insert(pair.clone(), at);
                } else if let Some(start) = prior {
                    cache_last.insert(pair.clone(), start);
                }
                cache_started |= cache_due;
            }
            if regular_due || cache_due {
                due.push(pair.clone());
            }
            let start = previous.filter(|_| !regular_due).unwrap_or(at);
            next = next.min(start + interval);
            last.insert(pair, start);
        }
        if cache_started {
            let runs = json!(cache_last.iter().collect::<Vec<_>>());
            write(c, |tx| put_setting(tx, "plaza_monitor_cache_runs", &runs))?;
        }
        self.next = next;
        self.cache_last = cache_last;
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
            let work = pairs
                .into_iter()
                .map(|pair| {
                    let cache = s.cache_last.get(&pair) == Some(&at);
                    (pair, cache)
                })
                .collect::<Vec<_>>();
            drop(s);
            Ok(Some((Round(m), work, cfg)))
        })
        .await?;
    let Some((guard, pairs, cfg)) = started else {
        return Ok(json!({"ok":true,"started":false}));
    };
    let worker = app.clone();
    tokio::spawn(async move {
        futures_util::stream::iter(pairs)
            .for_each_concurrent(4, |((ch, name), cache)| {
                let options = probe_options(&cfg, &name, cache);
                let (app, round) = (&worker, &guard);
                async move {
                    if let Err(e) = gateway::probe(app, ch, name, &options).await {
                        eprintln!("Probe failed: {e}");
                    }
                    round.completed();
                }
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
    let size = if hour { 3600 } else { calendar::DAY };
    let period = |t: i64| calendar::slot_start(t, size);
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
        let date = calendar::date(slot);
        let grade = data.get(&slot);
        if hour {
            let mut label = format!("{:02}:00", ((slot + calendar::OFFSET) / 3600) % 24);
            if date != calendar::date(at) {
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
    let today = calendar::day_start(at);
    let since = today - (days - 1) * calendar::DAY;
    let bars_since = today - 6 * calendar::DAY;
    let mut current = latest_samples(c, &pairs, at)?;
    let mut out = json!({});
    let mut models = BTreeMap::<String, Vec<Pair>>::new();
    for pair in pairs {
        models.entry(pair.1.clone()).or_default().push(pair);
    }
    // A minute belongs to one hour and one local day. Its best visible
    // sample can serve both strips and the configured availability window.
    let mut stmt = c.prepare_cached(
        "SELECT checked_at/60,max(CASE WHEN ok!=1 THEN 0 WHEN
             (CASE WHEN ttft_ms>0 THEN ttft_ms ELSE coalesce(latency_ms,0) END)>?1 THEN 1 ELSE 2 END)
         FROM model_status WHERE channel IN (SELECT value FROM json_each(?2))
           AND model=?3 AND checked_at>=?4 AND checked_at<=?5 GROUP BY checked_at/60",
    )?;
    let slow = opt("MODEL_STATUS_SLOW_MS", "10000")
        .parse::<i64>()
        .unwrap_or(10000);
    for (name, members) in models {
        let mut channels = Vec::with_capacity(members.len());
        let mut best = Value::Null;
        for pair in members {
            let Some(r) = current.remove(&pair) else {
                continue;
            };
            channels.push(pair.0);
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
        }
        let mut points = vec![];
        let mut daily = BTreeMap::<i64, [usize; 3]>::new();
        let (mut good, mut count) = (0usize, 0usize);
        if !channels.is_empty() {
            let mut data = stmt.query(params![
                slow,
                json!(channels).to_string(),
                name,
                since.min(bars_since),
                at
            ])?;
            while let Some(row) = data.next_row()? {
                let time = row.get::<i64>(0)? * 60;
                let score: usize = row.get(1)?;
                if time >= bars_since {
                    // rank swaps the display codes for slow and healthy.
                    points.push((time, rank(score as i64)));
                }
                if time >= since {
                    count += 1;
                    good += usize::from(score != 0);
                    daily.entry(calendar::day_start(time)).or_default()[score] += 1;
                }
            }
        }
        let mut result = latest(best, &points, at, true);
        result["days"] = json!(days);
        result["through"] = json!(calendar::date(at));
        if count != 0 {
            let daily = daily
                .into_iter()
                .map(|(day, counts)| (calendar::date(day), counts))
                .collect::<BTreeMap<_, _>>();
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
    fn paired_checks_share_a_due_slot_and_keep_independent_clocks() -> Result<()> {
        let c = Connection::open_in_memory()?;
        c.execute_batch(include_str!("schema.sql"))?;
        let cfg = json!({"interval":600,"prompt":"common","max_tokens":32,
            "model_cache_probes":{"glm":{"interval":3600,"prompt":"custom"}}});
        let pair = ("nv".to_owned(), "glm".to_owned());
        let pairs = vec![pair.clone()];
        let mut state = State::default();
        for i in 0..=6 {
            let at = 1000 + 600 * i;
            assert_eq!(state.due(&c, &cfg, pairs.clone(), at, false)?, pairs);
            assert_eq!(state.cache_last[&pair] == at, i == 0 || i == 6);
            assert_eq!(state.next, at + 600);
        }
        c.execute_batch(
            "INSERT INTO model_status(channel,model,ok,latency_ms,checked_at)
            VALUES('nv','glm',1,5,5200)",
        )?;
        let mut restarted = State::default();
        assert!(
            restarted
                .due(&c, &cfg, pairs.clone(), 5300, false)?
                .is_empty()
        );
        assert_eq!(restarted.cache_last[&pair], 4600);
        let mut faster = cfg;
        faster["model_cache_probes"]["glm"]["interval"] = json!(900);
        assert_eq!(
            restarted.due(&c, &faster, pairs.clone(), 5500, false)?,
            pairs
        );
        assert_eq!(restarted.next, 5800);
        assert_eq!(restarted.cache_last[&pair], 5500);
        assert_eq!(
            restarted.due(&c, &faster, pairs.clone(), 5800, false)?,
            pairs
        );
        assert_eq!(restarted.cache_last[&pair], 5500);
        Ok(())
    }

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

    #[tokio::test]
    async fn market_keeps_visible_minutes_and_calendar_windows_separate() -> Result<()> {
        let c = match std::env::var("BITAPI_PG_TEST_URL") {
            Ok(url) => {
                let target = crate::test_postgres::test_database(&url).await;
                let c = Connection::postgres(target.as_str())?;
                crate::storage::schema::create(&c)?;
                c
            }
            Err(_) => {
                let c = Connection::open_in_memory()?;
                c.execute_batch(include_str!("schema.sql"))?;
                c
            }
        };
        // The seventh bar starts Dec 26. Midnight on Jan 1 is 1704038400.
        c.execute_batch(
            "INSERT INTO model_status(channel,model,ok,latency_ms,checked_at) VALUES
             ('east','m',1,10,1703519999),('east','m',0,5,1703520000),
             ('east','m',1,80000,1704038399),('east','m',1,80000,1704038400),
             ('west','m',1,10,1704038430),('west','m',0,5,1704038490),
             ('hidden','m',1,10,1704038490),('east','m',1,10,1704038491)",
        )?;
        let monitor = Monitor::default();
        let load = |days| {
            let pairs = ["east", "west"]
                .map(|ch| (ch.to_owned(), "m".to_owned()))
                .to_vec();
            market_samples(&monitor, &c, pairs, days, 1704038490)
        };
        let short = load(1)?;
        let long = load(8)?;
        assert_eq!(short["m"]["daily"], json!({"2024-01-01":[1,0,1]}));
        assert_eq!(short["m"]["availability"], 50.0);
        assert_eq!(long["m"]["availability"], 60.0);
        assert_eq!(short["m"]["bars"], long["m"]["bars"]);
        assert_eq!(short["m"]["bars"][0]["grade"], 0);
        assert_eq!(short["m"]["bars"][5]["grade"], 2);
        assert_eq!(short["m"]["bars"][6]["grade"], 1);
        assert_eq!(short["m"]["heartbeats"][22]["grade"], 2);
        assert_eq!(short["m"]["ok"], 0);
        Ok(())
    }

    #[test]
    fn inventory_replaces_old_account_trigger_once_without_resetting_revisions() -> Result<()> {
        let c = Connection::open_in_memory()?;
        c.execute_batch(include_str!("schema.sql"))?;
        write(&c, crate::storage::inventory::install)?;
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
        write(&c, crate::storage::inventory::install)?;
        c.execute("UPDATE accounts SET status='active',last_check=1", [])?;
        assert_eq!(revision()?, 2);
        c.execute("UPDATE accounts SET status='cooldown',last_check=1", [])?;
        assert_eq!(revision()?, 3);
        let schema = scalar(&c, "PRAGMA schema_version", [])?;
        write(&c, crate::storage::inventory::install)?;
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
