//! Derived previews (docs/spec.md §6). Everything under `previews/` is regenerable and safe to
//! delete; failures are recorded and never retried automatically.

use crate::failure::Failure;
use crate::locks::{LockOrRecover, RwLockOrRecover};
pub mod audio;
pub mod avatar;
pub mod convert;
pub mod dither;
pub mod ffmpeg;
pub mod photo;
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

/// Long side in px of the cover art for lock-screen media controls.
const COVER_SIZE: u32 = 512;
const QUEUE_DEPTH: usize = 256;
const WORKERS: usize = 4;
/// Skip absurdly large inputs rather than risk exhausting memory in the image decoder.
const MAX_NATIVE_IMAGE_BYTES: u64 = 512 * 1024 * 1024;

static TMP_COUNTER: AtomicU64 = AtomicU64::new(0);

/// A kind of preview. Its name is stored (the database, `config.toml`, the cache's file names)
/// and sent in URLs, so a name, once used, never changes.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub enum Kind {
    Thumb256,
    Thumb1024,
    Waveform,
    /// A copy of the audio in a format every browser plays.
    Audio,
    /// Duration, tags and the like, as JSON.
    Meta,
    /// Embedded album art.
    Cover,
}

impl Kind {
    /// Every kind, in the order the settings screen lists them.
    pub const ALL: [Kind; 6] = [
        Kind::Thumb256,
        Kind::Thumb1024,
        Kind::Waveform,
        Kind::Audio,
        Kind::Meta,
        Kind::Cover,
    ];

    pub fn as_str(self) -> &'static str {
        match self {
            Kind::Thumb256 => "thumb256",
            Kind::Thumb1024 => "thumb1024",
            Kind::Waveform => "waveform",
            Kind::Audio => "audio",
            Kind::Meta => "meta",
            Kind::Cover => "cover",
        }
    }

    pub fn parse(name: &str) -> Option<Kind> {
        Kind::ALL.into_iter().find(|k| k.as_str() == name)
    }

    pub fn class(self) -> Class {
        match self {
            Kind::Thumb256 | Kind::Thumb1024 => Class::Image,
            Kind::Waveform | Kind::Audio | Kind::Meta => Class::Audio,
            Kind::Cover => Class::Cover,
        }
    }
}

impl std::fmt::Display for Kind {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str(self.as_str())
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub enum Class {
    Image,
    Audio,
    /// Embedded album art. Its own class: most audio has none, and that must not redo the waveform.
    Cover,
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
    policy: RwLock<Policy>,
    /// Set when the server stops serving this store; the pre-builder then ends.
    stopped: std::sync::atomic::AtomicBool,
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
            stopped: std::sync::atomic::AtomicBool::new(false),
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

    /// Existing files are kept and still served; the pre-builder starts over.
    pub fn set_policy(&self, enabled: bool, off: &[String]) {
        *self.shared.policy.write_or_recover() = Policy {
            enabled,
            off: off.iter().cloned().collect(),
        };
        self.note_cleared();
    }

    pub fn enabled(&self) -> bool {
        self.shared.allows_any()
    }

    /// Policy only; whether the server *can* make it is [`Self::supports`].
    pub fn allows(&self, kind: Kind) -> bool {
        self.shared.allows(kind)
    }

    /// Ends the pre-builder; the workers end once the last handle to this service is dropped.
    pub fn stop(&self) {
        self.shared.stopped.store(true, Ordering::Relaxed);
    }

    pub fn stopped(&self) -> bool {
        self.shared.stopped.load(Ordering::Relaxed)
    }

    pub fn epoch(&self) -> u64 {
        self.shared.epoch.load(Ordering::Relaxed)
    }

    pub fn note_cleared(&self) {
        self.shared.epoch.fetch_add(1, Ordering::Relaxed);
    }

    pub fn inflight_len(&self) -> usize {
        self.shared.inflight.lock_or_recover().len()
    }

    pub fn tools(&self) -> &MediaTools {
        &self.shared.tools
    }

    pub fn supports(&self, kind: Kind, ext: &str) -> bool {
        let ffmpeg = self.shared.tools.has_ffmpeg();
        match kind {
            Kind::Thumb256 | Kind::Thumb1024 => {
                thumbs::decodable_natively(ext)
                    || (ffmpeg && matches!(ext, "tif" | "tiff" | "heic" | "heif" | "avif"))
            }
            Kind::Waveform | Kind::Cover => ffmpeg && audio::is_audio_ext(ext),
            Kind::Audio => ffmpeg && audio::is_audio_ext(ext) && !audio::browser_friendly(ext),
            Kind::Meta => self.shared.tools.ffprobe.is_some() && audio::is_audio_ext(ext),
        }
    }

    /// `None` if the file is gone or `rel` is not plain relative components (callers regenerate).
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
        // Nothing of this class is switched on: report success so the caller doesn't wait.
        if !kinds_for(job.class, &job.ext)
            .iter()
            .any(|k| self.shared.allows(*k))
        {
            return true;
        }
        let key = (job.content, job.class);
        if !self.shared.inflight.lock_or_recover().insert(key) {
            return true;
        }
        match self.tx.try_send(job) {
            Ok(()) => true,
            Err(TrySendError::Full(_) | TrySendError::Disconnected(_)) => {
                self.shared.inflight.lock_or_recover().remove(&key);
                false
            }
        }
    }
}

fn worker(shared: &Shared, rx: &Mutex<Receiver<Job>>) {
    loop {
        let job = {
            let guard = rx.lock_or_recover();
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
                    &Err("preview worker panicked".into()),
                );
            }
        }
        shared
            .inflight
            .lock_or_recover()
            .remove(&(job.content, job.class));
    }
}

impl Shared {
    fn allows_any(&self) -> bool {
        self.policy.read_or_recover().enabled
    }

    fn allows(&self, kind: Kind) -> bool {
        let p = self.policy.read_or_recover();
        p.enabled && !p.off.contains(kind.as_str())
    }
}

pub fn class_of_ext(svc: &PreviewService, ext: &str) -> Option<Class> {
    if svc.supports(Kind::Thumb256, ext) {
        Some(Class::Image)
    } else if svc.supports(Kind::Waveform, ext) {
        Some(Class::Audio)
    } else {
        None
    }
}

fn kinds_for(class: Class, ext: &str) -> Vec<Kind> {
    match class {
        Class::Image => vec![Kind::Thumb256, Kind::Thumb1024],
        Class::Audio if audio::browser_friendly(ext) => vec![Kind::Waveform, Kind::Meta],
        Class::Audio => vec![Kind::Waveform, Kind::Audio, Kind::Meta],
        Class::Cover => vec![Kind::Cover],
    }
}

fn record(shared: &Shared, content: &Hash, kind: Kind, result: &Result<String, Failure>) {
    // Most audio has no embedded art; that is an answer, not something to log.
    if let (Err(msg), true) = (result, kind != Kind::Cover) {
        log_warn!("preview", "{kind} for {content} failed: {msg}");
    }
    let mut repo = shared.repo.lock_or_recover();
    let outcome = match result {
        Ok(rel) => repo.preview_set(content, kind.as_str(), "ok", Some(rel)),
        Err(_) => repo.preview_set(content, kind.as_str(), "failed", None),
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

fn final_path(shared: &Shared, content: &Hash, kind: Kind, ext: &str) -> (String, PathBuf) {
    let hex = content.to_hex();
    let rel = format!("{}/{hex}.{kind}.{ext}", &hex[..2]);
    let full = shared.dir.join(&rel);
    (rel, full)
}

/// Atomic publish: derived files are written under tmp/ first.
fn publish(
    shared: &Shared,
    content: &Hash,
    kind: Kind,
    produced: &Path,
    ext: &str,
) -> Result<String, Failure> {
    let (rel, full) = final_path(shared, content, kind, ext);
    fs::create_dir_all(full.parent().expect("shard dir"))?;
    // Data before rename: a crash must not leave a torn preview that is then served for good.
    fs::OpenOptions::new()
        .write(true)
        .open(produced)?
        .sync_all()?;
    fs::rename(produced, &full)?;
    Ok(rel)
}

/// Removes everything a job left in `tmp/` (its input copy and half-made outputs) on any exit,
/// a panic included: the input can be gigabytes on the store's drive.
struct TmpStem<'a> {
    dir: &'a Path,
    stem: &'a str,
}

impl Drop for TmpStem<'_> {
    fn drop(&mut self) {
        for e in fs::read_dir(self.dir).into_iter().flatten().flatten() {
            let name = e.file_name();
            let rest = name.to_string_lossy();
            // `pv-…-1` must not take `pv-…-10`'s files: the stem is followed by `.` or `-`.
            if rest
                .strip_prefix(self.stem)
                .is_some_and(|r| r.starts_with('.') || r.starts_with('-'))
            {
                let _ = fs::remove_file(e.path());
            }
        }
    }
}

/// Sum of the stored chunk sizes, without reading them.
fn stored_size(blobs: &dyn BlobStore, chunks: &[Hash]) -> Result<u64, Failure> {
    let mut total = 0u64;
    for c in chunks {
        total = total.saturating_add(blobs.stat(c).map_err(|e| e.to_string())?.size);
    }
    Ok(total)
}

fn process(shared: &Shared, job: &Job) {
    let n = TMP_COUNTER.fetch_add(1, Ordering::Relaxed);
    let stem = format!("pv-{}-{n}", &job.content.to_hex()[..16]);
    let input = shared.tmp.join(format!("{stem}.{}", safe_ext(&job.ext)));
    let _cleanup = TmpStem {
        dir: &shared.tmp,
        stem: &stem,
    };

    // Refuse an image too big to decode before copying it out of the store.
    if job.class == Class::Image && thumbs::decodable_natively(&job.ext) {
        let refusal = match stored_size(&*shared.blobs, &job.chunks) {
            Ok(len) if len > MAX_NATIVE_IMAGE_BYTES => Some(Failure::from(format!(
                "image is too large to thumbnail ({len} bytes)"
            ))),
            Ok(_) => None,
            Err(e) => Some(e),
        };
        if let Some(msg) = refusal {
            for kind in kinds_for(job.class, &job.ext) {
                record(shared, &job.content, kind, &Err(msg.clone()));
            }
            return;
        }
    }

    let materialize = || -> Result<(), Failure> {
        if shared
            .blobs
            .clone_out(&job.content, &input)
            .unwrap_or(false)
        {
            return Ok(());
        }
        let file = File::create(&input)?;
        write_file(&*shared.blobs, &job.chunks, BufWriter::new(file))?;
        Ok(())
    };
    if let Err(msg) = materialize() {
        for kind in kinds_for(job.class, &job.ext) {
            record(shared, &job.content, kind, &Err(msg.clone()));
        }
        return;
    }

    match job.class {
        Class::Cover => build_cover(shared, job, &input, &stem),
        Class::Image => build_thumbs(shared, job, &input, &stem),
        Class::Audio => build_audio(shared, job, &input, &stem),
    }
}

fn build_cover(shared: &Shared, job: &Job, input: &Path, stem: &str) {
    if !shared.allows(Kind::Cover) {
        return;
    }
    let result = match shared.tools.ffmpeg.as_deref() {
        None => Err("ffmpeg is not installed".into()),
        Some(bin) => {
            let stem = shared.tmp.join(format!("{stem}-cover"));
            thumbs::thumbnail_ffmpeg(bin, input, &stem, COVER_SIZE).and_then(|ext| {
                let produced = stem.with_extension(ext);
                publish(shared, &job.content, Kind::Cover, &produced, ext).inspect_err(|_| {
                    let _ = fs::remove_file(&produced);
                })
            })
        }
    };
    record(shared, &job.content, Kind::Cover, &result);
}

fn build_thumbs(shared: &Shared, job: &Job, input: &Path, stem: &str) {
    for (kind, size) in thumbs::SIZES {
        if !shared.allows(kind) {
            continue;
        }
        let result = make_thumb(
            shared,
            job,
            input,
            &shared.tmp.join(format!("{stem}-{kind}")),
            size,
        )
        .and_then(|(produced, ext)| publish(shared, &job.content, kind, &produced, ext));
        record(shared, &job.content, kind, &result);
    }
}

/// Metadata is independent of the waveform and proxy: either can fail without the other.
fn build_audio(shared: &Shared, job: &Job, input: &Path, stem: &str) {
    if let Some(probe) = shared
        .tools
        .ffprobe
        .as_deref()
        .filter(|_| shared.allows(Kind::Meta))
    {
        let meta = audio::probe_json(probe, input).and_then(|json| {
            publish_json(shared, job, Kind::Meta, &format!("{stem}-meta.json"), json)
        });
        record(shared, &job.content, Kind::Meta, &meta);
    }
    let Some(bin) = shared.tools.ffmpeg.as_deref() else {
        for kind in kinds_for(job.class, &job.ext)
            .into_iter()
            .filter(|k| shared.allows(*k))
        {
            record(
                shared,
                &job.content,
                kind,
                &Err("ffmpeg is not installed".into()),
            );
        }
        return;
    };
    if shared.allows(Kind::Waveform) {
        let wave = audio::waveform_json(bin, input).and_then(|json| {
            publish_json(
                shared,
                job,
                Kind::Waveform,
                &format!("{stem}-wave.json"),
                json,
            )
        });
        record(shared, &job.content, Kind::Waveform, &wave);
    }
    if !audio::browser_friendly(&job.ext) && shared.allows(Kind::Audio) {
        let produced = shared.tmp.join(format!("{stem}-proxy.m4a"));
        let proxy = audio::make_proxy(bin, input, &produced)
            .and_then(|()| publish(shared, &job.content, Kind::Audio, &produced, "m4a"));
        if proxy.is_err() {
            let _ = fs::remove_file(&produced);
        }
        record(shared, &job.content, Kind::Audio, &proxy);
    }
}

fn publish_json(
    shared: &Shared,
    job: &Job,
    kind: Kind,
    tmp_name: &str,
    json: String,
) -> Result<String, Failure> {
    let produced = shared.tmp.join(tmp_name);
    fs::write(&produced, json)?;
    publish(shared, &job.content, kind, &produced, "json")
}

fn make_thumb(
    shared: &Shared,
    job: &Job,
    input: &Path,
    stem: &Path,
    size: u32,
) -> Result<(PathBuf, &'static str), Failure> {
    let native = thumbs::decodable_natively(&job.ext);
    let ext = if native {
        let len = fs::metadata(input)?.len();
        if len > MAX_NATIVE_IMAGE_BYTES {
            return Err(format!("image is too large to thumbnail ({len} bytes)").into());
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

#[cfg(test)]
mod tests {
    use super::{Class, Kind, TmpStem};
    use std::fs;

    #[test]
    fn a_jobs_temp_files_go_even_when_it_panics() {
        let dir = tempfile::tempdir().unwrap();
        for name in [
            "pv-ab-1.wav",
            "pv-ab-1-cover.png",
            "pv-ab-10.wav",
            "up-x.part",
        ] {
            fs::write(dir.path().join(name), b"x").unwrap();
        }
        let r = std::panic::catch_unwind(|| {
            let _cleanup = TmpStem {
                dir: dir.path(),
                stem: "pv-ab-1",
            };
            panic!("a decoder bug");
        });
        assert!(r.is_err());
        let mut left: Vec<String> = fs::read_dir(dir.path())
            .unwrap()
            .map(|e| e.unwrap().file_name().to_string_lossy().into_owned())
            .collect();
        left.sort();
        assert_eq!(left, ["pv-ab-10.wav", "up-x.part"]);
    }

    #[test]
    fn kind_names_are_pinned_and_round_trip() {
        let names: Vec<&str> = Kind::ALL.iter().map(|k| k.as_str()).collect();
        assert_eq!(
            names,
            [
                "thumb256",
                "thumb1024",
                "waveform",
                "audio",
                "meta",
                "cover"
            ]
        );
        for kind in Kind::ALL {
            assert_eq!(Kind::parse(kind.as_str()), Some(kind));
            assert_eq!(kind.to_string(), kind.as_str());
        }
        assert_eq!(Kind::parse("thumb512"), None);
        assert_eq!(Kind::parse("Waveform"), None);
    }

    #[test]
    fn each_kind_belongs_to_the_job_that_makes_it() {
        assert_eq!(Kind::Thumb1024.class(), Class::Image);
        assert_eq!(Kind::Meta.class(), Class::Audio);
        assert_eq!(Kind::Cover.class(), Class::Cover);
    }
}
