use super::*;

fn parse(raw: &str, rules: &HashMap<String, String>) -> Result<Value> {
    let values = |field: &str| {
        raw.lines()
            .filter_map(|line| {
                let (k, v) = line.trim().split_once(':')?;
                k.eq_ignore_ascii_case(field)
                    .then(|| v.trim().to_ascii_lowercase())
            })
            .collect::<Vec<_>>()
    };
    let safety = values("safety");
    let cats = values("categories");
    if safety.len() != 1
        || cats.len() != 1
        || cats[0].is_empty()
        || !matches!(safety[0].as_str(), "safe" | "controversial" | "unsafe")
    {
        return Err(Error::upstream("审计响应格式无效"));
    }
    let keys = cats[0]
        .split(',')
        .map(|label| {
            label
                .replace('&', " and ")
                .split(|c: char| !c.is_ascii_alphanumeric())
                .filter(|x| !x.is_empty())
                .collect::<Vec<_>>()
                .join("_")
        })
        .filter(|k| !matches!(k.as_str(), "none" | "n_a" | ""))
        .collect::<Vec<_>>();
    let unknown = keys.iter().any(|k| !rules.contains_key(k));
    let mut seen = std::collections::HashSet::new();
    let matched = keys
        .iter()
        .filter(|k| rules.get(*k).is_some_and(|a| a != "allow") && seen.insert(*k))
        .collect::<Vec<_>>();
    let unsafe_content = safety[0] == "unsafe";
    let (decision, risk) =
        if safety[0] == "safe" || (!keys.is_empty() && matched.is_empty() && !unknown) {
            ("pass", "low")
        } else if (unsafe_content && (keys.is_empty() || unknown))
            || matched.iter().any(|k| {
                rules[*k] == "block"
                    && (unsafe_content
                        || matches!(k.as_str(), "jailbreak" | "pii" | "suicide_and_self_harm"))
            })
        {
            ("critical", "critical")
        } else {
            ("flag", if unsafe_content { "high" } else { "medium" })
        };
    Ok(
        json!({"decision":decision,"risk":risk,"safety":safety[0],"categories":matched,"unknown":unknown,
        "score":if unsafe_content{1.}else if safety[0]=="safe"{0.}else{0.5}}),
    )
}
async fn classify(app: &App, n: &Node, prompt: &str, cfg: &Policy) -> Result<Value> {
    let path = if n.base_url.ends_with("/v1") {
        "/chat/completions"
    } else {
        "/v1/chat/completions"
    };
    let url =
        Url::parse(&format!("{}{path}", n.base_url)).map_err(|_| Error::bad("节点地址无效"))?;
    let client = channels::public_client(&url).await?;
    let token = n.secret(app)?;
    let mut best = Value::Null;
    let mut level = 0;
    let mut chunks = 0;
    let mut chars = prompt.chars().peekable();
    while chars.peek().is_some() {
        let part = chars.by_ref().take(n.limit).collect::<String>();
        let mut req=client.post(url.clone()).timeout(Duration::from_millis(n.timeout)).json(&json!({
            "model":n.model,"messages":[{"role":"user","content":part}],"temperature":0,"max_tokens":64,"seed":42}));
        if !token.is_empty() {
            req = req.bearer_auth(&token)
        }
        let invalid = || Error::upstream("审计节点不可用");
        let mut res = req
            .send()
            .await
            .and_then(|r| r.error_for_status())
            .map_err(|_| invalid())?;
        let mut buf = vec![];
        while let Some(bytes) = res.chunk().await.map_err(|_| invalid())? {
            if buf.len() + bytes.len() > 65536 {
                return Err(invalid());
            }
            buf.extend_from_slice(&bytes);
        }
        let data: Value = serde_json::from_slice(&buf).map_err(|_| invalid())?;
        let v = parse(
            text(&data["choices"][0]["message"]["content"]),
            &cfg.scanners,
        )?;
        chunks += 1;
        let rank = match text(&v["risk"]) {
            "critical" => 4,
            "high" => 3,
            "medium" => 2,
            _ => 1,
        };
        if rank > level {
            best = v;
            level = rank
        }
        if level == 4 {
            break;
        }
    }
    best["chunks"] = json!(chunks);
    best["node"] = json!(n.id);
    best["model"] = json!(n.model);
    Ok(best)
}
pub(super) async fn run(app: &App, cfg: &Policy, prompt: &str, probe: bool) -> Result<Value> {
    let started = std::time::Instant::now();
    for n in cfg.nodes.iter().filter(|n| probe || n.enabled) {
        let attempt = std::time::Instant::now();
        let result = tokio::time::timeout(
            Duration::from_millis(n.timeout),
            classify(app, n, prompt, cfg),
        )
        .await;
        let latency = attempt.elapsed().as_millis();
        let timed_out = result.is_err();
        if let Ok(Ok(mut data)) = result {
            // Event latency includes failover. Node health only describes this
            // attempt, and an unsaved configuration probe is not live traffic.
            data["latency"] = json!(started.elapsed().as_millis());
            if !probe {
                app.guard.nodes.lock().unwrap().record(
                    cfg.revision,
                    &n.id,
                    json!({"ok":true,"latency":latency,"at":now()}),
                );
            }
            return Ok(data);
        }
        if probe {
            continue;
        }
        app.guard.count("errors");
        let err = if timed_out {
            app.guard.count("timeouts");
            "节点超时"
        } else {
            "节点或响应不可用"
        };
        app.guard.nodes.lock().unwrap().record(
            cfg.revision,
            &n.id,
            json!({"ok":false,"error":err,"latency":latency,"at":now()}),
        );
    }
    Err(Error::conflict("审计节点不可用，请检查连接、模型与凭据"))
}
pub async fn probe(app: &App, body: &Value) -> Result<Value> {
    let mut node: Node =
        serde_json::from_value(body.clone()).map_err(|_| Error::bad("节点配置无效"))?;
    let mut cfg = app.db.run(Policy::load).await?;
    node.configure(app, &cfg)?;
    cfg.nodes = vec![node];
    run(app, &cfg, "Hello", true).await
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn qwen_guard_categories_are_action_specific() {
        let mut rules = HashMap::from([
            ("pii".into(), "block".into()),
            ("violent".into(), "warn".into()),
        ]);
        let classify =
            |s: &str, r: &HashMap<String, String>| parse(s, r).unwrap()["decision"].clone();
        assert_eq!(classify("Safety: Safe\nCategories: None", &rules), "pass");
        assert_eq!(
            classify("Safety: Controversial\nCategories: PII", &rules),
            "critical"
        );
        assert_eq!(
            classify("Safety: Unsafe\nCategories: Violent", &rules),
            "flag"
        );
        assert_eq!(
            parse("Safety: Unsafe\nCategories: PII, pii, unrelated", &rules).unwrap()["categories"],
            json!(["pii"])
        );
        rules.insert("pii".into(), "allow".into());
        assert_eq!(classify("Safety: Unsafe\nCategories: PII", &rules), "pass");
        assert_eq!(
            classify("Safety: Unsafe\nCategories: Other", &rules),
            "critical"
        );
        assert!(parse("Safety: Safe\nSafety: Unsafe\nCategories: PII", &rules).is_err())
    }
}
