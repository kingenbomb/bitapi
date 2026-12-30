//! Public HTTP errors and private diagnostics share an envelope. Only the
//! response projection below decides which fields leave the server.
use crate::logging;
use axum::{
    Json,
    http::StatusCode,
    response::{IntoResponse, Response},
};
use serde_json::{Value, json};

#[derive(Debug, Clone, Default)]
struct ErrorInfo {
    details: Option<Value>,
    code: Option<&'static str>,
    request_id: Option<String>,
    log_reason: Option<String>,
    upstream_http: Option<StatusCode>,
    // Internal meter for an unsuccessful collected Responses stream.
    // Never included in the public error response.
    upstream_usage: Option<Value>,
    // In-band errors have an HTTP 200 envelope. Only explicit server
    // failures should increment the channel's circuit breaker.
    in_band_channel_fault: Option<bool>,
    duplicate_request: bool,
    retry_until: Option<i64>,
}
#[derive(Debug, Clone)]
pub struct Error(pub StatusCode, pub String, Option<Box<ErrorInfo>>);
pub type Result<T> = std::result::Result<T, Error>;
impl Error {
    pub fn new(status: StatusCode, message: String) -> Self {
        Self(status, message, None)
    }
    fn info_mut(&mut self) -> &mut ErrorInfo {
        self.2.get_or_insert_with(Default::default)
    }
    pub(crate) fn code(&self) -> Option<&'static str> {
        self.2.as_ref()?.code
    }
    pub(crate) fn in_band_channel_fault(&self) -> Option<bool> {
        self.2.as_ref()?.in_band_channel_fault
    }
    pub(crate) fn with_in_band_channel_fault(mut self, fault: bool) -> Self {
        self.info_mut().in_band_channel_fault = Some(fault);
        self
    }
    pub(crate) fn with_interrupted_usage(mut self, usage: Option<Value>) -> Self {
        if usage.is_some() {
            self.info_mut().upstream_usage = usage;
        }
        self
    }
    pub(crate) fn take_interrupted_usage(&mut self) -> Option<Value> {
        self.2.as_mut()?.upstream_usage.take()
    }
    pub(crate) fn retry_until(&self) -> Option<i64> {
        self.2.as_ref()?.retry_until
    }
    pub(crate) fn with_retry_until(mut self, deadline: Option<i64>) -> Self {
        self.info_mut().retry_until = deadline;
        self
    }
    pub(crate) fn payment(code: &str, message: String, mut details: Value) -> Self {
        details["code"] = json!(code);
        details["message"] = json!(message);
        Self(
            StatusCode::PAYMENT_REQUIRED,
            message,
            Some(Box::new(ErrorInfo {
                details: Some(details),
                ..Default::default()
            })),
        )
    }
    pub(crate) fn with_code(mut self, code: &'static str) -> Self {
        self.info_mut().code = Some(code);
        self
    }
    pub(crate) fn with_request_id(mut self, id: String) -> Self {
        self.info_mut().request_id = Some(id);
        self
    }
    /// Marks an HTTP error received from the dispatched model request.
    pub fn with_upstream_http(self) -> Self {
        let status = self.0;
        self.with_upstream_http_status(status)
    }
    /// Retain the model response status when an adapter maps the public error.
    pub fn with_upstream_http_status(mut self, status: StatusCode) -> Self {
        self.info_mut().upstream_http = Some(status);
        self
    }
    pub(crate) fn upstream_http_status(&self) -> Option<StatusCode> {
        self.2.as_ref().and_then(|info| info.upstream_http)
    }
    // Extension messages can contain request or provider data. Keep their public
    // response unchanged, but only persist a gateway-authored explanation.
    pub fn with_log_reason(mut self, reason: impl Into<String>) -> Self {
        self.info_mut().log_reason = Some(reason.into());
        self
    }
    pub(crate) fn log_reason(&self) -> String {
        let reason = self
            .2
            .as_ref()
            .and_then(|info| info.log_reason.as_deref())
            .unwrap_or(&self.1);
        match reason {
            "internal error" => "网关内部错误".into(),
            "not found" => "请求的资源不存在".into(),
            "invalid or expired token" => "身份验证失败".into(),
            s => logging::field(s),
        }
    }
    pub fn bad(s: impl Into<String>) -> Self {
        Self::new(StatusCode::BAD_REQUEST, s.into())
    }
    pub fn forbidden(s: impl Into<String>) -> Self {
        Self::new(StatusCode::FORBIDDEN, s.into())
    }
    pub fn unauthorized() -> Self {
        Self::new(StatusCode::UNAUTHORIZED, "invalid or expired token".into())
    }
    pub fn conflict(s: impl Into<String>) -> Self {
        Self::new(StatusCode::CONFLICT, s.into())
    }
    pub(crate) fn duplicate_request() -> Self {
        let mut error = Self::conflict("该请求已处理");
        error.info_mut().duplicate_request = true;
        error
    }
    pub(crate) fn is_duplicate_request(&self) -> bool {
        self.2.as_ref().is_some_and(|info| info.duplicate_request)
    }
    pub fn missing() -> Self {
        Self::new(StatusCode::NOT_FOUND, "not found".into())
    }
    pub fn internal() -> Self {
        Self::new(StatusCode::INTERNAL_SERVER_ERROR, "internal error".into())
    }
    pub fn upstream(s: impl Into<String>) -> Self {
        Self::new(StatusCode::BAD_GATEWAY, s.into())
    }
    pub fn limited() -> Self {
        Self::new(
            StatusCode::TOO_MANY_REQUESTS,
            "请求过于频繁，请稍后重试".into(),
        )
    }
}
impl std::fmt::Display for Error {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str(&self.1)
    }
}
impl std::error::Error for Error {}
impl From<rusqlite::Error> for Error {
    fn from(e: rusqlite::Error) -> Self {
        if let Some(code) = e.sqlite_error_code() {
            if code == rusqlite::ErrorCode::ConstraintViolation {
                return Self::conflict("记录冲突或不符合约束");
            }
            eprintln!("SQLite error: {code:?}");
        } else {
            eprintln!("SQLite operation failed: {:?}", std::mem::discriminant(&e));
        }
        Self::internal()
    }
}
impl IntoResponse for Error {
    fn into_response(self) -> Response {
        let info = self.2.map(|v| *v).unwrap_or_default();
        let detail = info.details.unwrap_or(Value::String(self.1));
        let mut body = json!({"detail":detail});
        if let Some(code) = info.code {
            body["code"] = json!(code);
        }
        let mut response = (self.0, Json(body)).into_response();
        if let Some(id) = info.request_id.and_then(|s| s.parse().ok()) {
            response.headers_mut().insert("x-request-id", id);
        }
        response
    }
}

#[tokio::test]
async fn response_excludes_internal_meter_and_provider_diagnostics() {
    let mut error = Error::upstream("public")
        .with_code("unavailable")
        .with_request_id("request-1".into())
        .with_upstream_http_status(StatusCode::TOO_MANY_REQUESTS)
        .with_retry_until(Some(1234))
        .with_in_band_channel_fault(false)
        .with_log_reason("internal")
        .with_interrupted_usage(Some(json!({"input_tokens": 7})));
    let response = error.clone().into_response();
    assert_eq!(response.status(), StatusCode::BAD_GATEWAY);
    assert_eq!(response.headers()["x-request-id"], "request-1");
    let body = axum::body::to_bytes(response.into_body(), 1024)
        .await
        .unwrap();
    assert_eq!(
        serde_json::from_slice::<Value>(&body).unwrap(),
        json!({"detail":"public","code":"unavailable"})
    );
    assert_eq!(error.log_reason(), "internal");
    assert_eq!(
        error.take_interrupted_usage(),
        Some(json!({"input_tokens": 7}))
    );
    assert_eq!(error.take_interrupted_usage(), None);
}
