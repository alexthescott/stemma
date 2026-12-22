use super::error::{ApiError, ApiResult};
use super::AppState;
use crate::model::Hash;
use crate::server::error::blocking;
use axum::body::{Body, Bytes};
use axum::http::{header, HeaderMap, HeaderValue, StatusCode};
use axum::response::{IntoResponse, Response};
use std::io::{self, Read, Seek, SeekFrom};
use std::path::PathBuf;
use tokio::sync::mpsc;
use tokio_stream::wrappers::ReceiverStream;

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Kind {
    Image,
    Audio,
    Video,
    Text,
    Pdf,
    Other,
}

impl Kind {
    pub fn as_str(self) -> &'static str {
        match self {
            Kind::Image => "image",
            Kind::Audio => "audio",
            Kind::Video => "video",
            Kind::Text => "text",
            Kind::Pdf => "pdf",
            Kind::Other => "other",
        }
    }
}

pub fn extension(name: &str) -> String {
    name.rsplit_once('.')
        .map(|(_, e)| e.to_ascii_lowercase())
        .unwrap_or_default()
}

/// `(mime type, kind, safe inline)`. HTML/JS/XML are served as plain text so user files never run
/// in the app's origin.
pub fn classify(name: &str) -> (&'static str, Kind, bool) {
    match extension(name).as_str() {
        "png" => ("image/png", Kind::Image, true),
        "jpg" | "jpeg" => ("image/jpeg", Kind::Image, true),
        "gif" => ("image/gif", Kind::Image, true),
        "webp" => ("image/webp", Kind::Image, true),
        "bmp" => ("image/bmp", Kind::Image, true),
        "avif" => ("image/avif", Kind::Image, true),
        "svg" => ("image/svg+xml", Kind::Image, true),
        "tif" | "tiff" => ("image/tiff", Kind::Image, false),
        "heic" | "heif" => ("image/heic", Kind::Image, false),
        "wav" => ("audio/wav", Kind::Audio, true),
        "mp3" => ("audio/mpeg", Kind::Audio, true),
        "flac" => ("audio/flac", Kind::Audio, true),
        "ogg" | "oga" => ("audio/ogg", Kind::Audio, true),
        "opus" => ("audio/ogg", Kind::Audio, true),
        "m4a" | "aac" => ("audio/mp4", Kind::Audio, true),
        "aif" | "aiff" => ("audio/aiff", Kind::Audio, true),
        "mp4" | "m4v" => ("video/mp4", Kind::Video, true),
        "mov" => ("video/quicktime", Kind::Video, true),
        "webm" => ("video/webm", Kind::Video, true),
        "pdf" => ("application/pdf", Kind::Pdf, true),
        "txt" | "md" | "markdown" | "log" | "json" | "csv" | "tsv" | "xml" | "html" | "htm"
        | "css" | "js" | "ts" | "rs" | "py" | "toml" | "yaml" | "yml" | "ini" | "cfg" | "srt"
        | "lrc" | "sh" | "rtf" => ("text/plain; charset=utf-8", Kind::Text, true),
        _ => ("application/octet-stream", Kind::Other, false),
    }
}

#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub enum Disposition {
    Inline,
    Attachment,
}

/// `Content-Disposition` with an ASCII fallback and an RFC 5987 UTF-8 name.
pub fn content_disposition(disposition: Disposition, name: &str) -> String {
    let base = name.rsplit('/').next().unwrap_or(name);
    let ascii: String = base
        .chars()
        .map(|c| {
            if c.is_ascii_graphic() && !matches!(c, '"' | '\\' | '%' | ';') || c == ' ' {
                c
            } else {
                '_'
            }
        })
        .collect();
    let mut encoded = String::new();
    for b in base.bytes() {
        if b.is_ascii_alphanumeric() || matches!(b, b'.' | b'-' | b'_') {
            encoded.push(b as char);
        } else {
            encoded.push_str(&format!("%{b:02X}"));
        }
    }
    let kind = match disposition {
        Disposition::Inline => "inline",
        Disposition::Attachment => "attachment",
    };
    format!("{kind}; filename=\"{ascii}\"; filename*=UTF-8''{encoded}")
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum RangeSpec {
    Full,
    /// Inclusive byte range.
    Partial(u64, u64),
    Unsatisfiable,
}

/// Single-range `Range: bytes=…`. Multi-range and malformed headers are
/// ignored (full response), as RFC 9110 allows.
/// The `Range` to answer. With `If-Range` naming anything but this exact content, the browser holds
/// part of an older file and must get all of the new one.
pub fn wanted_range<'a>(h: &'a HeaderMap, etag: Option<&str>) -> Option<&'a str> {
    let stale = h
        .get(header::IF_RANGE)
        .is_some_and(|v| etag.is_none_or(|e| v.as_bytes() != e.as_bytes()));
    h.get(header::RANGE)
        .filter(|_| !stale)
        .and_then(|v| v.to_str().ok())
}

pub fn parse_range(header: Option<&str>, size: u64) -> RangeSpec {
    let Some(spec) = header.and_then(|h| h.trim().strip_prefix("bytes=")) else {
        return RangeSpec::Full;
    };
    if spec.contains(',') || size == 0 {
        return RangeSpec::Full;
    }
    let Some((a, b)) = spec.split_once('-') else {
        return RangeSpec::Full;
    };
    let (a, b) = (a.trim(), b.trim());
    if a.is_empty() {
        return match b.parse::<u64>() {
            Ok(0) => RangeSpec::Unsatisfiable,
            Ok(n) => RangeSpec::Partial(size.saturating_sub(n), size - 1),
            Err(_) => RangeSpec::Full,
        };
    }
    let Ok(start) = a.parse::<u64>() else {
        return RangeSpec::Full;
    };
    let end = if b.is_empty() {
        size - 1
    } else {
        match b.parse::<u64>() {
            Ok(e) => e.min(size - 1),
            Err(_) => return RangeSpec::Full,
        }
    };
    if start >= size {
        RangeSpec::Unsatisfiable
    } else if start > end {
        RangeSpec::Full
    } else {
        RangeSpec::Partial(start, end)
    }
}

pub enum Source {
    /// Chunk ids with their byte lengths, in file order.
    Chunks(Vec<(Hash, u64)>),
    /// A derived file on local disk (thumbnails, audio proxies).
    File(PathBuf),
}

pub struct FileMeta {
    pub content_type: String,
    pub disposition: String,
    pub etag: String,
}

/// Looks up chunk sizes up front so Range requests can seek. A chunk that is
/// not local yields 503 ("not available on this node") before any bytes are sent.
pub async fn chunk_source(state: &AppState, chunks: &[Hash], expected: u64) -> ApiResult<Source> {
    let state = state.clone();
    let chunks = chunks.to_vec();
    blocking(move || {
        let mut out = Vec::with_capacity(chunks.len());
        let mut total = 0u64;
        for id in chunks {
            let size = if let Some(s) = state.recent_chunk_size(&id) {
                s
            } else {
                let s = state.blobs().stat(&id)?.size;
                state.remember_chunk_size(id, s);
                s
            };
            total += size;
            out.push((id, size));
        }
        if total != expected {
            return Err(ApiError::internal(format!(
                "stored chunks total {total} bytes but the manifest says {expected}"
            )));
        }
        Ok(Source::Chunks(out))
    })
    .await?
}

/// True when `If-None-Match` (a list, possibly weak, or `*`) already names `etag`
/// (quoted). ETags here are content hashes, so a match means the bytes are unchanged.
pub fn client_has(req_headers: &HeaderMap, etag: &str) -> bool {
    req_headers
        .get(header::IF_NONE_MATCH)
        .and_then(|v| v.to_str().ok())
        .is_some_and(|v| {
            v.split(',').any(|c| {
                let c = c.trim();
                c == "*" || c.trim_start_matches("W/") == etag
            })
        })
}

/// A small stored PNG named by its version, or a 304 when the browser has that version. Both
/// carry `cache`: a 304 replaces the browser's stored headers.
pub fn versioned_png(png: Vec<u8>, etag: &str, cache: &'static str, req: &HeaderMap) -> Response {
    let quoted = format!("\"{etag}\"");
    let mut res = if client_has(req, &quoted) {
        StatusCode::NOT_MODIFIED.into_response()
    } else {
        let mut res = Response::new(Body::from(png));
        res.headers_mut()
            .insert(header::CONTENT_TYPE, HeaderValue::from_static("image/png"));
        res
    };
    let h = res.headers_mut();
    h.insert(header::CACHE_CONTROL, HeaderValue::from_static(cache));
    if let Ok(v) = HeaderValue::from_str(&quoted) {
        h.insert(header::ETAG, v);
    }
    res
}

/// A bodiless 304 carrying the same validators `respond` would send.
pub fn not_modified(meta_etag: &str) -> Response {
    let mut res = StatusCode::NOT_MODIFIED.into_response();
    let h = res.headers_mut();
    if let Ok(v) = HeaderValue::from_str(&format!("\"{meta_etag}\"")) {
        h.insert(header::ETAG, v);
    }
    h.insert(
        header::CACHE_CONTROL,
        HeaderValue::from_static("private, max-age=3600"),
    );
    res
}

pub fn respond(
    state: &AppState,
    req_headers: &HeaderMap,
    source: Source,
    size: u64,
    meta: &FileMeta,
) -> Response {
    let etag = format!("\"{}\"", meta.etag);
    let mut res = if client_has(req_headers, &etag) {
        StatusCode::NOT_MODIFIED.into_response()
    } else {
        let range = parse_range(wanted_range(req_headers, Some(&etag)), size);
        build(state, source, size, range, meta)
    };
    let h = res.headers_mut();
    if let Ok(v) = HeaderValue::from_str(&etag) {
        h.insert(header::ETAG, v);
    }
    h.insert(
        header::CACHE_CONTROL,
        HeaderValue::from_static("private, max-age=3600"),
    );
    let (csp, frame) = file_policy(&meta.content_type);
    h.insert(
        header::CONTENT_SECURITY_POLICY,
        HeaderValue::from_static(csp),
    );
    h.insert(header::X_FRAME_OPTIONS, HeaderValue::from_static(frame));
    res
}

/// Everything is sandboxed and unframeable except PDFs: built-in viewers refuse sandboxed
/// documents, so the app may frame one. A PDF still loads nothing else; its scripts run only in the
/// browser's isolated viewer.
pub fn file_policy(content_type: &str) -> (&'static str, &'static str) {
    if content_type == "application/pdf" {
        (
            "default-src 'none'; object-src 'self'; frame-ancestors 'self'; base-uri 'none'; form-action 'none'",
            "SAMEORIGIN",
        )
    } else {
        (
            "default-src 'none'; style-src 'unsafe-inline'; sandbox; frame-ancestors 'none'",
            "DENY",
        )
    }
}

fn build(
    state: &AppState,
    source: Source,
    size: u64,
    range: RangeSpec,
    meta: &FileMeta,
) -> Response {
    let (status, start, end) = match range {
        RangeSpec::Unsatisfiable => {
            return (
                StatusCode::RANGE_NOT_SATISFIABLE,
                [(header::CONTENT_RANGE, format!("bytes */{size}"))],
            )
                .into_response();
        }
        RangeSpec::Full => (StatusCode::OK, 0, size.saturating_sub(1)),
        RangeSpec::Partial(a, b) => (StatusCode::PARTIAL_CONTENT, a, b),
    };
    let len = if size == 0 { 0 } else { end - start + 1 };

    let mut res = if len == 0 {
        Response::new(Body::empty())
    } else {
        let Some(permit) = state.try_stream_slot() else {
            return ApiError::busy().into_response();
        };
        let (tx, rx) = mpsc::channel::<io::Result<Bytes>>(4);
        let state = state.clone();
        tokio::task::spawn_blocking(move || {
            let _permit = permit; // released when this transfer ends
            let result = match source {
                Source::Chunks(chunks) => produce_chunks(&state, &chunks, start, end, &tx),
                Source::File(path) => produce_file(&path, start, len, &tx),
            };
            if let Err(e) = result {
                cut_short("a file", &e, &tx);
            }
        });
        Response::new(Body::from_stream(ReceiverStream::new(rx)))
    };
    *res.status_mut() = status;
    let h = res.headers_mut();
    if let Ok(v) = HeaderValue::from_str(&meta.content_type) {
        h.insert(header::CONTENT_TYPE, v);
    }
    if let Ok(v) = HeaderValue::from_str(&meta.disposition) {
        h.insert(header::CONTENT_DISPOSITION, v);
    }
    h.insert(header::ACCEPT_RANGES, HeaderValue::from_static("bytes"));
    h.insert(header::CONTENT_LENGTH, len.into());
    if status == StatusCode::PARTIAL_CONTENT {
        if let Ok(v) = HeaderValue::from_str(&format!("bytes {start}-{end}/{size}")) {
            h.insert(header::CONTENT_RANGE, v);
        }
    }
    res
}

type Tx = mpsc::Sender<io::Result<Bytes>>;

/// Ends a download that has already begun. Its status is long sent, so the log is the only place
/// that says why; one the other side gave up on is not worth a line.
pub(super) fn cut_short(what: &str, e: &io::Error, tx: &Tx) {
    if !tx.is_closed() {
        log_warn!("files", "a download of {what} was cut short: {e}");
    }
    let _ = tx.blocking_send(Err(io::Error::new(e.kind(), e.to_string())));
}

fn produce_chunks(
    state: &AppState,
    chunks: &[(Hash, u64)],
    start: u64,
    end: u64,
    tx: &Tx,
) -> io::Result<()> {
    let mut pos = 0u64;
    for (id, size) in chunks {
        let (chunk_start, chunk_end) = (pos, pos + size);
        pos = chunk_end;
        if chunk_end <= start {
            continue;
        }
        if chunk_start > end {
            break;
        }
        // Chunk sizes were checked by `chunk_source`; read just the slice this request needs.
        let from = start.saturating_sub(chunk_start);
        let to = (end + 1).min(chunk_end).saturating_sub(chunk_start);
        let bytes = state.blobs().get_range(id, from, to).map_err(|e| {
            if matches!(e, crate::store::StoreError::Missing(_)) {
                state.forget_chunk_sizes();
            }
            io::Error::other(e.to_string())
        })?;
        if bytes.len() as u64 != to - from {
            return Err(io::Error::other(format!("chunk {id} changed size on disk")));
        }
        if tx.blocking_send(Ok(Bytes::from(bytes))).is_err() {
            return Ok(()); // client went away
        }
    }
    Ok(())
}

pub(super) fn produce_file(
    path: &std::path::Path,
    start: u64,
    len: u64,
    tx: &Tx,
) -> io::Result<()> {
    let mut f = std::fs::File::open(path)?;
    f.seek(SeekFrom::Start(start))?;
    let mut remaining = len;
    let mut buf = vec![0u8; 256 * 1024];
    while remaining > 0 {
        let want = crate::store::clamp_to(remaining, buf.len());
        let n = f.read(&mut buf[..want])?;
        if n == 0 {
            return Err(io::ErrorKind::UnexpectedEof.into());
        }
        remaining -= n as u64;
        if tx
            .blocking_send(Ok(Bytes::copy_from_slice(&buf[..n])))
            .is_err()
        {
            return Ok(());
        }
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn if_none_match_handles_lists_weak_and_star() {
        let has = |v: &str| {
            let mut h = HeaderMap::new();
            h.insert(header::IF_NONE_MATCH, v.parse().unwrap());
            client_has(&h, "\"a\"")
        };
        assert!(has("\"a\""));
        assert!(has("W/\"a\""));
        assert!(has("\"b\", \"a\""));
        assert!(has("*"));
        assert!(!has("\"b\""));
    }

    #[test]
    fn range_parsing() {
        use RangeSpec::*;
        assert_eq!(parse_range(None, 100), Full);
        assert_eq!(parse_range(Some("bytes=0-9"), 100), Partial(0, 9));
        assert_eq!(parse_range(Some("bytes=90-"), 100), Partial(90, 99));
        assert_eq!(parse_range(Some("bytes=-10"), 100), Partial(90, 99));
        assert_eq!(parse_range(Some("bytes=-500"), 100), Partial(0, 99));
        assert_eq!(parse_range(Some("bytes=50-5000"), 100), Partial(50, 99));
        assert_eq!(parse_range(Some("bytes=100-"), 100), Unsatisfiable);
        assert_eq!(parse_range(Some("bytes=-0"), 100), Unsatisfiable);
        assert_eq!(parse_range(Some("bytes=0-1,5-6"), 100), Full);
        assert_eq!(parse_range(Some("bytes=9-3"), 100), Full);
        assert_eq!(parse_range(Some("items=0-3"), 100), Full);
        assert_eq!(parse_range(Some("bytes=abc"), 100), Full);
        assert_eq!(parse_range(Some("bytes=0-1"), 0), Full);
    }

    #[test]
    fn classification_never_inlines_active_content() {
        assert_eq!(classify("a.HTML").0, "text/plain; charset=utf-8");
        assert_eq!(classify("a.js").0, "text/plain; charset=utf-8");
        assert_eq!(classify("a.svg").1, Kind::Image);
        assert_eq!(classify("mix.WAV"), ("audio/wav", Kind::Audio, true));
        assert_eq!(
            classify("session.als"),
            ("application/octet-stream", Kind::Other, false)
        );
        assert_eq!(
            classify("Liner Notes.PDF"),
            ("application/pdf", Kind::Pdf, true)
        );
    }

    #[test]
    fn only_pdfs_skip_the_sandbox_and_only_the_app_may_frame_them() {
        for ct in [
            "image/svg+xml",
            "text/plain; charset=utf-8",
            "audio/wav",
            "application/octet-stream",
        ] {
            let (csp, frame) = file_policy(ct);
            assert!(
                csp.contains("sandbox") && csp.contains("frame-ancestors 'none'"),
                "{ct}"
            );
            assert_eq!(frame, "DENY");
        }
        let (csp, frame) = file_policy("application/pdf");
        assert!(!csp.contains("sandbox"));
        assert!(csp.contains("default-src 'none'") && csp.contains("frame-ancestors 'self'"));
        assert_eq!(frame, "SAMEORIGIN");
    }

    #[test]
    fn a_range_of_an_older_file_gets_the_whole_new_one() {
        let mut h = HeaderMap::new();
        h.insert(header::RANGE, HeaderValue::from_static("bytes=5-"));
        assert_eq!(wanted_range(&h, Some("\"new\"")), Some("bytes=5-"));
        h.insert(header::IF_RANGE, HeaderValue::from_static("\"new\""));
        assert_eq!(wanted_range(&h, Some("\"new\"")), Some("bytes=5-"));
        assert_eq!(wanted_range(&h, None), None);
        h.insert(header::IF_RANGE, HeaderValue::from_static("\"old\""));
        assert_eq!(wanted_range(&h, Some("\"new\"")), None);
    }

    #[test]
    fn disposition_is_header_safe() {
        let d = content_disposition(Disposition::Attachment, "dir/na\"me é.wav");
        assert!(d.starts_with("attachment; filename=\"na_me _.wav\""), "{d}");
        assert!(d.contains("filename*=UTF-8''na%22me%20%C3%A9.wav"), "{d}");
        assert!(!d.contains('\n'));
    }
}

#[cfg(test)]
mod chunk_cache_tests {
    use super::*;
    use crate::server::tests::{commit_samples, env_with};

    #[tokio::test]
    async fn a_chunk_found_missing_mid_stream_is_a_clean_503_next_time() {
        let data = vec![7u8; 4096];
        let e = env_with(|r| commit_samples(r, "p", &[("a.bin", data.clone())]));
        let (chunks, size) = {
            let repo = e.state.0.repo.lock().unwrap();
            let pid = repo.project_id("p").unwrap();
            let head = repo
                .line_head(pid, crate::repo::MAIN_LINE)
                .unwrap()
                .unwrap();
            let m = repo.manifest_of(&head).unwrap();
            let entry = &m.entries()[0];
            (entry.chunks.clone(), entry.size)
        };
        assert!(
            chunk_source(&e.state, &chunks, size).await.is_ok(),
            "sizes now cached"
        );
        for c in &chunks {
            e.state.blobs().delete(c).unwrap();
        }
        // The cached sizes still answer, so this request's headers promise the bytes...
        let Ok(Source::Chunks(sized)) = chunk_source(&e.state, &chunks, size).await else {
            panic!("expected the cached sizes");
        };
        let (tx, _rx) = mpsc::channel(4);
        let state = e.state.clone();
        let streamed =
            tokio::task::spawn_blocking(move || produce_chunks(&state, &sized, 0, size - 1, &tx))
                .await
                .unwrap();
        assert!(streamed.is_err());
        // ...but having found them gone, the next request is refused before any bytes.
        let next = chunk_source(&e.state, &chunks, size).await;
        assert_eq!(
            next.err().map(|e| e.status),
            Some(StatusCode::SERVICE_UNAVAILABLE)
        );
    }
}
