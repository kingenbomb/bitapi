//! Subscriber channel board. Only probe data can be reused between users.
use super::*;

const DAY: i64 = 86400;
pub(super) type Cache = Option<(String, Arc<BTreeMap<Pair, Stats>>)>;

pub(super) fn label(channel: &str) -> &str {
    edition::current()
        .channels
        .map_or(channel, |ext| ext.catalog_name(channel))
}

pub(super) struct Route {
    pub(super) pairs: Vec<Pair>,
    provider: String,
    selection: Option<(String, i64, String)>,
}

// Recheck the user's effective group on every read. Never infer model access
// from a historical probe, or combine a hidden channel with a visible one.
pub(super) fn routes(c: &Connection, u: &Value, cfg: &Value) -> Result<Vec<Route>> {
    if cfg["visible"] != true || cfg["enabled"] != true {
        return Ok(vec![]);
    }
    let Some(viewer) = keys::effective_group(c, u)?["id"].as_i64() else {
        return Ok(vec![]);
    };
    let configured = categories::configured(c)?;
    let mut ids = BTreeSet::from([viewer]);
    // Configured categories expose the chosen group's name. A shared model
    // or channel alone does not make that group visible to the viewer.
    if let Some(entries) = &configured {
        let requested: BTreeSet<_> = entries
            .iter()
            .flat_map(|(_, groups)| groups.iter().map(|(id, _)| *id))
            .collect();
        for g in catalog::groups(c)? {
            let id = int(&g["id"]);
            if requested.contains(&id) && keys::selectable(&g, int(&u["id"])) {
                ids.insert(id);
            }
        }
    }
    let groups = categories::eligible(c, &ids)?;
    let Some((_, allowed)) = groups.get(&viewer) else {
        return Ok(vec![]);
    };
    let rules = channels::policies(c)?;
    let mut visible = BTreeMap::<&str, Vec<&Pair>>::new();
    for pair in allowed {
        if configured.is_some() || included(cfg, &pair.1) {
            visible.entry(&pair.1).or_default().push(pair);
        }
    }
    let mut out = Vec::new();
    let mut append = |model: &str, category: Option<&str>, id: i64| {
        let (Some(routes), Some((name, selected))) = (visible.get(model), groups.get(&id)) else {
            return;
        };
        let mut aliases = BTreeMap::<&str, Vec<Pair>>::new();
        for &pair in routes {
            if selected.contains(pair) {
                aliases
                    .entry(label(&pair.0))
                    .or_default()
                    .push(pair.clone());
            }
        }
        for pairs in aliases.into_values() {
            out.push(Route {
                pairs,
                provider: text(&rules[model]["provider"]).to_owned(),
                selection: category.map(|title| (title.to_owned(), id, name.clone())),
            });
        }
    };
    if let Some(categories) = configured {
        for (category, entries) in categories {
            for (id, models) in entries {
                for model in models {
                    append(&model, Some(&category), id);
                }
            }
        }
    } else {
        for model in visible.keys() {
            append(model, None, viewer);
        }
    }
    Ok(out)
}

fn percent(n: i64, d: i64) -> Option<f64> {
    (d > 0).then(|| (n as f64 / d as f64 * 10000.).round() / 100.)
}

// The 90-minute slice uses idx_usage_user_time. Match the upstream cache
// report's denominator, excluding unmeasured reads rather than using zero.
type Reads = HashMap<(Pair, Option<i64>), (i64, i64)>;
fn reads(c: &Connection, uid: i64, at: i64, grouped: bool) -> Result<Reads> {
    let mut stmt = c.prepare_cached(
        "WITH calls AS (
            SELECT channel,model,CASE WHEN json_valid(pricing_snapshot) THEN pricing_snapshot ELSE '{}' END snap
            FROM usage_logs WHERE user_id=? AND created_at>=? AND created_at<=? AND token_source='upstream'
              AND channel IS NOT NULL AND model IS NOT NULL
         ), measured AS (
            SELECT channel,model,json_extract(snap,'$.group_id') gid,json_extract(snap,'$.cache_read_tokens') rd,json_extract(snap,'$.total_ctx') inputs
            FROM calls WHERE coalesce(json_extract(snap,'$.end_reason'),'done')='done'
         )
         SELECT channel,model,gid,sum(rd),sum(inputs) FROM measured
         WHERE inputs>0 AND rd BETWEEN 0 AND inputs GROUP BY channel,model,gid"
    )?;
    let mut data = stmt.query(params![uid, at - 5400, at])?;
    let mut out = HashMap::new();
    while let Some(row) = data.next_row()? {
        let pair: Pair = (row.get(0)?, row.get(1)?);
        let gid = if grouped { row.get(2)? } else { None };
        let value = out.entry((pair, gid)).or_insert((0, 0));
        value.0 += row.get::<i64>(3)?;
        value.1 += row.get::<i64>(4)?;
    }
    Ok(out)
}

#[derive(Default)]
pub(super) struct Stats {
    windows: [(i64, i64); 3],
    latency: (i64, i64),
    recent: Vec<Value>,
}

impl Stats {
    fn add(&mut self, other: &Self) {
        for (dst, src) in self.windows.iter_mut().zip(other.windows) {
            dst.0 += src.0;
            dst.1 += src.1;
        }
        self.latency.0 += other.latency.0;
        self.latency.1 += other.latency.1;
        self.recent.extend_from_slice(&other.recent);
    }
    fn report(mut self, channel: &str, model: &str, provider: &str) -> Value {
        // A private edition can map several internal routes to one public code.
        // Keep at most 60 actual observations, oldest to newest, for that code.
        self.recent
            .sort_by_key(|s| (int(&s["checked_at"]), int(&s["id"])));
        let mut recent = self.recent.split_off(self.recent.len().saturating_sub(60));
        let last = recent.last().cloned().unwrap_or_default();
        for point in &mut recent {
            point.as_object_mut().unwrap().remove("id");
        }
        let [(s7, n7), (s15, n15), (s30, n30)] = self.windows;
        let (ms, n) = self.latency;
        json!({
            "channel":channel,"model":model,"provider":provider,
            "ok":last["ok"],"grade":last["grade"],"checked_at":last["checked_at"],
            "latency_ms":last["latency_ms"],"recent":recent,
            "availability_7d":percent(s7,n7),"availability_15d":percent(s15,n15),
            "availability_30d":percent(s30,n30),
            "avg_latency_7d_ms":(n>0).then(||(ms as f64/n as f64).round() as i64)
        })
    }
}

fn probes(
    monitor: &Monitor,
    c: &Connection,
    pairs: BTreeSet<&Pair>,
    at: i64,
) -> Result<Arc<BTreeMap<Pair, Stats>>> {
    let key = json!([
        at / 60,
        scalar(c, "SELECT coalesce(max(id),0) FROM model_status", [])?,
        pairs
    ])
    .to_string();
    if let Some((previous, data)) = monitor.board.lock().unwrap().as_ref()
        && *previous == key
    {
        return Ok(data.clone());
    }
    // Both statements seek idx_model_status_key_time. Keep the rolling
    // denominators independent from the card's 60-observation strip.
    let mut counts = c.prepare_cached(
        "WITH points AS (
           SELECT checked_at,ok,CASE WHEN ttft_ms>0 THEN ttft_ms ELSE latency_ms END ms
           FROM model_status WHERE channel=?1 AND model=?2 AND checked_at>=?3 AND checked_at<=?4
         ) SELECT count(*) FILTER(WHERE ok=1 AND checked_at>=?5),count(*) FILTER(WHERE checked_at>=?5),
                  count(*) FILTER(WHERE ok=1 AND checked_at>=?6),count(*) FILTER(WHERE checked_at>=?6),
                  count(*) FILTER(WHERE ok=1),count(*),
                  coalesce(sum(ms) FILTER(WHERE ok=1 AND ms>0 AND checked_at>=?5),0),
                  count(*) FILTER(WHERE ok=1 AND ms>0 AND checked_at>=?5) FROM points"
    )?;
    let mut recent = c.prepare_cached(
        "SELECT id,checked_at,ok,CASE WHEN ttft_ms>0 THEN ttft_ms ELSE latency_ms END latency_ms
         FROM model_status WHERE channel=? AND model=? AND checked_at<=?
         ORDER BY checked_at DESC,id DESC LIMIT 60",
    )?;
    let mut grouped = BTreeMap::new();
    for (channel, model) in pairs {
        let mut stats = Stats::default();
        counts.query_row(
            params![
                channel,
                model,
                at - 30 * DAY,
                at,
                at - 7 * DAY,
                at - 15 * DAY
            ],
            |r| {
                for (i, window) in stats.windows.iter_mut().enumerate() {
                    window.0 += r.get::<i64>(2 * i)?;
                    window.1 += r.get::<i64>(2 * i + 1)?;
                }
                stats.latency.0 += r.get::<i64>(6)?;
                stats.latency.1 += r.get::<i64>(7)?;
                Ok(())
            },
        )?;
        let mut data = recent.query(params![channel, model, at])?;
        while let Some(r) = data.next_row()? {
            let mut point = row(&r)?;
            if int(&point["latency_ms"]) <= 0 {
                point["latency_ms"] = Value::Null;
            }
            point["grade"] = json!(grade(&point));
            stats.recent.push(point);
        }
        grouped.insert((channel.clone(), model.clone()), stats);
    }
    let data = Arc::new(grouped);
    *monitor.board.lock().unwrap() = Some((key, data.clone()));
    Ok(data)
}

pub(crate) fn user(app: &App, c: &Connection, u: &Value) -> Result<Value> {
    read_snapshot(c, |tx| {
        let cfg = config(tx)?;
        let at = now();
        let board = routes(tx, u, &cfg)?;
        let mut rows = Vec::new();
        if let Some(first) = board.first() {
            let pairs = board
                .iter()
                .flat_map(|row| row.pairs.iter())
                .filter(|pair| included(&cfg, &pair.1))
                .collect();
            let shared = probes(&app.monitor, tx, pairs, at)?;
            let cache = reads(tx, int(&u["id"]), at, first.selection.is_some())?;
            for route in board {
                let gid = route.selection.as_ref().map(|(_, id, _)| *id);
                let mut stats = Stats::default();
                let (mut reads, mut inputs) = (0, 0);
                for pair in &route.pairs {
                    if let Some(samples) = shared.get(pair) {
                        stats.add(samples);
                    }
                    if let Some((rd, total)) = cache.get(&(pair.clone(), gid)) {
                        reads += rd;
                        inputs += total;
                    }
                }
                let (channel, model) = &route.pairs[0];
                let mut item = stats.report(label(channel), model, &route.provider);
                if let Some((category, _, name)) = route.selection {
                    item["category"] = json!(category);
                    item["group"] = json!(name);
                }
                item["cache_hit_rate_90m"] = json!(percent(reads, inputs));
                annotate_interval(&mut item, &cfg, model, at);
                rows.push(item);
            }
        }
        Ok(
            json!({"enabled":cfg["enabled"],"visible":cfg["visible"],"interval":cfg["interval"],"rows":rows}),
        )
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_shared_channel_does_not_make_an_exclusive_category_public() -> Result<()> {
        let c = Connection::open_in_memory()?;
        c.execute_batch(include_str!("../schema.sql"))?;
        c.execute_batch(
            r#"INSERT INTO groups(id,name,key_access) VALUES (1,'One','public'),(2,'Two','exclusive');
               INSERT INTO channels(name,base_url,models) VALUES ('left','https://example.invalid','["common"]');
               INSERT INTO accounts(channel,identity,status,group_ids) VALUES ('left','a','active','[1,2]');
               INSERT INTO model_pricing(model_pattern) VALUES ('common');"#,
        )?;
        categories::save(
            &c,
            &json!({"version":"0","categories":[{"name":"Custom","groups":[
                {"group_id":"1","models":["common"]},{"group_id":"2","models":["common"]}
            ]}]}),
        )?;
        let cfg = json!({"visible":true,"enabled":true});
        let u = json!({"id":42,"group_id":2});
        let visible = routes(&c, &u, &cfg)?;
        assert_eq!(visible.len(), 1);
        assert_eq!(visible[0].selection.as_ref().unwrap().1, 1);
        c.execute("UPDATE groups SET key_user_ids='[42]' WHERE id=2", [])?;
        assert_eq!(routes(&c, &u, &cfg)?.len(), 2);
        c.execute("UPDATE groups SET key_user_ids='[]',status='disabled'", [])?;
        assert!(routes(&c, &u, &cfg)?.is_empty());
        Ok(())
    }

    #[test]
    fn channel_windows_and_history_do_not_mix_routes_or_count_future_probes() -> Result<()> {
        let c = Connection::open_in_memory()?;
        c.execute_batch(include_str!("../schema.sql"))?;
        let at = 42 * DAY;
        let sample = |channel: &str, ok: i64, t: i64| {
            c.execute(
                "INSERT INTO model_status(channel,model,ok,latency_ms,ttft_ms,checked_at,error)
             VALUES(?,'chat',?,500,10,?,'private')",
                params![channel, ok, t],
            )
        };
        for i in 0..60 {
            sample("a", 1, at - i)?;
        }
        sample("a", 0, at)?;
        sample("a", 1, at + 1)?;
        sample("a", 1, at - 8 * DAY)?;
        sample("a", 0, at - 16 * DAY)?;
        sample("a", 1, at - 31 * DAY)?;
        sample("b", 1, at)?;
        let pairs = ["a", "b", "c"].map(|name| (name.to_owned(), "chat".to_owned()));
        let monitor = Monitor::default();
        let load = || probes(&monitor, &c, pairs.iter().collect(), at);
        let data = load()?;
        let report = |idx: usize| {
            let mut stats = Stats::default();
            stats.add(&data[&pairs[idx]]);
            stats.report(&pairs[idx].0, "chat", "")
        };
        let a = report(0);
        assert_eq!(a["availability_7d"], 98.36);
        assert_eq!(a["availability_15d"], 98.39);
        assert_eq!(a["availability_30d"], 96.83);
        assert_eq!(a["avg_latency_7d_ms"], 10);
        assert_eq!(a["grade"], 0);
        assert_eq!(a["recent"].as_array().unwrap().len(), 60);
        assert_eq!(a["recent"][0]["checked_at"], at - 58);
        assert_eq!(a["recent"][59]["grade"], 0);
        assert!(a["recent"][59].get("id").is_none());
        assert!(!a.to_string().contains("private"));
        assert_eq!(report(1)["availability_30d"], 100.);
        assert!(report(2)["availability_7d"].is_null());
        assert!(report(2)["latency_ms"].is_null());
        assert!(Arc::ptr_eq(&data, &load()?));
        sample("b", 0, at)?;
        assert!(!Arc::ptr_eq(&data, &load()?));
        Ok(())
    }

    #[test]
    fn board_cache_reads_only_count_personal_completed_measured_requests() -> Result<()> {
        let c = Connection::open_in_memory()?;
        c.execute_batch(include_str!("../schema.sql"))?;
        c.execute_batch(r#"INSERT INTO usage_logs(user_id,channel,model,created_at,token_source,pricing_snapshot)
            VALUES (1,'a','chat',4600,'upstream','{"group_id":1,"cache_read_tokens":5,"total_ctx":10}'),
             (1,'a','chat',9999,'upstream','{"group_id":1,"cache_read_tokens":0,"total_ctx":10}'),
             (1,'a','chat',9999,'upstream','{"group_id":2,"cache_read_tokens":10,"total_ctx":10}'),
             (2,'a','chat',9999,'upstream','{"group_id":1,"cache_read_tokens":2,"total_ctx":3}'),
             (1,'a','chat',4599,'upstream','{"group_id":1,"cache_read_tokens":4,"total_ctx":4}'),
             (1,'a','chat',10001,'upstream','{"group_id":1,"cache_read_tokens":4,"total_ctx":4}'),
             (1,'a','chat',9999,'upstream','{"cache_read_tokens":80,"total_ctx":40}'),
             (1,'a','chat',9999,'upstream','{"cache_read_tokens":20,"total_ctx":40,"end_reason":"error"}'),
             (1,'b','chat',9999,'upstream','{"total_ctx":10}'),
             (1,'b','chat',9999,'estimate','{"cache_read_tokens":2,"total_ctx":10}')"#)?;
        let combined = reads(&c, 1, 10000, false)?;
        let key = |group| (("a".to_string(), "chat".to_string()), group);
        assert_eq!(combined.len(), 1);
        assert_eq!(combined[&key(None)], (15, 30));
        let grouped = reads(&c, 1, 10000, true)?;
        assert_eq!(grouped.len(), 2);
        assert_eq!(grouped[&key(Some(1))], (5, 20));
        assert_eq!(grouped[&key(Some(2))], (10, 10));
        Ok(())
    }
}
