//! Cross-cutting security checks: sessions, CSRF, error hygiene and the embedded frontend.

use super::session;
use super::tests::*;
use axum::http::{Method, StatusCode};
use serde_json::json;
use std::collections::HashSet;

#[tokio::test]
async fn api_responses_are_never_cached() {
    let e = env();
    let (tok, _) = login(&e.app).await;
    for uri in ["/api/me", "/api/projects", "/api/status"] {
        let r = get(&e.app, uri, &tok).await;
        assert_eq!(r.header("cache-control"), "no-store", "{uri}");
    }
    // Errors too, including the unauthenticated ones.
    let r = send(&e.app, Method::GET, "/api/me", Req::default()).await;
    assert_eq!(r.status, StatusCode::UNAUTHORIZED);
    assert_eq!(r.header("cache-control"), "no-store");
}

#[tokio::test]
#[expect(
    clippy::await_holding_lock,
    reason = "holding the writer is what this tests"
)]
async fn pages_and_sign_ins_carry_on_while_the_writer_is_busy() {
    let e = env();
    let state = super::AppState::new(&e.dd, super::ServeOptions::default()).unwrap();
    let app = super::router(state.clone());
    let (tok, _) = login(&app).await;
    // What a long purge does: holds the one writing connection throughout.
    let _busy = state.0.repo.lock().unwrap();
    for uri in ["/api/me", "/api/projects", "/theme.js"] {
        let r = tokio::time::timeout(std::time::Duration::from_secs(5), get(&app, uri, &tok))
            .await
            .unwrap_or_else(|_| panic!("{uri} waited for the writer"));
        assert_eq!(r.status, StatusCode::OK, "{uri}");
    }
}

#[tokio::test]
async fn csrf_tokens_are_bound_to_their_own_session() {
    let e = env();
    let (tok_a, csrf_a) = login(&e.app).await;
    let (tok_b, csrf_b) = login(&e.app).await;
    assert_ne!(csrf_a, csrf_b);
    let body = json!({"name": "x-project"});
    // A's token with B's cookie is refused; so is no token, and a near-miss.
    for bad in [csrf_a.as_str(), "", &csrf_b[..csrf_b.len() - 1]] {
        let r = post(&e.app, "/api/projects", &tok_b, bad, body.clone()).await;
        assert_eq!(r.status, StatusCode::FORBIDDEN, "token {bad:?}");
    }
    assert_eq!(
        post(&e.app, "/api/projects", &tok_a, &csrf_a, body)
            .await
            .status,
        StatusCode::OK
    );
}

#[tokio::test]
async fn csrf_is_checked_for_every_unsafe_method() {
    let e = env();
    let (tok, csrf) = login(&e.app).await;
    for method in [Method::POST, Method::PUT, Method::PATCH, Method::DELETE] {
        let r = send(
            &e.app,
            method.clone(),
            "/api/projects/whatever",
            Req {
                cookie: Some(&tok),
                ..Default::default()
            },
        )
        .await;
        // Either the CSRF layer (403) or the router (405) stops it; never a handler.
        assert!(
            matches!(
                r.status,
                StatusCode::FORBIDDEN | StatusCode::METHOD_NOT_ALLOWED
            ),
            "{method}: {}",
            r.status
        );
    }
    // The token does not travel via cookie or query string.
    let r = send(
        &e.app,
        Method::POST,
        &format!("/api/projects?csrf={csrf}"),
        Req {
            cookie: Some(&tok),
            json: Some(json!({"name": "q"})),
            ..Default::default()
        },
    )
    .await;
    assert_eq!(r.status, StatusCode::FORBIDDEN);
}

#[tokio::test]
async fn logout_kills_the_session_server_side() {
    let e = env();
    let (tok, csrf) = login(&e.app).await;
    assert_eq!(get(&e.app, "/api/me", &tok).await.status, StatusCode::OK);
    let r = post(&e.app, "/api/logout", &tok, &csrf, json!({})).await;
    assert_eq!(r.status, StatusCode::OK);
    let cleared = r.header("set-cookie");
    assert!(cleared.contains("Max-Age=0") && cleared.contains("HttpOnly"));
    // Replaying the old cookie (e.g. one that was stolen) no longer works.
    assert_eq!(
        get(&e.app, "/api/me", &tok).await.status,
        StatusCode::UNAUTHORIZED
    );
    let r = post(&e.app, "/api/projects", &tok, &csrf, json!({"name": "x"})).await;
    assert_eq!(r.status, StatusCode::UNAUTHORIZED);
}

#[tokio::test]
async fn malformed_cookies_are_just_unauthenticated() {
    let e = env();
    let (tok, _) = login(&e.app).await;
    let long = "a".repeat(100_000);
    let cases = [
        String::new(),
        "stemma_session=".into(),
        "stemma_session=;".into(),
        "stemma_session=%00%ff".into(),
        format!("stemma_session={long}"),
        format!("other={tok}"),
        // Only an exact cookie name counts, not a suffix match.
        format!("xstemma_session={tok}"),
        // The token must not be accepted in upper case or with padding.
        format!("stemma_session={}", tok.to_uppercase()),
        format!("stemma_session={tok}x"),
        "stemma_session=' OR '1'='1".into(),
    ];
    for cookie in cases {
        let r = send(
            &e.app,
            Method::GET,
            "/api/me",
            Req {
                extra: vec![("cookie", cookie.clone())],
                ..Default::default()
            },
        )
        .await;
        assert_eq!(r.status, StatusCode::UNAUTHORIZED, "cookie {:.40}", cookie);
    }
    // A session token passed anywhere other than the cookie is ignored.
    let r = send(
        &e.app,
        Method::GET,
        &format!("/api/me?stemma_session={tok}"),
        Req {
            extra: vec![("authorization", format!("Bearer {tok}"))],
            ..Default::default()
        },
    )
    .await;
    assert_eq!(r.status, StatusCode::UNAUTHORIZED);
}

#[tokio::test]
async fn session_tokens_are_stored_hashed_and_expire() {
    let e = env();
    let (tok, _) = login(&e.app).await;
    let db = rusqlite::Connection::open(e.dd.root().join("meta.db")).unwrap();
    let stored: Vec<String> = db
        .prepare("SELECT token_hash FROM sessions")
        .unwrap()
        .query_map([], |r| r.get(0))
        .unwrap()
        .map(Result::unwrap)
        .collect();
    assert!(!stored.is_empty());
    assert!(!stored.contains(&tok), "raw token must not be stored");
    assert!(stored.contains(&session::token_hash(&tok)));

    // Push every session into the past: the cookie stops working immediately.
    db.execute("UPDATE sessions SET expires_at = 1", [])
        .unwrap();
    assert_eq!(
        get(&e.app, "/api/me", &tok).await.status,
        StatusCode::UNAUTHORIZED
    );
}

#[tokio::test]
async fn login_does_not_reveal_which_part_was_wrong() {
    let e = env();
    let attempt = |name: &'static str, password: &'static str| {
        let app = e.app.clone();
        async move {
            send(
                &app,
                Method::POST,
                "/api/login",
                Req {
                    json: Some(json!({"name": name, "password": password})),
                    ..Default::default()
                },
            )
            .await
        }
    };
    let wrong_pw = attempt(USER, "not the password").await;
    let wrong_user = attempt("nobody-here", "not the password").await;
    assert_eq!(wrong_pw.status, StatusCode::UNAUTHORIZED);
    assert_eq!(wrong_pw.status, wrong_user.status);
    assert_eq!(wrong_pw.body, wrong_user.body);
    assert!(wrong_pw.headers.get("set-cookie").is_none());
    // Odd inputs are clean 4xx responses, never a 500.
    for (n, p) in [
        ("", ""),
        ("a\0b", "x"),
        ("alex' --", "x"),
        ("\u{202e}alex", "x"),
    ] {
        let r = attempt(n, p).await;
        assert!(r.status.is_client_error(), "{n:?}: {}", r.status);
    }
}

#[tokio::test]
async fn login_rejects_foreign_origins_and_wrong_shapes() {
    let e = env();
    let r = send(
        &e.app,
        Method::POST,
        "/api/login",
        Req {
            json: Some(json!({"name": USER, "password": PASSWORD})),
            extra: vec![("origin", "https://evil.example".into())],
            ..Default::default()
        },
    )
    .await;
    assert_eq!(r.status, StatusCode::FORBIDDEN);
    assert!(r.headers.get("set-cookie").is_none());
    // A wrong-typed body is a client error, and nothing is logged in.
    let r = send(
        &e.app,
        Method::POST,
        "/api/login",
        Req {
            json: Some(json!({"name": ["alex"], "password": {"$ne": ""}})),
            ..Default::default()
        },
    )
    .await;
    assert!(r.status.is_client_error());
    assert!(r.headers.get("set-cookie").is_none());
}

#[tokio::test]
async fn oversized_json_bodies_are_refused() {
    let e = env();
    let (tok, csrf) = login(&e.app).await;
    let big = "x".repeat(8 * 1024 * 1024);
    let r = post(&e.app, "/api/projects", &tok, &csrf, json!({ "name": big })).await;
    assert_eq!(r.status, StatusCode::PAYLOAD_TOO_LARGE);
}

#[tokio::test]
async fn unknown_api_routes_do_not_fall_through_to_the_app_shell() {
    let e = env();
    let (tok, _) = login(&e.app).await;
    let r = get(&e.app, "/api/definitely-not-a-route", &tok).await;
    assert_eq!(r.status, StatusCode::NOT_FOUND);
    assert!(!r.header("content-type").starts_with("text/html"));
}

#[tokio::test]
async fn the_app_shell_answers_only_reads() {
    let e = env();
    for method in ["TRACE", "PUT", "DELETE", "PATCH", "POST"] {
        let m = Method::from_bytes(method.as_bytes()).unwrap();
        for path in ["/", "/projects", "/app.js"] {
            let r = send(&e.app, m.clone(), path, Req::default()).await;
            assert_eq!(r.status, StatusCode::METHOD_NOT_ALLOWED, "{method} {path}");
            assert!(
                !r.header("content-type").starts_with("text/html"),
                "{method} {path}"
            );
        }
    }
    assert_eq!(
        send(&e.app, Method::HEAD, "/", Req::default()).await.status,
        StatusCode::OK
    );
}

#[tokio::test]
async fn errors_do_not_leak_server_paths() {
    let e = env_with(|r| commit_samples(r, "album", &sample_files()));
    let (tok, _) = login(&e.app).await;
    let store = e.dd.root().to_string_lossy().into_owned();
    let probes = [
        "/api/projects/album/file?snapshot=zz&path=a",
        "/api/projects/album/file?line=main&path=../../../etc/passwd",
        "/api/projects/album/file?line=main&path=%2Fetc%2Fpasswd",
        "/api/projects/album/file?line=main&path=..%5C..%5Cwindows",
        "/api/projects/album/file?line=main&path=%00",
        "/api/projects/%2e%2e%2f%2e%2e/log",
        "/api/projects/album/preview?hash=../../meta.db&kind=thumb256",
    ];
    for uri in probes {
        let r = get(&e.app, uri, &tok).await;
        assert!(
            r.status.is_client_error(),
            "{uri}: {} {}",
            r.status,
            String::from_utf8_lossy(&r.body)
        );
        let body = String::from_utf8_lossy(&r.body);
        assert!(!body.contains(&store), "{uri} leaked the data dir: {body}");
        assert!(!body.contains("root:"), "{uri}");
    }
}

// ---- the embedded frontend ----

fn assets_dir() -> std::path::PathBuf {
    std::path::Path::new(env!("CARGO_MANIFEST_DIR")).join("src/web/assets")
}

/// Every embedded file, as its served path relative to the assets root (`dither/d50.png`).
fn asset_names() -> Vec<String> {
    fn walk(dir: &std::path::Path, prefix: &str, out: &mut Vec<String>) {
        for e in std::fs::read_dir(dir).unwrap() {
            let e = e.unwrap();
            let name = format!("{prefix}{}", e.file_name().into_string().unwrap());
            if e.file_type().unwrap().is_dir() {
                walk(&e.path(), &format!("{name}/"), out);
            } else {
                out.push(name);
            }
        }
    }
    let mut v = Vec::new();
    walk(&assets_dir(), "", &mut v);
    v.sort();
    v
}

/// The files the page itself parses and runs (licence texts and binaries are not).
fn is_code(name: &str) -> bool {
    [".js", ".html", ".css"]
        .iter()
        .any(|ext| name.ends_with(ext))
}

/// Served by a route, not embedded: generated per user (see `server::prefs`).
const DYNAMIC_ASSETS: &[&str] = &["theme.js"];

fn read_asset(name: &str) -> String {
    std::fs::read_to_string(assets_dir().join(name)).unwrap()
}

#[test]
fn the_page_works_under_its_own_content_security_policy() {
    // CSP is `script-src 'self'; style-src 'self'`: no inline script, handler or style.
    let html = read_asset("index.html");
    let lower = html.to_lowercase();
    for banned in [" on", "javascript:", "style="] {
        for (i, _) in lower.match_indices(banned) {
            if banned == " on" {
                // only flag real event-handler attributes like ` onclick=`
                let rest = &lower[i + 1..];
                let attr: String = rest
                    .chars()
                    .take_while(|c| c.is_ascii_alphabetic())
                    .collect();
                if rest[attr.len()..].starts_with('=') && attr.starts_with("on") {
                    panic!("inline event handler `{attr}` in index.html");
                }
            } else {
                panic!("index.html contains `{banned}`");
            }
        }
    }
    for (i, _) in lower.match_indices("<script") {
        let tag = &lower[i..lower[i..].find('>').map_or(lower.len(), |e| i + e)];
        assert!(tag.contains("src="), "inline <script> in index.html: {tag}");
    }
    assert!(!lower.contains("<style"), "inline <style> in index.html");
    // Nothing is loaded from another origin.
    for needle in ["http://", "https://", "//cdn", "//fonts"] {
        for name in asset_names() {
            if !is_code(&name) {
                continue;
            }
            let text = read_asset(&name);
            for line in text.lines().filter(|l| l.contains(needle)) {
                let l = line.trim_start();
                assert!(
                    l.starts_with("//")
                        || l.starts_with("/*")
                        || l.starts_with('*')
                        || l.starts_with("<!--")
                        || l.contains("rel=\"noopener")
                        // The SVG namespace is an XML identifier for createElementNS, never fetched.
                        || l.contains("'http://www.w3.org/2000/svg'")
                        || l.contains("example."),
                    "{name} references an external origin: {line}"
                );
            }
        }
    }
}

#[test]
fn scripts_never_write_style_attributes() {
    // `style-src 'self'` makes the browser drop style attributes without a sound, so a
    // script must set styles through the CSSOM (`el.style.x = …`, or `h()`'s style object).
    let banned = [
        "style: '",
        "style: \"",
        "style: `",
        "setAttribute('style'",
        "setAttribute(\"style\"",
        ".cssText",
    ];
    for name in asset_names().iter().filter(|n| n.ends_with(".js")) {
        for (n, line) in read_asset(name).lines().enumerate() {
            if line.trim_start().starts_with("//") {
                continue;
            }
            for needle in banned {
                assert!(
                    !line.contains(needle),
                    "{name}:{} writes a style attribute (`{needle}`), which the CSP drops",
                    n + 1
                );
            }
        }
    }
}

#[test]
fn the_frontend_never_builds_markup_from_strings() {
    // File names, project names and user names are attacker-controlled text.
    // The UI renders them via createTextNode/textContent only.
    let sinks = [
        "innerHTML",
        "outerHTML",
        "insertAdjacentHTML",
        "document.write",
        "eval(",
        "new Function",
        "setTimeout(\"",
        "setTimeout('",
        "srcdoc",
        "DOMParser",
        "createContextualFragment",
    ];
    for name in asset_names().iter().filter(|n| n.ends_with(".js")) {
        // Comments may talk about the sinks; code may not use them.
        let text: String = read_asset(name)
            .lines()
            .filter(|l| !l.trim_start().starts_with("//"))
            .collect::<Vec<_>>()
            .join("\n");
        for sink in sinks {
            assert!(!text.contains(sink), "{name} uses `{sink}`");
        }
    }
}

/// Cloudflare (and other proxies) refuse request bodies over 100 MB, so the page sends anything
/// big in pieces: files over the piece threshold, and zips to unpack, through `/parts`.
#[test]
fn the_page_never_sends_a_big_file_in_one_request() {
    let transfer = read_asset("uploadtransfer.js");
    let number = |name: &str| -> u64 {
        let line = transfer
            .lines()
            .find(|l| l.contains(&format!("const {name} =")))
            .unwrap_or_else(|| panic!("{name} not found"));
        let expr = line.split('=').nth(1).unwrap().trim().trim_end_matches(';');
        expr.split('*')
            .map(|n| n.trim().parse::<u64>().unwrap())
            .product()
    };
    let mb = 1024 * 1024;
    assert!(number("PIECE_SIZE") <= 64 * mb);
    assert!(number("PIECE_THRESHOLD") <= 64 * mb);
    for name in asset_names().iter().filter(|n| n.ends_with(".js")) {
        assert!(
            !read_asset(name).contains("uploadUrls.zip("),
            "{name} sends a whole zip in one request; use uploadZip (pieces)"
        );
    }
}

#[test]
fn every_import_and_reference_resolves_to_an_embedded_file() {
    let names: HashSet<String> = asset_names().into_iter().collect();
    let mut checked = 0;
    for name in names
        .iter()
        .filter(|n| n.ends_with(".js") || n.ends_with(".html"))
    {
        let text = read_asset(name);
        for quote in ['\'', '"'] {
            for piece in text.split(quote) {
                let Some(rel) = piece.strip_prefix("./").or_else(|| piece.strip_prefix('/')) else {
                    continue;
                };
                let rel = rel.split(['?', '#']).next().unwrap();
                let looks_like_file = [".js", ".css", ".svg", ".png", ".ico", ".woff2"]
                    .iter()
                    .any(|ext| rel.ends_with(ext));
                if looks_like_file
                    && !rel.contains(' ')
                    && !rel.starts_with("api/")
                    && !DYNAMIC_ASSETS.contains(&rel)
                {
                    assert!(names.contains(rel), "{name} references missing asset {rel}");
                    checked += 1;
                }
            }
        }
    }
    // Stylesheets: every url(/...) is an embedded file (dither tiles, plates, fonts).
    for name in names.iter().filter(|n| n.ends_with(".css")) {
        let text = read_asset(name);
        for piece in text.split("url(").skip(1) {
            let target = piece.split(')').next().unwrap().trim_matches(['"', '\'']);
            let rel = target.strip_prefix('/').unwrap_or_else(|| {
                panic!("{name}: url({target}) should be a root-relative embedded path")
            });
            assert!(names.contains(rel), "{name} references missing asset {rel}");
            checked += 1;
        }
    }
    assert!(
        checked > 10,
        "only found {checked} references; scanner is broken"
    );
}

#[tokio::test]
async fn theme_js_is_served_where_index_html_loads_it() {
    let e = env();
    assert!(read_asset("index.html").contains("<script src=\"/theme.js\"></script>"));
    let r = send(&e.app, Method::GET, "/theme.js", Req::default()).await;
    assert_eq!(r.status, StatusCode::OK);
    assert!(r.header("content-type").starts_with("text/javascript"));
    assert_eq!(r.header("x-content-type-options"), "nosniff");
}

#[tokio::test]
async fn assets_are_served_with_the_right_types_and_nothing_else() {
    let e = env();
    for name in asset_names() {
        let r = send(&e.app, Method::GET, &format!("/{name}"), Req::default()).await;
        assert_eq!(r.status, StatusCode::OK, "{name}");
        let ty = r.header("content-type");
        let want = match name.rsplit('.').next().unwrap() {
            "js" => "text/javascript",
            "css" => "text/css",
            "html" => "text/html",
            "svg" => "image/svg+xml",
            "png" => "image/png",
            "ico" => "image/x-icon",
            "webmanifest" => "application/manifest+json",
            "woff2" => "font/woff2",
            "txt" => "text/plain",
            other => panic!("unexpected asset type {other}"),
        };
        assert!(ty.starts_with(want), "{name}: {ty}");
        assert_eq!(r.header("x-content-type-options"), "nosniff");
    }
    // Source-tree and traversal probes find nothing.
    for uri in [
        "/../Cargo.toml",
        "/%2e%2e/Cargo.toml",
        "/..%2fCargo.toml",
        "/src/main.rs",
        "/.env",
        "//etc/passwd",
    ] {
        let r = send(&e.app, Method::GET, uri, Req::default()).await;
        assert!(
            r.status == StatusCode::NOT_FOUND || r.status.is_client_error(),
            "{uri}: {}",
            r.status
        );
        assert!(
            !String::from_utf8_lossy(&r.body).contains("[package]"),
            "{uri}"
        );
    }
}

// ---- hosting: health probe and reverse-proxy awareness ----

#[tokio::test]
async fn healthz_is_public_minimal_and_read_only() {
    let e = env();
    let r = send(&e.app, Method::GET, "/healthz", Req::default()).await;
    assert_eq!(r.status, StatusCode::OK);
    assert_eq!(r.json(), json!({"ok": true}), "says nothing but ok");
    assert_eq!(r.header("x-content-type-options"), "nosniff");
    // It can't be used to change anything.
    let r = send(&e.app, Method::POST, "/healthz", Req::default()).await;
    assert!(r.status == StatusCode::METHOD_NOT_ALLOWED || r.status.is_client_error());
}

fn env_behind_proxy(trust: bool) -> Env {
    env().with_options(super::ServeOptions {
        trust_proxy: trust,
        ..Default::default()
    })
}

/// A failed login for a distinct user name (so only the per-address limit can trip), as seen from `ip`.
async fn bad_login(app: &axum::Router, n: usize, ip: &str) -> StatusCode {
    send(
        app,
        Method::POST,
        "/api/login",
        Req {
            json: Some(json!({"name": format!("nobody-{n}"), "password": "wrong password"})),
            extra: vec![("x-forwarded-for", ip.to_owned())],
            ..Default::default()
        },
    )
    .await
    .status
}

#[tokio::test]
async fn forged_forwarded_for_cannot_dodge_the_rate_limit_by_default() {
    let e = env_behind_proxy(false);
    for n in 0..5 {
        assert_eq!(
            bad_login(&e.app, n, &format!("10.0.0.{n}")).await,
            StatusCode::UNAUTHORIZED
        );
    }
    // A fresh "address" each time makes no difference: the header isn't trusted.
    assert_eq!(
        bad_login(&e.app, 99, "198.51.100.77").await,
        StatusCode::TOO_MANY_REQUESTS
    );
}

#[tokio::test]
async fn behind_a_trusted_proxy_each_client_is_limited_on_its_own() {
    let e = env_behind_proxy(true);
    for n in 0..5 {
        assert_eq!(
            bad_login(&e.app, n, "203.0.113.9").await,
            StatusCode::UNAUTHORIZED
        );
    }
    // That client is locked out...
    assert_eq!(
        bad_login(&e.app, 50, "203.0.113.9").await,
        StatusCode::TOO_MANY_REQUESTS
    );
    // ...but a different client behind the same proxy is not (the proxy isn't a single "attacker").
    assert_eq!(
        bad_login(&e.app, 51, "203.0.113.10").await,
        StatusCode::UNAUTHORIZED
    );
    // And a forged prefix can't shake the lock: the proxy's own (last) entry decides.
    assert_eq!(
        bad_login(&e.app, 52, "9.9.9.9, 203.0.113.9").await,
        StatusCode::TOO_MANY_REQUESTS
    );
    // A malformed header falls back to the connection address rather than erroring.
    assert!(bad_login(&e.app, 53, "garbage").await.is_client_error());
}
