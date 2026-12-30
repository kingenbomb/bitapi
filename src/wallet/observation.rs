//! Only these upstream identifiers, phases and counters may accompany an
//! interrupted meter. Observations never authorize a debit.
use serde_json::{Value, json};

pub(crate) fn valid_phase(phase: &str) -> bool {
    matches!(
        phase,
        "started" | "partial" | "terminal" | "failed" | "conflict"
    )
}

pub(crate) fn valid_upstream_id(s: &str) -> bool {
    !s.is_empty()
        && s.len() <= 160
        && s.bytes()
            .all(|b| b.is_ascii_alphanumeric() || b"._:-".contains(&b))
        && !s.to_ascii_lowercase().contains("sk-")
}

pub(crate) fn native_progress_usage(raw: &Value) -> Option<Value> {
    let count = |v: &Value| v.as_i64().filter(|n| *n >= 0);
    let mut out = json!({});
    for (key, alias, detail) in [
        ("input_tokens", "prompt_tokens", "cached_tokens"),
        ("output_tokens", "completion_tokens", "reasoning_tokens"),
    ] {
        if let Some(n) = count(&raw[key]).or_else(|| count(&raw[alias])) {
            out[key] = json!(n);
        }
        let details = format!("{key}_details");
        if let Some(n) = count(&raw[&details][detail])
            .or_else(|| count(&raw[format!("{alias}_details")][detail]))
        {
            out[details][detail] = json!(n);
        }
    }
    if let Some(n) = count(&raw["total_tokens"]) {
        out["total_tokens"] = json!(n);
    }
    (!out.as_object()?.is_empty()).then_some(out)
}
