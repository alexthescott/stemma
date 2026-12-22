//! A file that changes while it is being read is never sent: that aborts the round.

use super::error::{ClientError, ClientResult};
use super::http::{enc, Http};
use super::progress::Progress;
use super::reply::field_u64;
use super::scan::{self, Hashed};
use serde_json::json;
use std::fs::{self, File};
use std::io::{Read, Seek, SeekFrom};
use std::sync::atomic::{AtomicBool, AtomicU64, AtomicUsize, Ordering};
use std::time::Duration;

/// Files at least this big go up in pieces so a dropped connection resumes instead of restarting.
const PIECE_THRESHOLD: u64 = 32 * 1024 * 1024;
const PIECE_SIZE: u64 = 8 * 1024 * 1024;
// No request may carry more than a proxy lets through: Cloudflare refuses bodies over 100 MB.
const _: () = assert!(PIECE_THRESHOLD <= 64 * 1024 * 1024 && PIECE_SIZE <= 64 * 1024 * 1024);
const MAX_RETRIES: u32 = 6;
/// Between asks while the server is still storing a file whose first reply was lost.
const STILL_STORING: Duration = Duration::from_secs(2);
const UPLOAD_THREADS: usize = 3;

fn backoff(attempt: u32) -> Duration {
    Duration::from_millis((500u64 << attempt.min(5)).min(15_000))
}

pub(super) fn upload_all(
    http: &Http,
    sid: &str,
    files: &[&Hashed],
    already: (u64, u64),
    voice: super::Voice,
    progress: &Progress,
) -> ClientResult<()> {
    if files.is_empty() {
        return Ok(());
    }
    progress.set_total(
        files.len() as u64 + already.0,
        files.iter().map(|f| f.size).sum::<u64>() + already.1,
    );
    let done = AtomicUsize::new(0);
    let sent = AtomicU64::new(0);
    // Handing files over as clones is tried only with a node on this computer, and stops at the
    // first sign it cannot work here (another volume, a file system that cannot clone).
    let handover = AtomicBool::new(http.targets_this_computer());
    let results = crate::parallel::try_map(files, UPLOAD_THREADS, |&f| {
        progress.start_file(&f.rel);
        upload_one(http, sid, f, &handover)?;
        progress.add_bytes(f.size);
        progress.finish_file(&f.rel);
        let sent_so_far = sent.fetch_add(f.size, Ordering::Relaxed) + f.size;
        let n = done.fetch_add(1, Ordering::SeqCst) + 1;
        if voice == super::Voice::Narrate {
            say_progress(n, files.len(), f.size, sent_so_far);
        }
        Ok(())
    });
    let mut errs: Vec<ClientError> = results
        .into_iter()
        .flatten()
        .filter_map(Result::err)
        .collect();
    if errs.is_empty() {
        return Ok(());
    }
    // One error, of the first one's kind, listing them all.
    let all: Vec<String> = errs.iter().map(ToString::to_string).collect();
    Err(errs.swap_remove(0).map_message(|_| all.join("\n")))
}

/// Prints "N of M files sent" every 25 files, after any big file, and at the end.
fn say_progress(n: usize, total: usize, last_file_size: u64, sent_bytes: u64) {
    if n.is_multiple_of(25) || last_file_size >= PIECE_THRESHOLD || n == total {
        eprintln!(
            "  {n} of {total} files sent ({})",
            crate::human::bytes(sent_bytes)
        );
    }
}

enum Sent {
    /// The server's project rules ignore this file.
    Skipped,
    /// The hash the server computed, if the reply that carried it arrived.
    Hash(Option<String>),
}

fn changed(rel: &str) -> ClientError {
    ClientError::Local(format!(
        "{rel} changed while it was being synced; it will be picked up next time (nothing was saved)"
    ))
}

fn cannot_read(f: &Hashed, e: std::io::Error) -> ClientError {
    ClientError::local(
        format!("cannot read {}", f.rel),
        crate::platform::io_text(&e),
    )
}

fn unchanged_since_hashing(f: &Hashed) -> ClientResult<()> {
    let meta = fs::metadata(&f.abs).map_err(|e| cannot_read(f, e))?;
    if meta.len() != f.size || scan::mtime_ns(&meta) != f.mtime_ns {
        return Err(changed(&f.rel));
    }
    Ok(())
}

fn upload_one(http: &Http, sid: &str, f: &Hashed, handover: &AtomicBool) -> ClientResult<()> {
    unchanged_since_hashing(f)?;
    let handed = if f.size >= HANDOVER_MIN && handover.load(Ordering::Relaxed) {
        let h = hand_over(http, sid, f)?;
        if h.is_none() {
            handover.store(false, Ordering::Relaxed);
        }
        h
    } else {
        None
    };
    let sent = match handed {
        Some(s) => s,
        None if f.size >= PIECE_THRESHOLD => upload_in_pieces(http, sid, f)?,
        None => upload_whole(http, sid, f)?,
    };
    // Neither the bytes the server counted nor the file on disk may differ from what we hashed.
    match sent {
        Sent::Skipped => return Ok(()),
        Sent::Hash(Some(h)) if h != f.hash => return Err(changed(&f.rel)),
        Sent::Hash(_) => {}
    }
    unchanged_since_hashing(f)
}

/// The node offers a slot only for files this big (`server::upload::DROP_MIN_BYTES`).
const HANDOVER_MIN: u64 = crate::store::MAX_CHUNK as u64;

/// Gives the node on this computer a copy-on-write clone of the file instead of its bytes, so the
/// store shares disk space with the folder. `None` when that cannot work here; the caller then
/// sends the bytes. Why: docs/decisions/2026-12-13-store-clone-file-objects.md, "Linked folders".
fn hand_over(http: &Http, sid: &str, f: &Hashed) -> ClientResult<Option<Sent>> {
    let r = http.post_json(
        &format!("/api/uploads/{sid}/drop"),
        &json!({ "path": f.rel, "size": f.size }),
    )?;
    if !r.ok() {
        // An older node (404), or one that does not see this request as local (403).
        return Ok(None);
    }
    if r.body["skipped"] == json!(true) {
        return Ok(Some(Sent::Skipped));
    }
    let (Some(slot), Some(at)) = (r.body["slot"].as_str(), r.body["at"].as_str()) else {
        return Ok(None);
    };
    match crate::platform::clone::clone_file(&f.abs, std::path::Path::new(at)) {
        Ok(crate::platform::clone::Cloned::Yes) => {}
        // Another volume, a file system that cannot clone, or a store this account cannot write
        // to: the node removes the unused slot when the upload ends.
        Ok(crate::platform::clone::Cloned::Unsupported) | Err(_) => return Ok(None),
    }
    let r = http.post_json(
        &format!("/api/uploads/{sid}/drop/{slot}"),
        &json!({ "file_hash": f.hash, "size": f.size }),
    )?;
    if r.status == 409 {
        return Err(changed(&f.rel));
    }
    if !r.ok() {
        return Err(r.error().about(&f.rel));
    }
    Ok(Some(Sent::Hash(
        r.body["file_hash"].as_str().map(str::to_owned),
    )))
}

fn retryable(status: u16) -> bool {
    status >= 500 || status == 408 || status == 429
}

fn upload_whole(http: &Http, sid: &str, f: &Hashed) -> ClientResult<Sent> {
    let url = format!("/api/uploads/{sid}/file?path={}", enc(&f.rel));
    let mut failures = 0;
    loop {
        let file = File::open(&f.abs).map_err(|e| cannot_read(f, e))?;
        let outcome = http.put_file(&url, &file);
        match outcome {
            Ok(r) if r.ok() => {
                if r.body["skipped"] == json!(true) {
                    return Ok(Sent::Skipped);
                }
                return Ok(Sent::Hash(r.body["file_hash"].as_str().map(str::to_owned)));
            }
            Ok(r) if !retryable(r.status) => return Err(r.error().about(&f.rel)),
            Ok(r) => {
                failures += 1;
                if failures > MAX_RETRIES {
                    return Err(r.error().about(&f.rel));
                }
            }
            Err(e) => {
                failures += 1;
                if failures > MAX_RETRIES {
                    return Err(e.about(&f.rel));
                }
            }
        }
        std::thread::sleep(backoff(failures));
    }
}

/// After a failure, asks the server how much it has and carries on from there.
fn upload_in_pieces(http: &Http, sid: &str, f: &Hashed) -> ClientResult<Sent> {
    let r = http.post_json(
        &format!("/api/uploads/{sid}/parts"),
        &json!({ "path": f.rel, "size": f.size, "file_hash": f.hash }),
    )?;
    if !r.ok() {
        return Err(r.error().about(&f.rel));
    }
    if r.body["skipped"] == json!(true) {
        return Ok(Sent::Skipped);
    }
    let part = r.body["part"]
        .as_str()
        .ok_or_else(|| ClientError::Server {
            status: r.status,
            message: "the server gave no part id".into(),
        })?
        .to_owned();
    let mut offset = field_u64(&r.body, "offset");
    let mut file = File::open(&f.abs).map_err(|e| cannot_read(f, e))?;
    let mut failures = 0;
    while offset < f.size {
        let end = (offset + PIECE_SIZE).min(f.size);
        let mut buf = vec![
            0u8;
            usize::try_from(end - offset)
                .map_err(|e| ClientError::Local(e.to_string()))?
        ];
        file.seek(SeekFrom::Start(offset))
            .and_then(|_| file.read_exact(&mut buf))
            .map_err(|e| cannot_read(f, e))?;
        let url = format!("/api/uploads/{sid}/parts/{part}?offset={offset}");
        match http.patch_bytes(&url, &buf) {
            Ok(r) if r.ok() => {
                offset = r.body["offset"].as_u64().unwrap_or(end);
                failures = 0;
                continue;
            }
            // The server knows better where we are (a retry after a lost reply).
            Ok(r) if r.status == 409 && r.body["offset"].is_u64() => {
                offset = field_u64(&r.body, "offset");
                continue;
            }
            Ok(r) if !retryable(r.status) => return Err(r.error().about(&f.rel)),
            _ => {}
        }
        failures += 1;
        if failures > MAX_RETRIES {
            return Err(ClientError::Unreachable(format!(
                "{}: the connection keeps failing",
                f.rel
            )));
        }
        std::thread::sleep(backoff(failures));
        if let Ok(s) = http.get(&format!("/api/uploads/{sid}/parts/{part}")) {
            if s.ok() {
                offset = field_u64(&s.body, "offset");
            }
        }
    }
    finish_part(http, sid, &part, &f.rel, f.size)
}

/// Safe to repeat: the server gives the same answer again. A 409 whose `offset` is the whole file
/// means an earlier request is still storing it, for as long as that takes.
fn finish_part(http: &Http, sid: &str, part: &str, rel: &str, size: u64) -> ClientResult<Sent> {
    let mut failures = 0;
    loop {
        match http.post_json(
            &format!("/api/uploads/{sid}/parts/{part}/finish"),
            &json!({}),
        ) {
            Ok(r) if r.ok() => {
                return Ok(Sent::Hash(r.body["file_hash"].as_str().map(str::to_owned)))
            }
            Ok(r) if r.status == 409 && r.body["offset"].as_u64() == Some(size) => {
                std::thread::sleep(STILL_STORING);
                continue;
            }
            Ok(r) if !retryable(r.status) => return Err(r.error().about(rel)),
            _ => {}
        }
        failures += 1;
        if failures > MAX_RETRIES {
            return Err(ClientError::Unreachable(format!(
                "{rel}: could not finish the upload"
            )));
        }
        std::thread::sleep(backoff(failures));
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn retries_back_off_but_never_wait_long() {
        let waits: Vec<_> = (1..10).map(|n| backoff(n).as_millis()).collect();
        assert!(waits.windows(2).all(|w| w[0] <= w[1]));
        assert_eq!(*waits.last().unwrap(), 15_000);
        assert!(retryable(500) && retryable(503) && retryable(429) && retryable(408));
        assert!(!retryable(400) && !retryable(404) && !retryable(409) && !retryable(422));
    }
}
