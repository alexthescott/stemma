//! API error type: maps repo/store failures to HTTP statuses with JSON bodies.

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
}

impl ApiError {
    pub fn new(status: StatusCode, message: impl Into<String>) -> Self {
        Self {
            status,
            message: message.into(),
        }
    }
    pub fn bad_request(message: impl Into<String>) -> Self {
        Self::new(StatusCode::BAD_REQUEST, message)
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

/// Server-side detail goes to stderr only; clients get a generic message.
fn tracing_log(msg: &str) {
    eprintln!("internal error: {msg}");
}

impl From<RepoError> for ApiError {
    fn from(e: RepoError) -> Self {
        match e {
            RepoError::NotFound(m) => Self::not_found(format!("not found: {m}")),
            RepoError::Forbidden(m) => Self::new(StatusCode::FORBIDDEN, m),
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
        (self.status, Json(json!({ "error": self.message }))).into_response()
    }
}

pub type ApiResult<T> = Result<T, ApiError>;
