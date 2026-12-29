//! Decode only upstream rate-limit metadata. Never persist an error body or
//! treat a local concurrency rejection as an upstream cooldown.
use super::*;
use time::{
    OffsetDateTime,
    format_description::well_known::{Rfc2822, Rfc3339},
};

pub(crate) const REASON: &str = "上游 HTTP 429";
const FALLBACK: i64 = 30;
const MAX_DELAY: i64 = 7 * 86400;

fn absolute(until: i64, at: i64) -> Option<i64> {
    (until > at).then(|| until.min(at + MAX_DELAY))
}

// Only Unix timestamps may be in milliseconds. Round fractional seconds up
// so a worker does not dispatch again before the advertised reset.
fn unix_seconds(timestamp: i64) -> i64 {
    if timestamp > 100_000_000_000 {
        timestamp / 1000 + i64::from(timestamp % 1000 != 0)
    } else {
        timestamp
    }
}

fn delay(seconds: f64, at: i64) -> Option<i64> {
    (seconds.is_finite() && seconds > 0.).then(|| at + (seconds.ceil() as i64).min(MAX_DELAY))
}

// OpenAI-compatible reset durations include e.g. "750ms" and "1m2.5s".
fn duration(mut raw: &str) -> Option<f64> {
    let mut seconds = 0.;
    while !raw.is_empty() {
        let n = raw.find(|c: char| !c.is_ascii_digit() && c != '.')?;
        let value = raw[..n].parse::<f64>().ok()?;
        let (scale, rest) = [("ms", 0.001), ("s", 1.), ("m", 60.), ("h", 3600.)]
            .into_iter()
            .find_map(|(unit, scale)| raw[n..].strip_prefix(unit).map(|s| (scale, s)))?;
        seconds += value * scale;
        raw = rest;
    }
    Some(seconds)
}

pub(crate) fn from_headers(headers: &HeaderMap, at: i64) -> Option<i64> {
    from_hints(|name| headers.get(name)?.to_str().ok(), at)
}

pub(crate) fn from_hints<'a>(get: impl Fn(&str) -> Option<&'a str>, at: i64) -> Option<i64> {
    let get = |name: &str| get(name).map(str::trim);
    if let Some(raw) = get("retry-after")
        && let Some(t) = raw.parse().ok().and_then(|s| delay(s, at)).or_else(|| {
            absolute(
                OffsetDateTime::parse(raw, &Rfc2822).ok()?.unix_timestamp(),
                at,
            )
        })
    {
        return Some(t);
    }
    let codex = ["primary", "secondary"].into_iter().filter_map(|window| {
        let prefix = format!("x-codex-{window}");
        let used = get(&format!("{prefix}-used-percent"))?
            .parse::<f64>()
            .ok()?;
        if !used.is_finite() || used < 100. {
            return None;
        }
        let reset = get(&format!("{prefix}-reset-at")).and_then(|v| v.parse().ok());
        reset
            .and_then(|t| absolute(unix_seconds(t), at))
            .or_else(|| {
                delay(
                    get(&format!("{prefix}-reset-after-seconds"))?
                        .parse()
                        .ok()?,
                    at,
                )
            })
    });
    let limits = ["requests", "tokens"].into_iter().filter_map(|unit| {
        if get(&format!("x-ratelimit-remaining-{unit}")).is_some_and(|v| v != "0") {
            return None;
        }
        let raw = get(&format!("x-ratelimit-reset-{unit}"))?;
        delay(duration(raw)?, at)
    });
    let anthropic = ["requests", "tokens", "input-tokens", "output-tokens"]
        .into_iter()
        .filter_map(|unit| {
            if get(&format!("anthropic-ratelimit-{unit}-remaining"))? != "0" {
                return None;
            }
            let raw = get(&format!("anthropic-ratelimit-{unit}-reset"))?;
            let reset = OffsetDateTime::parse(raw, &Rfc3339).ok()?;
            absolute(
                reset.unix_timestamp() + i64::from(reset.nanosecond() > 0),
                at,
            )
        });
    let unified = ["5h", "7d"].into_iter().filter_map(|window| {
        let prefix = format!("anthropic-ratelimit-unified-{window}");
        let exhausted = get(&format!("{prefix}-status"))
            .is_some_and(|s| s.eq_ignore_ascii_case("rejected"))
            || get(&format!("{prefix}-surpassed-threshold"))
                .is_some_and(|s| s.eq_ignore_ascii_case("true"))
            || get(&format!("{prefix}-utilization"))
                .and_then(|s| s.parse::<f64>().ok())
                .is_some_and(|n| n.is_finite() && n >= 1.);
        if !exhausted {
            return None;
        }
        let reset = unix_seconds(get(&format!("{prefix}-reset"))?.parse().ok()?);
        let max_age = if window == "5h" { 6 * 3600 } else { 8 * 86400 };
        if reset > at + max_age {
            return None;
        }
        absolute(reset, at)
    });
    codex.chain(limits).chain(anthropic).chain(unified).max()
}

pub(super) fn from_body(body: &Value, at: i64) -> Option<i64> {
    error_reset(&body["error"], at)
}

fn error_reset(e: &Value, at: i64) -> Option<i64> {
    e["resets_at"]
        .as_i64()
        .or_else(|| e["resets_at"].as_str()?.trim().parse().ok())
        .and_then(|t| absolute(unix_seconds(t), at))
        .or_else(|| {
            ["resets_in_seconds", "retry_after", "retry_after_seconds"]
                .into_iter()
                .find_map(|k| {
                    delay(
                        e[k].as_f64()
                            .or_else(|| e[k].as_str()?.trim().parse().ok())?,
                        at,
                    )
                })
        })
}

fn websocket_limited(event: &Value) -> bool {
    if failure_event(text(&event["type"])) != Some("error")
        && !event["error"].is_object()
        && !event["response"]["error"].is_object()
    {
        return false;
    }
    // The HTTP status can be on the envelope while the reset is on the
    // nested error. An empty error wrapper must not mask response.error.
    let details = [&event["error"], &event["response"]["error"], event];
    let quota = |v: &Value| {
        let code = text(v).trim().to_ascii_lowercase();
        code.starts_with("rate_limit") || code.starts_with("usage_limit")
    };
    // Only nested types describe errors. The envelope type names an
    // event, e.g. rate_limits.updated.
    details[..2].iter().any(|error| quota(&error["type"]))
        || details.into_iter().any(|error| {
            [&error["status"], &error["status_code"], &error["code"]]
                .into_iter()
                .any(|v| int(v) == 429 || text(v).trim() == "429")
                || quota(&error["code"])
                || text(&error["code"])
                    .trim()
                    .eq_ignore_ascii_case("insufficient_quota")
        })
}

// A successful upgrade can precede many turns. Only combine the failed
// turn's own signals, never a quota snapshot from the original 101 response.
#[derive(Default)]
pub(super) struct WebsocketLimit {
    first: Option<i64>,
    reset: Option<i64>,
}

impl WebsocketLimit {
    pub(super) fn observe(&mut self, event: &Value, now: i64) {
        if !websocket_limited(event) {
            return;
        }
        // A duplicate relative delay still describes the first rejection.
        let at = *self.first.get_or_insert(now);
        let reset = [&event["error"], &event["response"]["error"], event]
            .into_iter()
            .find_map(|error| error_reset(error, at));
        self.reset = self.reset.max(reset);
    }

    pub(super) fn until(&self, finished: bool) -> Option<i64> {
        // Protect the account during the one-second bare-error tail, but
        // don't let a provisional 30s outrank an explicit shorter reset.
        self.reset.or_else(|| {
            self.first
                .map(|at| at + if finished { FALLBACK } else { 1 })
        })
    }
}

pub(super) fn deadline(error: &Error) -> Option<i64> {
    (error.upstream_http_status() == Some(StatusCode::TOO_MANY_REQUESTS)).then(|| {
        error
            .2
            .as_ref()
            .and_then(|info| info.retry_until)
            .unwrap_or_else(|| now() + FALLBACK)
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    fn websocket_error(event: &Value, at: i64) -> Option<i64> {
        let mut limit = WebsocketLimit::default();
        limit.observe(event, at);
        limit.until(true)
    }

    #[test]
    fn websocket_duplicate_limits_use_one_clock_and_prefer_explicit_resets() {
        let at = 1_700_000_000;
        for (first, last) in [(Some(5), None), (None, Some(5)), (Some(5), Some(5))] {
            let mut limit = WebsocketLimit::default();
            limit.observe(
                &json!({"type":"error","status":429,"error":{
                    "resets_in_seconds": first
                }}),
                at,
            );
            assert_eq!(limit.until(false), Some(at + first.unwrap_or(1)));
            limit.observe(
                &json!({"type":"response.failed","response":{"error":{
                    "status_code":429,"resets_in_seconds":last
                }}}),
                at + 1,
            );
            assert_eq!(limit.until(true), Some(at + 5));
        }
    }

    #[test]
    fn websocket_rate_limits_require_a_signal_and_use_the_failed_turns_reset() {
        let at = 1_700_000_000_i64;
        let reset = (at + 75) * 1000;
        let event = json!({"type":"response.failed","response":{
            "error":{"type":"usage_limit_reached","resets_at":reset}
        }});
        assert_eq!(websocket_error(&event, at), Some(at + 75));
        for error in [
            json!({"type":"error","status":429}),
            json!({"type":"error","error":{"code":"rate_limit_exceeded"}}),
            json!({"type":"error","error":{"code":"insufficient_quota"}}),
        ] {
            assert_eq!(websocket_error(&error, at), Some(at + FALLBACK));
        }
        let invalid = json!({"type":"error","status":400,"error":{
            "code":"invalid_request_error","message":"rate_limit_exceeded","resets_in_seconds":60
        }});
        assert_eq!(websocket_error(&invalid, at), None);
        let snapshot = json!({"type":"rate_limits.updated","rate_limits":[{"remaining":0}]});
        assert_eq!(websocket_error(&snapshot, at), None);
    }

    #[test]
    fn websocket_status_code_cools_only_the_failed_turn() {
        let at = 1_700_000_000;
        for event in [
            json!({"type":"error","status_code":429,"error":{"resets_in_seconds":75}}),
            json!({"type":"error","error":{"status_code":"429","resets_in_seconds":75}}),
            json!({"type":"response.failed","error":{},"response":{
                "error":{"status_code":429,"resets_in_seconds":75}
            }}),
        ] {
            assert!(codex::terminal(&event).is_err());
            assert_eq!(websocket_error(&event, at), Some(at + 75));
        }
        let invalid = json!({"type":"error","error":{"status_code":400,"message":"429"}});
        assert_eq!(websocket_error(&invalid, at), None);
        let snapshot = json!({"type":"rate_limits.updated","status_code":429});
        assert_eq!(websocket_error(&snapshot, at), None);
        assert_eq!(
            websocket_error(&json!({"type":"rate_limits.updated","error":{}}), at),
            None
        );
    }

    #[test]
    fn retry_after_takes_precedence_and_cannot_pause_forever() {
        let at = 784111770;
        let mut headers = HeaderMap::new();
        headers.insert("x-ratelimit-reset-requests", "1m2.5s".parse().unwrap());
        assert_eq!(from_headers(&headers, at), Some(at + 63));
        headers.insert(
            "retry-after",
            "Sun, 06 Nov 1994 08:49:37 GMT".parse().unwrap(),
        );
        assert_eq!(from_headers(&headers, at), Some(at + 7));
        headers.insert("retry-after", "0.3".parse().unwrap());
        assert_eq!(from_headers(&headers, at), Some(at + 1));
        headers.insert("retry-after", "999999999".parse().unwrap());
        assert_eq!(from_headers(&headers, at), Some(at + MAX_DELAY));
        headers.insert("retry-after", "-1".parse().unwrap());
        headers.insert("x-ratelimit-remaining-requests", "10".parse().unwrap());
        assert_eq!(from_headers(&headers, at), None);
        assert_eq!(deadline(&Error::limited()), None);
        assert!(deadline(&Error::limited().with_upstream_http()).unwrap() >= now() + FALLBACK - 1);
    }

    #[test]
    fn unified_limits_only_use_exhausted_windows() {
        let mut h = HeaderMap::new();
        h.insert(
            "anthropic-ratelimit-unified-5h-reset",
            "300".parse().unwrap(),
        );
        h.insert(
            "anthropic-ratelimit-unified-7d-reset",
            "500".parse().unwrap(),
        );
        h.insert(
            "anthropic-ratelimit-unified-7d-utilization",
            "0.9".parse().unwrap(),
        );
        assert_eq!(from_headers(&h, 100), None);
        h.insert(
            "anthropic-ratelimit-unified-5h-utilization",
            "1.0".parse().unwrap(),
        );
        assert_eq!(from_headers(&h, 100), Some(300));
        h.insert(
            "anthropic-ratelimit-unified-7d-surpassed-threshold",
            "true".parse().unwrap(),
        );
        assert_eq!(from_headers(&h, 100), Some(500));
        h.insert("retry-after", "3".parse().unwrap());
        assert_eq!(from_headers(&h, 100), Some(103));
        assert_eq!(
            from_body(&json!({"error":{"resets_at":"300"}}), 100),
            Some(300)
        );
        assert_eq!(
            from_body(
                &json!({"error":{"resets_at":"99","resets_in_seconds":"1.1"}}),
                100
            ),
            Some(102)
        );
        assert_eq!(
            from_body(&json!({"error":{"resets_in_seconds":"NaN"}}), 100),
            None
        );
    }

    #[test]
    fn rejected_windows_accept_milliseconds_and_ignore_stale_or_implausible_resets() {
        let at = 1_700_000_000;
        let mut h = HeaderMap::new();
        let short = "anthropic-ratelimit-unified-5h-reset";
        let long = "anthropic-ratelimit-unified-7d-reset";
        h.insert(short, "1700000010250".parse().unwrap());
        h.insert(long, "1700000123".parse().unwrap());
        h.insert(
            "anthropic-ratelimit-unified-7d-status",
            "allowed".parse().unwrap(),
        );
        assert_eq!(from_headers(&h, at), None);
        h.insert(
            "anthropic-ratelimit-unified-5h-status",
            " ReJeCtEd ".parse().unwrap(),
        );
        assert_eq!(from_headers(&h, at), Some(at + 11));
        h.insert(
            "anthropic-ratelimit-unified-7d-status",
            "rejected".parse().unwrap(),
        );
        assert_eq!(from_headers(&h, at), Some(at + 123));
        h.insert(long, "1699999999999".parse().unwrap());
        assert_eq!(from_headers(&h, at), Some(at + 11));
        h.insert(short, (at + 6 * 3600 + 1).to_string().parse().unwrap());
        h.insert(long, (at + 8 * 86400 + 1).to_string().parse().unwrap());
        assert_eq!(from_headers(&h, at), None);
        h.insert(long, ((at + 8 * 86400) * 1000).to_string().parse().unwrap());
        assert_eq!(from_headers(&h, at), Some(at + MAX_DELAY));
    }

    #[test]
    fn absolute_resets_round_up_but_relative_delays_stay_in_seconds() {
        let at = 1_700_000_000;
        let mut h = HeaderMap::new();
        h.insert(
            "anthropic-ratelimit-requests-remaining",
            "0".parse().unwrap(),
        );
        h.insert(
            "anthropic-ratelimit-requests-reset",
            "2023-11-14T22:13:20.200Z".parse().unwrap(),
        );
        assert_eq!(from_headers(&h, at), Some(at + 1));
        h.insert("x-codex-primary-used-percent", "100".parse().unwrap());
        h.insert("x-codex-primary-reset-at", "1700000012000".parse().unwrap());
        h.insert("x-codex-primary-reset-after-seconds", "55".parse().unwrap());
        assert_eq!(from_headers(&h, at), Some(at + 12));
        h.insert("x-codex-primary-reset-at", "1699999999500".parse().unwrap());
        assert_eq!(from_headers(&h, at), Some(at + 55));
        assert_eq!(
            from_body(&json!({"error":{"resets_at":"1700000001200"}}), at),
            Some(at + 2)
        );
        assert_eq!(
            from_body(
                &json!({"error":{"resets_at":1700000000000_i64,"resets_in_seconds":30}}),
                at
            ),
            Some(at + 30)
        );
    }

    #[test]
    fn only_exhausted_windows_and_valid_body_hints_count() {
        let mut headers = HeaderMap::new();
        headers.insert("x-codex-primary-used-percent", "12.5".parse().unwrap());
        headers.insert(
            "x-codex-primary-reset-after-seconds",
            "55000".parse().unwrap(),
        );
        headers.insert("x-codex-secondary-used-percent", "100".parse().unwrap());
        headers.insert(
            "x-codex-secondary-reset-after-seconds",
            "10".parse().unwrap(),
        );
        assert_eq!(from_headers(&headers, 100), Some(110));
        headers.insert("x-codex-primary-used-percent", "100".parse().unwrap());
        assert_eq!(from_headers(&headers, 100), Some(55100));
        assert_eq!(
            from_body(&json!({"error":{"resets_at":500}}), 100),
            Some(500)
        );
        assert_eq!(
            from_body(
                &json!({"error":{"resets_at":99,"resets_in_seconds":20}}),
                100
            ),
            Some(120)
        );
        assert_eq!(
            from_body(
                &json!({"error":{"resets_at":-1,"message":"in 5 hours"}}),
                100
            ),
            None
        );
    }
}
