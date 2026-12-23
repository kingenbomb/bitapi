//! A single per-instance sync lock covers both the timer and the admin button.
//! Fetch and parse before acquiring the write transaction, then read the latest
//! edits, tombstones and bindings from the same database as the portal.
use super::*;
use crate::{App, gateway, opt};
use sources::Feed;
use std::time::Duration;

const PLAZA: &str = "https://xingdu.site/api/v1/model-plaza";
const REPORT: &str = "official_sync_latest";
const HOURS: &str = "official_sync_hours";

fn endpoints() -> [String; 2] {
    let offline = opt("PRICING_URL", feed::URL).is_empty();
    [
        opt("OFFICIAL_LITELLM_URL", if offline { "" } else { feed::URL }),
        opt("OFFICIAL_XINGDU_URL", if offline { "" } else { PLAZA }),
    ]
}

pub(super) fn status(c: &Connection) -> Result<Value> {
    let mut state = setting(c, REPORT, json!({}))?;
    let hours = int(&setting(c, HOURS, json!(24))?);
    let enabled = endpoints().iter().any(|x| !x.is_empty());
    state["available"] = json!(enabled);
    state["interval_hours"] = json!(hours);
    let retry = state["errors"].as_array().is_some_and(|v| !v.is_empty());
    let last = int(&state["last_at"]);
    let next = if last == 0 {
        0
    } else {
        last + 3600 * if retry { 1 } else { hours }
    };
    state["next_at"] = json!((enabled && hours > 0).then_some(next));
    Ok(state)
}

pub(super) fn schedule(c: &Connection, b: &Value) -> Result<Value> {
    let Some(hours @ (0 | 1 | 6 | 12 | 24)) = b["interval_hours"].as_i64() else {
        return Err(Error::bad("请选择关闭或每 1、6、12、24 小时更新"));
    };
    write(c, |tx| {
        put_setting(tx, HOURS, &json!(hours))?;
        status(tx)
    })
}

async fn fetch(
    app: &App,
    endpoint: &str,
    parse: fn(&Value) -> Option<Feed>,
) -> anyhow::Result<Feed> {
    let url = url::Url::parse(endpoint)?;
    anyhow::ensure!(
        url.scheme() == "https"
            || url.scheme() == "http" && matches!(url.host_str(), Some("127.0.0.1" | "[::1]"))
    );
    let res = app
        .http()
        .get(url)
        .timeout(Duration::from_secs(25))
        .send()
        .await?
        .error_for_status()?;
    let bytes = gateway::read_response_limit(res, 32 * 1024 * 1024)
        .await
        .map_err(|_| anyhow::anyhow!("read"))?;
    tokio::task::spawn_blocking(move || {
        let v: Value = serde_json::from_slice(&bytes)?;
        parse(&v).ok_or_else(|| anyhow::anyhow!("empty"))
    })
    .await?
}

fn merge(mut lite: Feed, plaza: Feed) -> Feed {
    lite.plaza = plaza.plaza;
    // Dated / legacy IDs listed by the vendor share the same tariff, including off-peak rates.
    for (alias, base) in [
        ("deepseek-v4.1-flash-1214", "deepseek-flash"),
        ("deepseek-v4.1-flash", "deepseek-flash"),
        ("deepseek-v4.1-flash-1017", "deepseek-flash"),
        ("deepseek-v4.1-flash-expires-on-0910", "deepseek-flash"),
        ("deepseek-v4-pro-0813", "deepseek-v4-pro"),
        ("claude-haiku-4.5", "claude-haiku-4-5"),
        ("claude-opus-4.5", "claude-opus-4-5"),
        ("claude-opus-4.6", "claude-opus-4-6"),
        ("claude-sonnet-4.5", "claude-sonnet-4-5"),
    ] {
        if (lite.plaza.contains(alias) || alias == "deepseek-v4.1-flash-1214")
            && let Some(mut row) = lite.prices.get(base).cloned()
        {
            row["model_pattern"] = json!(alias);
            lite.prices.entry(alias.into()).or_insert(row);
        }
    }
    for (name, row) in plaza.prices {
        if !lite.conflicts.contains(&name) {
            lite.prices.entry(name).or_insert(row);
        }
    }
    lite.conflicts.extend(plaza.conflicts);
    lite
}

// Preserve the curated source link, notes and revision if the actual schedule
// is identical. The embedded catalog omits optional nulls and zero defaults.
pub(super) fn same_tariff(a: &Value, b: &Value) -> bool {
    a["sync_source"] != "pending"
        && (a["sync_source"].is_null() || a["sync_source"] == b["sync_source"])
        && a["billing_mode"] == b["billing_mode"]
        && int(&a["long_threshold"]) == int(&b["long_threshold"])
        && PRICES.iter().all(|k| {
            if k.starts_with("long_") {
                a[*k].as_f64() == b[*k].as_f64()
            } else {
                num(&a[*k]) == num(&b[*k])
            }
        })
        && (a["price_rules"] == b["price_rules"]
            || a["price_rules"].is_null() && b["price_rules"] == json!({}))
}

fn apply(c: &Connection, uid: Option<i64>, feed: Feed, mut report: Value) -> Result<Value> {
    write(c, |tx| {
        let last = status(tx)?;
        if uid.is_none() && !due(&last) {
            return Ok(last);
        }
        report["last_at"] = json!(now());
        report["automatic"] = json!(uid.is_none());
        report["last_success"] = last["last_success"].clone();
        let (mut existing, protected) = catalog_state(tx)?;
        let book = list(tx)?;
        let (mut added, mut changed, mut updated, mut skipped) = (0, 0, 0, 0);
        let actor = uid.unwrap_or(0);
        for (name, row) in feed.prices {
            let before = existing.get(&name);
            let source = &row["sync_source"];
            // Never replace a vendor rate with a secondary quote on a partial feed.
            if protected.contains(&name)
                || source == "xingdu"
                    && before
                        .is_some_and(|p| !matches!(text(&p["sync_source"]), "xingdu" | "pending"))
            {
                skipped += 1;
                continue;
            }
            let Ok(mut next) = template(tx, &row) else {
                skipped += 1;
                continue;
            };
            next["sync_source"] = source.clone();
            if let Some(old) = before {
                if same_tariff(old, &next) {
                    continue;
                }
                // A malformed or truncated response must not silently remove advanced pricing.
                if old["sync_source"] != "pending"
                    && ((int(&old["long_threshold"]) > 0 && int(&next["long_threshold"]) == 0)
                        || [
                            "cache_read_price",
                            "cache_write_price",
                            "long_cache_read_price",
                            "long_cache_write_price",
                        ]
                        .iter()
                        .any(|k| num(&old[*k]) > 0. && row[*k].is_null())
                        || (old["price_rules"]["windows"].is_array()
                            && !next["price_rules"]["windows"].is_array()))
                {
                    skipped += 1;
                    continue;
                }
                changed += 1;
            } else {
                added += 1;
            }
            record(tx, actor, &name, before, Some(&next))?;
            for bound in book
                .rules
                .iter()
                .filter(|r| r["price_rules"]["official_model"] == name)
            {
                save_rule(tx, &materialize(tx, bound, &next)?, actor)?;
                updated += 1;
            }
            existing.insert(name, next);
        }
        if report["errors"].as_array().is_some_and(Vec::is_empty) {
            report["last_success"] = report["last_at"].clone();
        }
        if !feed.plaza.is_empty() {
            let missing: Vec<_> = feed
                .plaza
                .iter()
                .filter(|n| !existing.contains_key(*n))
                .map(|name| {
                    let reason = if protected.contains(name) {
                        "已手动删除"
                    } else if feed.conflicts.contains(name) {
                        "各组官方价不一致"
                    } else if feed.images.contains_key(name) {
                        "图片按独立 Token 计费，不能换算为固定次价"
                    } else {
                        "未提供可用的官方美元价"
                    };
                    json!({"model":name,"reason":reason,"image":feed.images.get(name)})
                })
                .collect();
            report["plaza_total"] = json!(feed.plaza.len());
            report["missing"] = json!(missing);
        }
        report["added"] = json!(added);
        report["changed"] = json!(changed);
        report["updated"] = json!(updated);
        report["protected"] = json!(skipped);
        put_setting(tx, REPORT, &report)?;
        status(tx)
    })
}

fn due(s: &Value) -> bool {
    s["next_at"].as_i64().is_some_and(|t| t <= now())
}

pub(crate) async fn run(app: &App, uid: Option<i64>) -> Result<Value> {
    let Ok(_guard) = app.official_sync.try_lock() else {
        return if uid.is_some() {
            Err(Error::conflict("官方价格正在同步，请稍后刷新"))
        } else {
            Ok(Value::Null)
        };
    };
    let [a, b] = endpoints();
    if a.is_empty() && b.is_empty() {
        return Err(Error::bad("官方价格源已关闭"));
    }
    if uid.is_none() && !app.db.run(|c| Ok(due(&status(c)?))).await? {
        return Ok(Value::Null);
    }
    let (lite, plaza) = tokio::join!(
        fetch(app, &a, sources::litellm),
        fetch(app, &b, sources::xingdu)
    );
    let mut errors = vec![];
    if !a.is_empty() && lite.is_err() {
        errors.push("LiteLLM");
    }
    if !b.is_empty() && plaza.is_err() {
        errors.push("星渡");
    }
    let failed = lite.is_err() && plaza.is_err();
    let lite = lite.unwrap_or_default();
    let plaza = plaza.unwrap_or_default();
    let report = json!({"errors":errors,"litellm":lite.prices.len(),"xingdu":plaza.prices.len()});
    let feed = merge(lite, plaza);
    let result = app.db.run(move |c| apply(c, uid, feed, report)).await?;
    if failed {
        return Err(Error::upstream("未取得有效官方价，已保留原价目表"));
    }
    Ok(result)
}

pub(crate) async fn worker(app: App) {
    if endpoints().iter().all(String::is_empty) {
        return;
    }
    let mut tick = tokio::time::interval(Duration::from_secs(60));
    tick.set_missed_tick_behavior(tokio::time::MissedTickBehavior::Skip);
    loop {
        tick.tick().await;
        if !app.pending()
            && let Err(e) = run(&app, None).await
        {
            eprintln!("Official pricing sync failed: {e}");
        }
    }
}
