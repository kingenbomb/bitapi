//! Shared transport policy for outbound HTTP. Callers own deadlines, status
//! handling and any streaming protocol.
use crate::{Error, Result};
use futures_util::StreamExt;
use std::time::Duration;

pub(crate) fn http_client() -> reqwest::ClientBuilder {
    reqwest::Client::builder()
        .redirect(reqwest::redirect::Policy::none())
        .no_proxy()
        .connect_timeout(Duration::from_secs(10))
        .pool_idle_timeout(Duration::from_secs(75))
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
