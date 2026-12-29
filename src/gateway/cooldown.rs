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
    from_hints(|name| headers.get(name)?.to_str().ok().map(str::trim), at)
}

pub(crate) fn from_hints<'a>(get: impl Fn(&str) -> Option<&'a str>, at: i64) -> Option<i64> {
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
        reset.and_then(|t| absolute(t, at)).or_else(|| {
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
            absolute(
                OffsetDateTime::parse(raw, &Rfc3339).ok()?.unix_timestamp(),
                at,
            )
        });
    codex.chain(limits).chain(anthropic).max()
}

pub(super) fn from_body(body: &Value, at: i64) -> Option<i64> {
    let e = &body["error"];
    e["resets_at"]
        .as_i64()
        .and_then(|t| absolute(t, at))
        .or_else(|| {
            ["resets_in_seconds", "retry_after", "retry_after_seconds"]
                .into_iter()
                .find_map(|k| delay(e[k].as_f64()?, at))
        })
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
