use crate::repo::RepoError;
use crate::store::StoreError;
use axum::http::StatusCode;
use axum::response::{IntoResponse, Response};
use axum::Json;
use serde_json::json;

#[derive(Debug)]
pub struct ApiError {
    pub status: StatusCode,
    pub message: String,
    /// Sent as `Retry-After` (seconds) on rate-limit responses.
    pub retry_after: Option<u64>,
    /// An ordinary answer, not a refusal: kept out of the log (see `request_log::Expected`).
    pub expected: bool,
    /// More to say than the message, merged into the JSON body beside `error`.
    pub fields: Option<serde_json::Map<String, serde_json::Value>>,
}

impl ApiError {
    pub fn new(status: StatusCode, message: impl Into<String>) -> Self {
        Self {
            status,
            message: message.into(),
            retry_after: None,
            expected: false,
            fields: None,
        }
    }
    pub fn with_fields(self, fields: serde_json::Value) -> Self {
        Self {
            fields: match fields {
                serde_json::Value::Object(m) => Some(m),
                _ => None,
            },
            ..self
        }
    }
    pub fn expected(self) -> Self {
        Self {
            expected: true,
            ..self
        }
    }
    pub fn too_many(message: impl Into<String>, retry_after_secs: u64) -> Self {
        Self {
            retry_after: Some(retry_after_secs),
            ..Self::new(StatusCode::TOO_MANY_REQUESTS, message)
        }
    }
    /// Every streaming slot is in use (see `AppState::try_stream_slot`).
    pub fn busy() -> Self {
        Self {
            retry_after: Some(5),
            ..Self::new(
                StatusCode::SERVICE_UNAVAILABLE,
                "the server is busy with other transfers; try again in a moment",
            )
        }
    }
    pub fn bad_request(message: impl Into<String>) -> Self {
        Self::new(StatusCode::BAD_REQUEST, message)
    }
    pub fn forbidden(message: impl Into<String>) -> Self {
        Self::new(StatusCode::FORBIDDEN, message)
    }
    pub fn conflict(message: impl Into<String>) -> Self {
        Self::new(StatusCode::CONFLICT, message)
    }
    pub fn not_found(message: impl Into<String>) -> Self {
        Self::new(StatusCode::NOT_FOUND, message)
    }
    pub fn unauthorized() -> Self {
        Self::new(StatusCode::UNAUTHORIZED, "login required")
    }
    pub fn internal(err: impl std::fmt::Display) -> Self {
        tracing_log(&err.to_string());
        Self::new(StatusCode::INTERNAL_SERVER_ERROR, "internal error")
    }
}

/// A task that panicked or was cancelled is an internal error; what `work` returns is passed
/// through.
pub async fn blocking<T: Send + 'static>(
    work: impl FnOnce() -> T + Send + 'static,
) -> Result<T, ApiError> {
    tokio::task::spawn_blocking(work)
        .await
        .map_err(ApiError::internal)
}

/// Server-side detail goes to the log only; clients get a generic message.
fn tracing_log(msg: &str) {
    log_error!("api", "internal error: {msg}");
}

impl From<RepoError> for ApiError {
    fn from(e: RepoError) -> Self {
        match e {
            RepoError::NotFound(m) => Self::not_found(format!("not found: {m}")),
            RepoError::Forbidden(m) => Self::forbidden(m),
            RepoError::AlreadyExists(m) => {
                Self::new(StatusCode::CONFLICT, format!("already exists: {m}"))
            }
            RepoError::Invalid(m) => Self::bad_request(m),
            RepoError::Ambiguous(m) => Self::bad_request(format!("ambiguous reference: {m}")),
            RepoError::Store(StoreError::Missing(_)) => Self::new(
                StatusCode::SERVICE_UNAVAILABLE,
                "file data is not available on this node",
            ),
            other => Self::internal(other),
        }
    }
}

impl From<StoreError> for ApiError {
    fn from(e: StoreError) -> Self {
        RepoError::Store(e).into()
    }
}

impl IntoResponse for ApiError {
    fn into_response(self) -> Response {
        let mut body = self.fields.unwrap_or_default();
        body.insert("error".into(), json!(&self.message));
        let mut res = (self.status, Json(serde_json::Value::Object(body))).into_response();
        res.extensions_mut()
            .insert(super::request_log::LoggedError(self.message));
        if self.expected {
            res.extensions_mut().insert(super::request_log::Expected);
        }
        if let Some(wait) = self.retry_after {
            res.headers_mut()
                .insert(axum::http::header::RETRY_AFTER, wait.into());
        }
        res
    }
}

pub type ApiResult<T> = Result<T, ApiError>;

/// The reply of a write that has nothing to report: `{"ok": true}`.
pub fn ok_reply() -> ApiResult<Json<serde_json::Value>> {
    Ok(Json(json!({ "ok": true })))
}
