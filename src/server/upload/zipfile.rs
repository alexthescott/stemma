use super::super::error::{ApiError, ApiResult};
use super::super::session::Session;
use super::super::AppState;
use super::transfer::{announced_len, drain, spool_to_file};
use super::{
    classify, with_upload, Staged, Verdict, MAX_EXPANSION_RATIO, MAX_FILES_PER_UPLOAD,
    MAX_UNPACKED_BYTES, RATIO_CHECK_FLOOR,
};
use crate::ingest::IgnoreRules;
use crate::repo::UserId;
use crate::server::error::blocking;
use crate::store::{ingest_reader_unsynced, StoreError};
use axum::extract::{Path, Request, State};
use axum::{Extension, Json};
use serde_json::{json, Value};
use std::fs::File;
use std::io::{BufReader, Read};
use std::path::Path as FsPath;

struct Unpacked {
    files: Vec<(String, Staged)>,
    problems: Vec<String>,
    warnings: Vec<String>,
    skipped: usize,
    stripped_root: Option<String>,
}

fn store_err(e: StoreError) -> String {
    e.to_string()
}

pub(super) enum UnpackError {
    Bad(String),
    NoRoom(ApiError),
}

impl From<String> for UnpackError {
    fn from(m: String) -> Self {
        Self::Bad(m)
    }
}

impl From<&str> for UnpackError {
    fn from(m: &str) -> Self {
        Self::Bad(m.to_owned())
    }
}

/// Reads every entry of the zip at `path` into the store. Names are validated like
/// any other upload; entries that would escape the project (`../x`) are problems.
fn unpack_zip(
    blobs: &dyn crate::store::BlobStore,
    path: &FsPath,
    rules: &IgnoreRules,
    reserve: &dyn Fn(u64) -> Result<(), ApiError>,
) -> Result<Unpacked, UnpackError> {
    let file = File::open(path).map_err(|e| e.to_string())?;
    let file_len = file.metadata().map_err(|e| e.to_string())?.len();
    let mut archive = zip::ZipArchive::new(BufReader::new(file))
        .map_err(|e| format!("not a readable zip file: {e}"))?;
    if archive.len() > MAX_FILES_PER_UPLOAD {
        return Err("zip contains too many entries".into());
    }
    let mut out = Unpacked {
        files: Vec::new(),
        problems: Vec::new(),
        warnings: Vec::new(),
        skipped: 0,
        stripped_root: None,
    };
    let (items, declared_total) = list_entries(&mut archive, file_len, &mut out)?;

    // The archive is charged for what it unpacks to, before a byte of it is hashed or written:
    // its own length (reserved on arrival) says little about a compressed archive.
    reserve(declared_total).map_err(UnpackError::NoRoom)?;

    let root = common_root(&items, rules);
    for (i, name) in items {
        let rel = match &root {
            Some(r) => name
                .strip_prefix(&format!("{r}/"))
                .map_or(name.as_str(), |s| s),
            None => name.as_str(),
        };
        match classify(rules, rel) {
            Verdict::Ignored => out.skipped += 1,
            Verdict::Bad(msg) => out.problems.push(msg),
            Verdict::Keep(p) => {
                let mut entry = archive.by_index(i).map_err(|e| e.to_string())?;
                // Never read past what the entry declared, whatever its stream claims.
                let limit = entry.size();
                let rec = ingest_reader_unsynced(blobs, &mut (&mut entry).take(limit))
                    .map_err(store_err)?;
                // Read to the entry's end: nothing may be left, and reaching it makes the zip
                // reader check the CRC.
                let mut past = [0u8; 1];
                match entry.read(&mut past) {
                    Ok(0) => {}
                    Ok(_) => {
                        out.problems.push(format!(
                            "{p}: the zip says it is {limit} bytes but it holds more; the archive \
                             is damaged"
                        ));
                        continue;
                    }
                    Err(e) => {
                        out.problems
                            .push(format!("{p}: the zip entry is damaged ({e})"));
                        continue;
                    }
                }
                out.files.push((
                    p,
                    Staged {
                        size: rec.size,
                        file_hash: rec.file_hash,
                        chunks: rec.chunks,
                    },
                ));
            }
        }
    }
    out.stripped_root = root;
    Ok(out)
}

/// The files in the archive as `(index, path)`, and the total size they declare. Entries that
/// can't be stored are noted in `out` and left out; an archive that would unpack to far more
/// than its `compressed` size is refused before anything is read.
fn list_entries<R: std::io::Read + std::io::Seek>(
    archive: &mut zip::ZipArchive<R>,
    compressed: u64,
    out: &mut Unpacked,
) -> Result<(Vec<(usize, String)>, u64), UnpackError> {
    let mut items: Vec<(usize, String)> = Vec::new();
    let mut declared_total = 0u64;
    for i in 0..archive.len() {
        let entry = archive
            .by_index(i)
            .map_err(|e| format!("damaged zip entry: {e}"))?;
        if entry.is_dir() {
            continue;
        }
        declared_total = declared_total.saturating_add(entry.size());
        if declared_total > MAX_UNPACKED_BYTES
            || (declared_total > RATIO_CHECK_FLOOR
                && declared_total / MAX_EXPANSION_RATIO > compressed)
        {
            return Err(
                "this zip expands to far more than its size (or is simply too large); \
                 upload the folder's files directly instead"
                    .into(),
            );
        }
        let raw = entry.name().map_or_else(
            |_| "<name is not valid text>".to_owned(),
            std::borrow::Cow::into_owned,
        );
        if entry.encrypted() {
            out.problems
                .push(format!("{raw}: encrypted entries are not supported"));
            continue;
        }
        if entry.unix_mode().is_some_and(|m| m & 0o170000 == 0o120000) {
            out.warnings.push(format!("skipped symlink in zip: {raw}"));
            continue;
        }
        let Some(safe) = entry.enclosed_name() else {
            out.problems.push(format!("unsafe path in zip: {raw:?}"));
            continue;
        };
        let parts: Option<Vec<&str>> = safe.components().map(|c| c.as_os_str().to_str()).collect();
        match parts {
            Some(p) if !p.is_empty() => items.push((i, p.join("/"))),
            _ => out
                .problems
                .push(format!("{raw:?}: name is not valid UTF-8")),
        }
    }
    Ok((items, declared_total))
}

/// The one folder every kept entry is inside, if there is one: like `stemma snapshot <folder>`,
/// the folder a zip was made from is not part of the paths.
fn common_root(items: &[(usize, String)], rules: &IgnoreRules) -> Option<String> {
    let is_junk =
        |name: &str| name.split('/').any(|c| c == "__MACOSX") || rules.is_path_ignored(name);
    let roots: std::collections::BTreeSet<&str> = items
        .iter()
        .filter(|(_, n)| !is_junk(n))
        .map(|(_, n)| n.split('/').next().unwrap_or(""))
        .collect();
    let strip = roots.len() == 1
        && items
            .iter()
            .filter(|(_, n)| !is_junk(n))
            .all(|(_, n)| n.contains('/'));
    strip.then(|| roots.iter().next().unwrap().to_string())
}

pub async fn zip(
    State(state): State<AppState>,
    Extension(sess): Extension<Session>,
    Path(id): Path<String>,
    req: Request,
) -> ApiResult<Json<Value>> {
    let rules = with_upload(&state, &id, sess.user_id, |u| Ok(u.rules.clone()))?;
    // The zip is unpacked into the store, so its size is a floor for what it will add.
    let compressed = announced_len(req.headers());
    let mut room = match state.hold_room(compressed).await {
        Ok(room) => room,
        Err(e) => {
            drain(req.into_body()).await;
            return Err(e);
        }
    };
    let tmp = state.0.tmp_dir.join(format!(
        "upload-{}.zip",
        &super::super::session::generate_token()[..16]
    ));
    spool_to_file(&state, req.into_body(), tmp.clone(), &mut room).await?;
    unpack_into(&state, &id, sess.user_id, rules, tmp)
        .await
        .map(Json)
}

/// Unpacks a zip that is complete on disk (`tmp`, removed afterwards) into the upload. The zip's
/// own size was reserved when it arrived and is the caller's to hand back; each unpacked file
/// reserves its own room as it goes.
pub(super) async fn unpack_into(
    state: &AppState,
    id: &str,
    user_id: UserId,
    rules: crate::ingest::IgnoreRules,
    tmp: std::path::PathBuf,
) -> ApiResult<Value> {
    let st = state.clone();
    let unpack_path = tmp.clone();
    let runtime = tokio::runtime::Handle::current();
    let room = state.hold_room(0).await?;
    let (result, room) = blocking(move || {
        let room = std::cell::RefCell::new(room);
        let reserve = |n: u64| runtime.block_on(room.borrow_mut().add(n));
        let r = unpack_zip(st.blobs(), &unpack_path, &rules, &reserve);
        let _ = std::fs::remove_file(&unpack_path);
        (r, room.into_inner())
    })
    .await?;
    let unpacked = result?;

    let (added, root) = (unpacked.files.len(), unpacked.stripped_root.clone());
    let bytes = unpacked.files.iter().map(|(_, f)| f.size).sum();
    with_upload(state, id, user_id, move |u| {
        u.room_for(unpacked.files.iter().map(|(p, _)| p))?;
        u.files.extend(unpacked.files);
        u.problems.extend(unpacked.problems);
        u.warnings.extend(unpacked.warnings);
        u.skipped += unpacked.skipped;
        if unpacked.stripped_root.is_some() {
            u.stripped_root = unpacked.stripped_root;
        }
        Ok(())
    })?;
    room.keep(bytes);
    Ok(json!({ "files": added, "stripped_root": root }))
}
