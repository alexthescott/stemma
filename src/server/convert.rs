//! Converting a sound or video file to wav or mp3 on request. The result is stored like an upload
//! that has not been saved yet: the person downloads it, or stages it into the project with a
//! `converted` edit. Nothing here changes a line. See docs/spec.md §6a.

use super::error::{blocking, ApiError, ApiResult};
use super::files::{self, FileMeta};
use super::session::Session;
use super::AppState;
use crate::locks::LockOrRecover;
use crate::preview::audio::is_audio_ext;
use crate::preview::convert::{self, Target};
use crate::repo::{Access, UserId, Who};
use crate::store::{ingest_reader, write_file, FileRecord};
use axum::extract::{Path, State};
use axum::http::{HeaderMap, StatusCode};
use axum::response::{IntoResponse, Response};
use axum::{Extension, Json};
use serde::Deserialize;
use serde_json::json;
use std::collections::HashMap;
use std::io::{BufReader, BufWriter};
use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant};

/// As long as an unsaved upload is kept.
const TTL: Duration = Duration::from_secs(12 * 3600);
/// Conversions one person may have waiting or running at once.
const PER_PERSON: usize = 2;
/// Conversions kept on the node at once, finished ones included.
const MAX_KEPT: usize = 64;

enum Phase {
    Queued,
    Running,
    Done(FileRecord),
    Failed(String),
}

struct Conversion {
    uid: UserId,
    project: String,
    /// What the file is called when downloaded: the source's name with the new extension.
    name: String,
    target: Target,
    created: Instant,
    /// Microseconds of sound in the source, once probed; 0 until then.
    length_us: AtomicU64,
    done_us: Arc<AtomicU64>,
    phase: Mutex<Phase>,
}

impl Conversion {
    fn active(&self) -> bool {
        matches!(
            *self.phase.lock_or_recover(),
            Phase::Queued | Phase::Running
        )
    }
}

/// Every conversion on this node, by id. One runs at a time: ffmpeg already uses every core.
pub struct Conversions {
    all: Mutex<HashMap<String, Arc<Conversion>>>,
    slot: Arc<tokio::sync::Semaphore>,
}

impl Default for Conversions {
    fn default() -> Self {
        Self {
            all: Mutex::default(),
            slot: Arc::new(tokio::sync::Semaphore::new(1)),
        }
    }
}

impl Conversions {
    fn get(&self, id: &str, uid: UserId) -> Option<Arc<Conversion>> {
        self.all
            .lock_or_recover()
            .get(id)
            .filter(|c| c.uid == uid && c.created.elapsed() < TTL)
            .cloned()
    }

    /// The finished file, for a save by the same person into the same project.
    pub fn finished(&self, id: &str, uid: UserId, project: &str) -> Option<FileRecord> {
        let conv = self.get(id, uid).filter(|c| c.project == project)?;
        let phase = conv.phase.lock_or_recover();
        match &*phase {
            Phase::Done(rec) => Some(rec.clone()),
            _ => None,
        }
    }

    /// Chunks of finished conversions nobody has saved or downloaded yet; see
    /// `Uploads::staged_chunks`.
    pub(super) fn kept_chunks(&self) -> Vec<crate::model::Hash> {
        let all = self.all.lock_or_recover();
        all.values()
            .filter_map(|c| match &*c.phase.lock_or_recover() {
                Phase::Done(rec) => Some(rec.chunks.clone()),
                _ => None,
            })
            .flatten()
            .collect()
    }

    fn add(&self, id: String, conv: Arc<Conversion>) -> ApiResult<()> {
        let mut all = self.all.lock_or_recover();
        all.retain(|_, c| c.created.elapsed() < TTL);
        if all
            .values()
            .filter(|c| c.uid == conv.uid && c.active())
            .count()
            >= PER_PERSON
        {
            return Err(ApiError::new(
                StatusCode::TOO_MANY_REQUESTS,
                "you have two conversions running already; wait for one to finish",
            ));
        }
        if all.len() >= MAX_KEPT {
            // Make room by forgetting the oldest finished one; never a running one.
            let oldest = all
                .iter()
                .filter(|(_, c)| !c.active())
                .min_by_key(|(_, c)| c.created)
                .map(|(k, _)| k.clone());
            match oldest {
                Some(k) => {
                    all.remove(&k);
                }
                None => {
                    return Err(ApiError::new(
                        StatusCode::TOO_MANY_REQUESTS,
                        "this node is busy converting; try again in a few minutes",
                    ))
                }
            }
        }
        all.insert(id, conv);
        Ok(())
    }
}

#[derive(Deserialize)]
pub struct ConvertBody {
    path: String,
    #[serde(rename = "ref")]
    reference: Option<String>,
    format: String,
}

/// Which files can be converted: sound, and video (for its sound).
pub fn convertible(path: &str) -> bool {
    let (_, kind, _) = files::classify(path);
    matches!(kind, files::Kind::Audio | files::Kind::Video) || is_audio_ext(&files::extension(path))
}

fn output_name(path: &str, target: Target) -> String {
    let base = path.rsplit('/').next().unwrap_or(path);
    let stem = base.rsplit_once('.').map_or(base, |(s, _)| s);
    format!("{stem}.{}", target.ext())
}

/// Only plain extensions reach a temp file's name; anything else is read as `.bin`.
fn safe_ext(ext: &str) -> &str {
    if !ext.is_empty() && ext.len() <= 8 && ext.chars().all(|c| c.is_ascii_alphanumeric()) {
        ext
    } else {
        "bin"
    }
}

pub async fn start(
    State(state): State<AppState>,
    Extension(sess): Extension<Session>,
    Path(project): Path<String>,
    Json(body): Json<ConvertBody>,
) -> ApiResult<Response> {
    let target = Target::parse(&body.format)
        .ok_or_else(|| ApiError::bad_request("files can be converted to wav or mp3"))?;
    if !convertible(&body.path) {
        return Err(ApiError::bad_request(
            "only sound and video files can be converted",
        ));
    }
    let ext = files::extension(&body.path);
    if target.is_ext(&ext) {
        return Err(ApiError::bad_request(format!(
            "this is already a {} file",
            target.ext()
        )));
    }
    // Access and existence first: a missing tool must not tell a stranger the file is there.
    let entry = super::api::requested_entry(
        &state,
        &sess,
        project.clone(),
        body.reference.clone(),
        &body.path,
    )
    .await?;
    let tools = state.previews().tools().clone();
    let (Some(ffmpeg), Some(ffprobe)) = (tools.ffmpeg, tools.ffprobe) else {
        return Err(ApiError::new(
            StatusCode::SERVICE_UNAVAILABLE,
            "ffmpeg is not installed on this node, so it can't convert files",
        ));
    };
    let can = {
        let ffmpeg = ffmpeg.clone();
        blocking(move || convert::supports(&ffmpeg, target)).await?
    };
    if !can {
        return Err(ApiError::new(
            StatusCode::SERVICE_UNAVAILABLE,
            format!("this node's ffmpeg can't make {} files", target.ext()),
        ));
    }
    // The source must be on this node (a missing chunk answers 503 here, before anything starts).
    files::chunk_source(&state, &entry.chunks, entry.size).await?;

    let id = super::session::generate_token()[..24].to_owned();
    let conv = Arc::new(Conversion {
        uid: sess.user_id,
        project,
        name: output_name(&body.path, target),
        target,
        created: Instant::now(),
        length_us: AtomicU64::new(0),
        done_us: Arc::default(),
        phase: Mutex::new(Phase::Queued),
    });
    state.conversions().add(id.clone(), conv.clone())?;
    log_info!(
        "convert",
        "{} started converting a file to {}",
        sess.name,
        target.ext()
    );

    let slot = state.conversions().slot.clone();
    let (st, job_id, chunks) = (state.clone(), id.clone(), entry.chunks.clone());
    tokio::spawn(async move {
        let Ok(_permit) = slot.acquire_owned().await else {
            return;
        };
        *conv.phase.lock_or_recover() = Phase::Running;
        let started = Instant::now();
        let work = {
            let (st, conv, job_id) = (st.clone(), conv.clone(), job_id.clone());
            move || {
                let job = Job {
                    id: &job_id,
                    chunks: &chunks,
                    ext: &ext,
                    ffmpeg: &ffmpeg,
                    ffprobe: &ffprobe,
                };
                run(&st, &conv, &job)
            }
        };
        let result = blocking(work).await.unwrap_or_else(|e| Err(e.message));
        let secs = started.elapsed().as_secs();
        *conv.phase.lock_or_recover() = match result {
            Ok(rec) => {
                log_info!("convert", "made a {} file in {secs}s", conv.target.ext());
                Phase::Done(rec)
            }
            Err(msg) => {
                log_warn!("convert", "a conversion failed after {secs}s: {msg}");
                Phase::Failed(shown_failure(&msg))
            }
        };
    });
    Ok((
        StatusCode::ACCEPTED,
        Json(json!({ "id": id, "name": output_name(&body.path, target) })),
    )
        .into_response())
}

/// ffmpeg's own words go to the log; the person gets a sentence.
fn shown_failure(msg: &str) -> String {
    if msg.starts_with("this file has no sound") || msg.starts_with("Not enough room") {
        msg.to_owned()
    } else {
        "ffmpeg couldn't convert this file".to_owned()
    }
}

struct Job<'a> {
    id: &'a str,
    chunks: &'a [crate::model::Hash],
    ext: &'a str,
    ffmpeg: &'a std::path::Path,
    ffprobe: &'a std::path::Path,
}

fn run(state: &AppState, conv: &Conversion, job: &Job) -> Result<FileRecord, String> {
    let Job {
        id,
        chunks,
        ext,
        ffmpeg,
        ffprobe,
    } = *job;
    let input = state.tmp_dir().join(format!("cv-{id}.{}", safe_ext(ext)));
    let output = state
        .tmp_dir()
        .join(format!("cv-{id}-out.{}", conv.target.ext()));
    let result = (|| -> Result<FileRecord, String> {
        let file = std::fs::File::create(&input).map_err(|e| e.to_string())?;
        write_file(state.blobs(), chunks, BufWriter::new(file)).map_err(|e| e.to_string())?;
        let source = convert::probe(ffprobe, &input).map_err(|e| e.to_string())?;
        #[allow(clippy::cast_possible_truncation, clippy::cast_sign_loss)]
        let length = source.duration.map_or(0, |d| (d.max(0.0) * 1e6) as u64);
        conv.length_us.store(length, Ordering::Relaxed);
        convert::convert(
            ffmpeg,
            &input,
            &output,
            conv.target,
            &source,
            conv.done_us.clone(),
        )
        .map_err(|e| e.to_string())?;
        let made = std::fs::File::open(&output).map_err(|e| e.to_string())?;
        let size = made.metadata().map_err(|e| e.to_string())?.len();
        tokio::runtime::Handle::current()
            .block_on(state.reserve_room(size))
            .map_err(|e| e.message)?;
        ingest_reader(state.blobs(), BufReader::new(made)).map_err(|e| {
            state.release_room(size);
            e.to_string()
        })
    })();
    let _ = std::fs::remove_file(&input);
    let _ = std::fs::remove_file(&output);
    result
}

pub async fn status(
    State(state): State<AppState>,
    Extension(sess): Extension<Session>,
    Path(id): Path<String>,
) -> ApiResult<Json<serde_json::Value>> {
    let conv = state
        .conversions()
        .get(&id, sess.user_id)
        .ok_or_else(|| ApiError::not_found("no such conversion"))?;
    let length = conv.length_us.load(Ordering::Relaxed);
    #[allow(clippy::cast_precision_loss)]
    let progress = if length == 0 {
        0.0
    } else {
        (conv.done_us.load(Ordering::Relaxed) as f64 / length as f64).min(1.0)
    };
    let phase = conv.phase.lock_or_recover();
    let mut out = json!({
        "id": id,
        "name": conv.name,
        "format": conv.target.ext(),
        "progress": progress,
    });
    match &*phase {
        Phase::Queued => out["state"] = json!("queued"),
        Phase::Running => out["state"] = json!("running"),
        Phase::Done(rec) => {
            out["state"] = json!("done");
            out["progress"] = json!(1.0);
            out["size"] = json!(rec.size);
        }
        Phase::Failed(msg) => {
            out["state"] = json!("failed");
            out["error"] = json!(msg);
        }
    }
    Ok(Json(out))
}

pub async fn download(
    State(state): State<AppState>,
    Extension(sess): Extension<Session>,
    Path(id): Path<String>,
    headers: HeaderMap,
) -> ApiResult<Response> {
    let conv = state
        .conversions()
        .get(&id, sess.user_id)
        .ok_or_else(|| ApiError::not_found("no such conversion"))?;
    // Still a member of the project it came from.
    let (project, who) = (conv.project.clone(), sess.who());
    state
        .with_read(move |r| r.require(&project, who, Access::Viewer).map(|_| ()))
        .await?;
    let rec = match &*conv.phase.lock_or_recover() {
        Phase::Done(rec) => rec.clone(),
        _ => return Err(ApiError::conflict("this conversion hasn't finished")),
    };
    let source = files::chunk_source(&state, &rec.chunks, rec.size).await?;
    let (mime, _, _) = files::classify(&conv.name);
    let meta = FileMeta {
        content_type: mime.to_owned(),
        disposition: files::content_disposition(files::Disposition::Attachment, &conv.name),
        etag: rec.file_hash.to_hex(),
    };
    Ok(files::respond(&state, &headers, source, rec.size, &meta))
}

/// For a save: the stored file of a finished conversion, checked to still be whole in the store.
pub async fn take(state: &AppState, id: &str, who: Who, project: &str) -> ApiResult<FileRecord> {
    let gone = || {
        ApiError::new(
            StatusCode::GONE,
            "a converted file is no longer on the node (they are kept 12 hours); convert it again",
        )
    };
    let rec = state
        .conversions()
        .finished(id, who.user_id, project)
        .ok_or_else(gone)?;
    let (st, chunks) = (state.clone(), rec.chunks.clone());
    let whole = blocking(move || chunks.iter().all(|c| st.blobs().has(c).unwrap_or(false))).await?;
    if whole {
        Ok(rec)
    } else {
        Err(gone())
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn sound_and_video_are_convertible_and_nothing_else() {
        for p in [
            "a.wav", "b/c.MOV", "d.mp4", "e.flac", "f.caf", "g.aiff", "h.webm",
        ] {
            assert!(convertible(p), "{p}");
        }
        for p in ["a.txt", "b.png", "c", "d.als", "e.wav/x"] {
            assert!(!convertible(p), "{p}");
        }
    }

    #[test]
    fn the_output_keeps_the_name_and_changes_the_extension() {
        assert_eq!(output_name("takes/take 3.mov", Target::Wav), "take 3.wav");
        assert_eq!(output_name("mix.v2.aiff", Target::Mp3), "mix.v2.mp3");
        assert_eq!(output_name("noext", Target::Wav), "noext.wav");
    }

    #[test]
    fn a_temp_name_never_carries_a_strange_extension() {
        assert_eq!(safe_ext("wav"), "wav");
        assert_eq!(safe_ext("../x"), "bin");
        assert_eq!(safe_ext(""), "bin");
        assert_eq!(safe_ext("verylongext"), "bin");
    }

    #[test]
    fn failures_shown_to_people_are_plain() {
        assert_eq!(
            shown_failure("this file has no sound to convert"),
            "this file has no sound to convert"
        );
        assert_eq!(
            shown_failure("ffmpeg failed (exit 1): /tmp/cv-x.mov: Invalid data"),
            "ffmpeg couldn't convert this file"
        );
    }
}
