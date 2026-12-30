//! Shared transport policy for outbound HTTP. Callers own deadlines, status
//! handling and any streaming protocol.
use crate::{Error, Result};
use futures_util::StreamExt;
use std::{net::IpAddr, time::Duration};
use url::Url;

pub(crate) fn http_client() -> reqwest::ClientBuilder {
    reqwest::Client::builder()
        .redirect(reqwest::redirect::Policy::none())
        .no_proxy()
        .connect_timeout(Duration::from_secs(10))
        .pool_idle_timeout(Duration::from_secs(75))
}

pub fn base(raw: &str) -> Result<Url> {
    let u = Url::parse(raw.trim()).map_err(|_| Error::bad("上游地址格式不正确"))?;
    if !matches!(u.scheme(), "http" | "https")
        || u.host().is_none()
        || u.query().is_some()
        || u.fragment().is_some()
        || !u.username().is_empty()
        || u.password().is_some()
        || raw.contains(['\\', '\r', '\n'])
    {
        return Err(Error::bad("请填写完整的上游地址，不能包含凭据或查询参数"));
    }
    Ok(u)
}
pub(crate) fn public(ip: IpAddr) -> bool {
    match ip.to_canonical() {
        IpAddr::V4(v) => {
            let [a, b, d, _] = v.octets();
            !v.is_private()
                && !v.is_link_local()
                && !v.is_documentation()
                && !matches!(a, 0 | 127 | 224..=255)
                && !(a == 100 && (64..128).contains(&b))
                && !(a == 198 && matches!(b, 18 | 19))
                && !(a == 192 && ((b == 0 && d == 0) || (b == 88 && d == 99)))
        }
        IpAddr::V6(v) => {
            let [a, b, ..] = v.segments();
            (0x2000..0x4000).contains(&a)
                && a != 0x2002
                && !(a == 0x2001 && (b < 0x200 || b == 0xdb8))
        }
    }
}

/// Resolve once and bind the HTTP client to that exact set of public addresses.
/// This check also applies to subsequent calls to endpoints supplied by users.
pub(crate) async fn public_client(url: &Url) -> Result<reqwest::Client> {
    let host = url.host_str().ok_or_else(|| Error::bad("缺少主机名"))?;
    if url.scheme() != "https" || url.port() == Some(0) {
        return Err(Error::bad("请使用公网 HTTPS 地址"));
    }
    let port = url.port_or_known_default().unwrap_or(443);
    let resolved = match url.host() {
        Some(url::Host::Ipv4(addr)) => vec![(addr, port).into()],
        Some(url::Host::Ipv6(addr)) => vec![(addr, port).into()],
        _ => tokio::time::timeout(
            Duration::from_secs(8),
            tokio::net::lookup_host((host, port)),
        )
        .await
        .map_err(|_| Error::bad("上游地址解析超时"))?
        .map_err(|_| Error::bad("上游地址解析失败"))?
        .collect::<Vec<_>>(),
    };
    if resolved.is_empty() || resolved.iter().any(|v| !public(v.ip())) {
        return Err(Error::bad("请使用公网 HTTPS 地址"));
    }
    http_client()
        .resolve_to_addrs(host, &resolved)
        .timeout(Duration::from_secs(10))
        .build()
        .map_err(|_| Error::internal())
}

pub(crate) async fn read_response_limit(res: reqwest::Response, limit: usize) -> Result<Vec<u8>> {
    let mut bytes = Vec::new();
    let mut stream = res.bytes_stream();
    while let Some(value) = stream.next().await {
        let chunk = value.map_err(|_| Error::upstream("上游响应中断"))?;
        if bytes.len() + chunk.len() > limit {
            return Err(Error::upstream("上游响应过大"));
        }
        bytes.extend_from_slice(&chunk);
    }
    Ok(bytes)
}

pub async fn read_response(res: reqwest::Response) -> Result<Vec<u8>> {
    read_response_limit(res, 64 * 1024 * 1024).await
}
