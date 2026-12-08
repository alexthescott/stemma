//! While the store's drive is away: one calm page on the node's address, and `503` with
//! `x-stemma-drive-missing` for everything else, until the store is back. why: docs/hosting.md,
//! "When the drive is unplugged"

use axum::http::{header, HeaderValue, StatusCode, Uri};
use axum::response::{IntoResponse, Response};
use std::net::SocketAddr;
use std::path::{Path, PathBuf};
use std::time::Duration;

pub const DRIVE_MISSING_HEADER: &str = "x-stemma-drive-missing";
const LOOK_EVERY: Duration = Duration::from_secs(3);

/// How often a serving node checks that its store is still there; `STEMMA_WATCH_MS` shortens it
/// for tests.
pub fn watch_every() -> Duration {
    std::env::var("STEMMA_WATCH_MS")
        .ok()
        .and_then(|v| v.parse().ok())
        .map_or(Duration::from_secs(10), Duration::from_millis)
}

fn page(store: &Path) -> String {
    let store = html_escape(&store.display().to_string());
    format!(
        "<!DOCTYPE html><html lang=\"en\"><head><meta charset=\"utf-8\">\
<meta name=\"viewport\" content=\"width=device-width, initial-scale=1\">\
<meta http-equiv=\"refresh\" content=\"5\"><title>stemma · waiting for the drive</title>\
<style>body{{font:16px/1.5 ui-monospace,Menlo,monospace;background:#111;color:#eee;margin:0;\
display:grid;place-items:center;min-height:100vh}}main{{max-width:34rem;padding:2rem}}\
h1{{font-size:1.2rem}}code{{word-break:break-all}}</style></head><body><main>\
<h1>stemma · the store's drive is not connected</h1>\
<p>this node keeps its files at <code>{store}</code>, which isn't there right now.</p>\
<p>plug the drive back in. this page comes back by itself when it is; nothing was changed \
and nothing is lost.</p></main></body></html>"
    )
}

fn html_escape(s: &str) -> String {
    s.replace('&', "&amp;")
        .replace('<', "&lt;")
        .replace('>', "&gt;")
        .replace('"', "&quot;")
}

async fn answer(store: PathBuf, uri: Uri) -> Response {
    let path = uri.path();
    let mut res = if path.starts_with("/api/") || path == "/healthz" {
        (
            StatusCode::SERVICE_UNAVAILABLE,
            axum::Json(serde_json::json!({
                "error": "the node's drive is not connected",
                "needs": "drive",
            })),
        )
            .into_response()
    } else {
        (
            StatusCode::SERVICE_UNAVAILABLE,
            [(header::CONTENT_TYPE, "text/html; charset=utf-8")],
            page(&store),
        )
            .into_response()
    };
    let h = res.headers_mut();
    h.insert(DRIVE_MISSING_HEADER, HeaderValue::from_static("1"));
    h.insert(header::CACHE_CONTROL, HeaderValue::from_static("no-store"));
    h.insert(
        header::CONTENT_SECURITY_POLICY,
        HeaderValue::from_static(
            "default-src 'none'; style-src 'unsafe-inline'; frame-ancestors 'none'",
        ),
    );
    h.insert(header::RETRY_AFTER, HeaderValue::from_static("5"));
    res
}

/// Serves the waiting page at `bind` until `find` names a store that opens (returned), or the
/// process is asked to stop (`None`).
pub async fn wait_for_store(
    bind: SocketAddr,
    shown: PathBuf,
    find: impl Fn() -> Option<PathBuf>,
) -> Result<Option<PathBuf>, Box<dyn std::error::Error>> {
    let listener = tokio::net::TcpListener::bind(bind).await?;
    log_warn!(
        "serve",
        "the store at {} is not there (drive unplugged?); waiting for it on {bind}",
        shown.display()
    );
    let app = axum::Router::new().fallback({
        let shown = shown.clone();
        move |uri: Uri| answer(shown.clone(), uri)
    });
    let (tx, rx) = tokio::sync::oneshot::channel::<Option<PathBuf>>();
    let looking = async move {
        let mut tick = tokio::time::interval(LOOK_EVERY.min(watch_every()));
        loop {
            tick.tick().await;
            if let Some(found) = find() {
                return Some(found);
            }
        }
    };
    let stop = async move {
        let found = tokio::select! {
            f = looking => f,
            () = crate::platform::shutdown_signal() => None,
        };
        let _ = tx.send(found);
    };
    super::serve_on(listener, app, super::HEADER_READ_TIMEOUT, stop).await;
    let found = rx.await.ok().flatten();
    if let Some(p) = &found {
        log_info!("serve", "the store is back at {}", p.display());
    }
    Ok(found)
}

#[cfg(test)]
mod tests {
    use super::*;
    use http_body_util::BodyExt;

    #[tokio::test]
    async fn every_address_says_the_drive_is_missing() {
        let api = answer(
            PathBuf::from("/Volumes/Stemma/stemma"),
            Uri::from_static("/api/me"),
        )
        .await;
        assert_eq!(api.status(), StatusCode::SERVICE_UNAVAILABLE);
        assert!(api.headers().contains_key(DRIVE_MISSING_HEADER));
        let page = answer(PathBuf::from("/Volumes/<x>"), Uri::from_static("/")).await;
        assert!(page.headers().contains_key(DRIVE_MISSING_HEADER));
        let body = page.into_body().collect().await.unwrap().to_bytes();
        let body = String::from_utf8_lossy(&body);
        assert!(
            body.contains("not connected") && body.contains("/Volumes/&lt;x&gt;"),
            "{body}"
        );
    }
}
