//! Optional single-worker LiteLLM fallback. Replace the in-memory snapshot
//! only after a complete catalog has parsed and the cache has been persisted.
use super::*;
use crate::{App, opt, outbound};
use std::{
    collections::HashMap,
    io::Write,
    path::{Path, PathBuf},
    sync::RwLock,
    time::Duration,
};
pub(super) const URL: &str =
    "https://raw.githubusercontent.com/BerriAI/litellm/main/model_prices_and_context_window.json";
const LIMIT: usize = 32 * 1024 * 1024;

#[derive(Default)]
struct Feed {
    entries: HashMap<String, Value>,
    source: &'static str,
    at: i64,
}
static TABLE: LazyLock<RwLock<Feed>> = LazyLock::new(Default::default);
pub(super) fn lookup(name: &str) -> Value {
    TABLE
        .read()
        .ok()
        .and_then(|t| t.entries.get(name).cloned())
        .unwrap_or(Value::Null)
}
pub(super) fn status(n: usize) -> Value {
    let t = TABLE.read().unwrap_or_else(|e| e.into_inner());
    json!({"source":if t.entries.is_empty(){"builtin".to_owned()}else{format!("builtin+{}",t.source)},
        "entries":n+t.entries.len(),"builtin_entries":n,"litellm_entries":t.entries.len(),"loaded_at":(t.at>0).then_some(t.at)})
}

fn price(name: &str, row: &Value) -> Option<Value> {
    let id = name.strip_prefix("openai/").unwrap_or(name);
    if crate::channels::openai_image(id) {
        let mut rule = official::sources::image_row(id, row)?;
        rule["model_pattern"] = json!(name);
        rule["source"] = json!("litellm");
        return Some(rule);
    }
    if name == "sample_spec"
        || !row.is_object()
        || (row["input_cost_per_token"].is_null() && row["output_cost_per_token"].is_null())
    {
        return None;
    }
    let number = |key: &str| {
        let v = &row[key];
        if v.is_null() {
            return Some(0.);
        }
        v.as_f64()
            .or_else(|| text(v).parse().ok())
            .filter(|n| n.is_finite() && *n >= 0.)
    };
    let mut rule = json!({"model_pattern":name,"billing_mode":"token","source":"litellm","per_request_price":0.0,
        "long_threshold":int(&row["long_context_input_token_threshold"]).max(0),"price_rules":{}});
    for (column, raw) in [
        ("input_price", "input_cost_per_token"),
        ("output_price", "output_cost_per_token"),
        ("cache_read_price", "cache_read_input_token_cost"),
        ("cache_write_price", "cache_creation_input_token_cost"),
    ] {
        let amount = number(raw)? * 1_000_000.;
        if !amount.is_finite() {
            return None;
        }
        rule[column] = json!(amount);
        let direction = column.trim_end_matches("_price");
        let multiplier = number(&format!("long_context_{direction}_cost_multiplier"))?;
        let extended = amount * multiplier;
        if !extended.is_finite() {
            return None;
        }
        rule[format!("long_{column}")] =
            json!((multiplier > 0. && !row[raw].is_null()).then_some(extended));
    }
    Some(rule)
}
fn parse(raw: &[u8], source: &'static str) -> anyhow::Result<Feed> {
    anyhow::ensure!(raw.len() <= LIMIT);
    let entries: HashMap<_, _> = serde_json::from_slice::<HashMap<String, Value>>(raw)?
        .into_iter()
        .filter_map(|(name, v)| price(&name, &v).map(|p| (name, p)))
        .collect();
    anyhow::ensure!(!entries.is_empty());
    Ok(Feed {
        entries,
        at: now(),
        source,
    })
}
fn install(t: Feed) {
    let previous = std::mem::replace(&mut *TABLE.write().unwrap_or_else(|e| e.into_inner()), t);
    drop(previous)
}
fn directory(path: &Path) -> &Path {
    path.parent()
        .filter(|p| !p.as_os_str().is_empty())
        .unwrap_or(Path::new("."))
}

// Exclusive creation keeps concurrent writers separate. A second slot allows
// recovery after a crash without accumulating a new orphan on every restart.
fn slots(path: &Path) -> [String; 2] {
    let digest = hex::encode(Sha256::digest(
        path.file_name().unwrap_or_default().as_encoded_bytes(),
    ));
    [0, 1].map(|n| format!(".bitapi-pricing-{}-{n}.partial", &digest[..24]))
}

fn expire_stages(path: &Path) {
    for name in slots(path) {
        let file = directory(path).join(name);
        if let Ok(meta) = file.symlink_metadata()
            && meta.is_file()
            && let Ok(time) = meta.modified()
            && time
                .elapsed()
                .is_ok_and(|age| age >= Duration::from_secs(86400))
        {
            let _ = std::fs::remove_file(file);
        }
    }
}

fn stage(path: &Path) -> std::io::Result<tempfile::NamedTempFile> {
    let create = |name: &str| {
        tempfile::Builder::new()
            .prefix(name)
            .rand_bytes(0)
            .tempfile_in(directory(path))
    };
    let [first, second] = slots(path);
    match create(&first) {
        Err(e) if e.kind() == std::io::ErrorKind::AlreadyExists => create(&second),
        result => result,
    }
}

fn save(path: &Path, raw: &[u8]) -> anyhow::Result<()> {
    let t = parse(raw, "remote")?;
    let parent = directory(path);
    std::fs::create_dir_all(parent)?;
    expire_stages(path);
    anyhow::ensure!(crate::disk::has_space(parent, raw.len() as u64));
    let mut tmp = stage(path)?;
    tmp.write_all(raw)?;
    tmp.as_file().sync_all()?;
    tmp.persist(path)?;
    install(t);
    Ok(())
}
async fn fetch(app: &App, url: &str, path: PathBuf) -> anyhow::Result<()> {
    let u = url::Url::parse(url)?;
    anyhow::ensure!(
        u.scheme() == "https"
            || u.scheme() == "http" && matches!(u.host_str(), Some("127.0.0.1" | "[::1]"))
    );
    let res = app
        .client
        .get(u)
        .timeout(Duration::from_secs(20))
        .send()
        .await?
        .error_for_status()?;
    let bytes = outbound::read_response(res)
        .await
        .map_err(|_| anyhow::anyhow!("catalog read failed"))?;
    tokio::task::spawn_blocking(move || save(&path, &bytes)).await?
}
impl App {
    pub async fn pricing_worker(self) {
        let path = PathBuf::from(opt(
            "PRICING_PATH",
            &self
                .cfg
                .path
                .with_file_name("litellm_pricing.json")
                .to_string_lossy(),
        ));
        let url = opt("PRICING_URL", URL);
        let seconds = opt("PRICING_REFRESH", "86400")
            .parse::<u64>()
            .unwrap_or(86400);
        let file = path.clone();
        let local = tokio::task::spawn_blocking(move || {
            expire_stages(&file);
            if std::fs::metadata(&file).ok()?.len() > LIMIT as u64 {
                return None;
            }
            let t = parse(&std::fs::read(file).ok()?, "file").ok()?;
            install(t);
            Some(())
        })
        .await
        .ok()
        .flatten()
        .is_some();
        if url.is_empty() {
            return;
        }
        let mut wait = local;
        loop {
            if wait {
                if seconds == 0 {
                    return;
                }
                tokio::time::sleep(Duration::from_secs(seconds)).await;
            }
            if fetch(&self, &url, path.clone()).await.is_err() {
                eprintln!("Pricing refresh failed, keeping previous catalog");
            }
            wait = true;
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn interrupted_refreshes_are_bounded_and_expire_only_their_own_stages() {
        let d = tempfile::tempdir().unwrap();
        let path = d.path().join("prices.json");
        let sibling = d.path().join("other.json");
        let stale = std::time::SystemTime::now() - Duration::from_secs(86401);
        let old = stage(&path).unwrap().into_temp_path().keep().unwrap();
        let other = stage(&sibling).unwrap().into_temp_path().keep().unwrap();
        let fresh = stage(&path).unwrap();
        std::fs::write(&path, b"previous").unwrap();
        for file in [&old, &other, &path] {
            std::fs::File::options()
                .write(true)
                .open(file)
                .unwrap()
                .set_modified(stale)
                .unwrap();
        }
        assert_eq!(
            stage(&path).unwrap_err().kind(),
            std::io::ErrorKind::AlreadyExists
        );
        expire_stages(&path);
        assert!(!old.exists());
        assert!(other.exists() && fresh.path().exists());
        assert_eq!(std::fs::read(&path).unwrap(), b"previous");
        assert_eq!(stage(&path).unwrap().path(), old);
    }

    #[test]
    fn fallback_is_per_million_and_uses_long_context_threshold() {
        let input = json!({"image":{"per_image":2},"bad":{"input_cost_per_token":-1},"sample_spec":{"input_cost_per_token":1},
        "fixture":{"input_cost_per_token":0.000001,"output_cost_per_token":0.000002,"cache_read_input_token_cost":0.0000005,"long_context_input_token_threshold":100,"long_context_input_cost_multiplier":3}});
        let t = parse(input.to_string().as_bytes(), "file").unwrap();
        assert_eq!(t.entries.len(), 1);
        let rule = &t.entries["fixture"];
        assert_eq!(rule["input_price"], 1.0);
        assert_eq!(rule["long_input_price"], 3.0);
        assert_eq!(rule["cache_read_price"], 0.5);
        assert!(rule["long_output_price"].is_null());
        let d = tempfile::tempdir().unwrap();
        let path = d.path().join("catalog.json");
        std::fs::write(&path, b"previous").unwrap();
        assert!(save(&path, b"{}").is_err());
        assert_eq!(std::fs::read(&path).unwrap(), b"previous");
    }
}
