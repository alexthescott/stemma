//! Derived previews (docs/spec.md §6): thumbnails, waveforms, audio proxies.
//!
//! Keyed by *content hash* + kind, so versions, forks and (later) nodes share
//! them. Everything under `previews/` is regenerable and safe to delete. A
//! bounded pool of worker threads does the work; failures are recorded and
//! never retried automatically.

pub mod audio;
pub mod avatar;
pub mod dither;
pub mod ffmpeg;
pub mod prebuild;
pub mod prune;
pub mod thumbs;

use crate::model::Hash;
use crate::repo::Repo;
use crate::store::{write_file, BlobStore};
use ffmpeg::MediaTools;
use std::collections::HashSet;
use std::fs::{self, File};
use std::io::BufWriter;
use std::path::{Component, Path, PathBuf};
use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::mpsc::{sync_channel, Receiver, SyncSender, TrySendError};
use std::sync::{Arc, Mutex, RwLock};

pub const KINDS: [&str; 6] = [
    "thumb256",
    "thumb1024",
    "waveform",
    "audio",
    "meta",
    "cover",
];
/// Long side of the cover art served for media controls and lock screens.
const COVER_SIZE: u32 = 512;
const QUEUE_DEPTH: usize = 256;
const WORKERS: usize = 4;
/// Skip absurdly large inputs rather than risk exhausting memory in the image decoder.
const MAX_NATIVE_IMAGE_BYTES: u64 = 512 * 1024 * 1024;

static TMP_COUNTER: AtomicU64 = AtomicU64::new(0);

#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub enum Class {
    Image,
    Audio,
    /// Embedded album art. Its own class: most audio has none, and that must not redo the waveform.
    Cover,
}

pub fn class_of(kind: &str) -> Option<Class> {
    match kind {
        "thumb256" | "thumb1024" => Some(Class::Image),
        "waveform" | "audio" | "meta" => Some(Class::Audio),
        "cover" => Some(Class::Cover),
        _ => None,
    }
}

pub fn content_type_for(rel_path: &str) -> &'static str {
    match rel_path.rsplit('.').next().unwrap_or("") {
        "jpg" => "image/jpeg",
        "png" => "image/png",
        "json" => "application/json",
        "m4a" => "audio/mp4",
        _ => "application/octet-stream",
    }
}

#[derive(Clone)]
pub struct Job {
    pub content: Hash,
    pub class: Class,
    pub ext: String,
    pub chunks: Vec<Hash>,
}

struct Shared {
    tools: MediaTools,
    dir: PathBuf,
    tmp: PathBuf,
    blobs: Arc<dyn BlobStore>,
    repo: Arc<Mutex<Repo>>,
    inflight: Mutex<HashSet<(Hash, Class)>>,
    /// Bumped when the cache is cleared, so the pre-builder starts over.
    epoch: AtomicU64,
    /// What may be made: set from `config.toml` at start and by the settings screen.
    policy: RwLock<Policy>,
}

#[derive(Clone)]
struct Policy {
    enabled: bool,
    off: HashSet<String>,
}

#[derive(Clone)]
pub struct PreviewService {
    shared: Arc<Shared>,
    tx: SyncSender<Job>,
}

impl PreviewService {
    pub fn start(
        tools: MediaTools,
        dir: PathBuf,
        tmp: PathBuf,
        blobs: Arc<dyn BlobStore>,
        repo: Arc<Mutex<Repo>>,
    ) -> Self {
        let shared = Arc::new(Shared {
            tools,
            dir,
            tmp,
            blobs,
            repo,
            inflight: Mutex::new(HashSet::new()),
            epoch: AtomicU64::new(0),
            policy: RwLock::new(Policy {
                enabled: true,
                off: HashSet::new(),
            }),
        });
        let (tx, rx) = sync_channel::<Job>(QUEUE_DEPTH);
        let rx = Arc::new(Mutex::new(rx));
        for i in 0..WORKERS {
            let (shared, rx) = (shared.clone(), rx.clone());
            std::thread::Builder::new()
                .name(format!("preview-{i}"))
                .spawn(move || worker(&shared, &rx))
                .expect("spawn preview worker");
        }
        Self { shared, tx }
    }

    /// Sets what may be made: the cache as a whole, and kinds switched off one by one. Existing
    /// files are untouched and still served. The pre-builder starts over so it sees the change.
    pub fn set_policy(&self, enabled: bool, off: &[String]) {
        *self
            .shared
            .policy
            .write()
            .unwrap_or_else(|e| e.into_inner()) = Policy {
            enabled,
            off: off.iter().cloned().collect(),
        };
        self.note_cleared();
    }

    /// Is the cache on at all?
    pub fn enabled(&self) -> bool {
        self.shared.allows_any()
    }

    /// May this kind be made now? (Whether the server *can* make it is [`Self::supports`].)
    pub fn allows(&self, kind: &str) -> bool {
        self.shared.allows(kind)
    }

    /// Changes whenever the cache is cleared.
    pub fn epoch(&self) -> u64 {
        self.shared.epoch.load(Ordering::Relaxed)
    }

    /// Tells the pre-builder the cache was cleared, so it looks at everything again.
    pub fn note_cleared(&self) {
        self.shared.epoch.fetch_add(1, Ordering::Relaxed);
    }

    /// Jobs queued or running right now.
    pub fn inflight_len(&self) -> usize {
        self.shared
            .inflight
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .len()
    }

    pub fn tools(&self) -> &MediaTools {
        &self.shared.tools
    }

    /// Can this kind be produced for a file with this extension on this server?
    pub fn supports(&self, kind: &str, ext: &str) -> bool {
        let ffmpeg = self.shared.tools.has_ffmpeg();
        match kind {
            "thumb256" | "thumb1024" => {
                thumbs::decodable_natively(ext)
                    || (ffmpeg && matches!(ext, "tif" | "tiff" | "heic" | "heif" | "avif"))
            }
            "waveform" => ffmpeg && audio::is_audio_ext(ext),
            "audio" => ffmpeg && audio::is_audio_ext(ext) && !audio::browser_friendly(ext),
            "cover" => ffmpeg && audio::is_audio_ext(ext),
            "meta" => self.shared.tools.ffprobe.is_some() && audio::is_audio_ext(ext),
            _ => false,
        }
    }

    /// Absolute path of a recorded preview, or `None` if the file is gone or the
    /// stored path looks wrong (the cache is disposable, so we just regenerate).
    pub fn resolve(&self, rel: &str) -> Option<PathBuf> {
        let rel = Path::new(rel);
        if !rel.components().all(|c| matches!(c, Component::Normal(_))) {
            return None;
        }
        let full = self.shared.dir.join(rel);
        full.is_file().then_some(full)
    }

    /// Queues generation unless it is already running. `false` = queue full (caller retries on next poll).
    pub fn enqueue(&self, job: Job) -> bool {
        // Nothing of this class is switched on: there is nothing to make, so nothing to wait for.
        if !kinds_for(job.class, &job.ext)
            .iter()
            .any(|k| self.shared.allows(k))
        {
            return true;
        }
        let key = (job.content, job.class);
        if !self
            .shared
            .inflight
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .insert(key)
        {
            return true;
        }
        match self.tx.try_send(job) {
            Ok(()) => true,
            Err(TrySendError::Full(_) | TrySendError::Disconnected(_)) => {
                self.shared
                    .inflight
                    .lock()
                    .unwrap_or_else(|e| e.into_inner())
                    .remove(&key);
                false
            }
        }
    }
}

fn worker(shared: &Shared, rx: &Mutex<Receiver<Job>>) {
    loop {
        let job = {
            let guard = rx.lock().unwrap_or_else(|e| e.into_inner());
            match guard.recv() {
                Ok(j) => j,
                Err(_) => return,
            }
        };
        let outcome =
            std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| process(shared, &job)));
        if outcome.is_err() {
            for kind in kinds_for(job.class, &job.ext) {
                record(
                    shared,
                    &job.content,
                    kind,
                    Err("preview worker panicked".into()),
                );
            }
        }
        shared
            .inflight
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .remove(&(job.content, job.class));
    }
}

impl Shared {
    fn allows_any(&self) -> bool {
        self.policy
            .read()
            .unwrap_or_else(|e| e.into_inner())
            .enabled
    }

    fn allows(&self, kind: &str) -> bool {
        let p = self.policy.read().unwrap_or_else(|e| e.into_inner());
        p.enabled && !p.off.contains(kind)
    }
}

/// Which kind of preview this server can make for a file extension, if any.
pub fn class_of_ext(svc: &PreviewService, ext: &str) -> Option<Class> {
    if svc.supports("thumb256", ext) {
        Some(Class::Image)
    } else if svc.supports("waveform", ext) {
        Some(Class::Audio)
    } else {
        None
    }
}

fn kinds_for(class: Class, ext: &str) -> Vec<&'static str> {
    match class {
        Class::Image => vec!["thumb256", "thumb1024"],
        Class::Audio if audio::browser_friendly(ext) => vec!["waveform", "meta"],
        Class::Audio => vec!["waveform", "audio", "meta"],
        Class::Cover => vec!["cover"],
    }
}

fn record(shared: &Shared, content: &Hash, kind: &str, result: Result<String, String>) {
    // Most audio has no embedded art; that is an answer, not something to log.
    if let (Err(msg), true) = (&result, kind != "cover") {
        log_warn!("preview", "{kind} for {content} failed: {msg}");
    }
    let mut repo = shared.repo.lock().unwrap_or_else(|e| e.into_inner());
    let outcome = match &result {
        Ok(rel) => repo.preview_set(content, kind, "ok", Some(rel)),
        Err(_) => repo.preview_set(content, kind, "failed", None),
    };
    if let Err(e) = outcome {
        log_warn!("preview", "could not record preview status: {e}");
    }
}

/// Extension we are willing to put on a temp file name (ffmpeg sniffs by content anyway).
fn safe_ext(ext: &str) -> &str {
    if !ext.is_empty() && ext.len() <= 8 && ext.bytes().all(|b| b.is_ascii_alphanumeric()) {
        ext
    } else {
        "bin"
    }
}

fn final_path(shared: &Shared, content: &Hash, kind: &str, ext: &str) -> (String, PathBuf) {
    let hex = content.to_hex();
    let rel = format!("{}/{hex}.{kind}.{ext}", &hex[..2]);
    let full = shared.dir.join(&rel);
    (rel, full)
}

/// Atomic publish: derived files are written under tmp/ first.
fn publish(
    shared: &Shared,
    content: &Hash,
    kind: &str,
    produced: &Path,
    ext: &str,
) -> Result<String, String> {
    let (rel, full) = final_path(shared, content, kind, ext);
    fs::create_dir_all(full.parent().expect("shard dir")).map_err(|e| e.to_string())?;
    fs::rename(produced, &full).map_err(|e| e.to_string())?;
    Ok(rel)
}

fn process(shared: &Shared, job: &Job) {
    let n = TMP_COUNTER.fetch_add(1, Ordering::Relaxed);
    let stem = format!("pv-{}-{n}", &job.content.to_hex()[..16]);
    let input = shared.tmp.join(format!("{stem}.{}", safe_ext(&job.ext)));

    let materialize = || -> Result<(), String> {
        let file = File::create(&input).map_err(|e| e.to_string())?;
        write_file(&*shared.blobs, &job.chunks, BufWriter::new(file)).map_err(|e| e.to_string())?;
        Ok(())
    };
    if let Err(msg) = materialize() {
        let _ = fs::remove_file(&input);
        for kind in kinds_for(job.class, &job.ext) {
            record(shared, &job.content, kind, Err(msg.clone()));
        }
        return;
    }

    match job.class {
        Class::Cover if !shared.allows("cover") => {}
        Class::Cover => {
            let result = match shared.tools.ffmpeg.as_deref() {
                None => Err("ffmpeg is not installed".to_owned()),
                Some(bin) => {
                    let stem = shared.tmp.join(format!("{stem}-cover"));
                    thumbs::thumbnail_ffmpeg(bin, &input, &stem, COVER_SIZE).and_then(|ext| {
                        let produced = stem.with_extension(ext);
                        publish(shared, &job.content, "cover", &produced, ext).inspect_err(|_| {
                            let _ = fs::remove_file(&produced);
                        })
                    })
                }
            };
            record(shared, &job.content, "cover", result);
        }
        Class::Image => {
            for (kind, size) in thumbs::SIZES {
                if !shared.allows(kind) {
                    continue;
                }
                let result = make_thumb(
                    shared,
                    job,
                    &input,
                    &shared.tmp.join(format!("{stem}-{kind}")),
                    size,
                )
                .and_then(|(produced, ext)| publish(shared, &job.content, kind, &produced, ext));
                record(shared, &job.content, kind, result);
            }
        }
        Class::Audio => {
            // Metadata is independent of the waveform: either can fail without the other.
            if let Some(probe) = shared
                .tools
                .ffprobe
                .as_deref()
                .filter(|_| shared.allows("meta"))
            {
                let meta = audio::probe_json(probe, &input).and_then(|json| {
                    let produced = shared.tmp.join(format!("{stem}-meta.json"));
                    fs::write(&produced, json).map_err(|e| e.to_string())?;
                    publish(shared, &job.content, "meta", &produced, "json")
                });
                record(shared, &job.content, "meta", meta);
            }
            let Some(bin) = shared.tools.ffmpeg.clone() else {
                for kind in kinds_for(job.class, &job.ext)
                    .into_iter()
                    .filter(|k| shared.allows(k))
                {
                    record(
                        shared,
                        &job.content,
                        kind,
                        Err("ffmpeg is not installed".into()),
                    );
                }
                let _ = fs::remove_file(&input);
                return;
            };
            if shared.allows("waveform") {
                let wave = audio::waveform_json(&bin, &input).and_then(|json| {
                    let produced = shared.tmp.join(format!("{stem}-wave.json"));
                    fs::write(&produced, json).map_err(|e| e.to_string())?;
                    publish(shared, &job.content, "waveform", &produced, "json")
                });
                record(shared, &job.content, "waveform", wave);
            }
            if !audio::browser_friendly(&job.ext) && shared.allows("audio") {
                let produced = shared.tmp.join(format!("{stem}-proxy.m4a"));
                let proxy = audio::make_proxy(&bin, &input, &produced)
                    .and_then(|()| publish(shared, &job.content, "audio", &produced, "m4a"));
                if proxy.is_err() {
                    let _ = fs::remove_file(&produced);
                }
                record(shared, &job.content, "audio", proxy);
            }
        }
    }
    let _ = fs::remove_file(&input);
}

/// Returns the produced file and its extension.
fn make_thumb(
    shared: &Shared,
    job: &Job,
    input: &Path,
    stem: &Path,
    size: u32,
) -> Result<(PathBuf, &'static str), String> {
    let native = thumbs::decodable_natively(&job.ext);
    let ext = if native {
        let len = fs::metadata(input).map_err(|e| e.to_string())?.len();
        if len > MAX_NATIVE_IMAGE_BYTES {
            return Err(format!("image is too large to thumbnail ({len} bytes)"));
        }
        thumbs::thumbnail_native(input, stem, size)?
    } else {
        let bin = shared
            .tools
            .ffmpeg
            .as_ref()
            .ok_or("ffmpeg is not installed")?;
        thumbs::thumbnail_ffmpeg(bin, input, stem, size)?
    };
    Ok((stem.with_extension(ext), ext))
}
