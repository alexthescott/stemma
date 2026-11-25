//! One log line per request worth knowing about: anything refused or failed, and anything slow.
//! Successful requests are not logged (set `STEMMA_LOG=debug` to see them all).
//!
//! A line names the route *pattern* (`/api/projects/{project}/zip`), never the address asked
//! for, so tokens in a query (`?t=`) or invite links never reach the log. Bodies, cookies and
//! headers are never logged.

use crate::logging::Level;
use axum::extract::{MatchedPath, Request};
use axum::http::StatusCode;
use axum::middleware::Next;
use axum::response::Response;
use std::time::{Duration, Instant};

/// A request that takes longer than this to answer is logged even when it succeeds. Measured to
/// the start of the answer, so a long download does not count.
pub const SLOW: Duration = Duration::from_secs(2);

/// The message an `ApiError` answered with, for the log line. Set by `ApiError::into_response`.
#[derive(Clone, Debug)]
pub struct LoggedError(pub String);

/// Marks an answer that reports how things are rather than refusing anything: a person with no
/// picture, a file with no cover art, a preview that could not be made. The page asks for these
/// on every visit, so they are logged like a success (only when slow, or with `STEMMA_LOG=debug`).
/// A preview's actual failure is logged once, by the worker, when it happens.
#[derive(Clone, Copy, Debug)]
pub struct Expected;

pub async fn log_requests(req: Request, next: Next) -> Response {
    let method = req.method().clone();
    let route = req
        .extensions()
        .get::<MatchedPath>()
        .map(|m| m.as_str().to_owned());
    let is_api = req.uri().path().starts_with("/api/");
    let began = Instant::now();
    let res = next.run(req).await;
    let took = began.elapsed();
    let status = res.status();
    let expected = res.extensions().get::<Expected>().is_some();
    let level = level_for(status, is_api, expected, took);
    if crate::logging::enabled(level) {
        let route = route.as_deref().unwrap_or("(page or asset)");
        let why = res
            .extensions()
            .get::<LoggedError>()
            .map(|e| format!(": {}", e.0))
            .unwrap_or_default();
        crate::logging::write(
            level,
            "http",
            format_args!(
                "{method} {route} → {} in {}ms{why}",
                status.as_u16(),
                took.as_millis()
            ),
        );
    }
    res
}

/// How loudly a finished request is logged (`Debug` for the routine ones).
pub fn level_for(status: StatusCode, is_api: bool, expected: bool, took: Duration) -> Level {
    if status == StatusCode::SERVICE_UNAVAILABLE {
        return Level::Warn;
    }
    if status.is_server_error() {
        return Level::Error;
    }
    // Signed-out pages and the tray's polling: expected, and constant.
    let routine = status == StatusCode::UNAUTHORIZED
        || (status == StatusCode::NOT_FOUND && !is_api)
        || status == StatusCode::NOT_MODIFIED;
    if status.is_client_error() && !routine && !expected {
        return Level::Warn;
    }
    if took > SLOW {
        return Level::Info;
    }
    Level::Debug
}

#[cfg(test)]
mod tests {
    use super::*;

    const QUICK: Duration = Duration::from_millis(5);

    #[test]
    fn refusals_and_failures_are_logged_and_routine_answers_are_not() {
        let l = |s: u16, api: bool, took: Duration| {
            level_for(StatusCode::from_u16(s).unwrap(), api, false, took)
        };
        assert_eq!(l(500, true, QUICK), Level::Error);
        assert_eq!(l(503, true, QUICK), Level::Warn);
        assert_eq!(l(409, true, QUICK), Level::Warn);
        assert_eq!(l(400, true, QUICK), Level::Warn);
        assert_eq!(l(429, true, QUICK), Level::Warn);
        assert_eq!(l(404, true, QUICK), Level::Warn);
        // Quiet unless STEMMA_LOG=debug.
        assert_eq!(l(200, true, QUICK), Level::Debug);
        assert_eq!(l(401, true, QUICK), Level::Debug);
        assert_eq!(l(404, false, QUICK), Level::Debug);
        assert_eq!(l(304, false, QUICK), Level::Debug);
        assert_eq!(l(200, true, SLOW + Duration::from_millis(1)), Level::Info);
    }

    #[test]
    fn an_expected_absence_is_quiet_but_a_failure_or_a_slow_answer_is_not() {
        let l =
            |s: u16, took: Duration| level_for(StatusCode::from_u16(s).unwrap(), true, true, took);
        assert_eq!(l(404, QUICK), Level::Debug);
        assert_eq!(l(424, QUICK), Level::Debug);
        assert_eq!(l(500, QUICK), Level::Error);
        assert_eq!(l(503, QUICK), Level::Warn);
        assert_eq!(l(404, SLOW + Duration::from_millis(1)), Level::Info);
    }
}
