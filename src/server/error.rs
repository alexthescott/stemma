use crate::repo::RepoError;
use crate::store::StoreError;
use axum::http::StatusCode;
use axum::response::{IntoResponse, Response};
use axum::Json;
use serde_json::json;

/// The `code` of the 409 for a save that would change nothing; clients go by it, not the words.
pub const NO_CHANGES: &str = "no_changes";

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
            other => match plain_failure(&other) {
                Some(plain) => {
                    log_warn!("api", "{}: {other}", plain.message);
                    plain
                }
                None => Self::internal(other),
            },
        }
    }
}

/// The failures a person can act on, said plainly instead of "internal error": the store's
/// drive is full, the database is busy for longer than its wait, or the system will not let
/// Stemma at the store.
fn plain_failure(e: &RepoError) -> Option<ApiError> {
    use rusqlite::ErrorCode;
    let full = || {
        ApiError::new(
            StatusCode::INSUFFICIENT_STORAGE,
            "the store's drive is full; free some room on it and try again",
        )
    };
    // On a Mac this is also a "removable volume" question not yet answered with Allow (unsigned
    // builds are asked after each update: docs/install.md).
    let refused = || {
        ApiError::new(
            StatusCode::INTERNAL_SERVER_ERROR,
            "stemma is not allowed to read or write its store. on a mac: system settings ▸ \
             privacy & security ▸ files and folders, allow stemma to use removable volumes; \
             otherwise check that your account may change the store's folder",
        )
    };
    match e {
        RepoError::Store(StoreError::Io(io)) => match io.kind() {
            std::io::ErrorKind::StorageFull => Some(full()),
            std::io::ErrorKind::PermissionDenied | std::io::ErrorKind::ReadOnlyFilesystem => {
                Some(refused())
            }
            _ => None,
        },
        RepoError::Db(crate::db::DbError::Sqlite(rusqlite::Error::SqliteFailure(f, _))) => {
            match f.code {
                ErrorCode::DiskFull => Some(full()),
                ErrorCode::DatabaseBusy | ErrorCode::DatabaseLocked => Some(ApiError::busy_db()),
                ErrorCode::PermissionDenied | ErrorCode::ReadOnly => Some(refused()),
                _ => None,
            }
        }
        _ => None,
    }
}

impl ApiError {
    fn busy_db() -> Self {
        Self {
            retry_after: Some(2),
            ..Self::new(
                StatusCode::SERVICE_UNAVAILABLE,
                "the server is busy with another change; try again in a moment",
            )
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

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_full_drive_and_a_busy_database_are_said_plainly() {
        let io = std::io::Error::new(std::io::ErrorKind::StorageFull, "no space");
        let full = ApiError::from(RepoError::Store(StoreError::Io(io)));
        assert_eq!(full.status, StatusCode::INSUFFICIENT_STORAGE);
        assert!(full.message.contains("drive is full"));

        let sqlite = |code| {
            RepoError::Db(crate::db::DbError::Sqlite(rusqlite::Error::SqliteFailure(
                rusqlite::ffi::Error::new(code),
                None,
            )))
        };
        let full = ApiError::from(sqlite(rusqlite::ffi::SQLITE_FULL));
        assert_eq!(full.status, StatusCode::INSUFFICIENT_STORAGE);
        let busy = ApiError::from(sqlite(rusqlite::ffi::SQLITE_BUSY));
        assert_eq!(busy.status, StatusCode::SERVICE_UNAVAILABLE);
        assert_eq!(busy.retry_after, Some(2));

        let other = ApiError::from(sqlite(rusqlite::ffi::SQLITE_CORRUPT));
        assert_eq!(other.message, "internal error");

        let denied = std::io::Error::new(std::io::ErrorKind::PermissionDenied, "EPERM");
        let refused = ApiError::from(RepoError::Store(StoreError::Io(denied)));
        assert!(
            refused.message.contains("not allowed to read or write"),
            "{}",
            refused.message
        );
        let read_only = ApiError::from(sqlite(rusqlite::ffi::SQLITE_READONLY));
        assert!(read_only.message.contains("not allowed to read or write"));
    }
}
