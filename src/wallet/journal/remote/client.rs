//! Transport for the write-once receipt store. Only the gateway has the
//! Fernet key. The caller verifies the identities inside each decrypted receipt.
use crate::{Error, Result};
use base64::{Engine, engine::general_purpose::URL_SAFE};
use fernet::Fernet;
use reqwest::{StatusCode, Url, header};
use sha2::{Digest, Sha256};
use std::{
    net::{IpAddr, SocketAddr},
    time::Duration,
};

const MAX_CIPHERTEXT: usize = 2 * 1024 * 1024;
const TIMEOUT: Duration = Duration::from_secs(2);
const METER: header::HeaderName = header::HeaderName::from_static("x-bitapi-meter");

pub(super) struct Client {
    http: reqwest::Client,
    origin: Url,
    cipher: Fernet,
}

fn invalid_config() -> anyhow::Error {
    anyhow::anyhow!(
        "远程计量配置无效，请检查 BITAPI_METER_REMOTE_URL、BITAPI_METER_REMOTE_TOKEN 和 BITAPI_METER_REMOTE_KEY"
    )
}

fn unavailable() -> Error {
    Error::upstream("远程计量请求失败")
}

fn invalid_receipt() -> Error {
    Error::conflict("远程计量凭据校验失败")
}

fn lower_hex(raw: &str, len: usize) -> bool {
    raw.len() == len && raw.bytes().all(|b| matches!(b, b'0'..=b'9' | b'a'..=b'f'))
}

fn etag(bytes: &[u8]) -> String {
    format!("\"{:x}\"", Sha256::digest(bytes))
}

fn single_header(response: &reqwest::Response, name: header::HeaderName) -> Option<&str> {
    let headers = response.headers().get_all(name);
    let mut values = headers.iter();
    let value = values.next()?.to_str().ok()?;
    values.next().is_none().then_some(value)
}

async fn read_limited(mut res: reqwest::Response, limit: usize) -> Result<Vec<u8>> {
    if res.content_length().is_some_and(|n| n > limit as u64) {
        return Err(invalid_receipt());
    }
    let mut bytes = Vec::new();
    while let Some(chunk) = res.chunk().await.map_err(|_| unavailable())? {
        if chunk.len() > limit - bytes.len() {
            return Err(invalid_receipt());
        }
        bytes.extend_from_slice(&chunk);
    }
    Ok(bytes)
}

fn parse_list(bytes: &[u8], after: &str) -> Result<Vec<String>> {
    let ids: Vec<String> = serde_json::from_slice(bytes).map_err(|_| invalid_receipt())?;
    let mut previous = after;
    if ids.len() > 64 {
        return Err(invalid_receipt());
    }
    for id in &ids {
        if !lower_hex(id, 32) || id.as_str() <= previous {
            return Err(invalid_receipt());
        }
        previous = id;
    }
    Ok(ids)
}

impl Client {
    pub(super) fn from_env() -> anyhow::Result<Option<Self>> {
        let read = |key: &str| match std::env::var(key) {
            Ok(value) => Ok(value),
            Err(std::env::VarError::NotPresent) => Ok(String::new()),
            Err(_) => Err(invalid_config()),
        };
        Self::configured(
            &read("BITAPI_METER_REMOTE_URL")?,
            &read("BITAPI_METER_REMOTE_TOKEN")?,
            &read("BITAPI_METER_REMOTE_KEY")?,
        )
    }

    fn configured(raw: &str, token: &str, key: &str) -> anyhow::Result<Option<Self>> {
        if raw.is_empty() && token.is_empty() && key.is_empty() {
            return Ok(None);
        }
        // Check the literal authority too: URL parsing normalizes /../, empty
        // userinfo and backslashes before the parsed path is available.
        let (scheme, rest) = raw.split_once("://").ok_or_else(invalid_config)?;
        let authority = rest.strip_suffix('/').unwrap_or(rest);
        let origin = Url::parse(raw).map_err(|_| invalid_config())?;
        let loopback = authority
            .parse::<SocketAddr>()
            .map(|a| a.ip())
            .or_else(|_| authority.trim_matches(['[', ']']).parse::<IpAddr>())
            .is_ok_and(|ip| ip.is_loopback());
        if authority.is_empty()
            || !scheme.eq_ignore_ascii_case(origin.scheme())
            || authority.contains(['/', '\\', '@', '?', '#'])
            || authority.ends_with(':')
            || raw.chars().any(|c| c.is_control() || c.is_whitespace())
            || origin.host().is_none()
            || origin.path() != "/"
            || origin.port() == Some(0)
            || !(origin.scheme() == "https" || origin.scheme() == "http" && loopback)
            || !crate::meter_store::valid_token(token)
            || key.trim_end_matches('=') == token.trim_end_matches('=')
            || !URL_SAFE.decode(key).is_ok_and(|k| k.len() == 32)
        {
            return Err(invalid_config());
        }
        let cipher = Fernet::new(key).ok_or_else(invalid_config)?;
        let mut auth = header::HeaderValue::from_str(&format!("Bearer {token}"))
            .map_err(|_| invalid_config())?;
        auth.set_sensitive(true);
        let mut headers = header::HeaderMap::new();
        headers.insert(header::AUTHORIZATION, auth);
        // The common client disables redirects and environment proxies.
        // The total request timeout includes reading the response body.
        let http = crate::outbound::http_client()
            .default_headers(headers)
            .connect_timeout(TIMEOUT)
            .timeout(TIMEOUT)
            .build()
            .map_err(|_| invalid_config())?;
        Ok(Some(Self {
            http,
            origin,
            cipher,
        }))
    }

    fn record(&self, journal: &str, nonce: &str) -> Result<Url> {
        if !lower_hex(journal, 32) || !lower_hex(nonce, 32) {
            return Err(Error::bad("远程计量标识无效"));
        }
        let mut url = self.origin.clone();
        url.set_path(&format!("/v1/meters/{journal}/{nonce}"));
        Ok(url)
    }

    pub(super) async fn put(&self, journal: &str, nonce: &str, payload: &str) -> Result<()> {
        let url = self.record(journal, nonce)?;
        let oversized = || Error::bad("远程计量凭据过大");
        if payload.len() > MAX_CIPHERTEXT {
            return Err(oversized());
        }
        let encrypted = self.cipher.encrypt(payload.as_bytes());
        if encrypted.len() > MAX_CIPHERTEXT {
            return Err(oversized());
        }
        let expected = etag(encrypted.as_bytes());
        match self.http.put(url).body(encrypted.into_bytes()).send().await {
            Ok(res) if matches!(res.status(), StatusCode::CREATED | StatusCode::NO_CONTENT) => {
                if single_header(&res, header::ETAG) != Some(expected.as_str()) {
                    return Err(invalid_receipt());
                }
                return Ok(());
            }
            Ok(res) if res.status() != StatusCode::CONFLICT => return Err(unavailable()),
            _ => (),
        }
        // Fernet randomizes each encryption. After a lost acknowledgment or
        // conflict only the authenticated plaintext can prove an earlier PUT.
        match self.get(journal, nonce).await? {
            Some((stored, _)) if stored == payload => Ok(()),
            Some(_) => Err(Error::conflict("远程计量凭据与本次写入不一致")),
            None => Err(unavailable()),
        }
    }

    pub(super) async fn get(&self, journal: &str, nonce: &str) -> Result<Option<(String, String)>> {
        let url = self.record(journal, nonce)?;
        let res = self.http.get(url).send().await.map_err(|_| unavailable())?;
        match res.status() {
            // A reverse proxy's generic 404 is not proof the store was reached.
            StatusCode::NOT_FOUND if single_header(&res, METER) == Some("missing") => {
                return Ok(None);
            }
            StatusCode::OK => (),
            _ => return Err(unavailable()),
        }
        let tag = single_header(&res, header::ETAG)
            .ok_or_else(invalid_receipt)?
            .to_owned();
        let bytes = read_limited(res, MAX_CIPHERTEXT).await?;
        if tag != etag(&bytes) {
            return Err(invalid_receipt());
        }
        let ciphertext = std::str::from_utf8(&bytes).map_err(|_| invalid_receipt())?;
        let raw = self
            .cipher
            .decrypt(ciphertext)
            .map_err(|_| invalid_receipt())?;
        let payload = String::from_utf8(raw).map_err(|_| invalid_receipt())?;
        Ok(Some((payload, tag)))
    }

    async fn require_ack(request: reqwest::RequestBuilder, expected: &str) -> Result<()> {
        let res = request.send().await.map_err(|_| unavailable())?;
        if res.status() == StatusCode::NO_CONTENT && single_header(&res, METER) == Some(expected) {
            Ok(())
        } else {
            Err(unavailable())
        }
    }

    pub(super) async fn confirm_absent(&self, journal: &str, nonce: &str) -> Result<()> {
        // A concurrent PUT may have arrived since GET. Retry from GET on conflict.
        let url = self.record(journal, nonce)?;
        Self::require_ack(self.http.post(url), "absent").await
    }

    pub(super) async fn probe(&self, journal: &str) -> Result<()> {
        // Legacy stores reject query parameters instead of saving a probe as a receipt.
        let url = self.record(journal, &crate::auth::random_hex::<16>())?;
        let request = self
            .http
            .put(url)
            .query(&[("probe", "1")])
            .body(crate::meter_store::PROBE_BODY);
        Self::require_ack(request, "writable").await
    }

    pub(super) async fn list(&self, journal: &str, after: &str) -> Result<Vec<String>> {
        if !lower_hex(journal, 32) || !after.is_empty() && !lower_hex(after, 32) {
            return Err(Error::bad("远程计量分页标识无效"));
        }
        let mut url = self.origin.clone();
        url.set_path(&format!("/v1/meters/{journal}"));
        let res = self
            .http
            .get(url)
            .query(&[("after", after)])
            .send()
            .await
            .map_err(|_| unavailable())?;
        if res.status() != StatusCode::OK {
            return Err(unavailable());
        }
        let bytes = read_limited(res, 16 * 1024).await?;
        parse_list(&bytes, after)
    }

    pub(super) async fn delete(&self, journal: &str, nonce: &str, etag: &str) -> Result<()> {
        let url = self.record(journal, nonce)?;
        if !etag
            .strip_prefix('"')
            .and_then(|s| s.strip_suffix('"'))
            .is_some_and(|s| lower_hex(s, 64))
        {
            return Err(invalid_receipt());
        }
        let res = self
            .http
            .delete(url)
            .header(header::IF_MATCH, etag)
            .send()
            .await
            .map_err(|_| unavailable())?;
        match res.status() {
            StatusCode::NO_CONTENT | StatusCode::NOT_FOUND => Ok(()),
            _ => Err(unavailable()),
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use axum::{
        Router,
        body::Bytes,
        http::{HeaderMap, Method, Uri},
        response::{IntoResponse, Response},
    };
    use std::sync::{
        Arc,
        atomic::{AtomicUsize, Ordering},
    };

    const JOURNAL: &str = "0123456789abcdef0123456789abcdef";
    const NONCE: &str = "fedcba9876543210fedcba9876543210";
    const TOKEN: &str = "test-only-store-authentication-token";

    #[test]
    fn remote_requires_an_origin_and_two_distinct_secrets() {
        let key = URL_SAFE.encode([0xfb; 32]);
        let secure = "https://meter.example.invalid";
        assert!(Client::configured("", "", "").unwrap().is_none());
        for origin in [secure, "http://127.0.0.1:8421", "http://[::1]/"] {
            assert!(Client::configured(origin, TOKEN, &key).unwrap().is_some());
        }
        for origin in [
            "",
            "http://localhost",
            "http://192.0.2.1",
            "http://127.1",
            "https://name:password@meter.invalid",
            "https://@meter.invalid",
            "https://meter.invalid/path",
            "https://meter.invalid//",
            "https://meter.invalid/../",
            "https://meter.invalid/%2E",
            "https://meter.invalid?",
            "https://meter.invalid#",
            "https://meter.invalid\\",
            "https://meter.invalid:\n443",
        ] {
            let err = Client::configured(origin, TOKEN, &key).err().unwrap();
            let message = format!("{err:?}");
            assert!(!message.contains(TOKEN) && !message.contains(&key));
            assert!(!message.contains("password"));
        }
        assert!(Client::configured(secure, "", &key).is_err());
        assert!(Client::configured(secure, "short", &key).is_err());
        assert!(Client::configured(secure, TOKEN, "").is_err());
        assert!(Client::configured(secure, TOKEN, &URL_SAFE.encode([0; 31])).is_err());
        assert!(Client::configured(secure, key.trim_end_matches('='), &key).is_err());
    }

    #[test]
    fn remote_pagination_rejects_ambiguous_or_nonadvancing_pages() {
        let ids: Vec<_> = (0..65).map(|i| format!("{i:032x}")).collect();
        let page = |v: &[String], cursor: &str| parse_list(&serde_json::to_vec(v).unwrap(), cursor);
        assert_eq!(page(&ids[1..], &ids[0]).unwrap(), ids[1..]);
        assert!(page(&ids, "").is_err());
        assert!(page(&ids[1..2], &ids[1]).is_err());
        assert!(page(&ids[1..2], &ids[2]).is_err());
        assert!(page(&[ids[1].clone(), ids[1].clone()], "").is_err());
        assert!(page(&[ids[2].clone(), ids[1].clone()], "").is_err());
        assert!(page(&[NONCE.to_uppercase()], "").is_err());
        assert!(parse_list(b"[null]", "").is_err());
    }

    #[tokio::test]
    async fn remote_rejects_chunked_ciphertext_over_the_limit() {
        let stream = tokio_stream::iter([
            Ok::<_, std::io::Error>(Bytes::from(vec![0; MAX_CIPHERTEXT])),
            Ok(Bytes::from_static(b"x")),
        ]);
        let response = axum::http::Response::new(reqwest::Body::wrap_stream(stream));
        let err = read_limited(response.into(), MAX_CIPHERTEXT)
            .await
            .unwrap_err();
        assert_eq!(err.0, StatusCode::CONFLICT);
    }

    async fn fixture(app: Router) -> (Client, tokio::task::JoinHandle<()>) {
        let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
        let origin = format!("http://{}", listener.local_addr().unwrap());
        let client = Client::configured(&origin, TOKEN, &URL_SAFE.encode([7; 32]))
            .unwrap()
            .unwrap();
        let task = tokio::spawn(async move { axum::serve(listener, app).await.unwrap() });
        (client, task)
    }

    #[tokio::test]
    async fn remote_probe_requires_authenticated_object_put_and_unique_writable_ack() {
        let nonces = Arc::new(std::sync::Mutex::new(std::collections::HashSet::new()));
        let seen = nonces.clone();
        let app = Router::new().fallback(
            move |method: Method, uri: Uri, headers: HeaderMap, body: Bytes| {
                let seen = seen.clone();
                async move {
                    if uri.path() == "/redirected" {
                        return (StatusCode::NO_CONTENT, [(METER, "writable")]).into_response();
                    }
                    assert_eq!(method, Method::PUT);
                    assert_eq!(uri.query(), Some("probe=1"));
                    let nonce = uri
                        .path()
                        .strip_prefix(&format!("/v1/meters/{JOURNAL}/"))
                        .unwrap();
                    assert!(lower_hex(nonce, 32));
                    let n = {
                        let mut seen = seen.lock().unwrap();
                        let n = seen.len();
                        assert!(seen.insert(nonce.to_owned()));
                        n
                    };
                    assert_eq!(
                        headers[header::AUTHORIZATION].to_str().unwrap(),
                        format!("Bearer {TOKEN}")
                    );
                    assert_eq!(body.as_ref(), crate::meter_store::PROBE_BODY);
                    let ok = StatusCode::NO_CONTENT;
                    let marker = [(METER, "writable")];
                    match n {
                        0 => ok.into_response(),
                        1 => (ok, [(METER, "absent")]).into_response(),
                        2 => {
                            let mut res = (ok, marker).into_response();
                            res.headers_mut()
                                .append(METER, header::HeaderValue::from_static("writable"));
                            res
                        }
                        3 => (ok, [(METER, "writable, writable")]).into_response(),
                        4 => (StatusCode::OK, marker).into_response(),
                        5 => (StatusCode::UNAUTHORIZED, marker).into_response(),
                        6 => (StatusCode::SERVICE_UNAVAILABLE, marker).into_response(),
                        7 => (StatusCode::FORBIDDEN, marker).into_response(),
                        8 => (StatusCode::CREATED, marker).into_response(),
                        9 => axum::response::Redirect::temporary("/redirected").into_response(),
                        _ => (ok, marker).into_response(),
                    }
                }
            },
        );
        let (client, task) = fixture(app).await;
        assert_eq!(
            client.probe(&JOURNAL.to_uppercase()).await.unwrap_err().0,
            StatusCode::BAD_REQUEST
        );
        for _ in 0..10 {
            assert_eq!(
                client.probe(JOURNAL).await.unwrap_err().0,
                StatusCode::BAD_GATEWAY
            );
        }
        client.probe(JOURNAL).await.unwrap();
        assert_eq!(nonces.lock().unwrap().len(), 11);
        task.abort();
    }

    #[tokio::test]
    async fn remote_absence_requires_a_single_store_marker_and_confirmation() {
        let app = Router::new().fallback(
            |method: Method, uri: Uri, headers: HeaderMap, body: Bytes| async move {
                assert_eq!(
                    headers[header::AUTHORIZATION].to_str().unwrap(),
                    format!("Bearer {TOKEN}")
                );
                assert!(body.is_empty());
                let nonce = uri
                    .path()
                    .strip_prefix(&format!("/v1/meters/{JOURNAL}/"))
                    .unwrap();
                let (status, marker, wrong) = match method {
                    Method::GET => (StatusCode::NOT_FOUND, "missing", "absent"),
                    Method::POST => (StatusCode::NO_CONTENT, "absent", "missing"),
                    _ => return StatusCode::METHOD_NOT_ALLOWED.into_response(),
                };
                match nonce.as_bytes().last().copied().unwrap() {
                    b'0' => (status, [(METER, marker)]).into_response(),
                    b'1' => status.into_response(),
                    b'2' => (status, [(METER, wrong)]).into_response(),
                    b'3' => {
                        let mut res = (status, [(METER, marker)]).into_response();
                        res.headers_mut()
                            .append(METER, header::HeaderValue::from_static(marker));
                        res
                    }
                    b'4' => (status, [(METER, format!("{marker}, {marker}"))]).into_response(),
                    b'5' => (StatusCode::CONFLICT, [(METER, marker)]).into_response(),
                    _ => (StatusCode::OK, [(METER, marker)]).into_response(),
                }
            },
        );
        let (client, task) = fixture(app).await;
        assert!(client.get(JOURNAL, NONCE).await.unwrap().is_none());
        client.confirm_absent(JOURNAL, NONCE).await.unwrap();
        for n in 1..=5 {
            let nonce = format!("{n:032x}");
            assert_eq!(
                client.get(JOURNAL, &nonce).await.unwrap_err().0,
                StatusCode::BAD_GATEWAY
            );
        }
        for n in 1..=6 {
            let nonce = format!("{n:032x}");
            assert_eq!(
                client.confirm_absent(JOURNAL, &nonce).await.unwrap_err().0,
                StatusCode::BAD_GATEWAY
            );
        }
        assert_eq!(
            client
                .confirm_absent(JOURNAL, "../other")
                .await
                .unwrap_err()
                .0,
            StatusCode::BAD_REQUEST
        );
        task.abort();
    }

    #[tokio::test]
    async fn lost_put_ack_and_conflicts_require_the_same_authenticated_plaintext() {
        let saved = Arc::new(tokio::sync::Mutex::new(None::<Bytes>));
        let calls = Arc::new(std::sync::Mutex::new(Vec::new()));
        let hits = calls.clone();
        let app = Router::new().fallback(
            move |method: Method, uri: Uri, headers: HeaderMap, bytes: Bytes| {
                let saved = saved.clone();
                let hits = hits.clone();
                async move {
                    assert_eq!(
                        headers[header::AUTHORIZATION].to_str().unwrap(),
                        format!("Bearer {TOKEN}")
                    );
                    if uri.to_string() == format!("/v1/meters/{JOURNAL}?after=") {
                        assert_eq!(method, Method::GET);
                        return axum::Json([NONCE]).into_response();
                    }
                    assert_eq!(uri.path(), format!("/v1/meters/{JOURNAL}/{NONCE}"));
                    hits.lock().unwrap().push(method.clone());
                    let mut slot = saved.lock().await;
                    if method == Method::PUT {
                        if slot.is_some() {
                            return StatusCode::CONFLICT.into_response();
                        }
                        assert!(
                            !std::str::from_utf8(&bytes)
                                .unwrap()
                                .contains("fixture-receipt")
                        );
                        *slot = Some(bytes);
                        drop(slot);
                        // The server committed. Drop the acknowledgment by never
                        // answering this PUT, and let the request deadline expire.
                        return std::future::pending::<Response>().await;
                    }
                    let Some(ciphertext) = slot.as_ref() else {
                        if method == Method::DELETE {
                            return StatusCode::NOT_FOUND.into_response();
                        }
                        return (StatusCode::NOT_FOUND, [(METER, "missing")]).into_response();
                    };
                    let tag = etag(ciphertext);
                    if method == Method::DELETE {
                        assert_eq!(headers[header::IF_MATCH].to_str().unwrap(), tag);
                        *slot = None;
                        return StatusCode::NO_CONTENT.into_response();
                    }
                    assert_eq!(method, Method::GET);
                    ([(header::ETAG, tag)], ciphertext.clone()).into_response()
                }
            },
        );
        let (client, task) = fixture(app).await;
        for _ in 0..2 {
            client.put(JOURNAL, NONCE, "fixture-receipt").await.unwrap();
        }
        let err = client.put(JOURNAL, NONCE, "different").await.unwrap_err();
        assert_eq!(err.0, StatusCode::CONFLICT);
        assert_eq!(
            *calls.lock().unwrap(),
            [
                Method::PUT,
                Method::GET,
                Method::PUT,
                Method::GET,
                Method::PUT,
                Method::GET,
            ]
        );
        assert_eq!(client.list(JOURNAL, "").await.unwrap(), [NONCE]);
        let (plain, tag) = client.get(JOURNAL, NONCE).await.unwrap().unwrap();
        assert_eq!(plain, "fixture-receipt");
        client.delete(JOURNAL, NONCE, &tag).await.unwrap();
        client.delete(JOURNAL, NONCE, &tag).await.unwrap();
        assert!(client.get(JOURNAL, NONCE).await.unwrap().is_none());
        task.abort();
    }

    #[tokio::test]
    async fn remote_checks_receipts_and_never_follows_redirects() {
        let redirects = Arc::new(AtomicUsize::new(0));
        let hits = redirects.clone();
        let app = Router::new().fallback(move |uri: Uri, body: Bytes| {
            let hits = hits.clone();
            async move {
                if uri.path() == "/redirected" {
                    hits.fetch_add(1, Ordering::SeqCst);
                    return StatusCode::NOT_FOUND.into_response();
                }
                match uri.path().as_bytes().last().copied().unwrap() {
                    b'0' => (StatusCode::CREATED, [(header::ETAG, etag(&body))]).into_response(),
                    b'1' => {
                        (StatusCode::NO_CONTENT, [(header::ETAG, etag(b"wrong"))]).into_response()
                    }
                    b'2' => ([(header::ETAG, etag(b"wrong"))], "invalid").into_response(),
                    b'3' => ([(header::ETAG, etag(b"invalid"))], "invalid").into_response(),
                    b'4' => {
                        ([(header::ETAG, etag(b""))], vec![0u8; MAX_CIPHERTEXT + 1]).into_response()
                    }
                    b'5' => StatusCode::UNAUTHORIZED.into_response(),
                    b'6' => StatusCode::SERVICE_UNAVAILABLE.into_response(),
                    _ => axum::response::Redirect::temporary("/redirected").into_response(),
                }
            }
        });
        let (client, task) = fixture(app).await;
        client
            .put(JOURNAL, &"0".repeat(32), "sample")
            .await
            .unwrap();
        assert!(
            client
                .put(JOURNAL, &"1".repeat(32), "sample")
                .await
                .is_err()
        );
        for n in 2..=7 {
            let error = client.get(JOURNAL, &format!("{n:032x}")).await.unwrap_err();
            assert_eq!(
                error.0,
                if n <= 4 {
                    StatusCode::CONFLICT
                } else {
                    StatusCode::BAD_GATEWAY
                }
            );
        }
        assert!(
            client
                .put(JOURNAL, &"7".repeat(32), "sample")
                .await
                .is_err()
        );
        assert_eq!(redirects.load(Ordering::SeqCst), 0);
        assert!(client.record(JOURNAL, "../other").is_err());
        assert!(client.record(&JOURNAL.to_uppercase(), NONCE).is_err());
        assert!(client.delete(JOURNAL, NONCE, "*").await.is_err());
        assert!(client.list(JOURNAL, "?").await.is_err());
        assert!(
            client
                .put(JOURNAL, NONCE, &"x".repeat(MAX_CIPHERTEXT))
                .await
                .is_err()
        );
        task.abort();
    }
}
