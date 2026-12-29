//! Normalize only comparable, standard USD rates. No group prices or routing data.
use super::*;

#[derive(Default)]
pub(super) struct Feed {
    pub prices: Catalog,
    pub plaza: BTreeSet<String>,
    pub conflicts: BTreeSet<String>,
}

impl Feed {
    fn insert(&mut self, name: &str, row: Value) {
        if self.conflicts.contains(name) {
            return;
        }
        if let Some(old) = self.prices.get(name) {
            if !sync::same_tariff(old, &row) {
                self.prices.remove(name);
                self.conflicts.insert(name.into());
            } else if old["cache_write_price"].is_null() && !row["cache_write_price"].is_null() {
                // Some adapters publish both a bare ID and a prefixed entry,
                // specifying a zero cache write cost only on one of them.
                self.prices.insert(name.into(), row);
            }
        } else {
            self.prices.insert(name.into(), row);
        }
    }
}

const COST: [&str; 4] = [
    "input_cost_per_token",
    "output_cost_per_token",
    "cache_read_input_token_cost",
    "cache_creation_input_token_cost",
];

// API responses are per token. Round conversion noise away at the precision shown in the editor.
fn million(v: &Value) -> Option<f64> {
    let n = v.as_f64()?;
    let price = (n * 1e16).round() / 1e10;
    (price.is_finite() && n >= 0. && (n == 0. || price > 0.)).then_some(price)
}

fn rates(row: &mut Value, source: &Value, fields: &[&str], suffix: &str, long: bool) -> Option<()> {
    for (i, field) in fields.iter().enumerate() {
        let v = &source[format!("{field}{suffix}")];
        if i >= 2 && v.is_null() {
            continue;
        }
        let rate = million(v)?;
        if i < 2 && rate <= 0. {
            return None;
        }
        let key = if long {
            format!("long_{}", PRICES[i])
        } else {
            PRICES[i].to_string()
        };
        row[key] = json!(rate);
    }
    Some(())
}

// Only strip an adapter namespace for that vendor's own models. A reseller's
// price for a third-party model must not become the vendor's direct price.
fn provider(adapter: &str, name: &str) -> Option<&'static str> {
    Some(match adapter {
        "openai" => "OpenAI",
        "anthropic" => "Anthropic",
        "gemini" => "Google",
        "xai" => "xAI",
        "moonshot" => "Moonshot AI",
        "deepseek" => "DeepSeek",
        "zai" => "Z.ai",
        "minimax" => "MiniMax",
        "mistral"
            if !["zai-", "glm-", "deepseek-"]
                .iter()
                .any(|x| name.starts_with(x)) =>
        {
            "Mistral AI"
        }
        "qwencloud" if name.starts_with("qwen") || name.starts_with("qwq") => "Alibaba Cloud",
        "tencent" if name.starts_with("hy") => "Tencent",
        "meta" => "Meta",
        "sarvam" => "Sarvam AI",
        "cohere_chat" => "Cohere",
        "ai21" => "AI21",
        _ => return None,
    })
}

// A provider tag alone does not make a reseller's quote a vendor price.
pub(super) fn vendor_source(vendor: &str, source: &str) -> bool {
    let domains: &[&str] = match vendor {
        "OpenAI" => &["openai.com"],
        "Anthropic" => &["anthropic.com", "claude.com"],
        "Google" => &["ai.google.dev", "cloud.google.com"],
        "xAI" => &["x.ai"],
        "Moonshot AI" => &["moonshot.ai", "kimi.ai"],
        "DeepSeek" => &["deepseek.com"],
        "Z.ai" => &["z.ai"],
        "MiniMax" => &["minimax.io"],
        "Mistral AI" => &["mistral.ai"],
        "Alibaba Cloud" => &["qwencloud.com", "alibabacloud.com"],
        "Tencent" => &["tencentcloud.com"],
        "Meta" => &["developer.meta.com", "meta.ai"],
        "Sarvam AI" => &["sarvam.ai"],
        "Cohere" => &["cohere.com"],
        "AI21" => &["ai21.com"],
        _ => return false,
    };
    url::Url::parse(source).is_ok_and(|u| {
        u.scheme() == "https"
            && u.username().is_empty()
            && u.password().is_none()
            && u.domain().is_some_and(|h| {
                domains
                    .iter()
                    .any(|d| h == *d || h.strip_suffix(d).is_some_and(|s| s.ends_with('.')))
            })
    })
}

fn lite_row(name: &str, vendor: &str, v: &Value) -> Option<Value> {
    let url = text(&v["source"]);
    if !vendor_source(vendor, url) || (!v["currency"].is_null() && v["currency"] != "USD") {
        return None;
    }
    let mut row = json!({"model_pattern":name,"billing_mode":"token","provider":vendor,
        "notes":"标准 Token 价","source_url":url,"long_threshold":0,"sync_source":"litellm"});
    rates(&mut row, v, &COST, "", false)?;
    if vendor == "Moonshot AI"
        && name == "kimi-k3.2-flash"
        && let Some(hour) = v.get("cache_creation_input_token_cost_above_1hr")
    {
        row["price_rules"]["cache_write_1h_price"] = json!(million(hour)?);
    }
    let mut suffixes = BTreeSet::new();
    for key in v.as_object()?.keys() {
        for field in COST {
            if let Some(s) = key.strip_prefix(field)
                && s.starts_with("_above_")
                && s.ends_with("k_tokens")
                && !s.contains("hr_")
            {
                suffixes.insert(s);
            }
        }
    }
    if !suffixes.is_empty() {
        if suffixes.len() != 1 {
            return None;
        }
        let suffix = suffixes.first()?;
        let limit = suffix
            .strip_prefix("_above_")?
            .strip_suffix("k_tokens")?
            .parse::<u32>()
            .ok()?
            .checked_mul(1000)?;
        if limit == 0 {
            return None;
        }
        row["long_threshold"] = json!(limit);
        rates(&mut row, v, &COST, suffix, true)?;
    }
    if !v["off_peak_pricing"].is_null() {
        let off = &v["off_peak_pricing"];
        // The existing billing calendar represents this Beijing workday schedule exactly.
        if vendor != "DeepSeek"
            || off["windows"]
                != json!([
            {"hours_utc":["00:00-01:00","04:00-06:00","10:00-00:00"],"weekdays":[1,2,3,4,5]},
            {"hours_utc":"00:00-00:00","weekdays":[6,7]}])
        {
            return None;
        }
        let ratio = num(&row["input_price"]) / million(&off[COST[0]])?;
        if !ratio.is_finite() || ratio < 1. {
            return None;
        }
        for i in 0..3 {
            let n = million(&off[COST[i]])?;
            if (num(&row[PRICES[i]]) - n * ratio).abs() > 1e-9 {
                return None;
            }
            row[PRICES[i]] = json!(n);
        }
        row["cache_write_price"] = row["input_price"].clone();
        row["notes"] = json!("闲时基价，缓存写按未命中输入计");
        let ratio = if ratio == 2. { json!(2) } else { json!(ratio) };
        row["price_rules"] = json!({"windows":[
            {"start":"09:00","end":"12:00","multiplier":ratio,"calendar":"cn_weekday"},
            {"start":"14:00","end":"18:00","multiplier":ratio,"calendar":"cn_weekday"}]});
    }
    Some(row)
}

// These plaza names are response modes, family names or reseller variants,
// not individually priced API models.
fn excluded(name: &str) -> bool {
    matches!(
        name,
        "quick-fast"
            | "quick-balanced"
            | "quick-smart"
            | "gpt-image-1k-th"
            | "gpt-image-2.5"
            | "gpt-image-2.6"
    )
}

pub(in crate::pricing) fn image_row(name: &str, v: &Value) -> Option<Value> {
    if v["litellm_provider"] != "openai"
        || v["mode"] != "image_generation"
        || !crate::channels::openai_image(name)
        || !vendor_source("OpenAI", text(&v["source"]))
        || (!v["currency"].is_null() && v["currency"] != "USD")
    {
        return None;
    }
    // Never substitute the text rate, per-image quotes or Batch discounts.
    let price = |key: &str| million(&v[key]).filter(|n| *n > 0.);
    Some(json!({
        "model_pattern": name, "provider":"OpenAI", "billing_mode":"token",
        "source_url":format!("https://developers.openai.com/api/docs/models/{name}"),
        "sync_source":"litellm", "long_threshold":0, "notes":"标准图片 Token 价",
        "input_price":price("input_cost_per_token")?,
        "cache_read_price":price("cache_read_input_token_cost")?,
        "output_price":price("output_cost_per_image_token")?,
        "cache_write_price":0,
        "price_rules":{"image_tokens":{
            "input_price":price("input_cost_per_image_token")?,
            "cache_read_price":price("cache_read_input_image_token_cost")?
        }}
    }))
}

pub(super) fn litellm(data: &Value) -> Option<Feed> {
    let mut feed = Feed::default();
    for (key, v) in data.as_object()? {
        let adapter = text(&v["litellm_provider"]);
        let name = key
            .strip_prefix(adapter)
            .and_then(|s| s.strip_prefix('/'))
            .unwrap_or(key);
        if name.contains('/') || name.starts_with("ft:") || !crate::channels::valid_model(name) {
            continue;
        }
        if excluded(name) {
            continue;
        }
        if name.starts_with("gpt-image-") {
            if let Some(row) = image_row(name, v) {
                feed.insert(name, row);
            }
            continue;
        }
        if v["mode"] == "chat"
            && let Some(vendor) = provider(adapter, name)
            && let Some(row) = lite_row(name, vendor, v)
        {
            feed.insert(name, row);
        }
    }
    (!feed.prices.is_empty()).then_some(feed)
}

// Use the plaza only as a model inventory. Its reference and group rates never enter the catalog.
pub(super) fn xingdu(data: &Value) -> Option<Feed> {
    let mut feed = Feed::default();
    for group in data["data"]["groups"].as_array()? {
        for m in group["models"].as_array()? {
            let name = text(&m["name"]);
            if !crate::channels::valid_model(name) {
                continue;
            }
            feed.plaza.insert(name.to_owned());
        }
    }
    (!feed.plaza.is_empty()).then_some(feed)
}
