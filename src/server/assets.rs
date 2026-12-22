use axum::http::{header, HeaderMap, StatusCode, Uri};
use axum::response::{IntoResponse, Response};
use rust_embed::RustEmbed;
use std::sync::OnceLock;

/// Where versioned assets live: `/v/<build id>/<file>`.
const VERSIONED: &str = "v/";
const IMMUTABLE: &str = "public, max-age=31536000, immutable";

#[derive(RustEmbed)]
#[folder = "src/web/assets/"]
struct Assets;

fn content_type(path: &str) -> &'static str {
    match path.rsplit('.').next().unwrap_or("") {
        "html" => "text/html; charset=utf-8",
        "js" | "mjs" => "text/javascript; charset=utf-8",
        "css" => "text/css; charset=utf-8",
        "svg" => "image/svg+xml",
        "png" => "image/png",
        "ico" => "image/x-icon",
        "woff2" => "font/woff2",
        "txt" => "text/plain; charset=utf-8",
        "json" => "application/json",
        "webmanifest" => "application/manifest+json",
        _ => "application/octet-stream",
    }
}

/// Identifies this set of embedded files. Assets under `/v/<this>/` can never change, so a
/// browser may keep them without asking again; a new build has a new id and so new addresses.
fn build_id() -> &'static str {
    static ID: OnceLock<String> = OnceLock::new();
    ID.get_or_init(|| {
        let mut hasher = blake3::Hasher::new();
        let mut names: Vec<_> = Assets::iter().collect();
        names.sort();
        for name in names {
            if let Some(file) = Assets::get(&name) {
                hasher.update(name.as_bytes());
                hasher.update(&file.metadata.sha256_hash());
            }
        }
        hasher.finalize().to_hex()[..16].to_owned()
    })
}

/// Points the page's scripts and stylesheet at this build. Every module imports its neighbours
/// relatively, so they all follow. `/theme.js` is per user and stays where it is.
fn with_versioned_assets(html: &str, id: &str) -> String {
    let mut out = String::with_capacity(html.len() + 2048);
    let mut rest = html;
    while let Some(at) = rest.find("=\"/") {
        let start = at + "=\"".len();
        out.push_str(&rest[..start]);
        rest = &rest[start..];
        let target = rest.split('"').next().unwrap_or("");
        if (target.ends_with(".js") || target.ends_with(".css")) && target != "/theme.js" {
            out.push_str(&format!("/{VERSIONED}{id}"));
        }
    }
    out.push_str(rest);
    out
}

/// Every module the page's entry reaches through static imports, nearest first. Preloading them
/// all fetches them side by side; a missing one costs a round trip for each level below it.
fn page_modules() -> &'static [String] {
    static MODULES: OnceLock<Vec<String>> = OnceLock::new();
    MODULES.get_or_init(|| {
        let mut found = vec!["app.js".to_owned()];
        let mut next = 0;
        while let Some(name) = found.get(next) {
            next += 1;
            let Some(file) = Assets::get(name) else {
                continue;
            };
            for import in static_imports(&String::from_utf8_lossy(&file.data)) {
                if !found.contains(&import) {
                    found.push(import);
                }
            }
        }
        found
    })
}

/// The `./x.js` names in `import ... from './x.js'`, `import './x.js'` and `export ... from`.
/// `import('./x.js')` is loaded when asked for, so it is left out.
fn static_imports(js: &str) -> Vec<String> {
    js.split("'./")
        .zip(js.split("'./").skip(1))
        .filter(|(before, _)| {
            let before = before.trim_end();
            before.ends_with("from") || before.ends_with("import")
        })
        .filter_map(|(_, after)| Some(after.split_once('\'')?.0.to_owned()))
        .collect()
}

const PRELOADS: &str = "<!-- modulepreload: src/server/assets.rs -->";

fn with_preloads(html: &str) -> String {
    let links: Vec<String> = page_modules()
        .iter()
        .map(|m| format!("<link rel=\"modulepreload\" href=\"/{m}\">"))
        .collect();
    html.replacen(PRELOADS, &links.join("\n"), 1)
}

pub async fn serve_asset(method: axum::http::Method, uri: Uri, headers: HeaderMap) -> Response {
    // The app and its files are only ever read. TRACE, PUT and the rest get no page back.
    if method != axum::http::Method::GET && method != axum::http::Method::HEAD {
        return (
            StatusCode::METHOD_NOT_ALLOWED,
            [(header::ALLOW, "GET, HEAD")],
            "method not allowed",
        )
            .into_response();
    }
    let raw = uri.path().trim_start_matches('/');
    // An address from another build still answers, but only ours may be kept for good.
    let (path, pinned) = match raw.strip_prefix(VERSIONED).and_then(|r| r.split_once('/')) {
        Some((id, rest)) => (rest, id == build_id()),
        None => (raw, false),
    };
    let path = if path.is_empty() { "index.html" } else { path };
    let Some(file) = Assets::get(path) else {
        return (StatusCode::NOT_FOUND, "not found").into_response();
    };
    let page = path.ends_with(".html");
    // Strong validator from the file's hash; everything but a pinned asset stays `no-cache` and
    // gets a cheap 304.
    let hash = crate::model::to_hex(&file.metadata.sha256_hash());
    let etag = if page {
        format!("\"{hash}-{}\"", build_id())
    } else {
        format!("\"{hash}\"")
    };
    let policy = if pinned { IMMUTABLE } else { "no-cache" };
    let cache = [
        (header::CACHE_CONTROL, policy.to_string()),
        (header::ETAG, etag.clone()),
    ];
    if super::files::client_has(&headers, &etag) {
        return (StatusCode::NOT_MODIFIED, cache).into_response();
    }
    let body = if page {
        with_versioned_assets(
            &with_preloads(&String::from_utf8_lossy(&file.data)),
            build_id(),
        )
        .into_bytes()
    } else {
        file.data.into_owned()
    };
    (
        [(header::CONTENT_TYPE, content_type(path).to_string())],
        cache,
        body,
    )
        .into_response()
}

#[cfg(test)]
mod tests {
    use super::{
        page_modules, static_imports, with_preloads, with_versioned_assets, Assets, PRELOADS,
    };

    #[test]
    fn the_page_preloads_every_module_it_will_import() {
        let page = Assets::get("index.html").unwrap();
        let html = with_preloads(&String::from_utf8_lossy(&page.data));
        assert!(!html.contains(PRELOADS));
        assert!(page_modules().len() > 50, "{:?}", page_modules());
        for m in page_modules() {
            assert!(Assets::get(m).is_some(), "{m} is imported but missing");
            assert_eq!(html.matches(&format!("href=\"/{m}\"")).count(), 1, "{m}");
        }
    }

    #[test]
    fn only_static_imports_are_preloaded() {
        let js = "import { a } from './a.js';\nimport './b.js';\nexport * from './c.js';\nconst d = () => import('./d.js');";
        assert_eq!(static_imports(js), ["a.js", "b.js", "c.js"]);
    }

    #[test]
    fn only_scripts_and_styles_are_versioned_and_theme_js_is_left_alone() {
        let page = r#"<script src="/theme.js"></script><link href="/style.css">
<link rel="modulepreload" href="/app.js"><link rel="icon" href="/favicon.svg"><a href="/#/x">x</a>"#;
        let expected = r#"<script src="/theme.js"></script><link href="/v/abc/style.css">
<link rel="modulepreload" href="/v/abc/app.js"><link rel="icon" href="/favicon.svg"><a href="/#/x">x</a>"#;
        assert_eq!(with_versioned_assets(page, "abc"), expected);
    }
}
