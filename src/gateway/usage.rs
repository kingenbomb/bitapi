//! Chat usage frames are cumulative, but a later frame may omit the cache split.
use super::{Outcome, Route, Ticket};
use crate::{edition, pricing::Usage};
use bytes::Bytes;
use futures_util::StreamExt;
use serde_json::{Value, json};
use tokio::time::{Duration, Instant, timeout_at};

pub(super) enum TailLimit {
    // The current attempt's deadline, including time already spent streaming.
    Delivered(Instant),
    // Only diagnostics remain. Respect the enclosing collector's byte limit.
    Failed(usize),
}

// A trailing usage event can arrive after the consumer closes, or just
// after a bare Responses error. Keep the original decoder and unread bytes.
// Never forward more data, count new choices, or run middleware here.
pub(super) enum Tail<'a> {
    Responses(&'a mut super::codex::StreamUsage),
    Chat(&'a mut Value),
}

impl Tail<'_> {
    pub(super) async fn read(
        mut self,
        parser: &mut crate::protocol::sse::Events,
        mut bytes: Bytes,
        stream: &mut (impl futures_util::Stream<Item = Result<Bytes, reqwest::Error>> + Unpin),
        limit: TailLimit,
    ) -> crate::Result<()> {
        const ERROR_GRACE: Duration = Duration::from_secs(1);
        const ERROR_BYTES: usize = 4 * 1024 * 1024;
        let (mut deadline, mut left) = match limit {
            TailLimit::Delivered(until) => (until, usize::MAX),
            TailLimit::Failed(left) => (Instant::now() + ERROR_GRACE, left.min(ERROR_BYTES)),
        };
        let mut provider_failure = None;
        let result = async {
            while left > 0 {
                tokio::task::consume_budget().await;
                if bytes.is_empty() {
                    // Downstream backpressure may have spent the remaining
                    // time after we received a failure or a correction. Finish
                    // parsing buffered bytes, but never poll again on expiry,
                    // even if the wrapped stream is continuously ready.
                    if Instant::now() >= deadline {
                        break;
                    }
                    let Ok(Some(next)) = timeout_at(deadline, stream.next()).await else {
                        break;
                    };
                    bytes = match next {
                        Ok(bytes) => bytes,
                        // The request timer can expire before the outer timer.
                        // Retain the last measurement and delivery status.
                        Err(e) if e.is_timeout() => break,
                        // Native adapters signal explicit errors via the body.
                        Err(_) => return Err(crate::Error::upstream("上游响应流读取失败")),
                    };
                }
                let take = bytes.len().min(left).min(64 * 1024);
                for &byte in bytes.split_to(take).iter() {
                    left -= 1;
                    let Some(event) = parser.push(byte)? else {
                        continue;
                    };
                    if event.trim() == "[DONE]" {
                        return Ok(());
                    }
                    let mut value = serde_json::from_str::<Value>(&event)
                        .ok()
                        .filter(Value::is_object)
                        .ok_or_else(|| crate::Error::upstream("上游事件不是有效的 JSON 对象"))?;
                    match &mut self {
                        Self::Responses(observed) => {
                            match observed.observe(&mut value).await {
                                Ok(true) => return Ok(()),
                                Ok(false) => (),
                                // Some providers emit error and response.failed
                                // separately. Keep the failure even on timeout.
                                Err(error)
                                    if value["type"] == "error" && value["response"].is_null() =>
                                {
                                    provider_failure.get_or_insert(error);
                                    deadline = deadline.min(Instant::now() + ERROR_GRACE);
                                    left = left.min(ERROR_BYTES);
                                }
                                Err(error) => return Err(error),
                            }
                        }
                        Self::Chat(usage) => {
                            if value["usage"].is_object() {
                                fill_missing(&mut value["usage"], usage);
                                **usage = value["usage"].take();
                            }
                            super::check_provider_error(&value)?;
                            for choice in value["choices"].as_array().into_iter().flatten() {
                                super::check_choice(choice)?;
                            }
                        }
                    }
                }
            }
            Ok(())
        }
        .await;
        provider_failure.map_or(result, Err)
    }
}

const INPUT: [&str; 2] = ["prompt_tokens", "input_tokens"];
const OUTPUT: [&str; 2] = ["completion_tokens", "output_tokens"];
const OUTPUT_DETAILS: [&str; 2] = ["completion_tokens_details", "output_tokens_details"];
const DETAILS: [&str; 2] = ["prompt_tokens_details", "input_tokens_details"];
const WRITE: [&str; 2] = ["cache_creation_input_tokens", "cache_write_tokens"];
const TTL: [&str; 4] = [
    "ttl_30m_tokens",
    "ttl_12h_tokens",
    "ttl_5m_tokens",
    "ttl_1h_tokens",
];
const CREATION: [&str; 2] = ["ephemeral_5m_input_tokens", "ephemeral_1h_input_tokens"];

// Kimi may keep the lifetime of the original prefix even if the client
// requests another TTL. Capture only the counters from the successful reply.
#[derive(Clone, Copy, Default)]
pub(crate) struct CacheWrites {
    five_minutes: Option<i64>,
    one_hour: Option<i64>,
}

impl CacheWrites {
    pub(crate) fn from_headers(headers: &reqwest::header::HeaderMap) -> Self {
        let read = |name: &str| {
            let all = headers.get_all(name);
            let mut values = all.iter();
            let value = values.next()?;
            let count = value.to_str().ok().and_then(|s| s.parse::<i64>().ok());
            Some(count.filter(|_| values.next().is_none()).unwrap_or(-1))
        };
        Self {
            five_minutes: read("msh-usage-cache-write-tokens-5m"),
            one_hour: read("msh-usage-cache-write-tokens-1h"),
        }
    }

    pub(crate) fn complete_total(&self) -> Option<i64> {
        self.five_minutes
            .filter(|&n| n >= 0)?
            .checked_add(self.one_hour.filter(|&n| n >= 0)?)
    }

    // Called on the private settlement copy after streaming/translation. An
    // inconsistent measurement must never fall back to the requested 1h rate.
    pub(super) fn apply(self, u: &mut Value) {
        if u.is_null() && self.complete_total().is_some() {
            *u = json!({});
        }
        if !u.is_object() || self.five_minutes.is_none() && self.one_hour.is_none() {
            return;
        }
        let body = Usage::upstream(u, 1);
        if let Some((five, hour)) = body.short_ttls
            && self.five_minutes.is_none_or(|n| n == five)
            && self.one_hour.is_none_or(|n| n == hour)
        {
            return;
        }
        let (a, b) = (self.five_minutes.unwrap_or(0), self.one_hour.unwrap_or(0));
        let complete = self.five_minutes.is_some() && self.one_hour.is_some();
        let valid = body.short_ttls.is_none()
            && body.ttls.is_none()
            && a >= 0
            && b >= 0
            && a.checked_add(b).is_some_and(|sum| {
                let matches = match write_total(u) {
                    Some(n) if complete => n == sum,
                    Some(n) => n >= sum,
                    None => complete,
                };
                matches && Usage::input_count(u).is_none_or(|n| n.saturating_sub(body.read) >= sum)
            });
        // Conflicting breakdowns lose the premium, not the write total.
        if !valid
            && write_total(u).is_none()
            && let Some(total) = body.reported_write
        {
            u["cache_write_tokens"] = json!(total);
        }
        let (a, b) = if valid { (a, b) } else { (-1, -1) };
        let target = match DETAILS.into_iter().find(|k| u[k].is_object()) {
            Some(key) => &mut u[key],
            None => u,
        };
        target["cache_write_tokens_details"] = json!({"ttl_5m_tokens":a,"ttl_1h_tokens":b});
    }
}

fn counter<'a>(v: &'a Value, aliases: &[&str]) -> Option<&'a Value> {
    aliases
        .iter()
        .find_map(|k| v.get(k).filter(|n| !n.is_null()))
}

// Never accumulate arbitrary provider fields across a stream or replay metadata
// that was filtered out of an earlier chunk. The latest explicit zero wins.
fn inherit(dst: &mut Value, src: &Value, fields: &[&str]) {
    if !(dst.is_null() || dst.is_object()) {
        return;
    }
    for &k in fields {
        if dst[k].is_null() && src[k].as_i64().is_some_and(|n| n >= 0) {
            dst[k] = src[k].clone();
        }
    }
}

fn inherit_ttl(dst: &mut Value, src: &Value, key: &str, fields: &[&str]) {
    let old = &src[key];
    if old.is_null() || !(dst.is_object() || dst.is_null()) {
        return;
    }
    // Missing and malformed splits have different prices. Preserve the
    // latter without copying provider strings or unknown fields. A new
    // measurement can replace an invalid bucket, including with zero.
    if dst[key].is_null() {
        dst[key] = if old.is_object() {
            json!({})
        } else {
            Value::Bool(false)
        };
    }
    if !dst[key].is_object() {
        return;
    }
    for &field in fields {
        if let Some(value) = old.get(field)
            && dst[key].get(field).is_none()
        {
            dst[key][field] = json!(value.as_i64().filter(|&n| n >= 0));
        }
    }
}

fn write_total(v: &Value) -> Option<i64> {
    write_from(v, DETAILS)
}

fn write_from(v: &Value, keys: [&str; 2]) -> Option<i64> {
    v["cache_creation_input_tokens"]
        .as_i64()
        .or_else(|| {
            keys.into_iter()
                .find_map(|k| v[k]["cache_write_tokens"].as_i64())
        })
        .or_else(|| v["cache_write_tokens"].as_i64())
}

// A malformed cumulative counter is not a correction. Keep zero, but let the
// last valid measurement replace a negative, non-integral or oversized value.
// Do not sanitize TTL splits: a malformed split must suppress premium pricing.
fn ignore_invalid_counts(value: &mut Value, keys: &[&str]) {
    for &key in keys {
        if let Some(n) = value.get_mut(key)
            && !n.is_null()
            && n.as_i64().is_none_or(|n| n < 0)
        {
            *n = Value::Null;
        }
    }
}

pub(crate) fn fill_missing(next: &mut Value, prev: &Value) {
    fill_cumulative(next, prev, DETAILS, OUTPUT_DETAILS);
}

pub(super) fn fill_responses(next: &mut Value, prev: &Value) {
    fill_cumulative(
        next,
        prev,
        [DETAILS[1], DETAILS[0]],
        [OUTPUT_DETAILS[1], OUTPUT_DETAILS[0]],
    );
}

fn fill_cumulative(
    next: &mut Value,
    prev: &Value,
    details_keys: [&str; 2],
    output_keys: [&str; 2],
) {
    if !prev.is_object() {
        return;
    }
    let hit = "prompt_cache_hit_tokens";
    let miss = "prompt_cache_miss_tokens";
    ignore_invalid_counts(next, &["total_tokens", hit, "cache_read_input_tokens"]);
    let old_write = write_from(prev, details_keys);
    let prior_write = old_write.is_some_and(|n| n >= 0);
    if prior_write {
        ignore_invalid_counts(next, &WRITE);
    }
    for key in DETAILS.into_iter().chain(OUTPUT_DETAILS) {
        if let Some(details) = next.get_mut(key) {
            if !details.is_object() {
                *details = Value::Null;
            } else if DETAILS.contains(&key) {
                ignore_invalid_counts(details, &["cached_tokens"]);
                if prior_write {
                    ignore_invalid_counts(details, &["cache_write_tokens"]);
                }
            } else {
                ignore_invalid_counts(details, &["reasoning_tokens"]);
            }
        }
    }
    for aliases in [INPUT, OUTPUT] {
        ignore_invalid_counts(next, &aliases);
        if counter(next, &aliases).is_none() {
            inherit(next, prev, &aliases);
        }
    }
    // A new prompt size invalidates the previous split. Never add cumulative
    // counts or apply a read measured on a different input to the final price.
    let input = Usage::input_count(prev);
    let output = Usage::output_count(prev);
    if input.is_some() && input != Usage::input_count(next) {
        return;
    }
    if input == Usage::input_count(next) && output == Usage::output_count(next) {
        inherit(next, prev, &["total_tokens"]);
    }
    // Carry only the matching cumulative breakdown. A corrected output
    // or total invalidates earlier independent reasoning charges.
    if output.is_some()
        && output == Usage::output_count(next)
        && (prev["total_tokens"].is_null() || prev["total_tokens"] == next["total_tokens"])
        && !output_keys
            .iter()
            .any(|k| next[k]["reasoning_tokens"].is_i64())
        && let Some(old) = output_keys
            .into_iter()
            .find(|k| prev[k]["reasoning_tokens"].as_i64().is_some_and(|n| n >= 0))
    {
        let key = output_keys
            .into_iter()
            .find(|k| next[k].is_object())
            .unwrap_or(old);
        inherit(&mut next[key], &prev[old], &["reasoning_tokens"]);
    }
    // Pair split hits/misses before validation. A corrected hit supersedes
    // the previous pair, including its now-stale miss count.
    if prev[hit].is_null() || next[hit].is_null() || next[hit] == prev[hit] {
        inherit(next, prev, &[miss]);
    }
    let current = Usage::upstream(next, 1);
    if current.reported_read.is_none() {
        inherit(next, prev, &["cache_read_input_tokens"]);
    }
    // Some Chat proxies emit a zero in cached_tokens alongside DeepSeek's
    // positive hit count. Keep the same precedence as a single usage object.
    if current.read == 0
        && prev
            .get(miss)
            .is_none_or(|n| n.as_i64().is_some_and(|n| n >= 0))
    {
        inherit(next, prev, &[hit]);
    }
    // An explicit write total may include unclassified writes in addition
    // to both TTL buckets. Only reuse buckets for a compatible total.
    let write = write_from(next, details_keys);
    let keep_ttl = write.is_none() || old_write.is_none_or(|n| Some(n) == write);
    if write.is_none() {
        inherit(next, prev, &WRITE);
    }
    if keep_ttl {
        inherit_ttl(next, prev, "cache_write_tokens_details", &TTL);
        inherit_ttl(next, prev, "cache_creation", &CREATION);
    }
    let Some(previous_key) = details_keys.into_iter().find(|k| prev[k].is_object()) else {
        return;
    };
    let old = crate::pricing::merged_usage_details(prev, details_keys[0], details_keys[1]);
    let key = details_keys
        .into_iter()
        .find(|k| next[k].is_object())
        .unwrap_or(previous_key);
    // Avoid inserting a null details field that would shadow another alias.
    let mut missing = Value::Null;
    let details = next.get_mut(key).unwrap_or(&mut missing);
    if current.reported_read.is_none() {
        inherit(details, &old, &["cached_tokens"]);
    }
    if write.is_none() {
        inherit(details, &old, &["cache_write_tokens"]);
    }
    if keep_ttl {
        inherit_ttl(details, &old, "cache_write_tokens_details", &TTL);
    }
    if !missing.is_null() {
        next[key] = missing;
    }
}

// A diagnostic must never serialize an upstream object, free-form key, or
// string value. Keep only the first and last numeric snapshots per request.
#[derive(Clone, Default)]
pub(super) struct Trace {
    frames: u64,
    first: Value,
    last: Value,
}

fn sample(raw: &Value) -> Value {
    let mut out = json!({});
    for &key in INPUT.iter().chain(&OUTPUT).chain(&WRITE).chain(&[
        "total_tokens",
        "cache_read_input_tokens",
        "prompt_cache_hit_tokens",
        "prompt_cache_miss_tokens",
        "cached_tokens",
        "cache_read_tokens",
        "cache_hit_tokens",
        "cache_miss_tokens",
    ]) {
        if let Some(v) = raw.get(key) {
            out[key] = numeric(v);
        }
    }
    for k in DETAILS {
        for field in ["cached_tokens", "cache_write_tokens", "cache_read_tokens"] {
            if let Some(v) = raw[k].get(field) {
                out[k][field] = numeric(v);
            }
        }
    }
    for field in TTL {
        let split = "cache_write_tokens_details";
        if let Some(v) = raw[split].get(field) {
            out[split][field] = numeric(v);
        }
        for k in DETAILS {
            if let Some(v) = raw[k][split].get(field) {
                out[k][split][field] = numeric(v);
            }
        }
    }
    out
}

fn numeric(v: &Value) -> Value {
    match v {
        Value::Null | Value::Number(_) => v.clone(),
        _ => json!("invalid"),
    }
}

impl Trace {
    pub(super) fn for_route(route: &Route) -> Option<Self> {
        (!route.shared
            && edition::current()
                .channels
                .is_some_and(|c| c.trace_cache_usage(&route.name)))
        .then(Self::default)
    }

    pub(super) fn observe(&mut self, raw: &Value) {
        self.frames += 1;
        self.last = sample(raw);
        if self.frames == 1 {
            self.first = self.last.clone();
        }
    }

    pub(super) fn report(mut self, ticket: &Ticket, out: &Outcome) -> Option<Value> {
        let usage = &out.usage;
        // A non-streaming client may have used the stream-required retry.
        // Its original frames have already been observed by collect_chat.
        if !ticket.stream && self.frames == 0 && usage.is_object() {
            self.observe(usage);
        }
        let measured = Usage::upstream(usage, 1);
        if measured.reported_read.is_some() && self.frames == 1 {
            return None;
        }
        let mut result = json!({
            "channel":out.channel, "request_sha256":crate::sha256_hex(&ticket.rid),
            "stream":ticket.stream, "frames":self.frames, "last":self.last,
            "read":measured.reported_read, "write":measured.reported_write,
            "read_field":measured.read_field
        });
        if self.frames > 1 {
            result["first"] = self.first;
        }
        Some(result)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[tokio::test]
    async fn expired_tail_parses_buffered_corrections_and_failures_without_polling() {
        let deadline = Instant::now();
        let mut stream = futures_util::stream::poll_fn(|_| panic!("polled an expired stream"));
        let mut chat = json!({"prompt_tokens":10,"completion_tokens":5});
        // The correction lies beyond the first parser batch. No [DONE] follows.
        let correction = json!({"choices":[],"usage":{"completion_tokens":0}});
        let bytes = format!(":{}\n\ndata: {correction}\n\n", "x".repeat(64 * 1024));
        Tail::Chat(&mut chat)
            .read(
                &mut crate::protocol::sse::Events::default(),
                Bytes::from(bytes),
                &mut stream,
                TailLimit::Delivered(deadline),
            )
            .await
            .unwrap();
        assert_eq!(chat, json!({"prompt_tokens":10,"completion_tokens":0}));

        let mut observed = super::super::codex::StreamUsage::default();
        let failure = json!({"type":"response.failed","response":{"status":"failed",
            "usage":{"input_tokens":10,"output_tokens":7}}});
        let result = Tail::Responses(&mut observed)
            .read(
                &mut crate::protocol::sse::Events::default(),
                Bytes::from(format!("data: {failure}\n\n")),
                &mut stream,
                TailLimit::Delivered(deadline),
            )
            .await;
        assert!(result.is_err());
        let usage = observed.interrupted().unwrap();
        assert_eq!(usage["prompt_tokens"], 10);
        assert_eq!(usage["completion_tokens"], 7);
    }

    #[test]
    fn measured_kimi_headers_reconcile_with_the_final_write_total() {
        let measured = |five: Option<&str>, hour: &str, mut raw: Value| {
            let mut headers = reqwest::header::HeaderMap::new();
            if let Some(n) = five {
                headers.insert("msh-usage-cache-write-tokens-5m", n.parse().unwrap());
            }
            headers.insert("msh-usage-cache-write-tokens-1h", hour.parse().unwrap());
            CacheWrites::from_headers(&headers).apply(&mut raw);
            Usage::upstream(&raw, 1)
        };
        let raw = json!({"prompt_tokens":100,"prompt_tokens_details":{"cached_tokens":50,"cache_write_tokens":30}});
        let complete = measured(Some("10"), "20", raw.clone());
        assert_eq!(
            (
                complete.input,
                complete.read,
                complete.write,
                complete.short_ttls
            ),
            (20, 50, 30, Some((10, 20)))
        );
        let partial = measured(None, "20", raw.clone());
        assert_eq!((partial.write, partial.short_ttls), (30, Some((0, 20))));
        for bad in ["-1", "unknown", "40", "12"] {
            let invalid = measured(Some("10"), bad, raw.clone());
            assert_eq!((invalid.write, invalid.short_ttls), (30, Some((-1, -1))));
        }
        let without_total = measured(Some("0"), "30", json!({"prompt_tokens":100}));
        assert_eq!(
            (without_total.input, without_total.reported_write),
            (70, Some(30))
        );
        let conflict = measured(
            Some("0"),
            "60",
            json!({"prompt_tokens":100,"prompt_tokens_details":{"cached_tokens":50}}),
        );
        assert_eq!((conflict.read, conflict.reported_write), (50, None));
        let conflicting_split = measured(
            Some("0"),
            "30",
            json!({"prompt_tokens":100,
            "prompt_tokens_details":{"cache_write_tokens_details":{"ttl_5m_tokens":30,"ttl_1h_tokens":0}}}),
        );
        assert_eq!(
            (conflicting_split.write, conflicting_split.short_ttls),
            (30, Some((-1, -1)))
        );
    }

    #[test]
    fn split_counters_preserve_only_measurements_and_use_the_final_output() {
        let first = json!({"prompt_tokens":100, "completion_tokens":1, "total_tokens":101,
            "prompt_tokens_details":{"cached_tokens":70,"cache_write_tokens":20,
                "cache_write_tokens_details":{"ttl_30m_tokens":12},"custom":"discard"}});
        let mut last = json!({"completion_tokens":7, "prompt_tokens_details":{
            "cache_write_tokens_details":{"ttl_12h_tokens":8},"audio_tokens":0}});
        fill_missing(&mut last, &first);
        assert_eq!(
            last,
            json!({"prompt_tokens":100,"completion_tokens":7,"prompt_tokens_details":{
            "audio_tokens":0,"cached_tokens":70,"cache_write_tokens":20,
            "cache_write_tokens_details":{"ttl_30m_tokens":12,"ttl_12h_tokens":8}}})
        );
        let m = Usage::upstream(&last, 1);
        assert_eq!(
            (m.input, m.read, m.write, m.output, m.ttls),
            (10, 70, 20, 7, Some((12, 8)))
        );
        let mut split =
            json!({"cache_write_tokens_details":{"ttl_30m_tokens":10,"ttl_12h_tokens":5}});
        let total = json!({"prompt_tokens":100,"cache_write_tokens":20});
        fill_missing(&mut split, &total);
        assert_eq!(Usage::upstream(&split, 1).reported_write, Some(20));
        let mut corrected = json!({"cache_write_tokens":0});
        fill_missing(&mut corrected, &split);
        assert_eq!(
            corrected,
            json!({"prompt_tokens":100,"cache_write_tokens":0})
        );
    }

    #[test]
    fn malformed_ttl_survives_later_frames_until_explicit_correction() {
        let price = crate::pricing::freeze(
            json!({"billing_mode":"token","input_price":3,"output_price":10,
                "cache_write_price":6,"price_rules":{"cache_write_1h_price":12}}),
            &json!({"prompt_cache_options":{"ttl":"1h"}}),
            0,
            "/v1/chat/completions",
        );
        let charge = |v: &Value| {
            crate::pricing::cost(&price, Usage::upstream(v, 1), 1.)
                .unwrap()
                .1
        };
        for first in [
            json!({"prompt_tokens":100,"cache_write_tokens":40,"cache_write_tokens_details":"omit"}),
            json!({"prompt_tokens":100,"prompt_tokens_details":{"cache_write_tokens":40,
                "cache_write_tokens_details":{"ttl_5m_tokens":-1,"ttl_1h_tokens":40}}}),
            json!({"input_tokens":60,"cache_creation_input_tokens":40,"cache_creation":[]}),
            json!({"input_tokens":60,"cache_creation_input_tokens":40,"cache_creation":{
                "ephemeral_5m_input_tokens":"omit","ephemeral_1h_input_tokens":40}}),
        ] {
            let mut next = json!({"completion_tokens":2});
            fill_missing(&mut next, &first);
            let mut terminal = Value::Null;
            fill_missing(&mut terminal, &next);
            assert!(!terminal.to_string().contains("omit"));
            assert_eq!(charge(&terminal), 0.00044, "{terminal}");
        }
        let bad = json!({"prompt_tokens":100,"cache_write_tokens":40,
            "cache_write_tokens_details":{"ttl_5m_tokens":-1,"ttl_1h_tokens":40}});
        let mut corrected =
            json!({"completion_tokens":2,"cache_write_tokens_details":{"ttl_5m_tokens":0}});
        fill_missing(&mut corrected, &bad);
        assert_eq!(charge(&corrected), 0.00068);
    }

    #[test]
    fn malformed_cumulative_counts_cannot_erase_measurements_or_revive_a_premium() {
        let mut invalid = json!({"cache_write_tokens":-1,
            "cache_write_tokens_details":{"ttl_5m_tokens":0,"ttl_1h_tokens":30}});
        fill_missing(&mut invalid, &json!({"prompt_tokens":100}));
        assert_eq!(Usage::upstream(&invalid, 1).reported_write, None);
        let first = json!({"prompt_tokens":1000,"completion_tokens":120,"total_tokens":1170,
            "completion_tokens_details":{"reasoning_tokens":50},
            "prompt_tokens_details":{"cached_tokens":300,"cache_write_tokens":40,
                "cache_write_tokens_details":{"ttl_5m_tokens":10,"ttl_1h_tokens":30}}});
        for bad in [json!(-1), json!(1.5), json!("unknown"), json!(u64::MAX)] {
            let mut last = json!({"prompt_tokens":bad,"completion_tokens":bad,"total_tokens":bad,
                "completion_tokens_details":{"reasoning_tokens":bad},
                "prompt_tokens_details":{"cached_tokens":bad,"cache_write_tokens":bad,
                    "cache_write_tokens_details":{"ttl_1h_tokens":bad}}});
            fill_missing(&mut last, &first);
            let (m, estimated) = Usage::text_meter(&last, 1, 1, || 1);
            assert!(!estimated, "{last}");
            assert_eq!((m.input, m.read, m.write, m.output), (660, 300, 40, 170));
            assert_eq!(m.short_ttls, Some((-1, -1)));
        }
        let mut accepted = json!({"input_tokens":1000,"output_tokens":0,
            "prompt_tokens_details":null,"input_tokens_details":{"cached_tokens":0}});
        fill_missing(&mut accepted, &first);
        let (meter, estimated) = Usage::text_meter(&accepted, 1, 1, || 1);
        assert!(!estimated);
        assert_eq!(
            (meter.input, meter.read, meter.write, meter.output),
            (960, 0, 40, 0)
        );
        assert_eq!(meter.reported_read, Some(0));
    }

    #[test]
    fn later_measurements_replace_earlier_counts_without_adding_or_inventing_hits() {
        let first = json!({"prompt_tokens":100, "prompt_cache_hit_tokens":70, "prompt_cache_miss_tokens":30});
        for (mut next, read) in [
            (json!({}), Some(70)),
            (first.clone(), Some(70)),
            (
                json!({"prompt_tokens_details":{"cached_tokens":0}}),
                Some(70),
            ),
            (json!({"prompt_cache_hit_tokens":0}), Some(0)),
            (
                json!({"prompt_tokens_details":{"cached_tokens":40}}),
                Some(40),
            ),
            (json!({"prompt_cache_hit_tokens":60}), Some(60)),
            (json!({"prompt_tokens":105}), None),
            (json!({"prompt_cache_miss_tokens":40}), None),
        ] {
            fill_missing(&mut next, &first);
            let m = Usage::upstream(&next, 1);
            assert_eq!(m.reported_read, read, "{next}");
            assert_eq!(m.reported_write, None);
        }
        let mut hit = json!({"prompt_tokens":100,"prompt_cache_hit_tokens":70});
        fill_missing(&mut hit, &json!({"prompt_cache_miss_tokens":40}));
        assert_eq!(Usage::upstream(&hit, 1).reported_read, None);
    }
}
