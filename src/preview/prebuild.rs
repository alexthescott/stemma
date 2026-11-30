//! Pre-building previews in the background, so a waveform or thumbnail is usually ready before
//! anyone opens the file.
//!
//! One low-priority thread. It looks at every snapshot it has not seen yet (newest first, so
//! fresh uploads come before the backfill of old history), finds the audio and image files
//! that have no recorded preview, and feeds them to the normal worker pool one at a time. It
//! keeps at most [`MAX_INFLIGHT`] jobs queued, so a person opening a file never waits behind a
//! long backlog, and it skips anything already recorded, failed ones included: nothing is
//! retried automatically (docs/spec.md §6).

use super::{class_of_ext, kinds_for, Job, PreviewService};
use crate::locks::LockOrRecover;
use crate::model::Hash;
use crate::repo::Repo;
use crate::store::BlobStore;
use std::collections::{HashSet, VecDeque};
use std::sync::{Arc, Mutex};
use std::time::Duration;

/// Jobs this thread may have in the pool at once (the pool has two workers).
pub const MAX_INFLIGHT: usize = 1;
const FEED_POLL: Duration = Duration::from_millis(500);
const DISCOVER_POLL: Duration = Duration::from_secs(15);

/// What has already been looked at, so each snapshot is read once and each file queued once.
#[derive(Default)]
pub struct Seen {
    snapshots: HashSet<Hash>,
    contents: HashSet<Hash>,
}

/// Previews still missing for the files of snapshots not seen before, newest snapshot first.
/// Takes the repo lock only for one snapshot at a time.
pub fn discover(
    repo: &Mutex<Repo>,
    blobs: &dyn BlobStore,
    svc: &PreviewService,
    seen: &mut Seen,
) -> Vec<Job> {
    let lock = || repo.lock_or_recover();
    let Ok(ids) = lock().all_snapshot_ids() else {
        return Vec::new();
    };
    let mut fresh: Vec<(u64, Hash)> = Vec::new();
    for id in ids.into_iter().filter(|id| !seen.snapshots.contains(id)) {
        if let Ok(info) = lock().snapshot(&id) {
            fresh.push((info.snapshot.timestamp, id));
        }
    }
    fresh.sort_by(|a, b| b.cmp(a));

    let mut jobs = Vec::new();
    for (_, id) in fresh {
        let manifest = {
            let repo = lock();
            match repo.manifest_of(&id) {
                Ok(m) => m,
                // Unreadable now; try again on a later pass rather than give up on it.
                Err(_) => continue,
            }
        };
        let mut complete = true;
        for entry in manifest.entries() {
            if seen.contents.contains(&entry.file_hash) {
                continue;
            }
            let ext = entry
                .path
                .rsplit_once('.')
                .map(|(_, e)| e.to_ascii_lowercase())
                .unwrap_or_default();
            let Some(class) = class_of_ext(svc, &ext) else {
                continue;
            };
            // Data that is not here yet (a partial copy) is not a failure: look again later.
            if entry.chunks.iter().any(|c| !blobs.has(c).unwrap_or(false)) {
                complete = false;
                continue;
            }
            seen.contents.insert(entry.file_hash);
            let missing = {
                let repo = lock();
                kinds_for(class, &ext)
                    .iter()
                    .filter(|k| svc.allows(**k))
                    .any(|k| matches!(repo.preview_get(&entry.file_hash, k.as_str()), Ok(None)))
            };
            if missing {
                jobs.push(Job {
                    content: entry.file_hash,
                    class,
                    ext,
                    chunks: entry.chunks.clone(),
                });
            }
        }
        if complete {
            seen.snapshots.insert(id);
        }
    }
    jobs
}

/// Starts the thread. It runs for the life of the process.
pub fn start(svc: PreviewService, repo: Arc<Mutex<Repo>>, blobs: Arc<dyn BlobStore>) {
    let spawned = std::thread::Builder::new()
        .name("preview-prebuild".into())
        .spawn(move || {
            let mut seen = Seen::default();
            let mut todo: VecDeque<Job> = VecDeque::new();
            let mut epoch = svc.epoch();
            loop {
                if svc.epoch() != epoch {
                    // The cache was cleared: forget what was already built and start over.
                    epoch = svc.epoch();
                    seen = Seen::default();
                    todo.clear();
                }
                if !svc.enabled() {
                    // The cache is off: build nothing ahead. Turning it on bumps the epoch.
                    todo.clear();
                    std::thread::sleep(FEED_POLL);
                    continue;
                }
                todo.extend(discover(&repo, &*blobs, &svc, &mut seen));
                while let Some(job) = todo.pop_front() {
                    while svc.inflight_len() >= MAX_INFLIGHT {
                        std::thread::sleep(FEED_POLL);
                    }
                    // A full queue means people are busy: put it back and wait.
                    if !svc.enqueue(job.clone()) {
                        todo.push_front(job);
                        std::thread::sleep(FEED_POLL);
                    }
                }
                std::thread::sleep(DISCOVER_POLL);
            }
        });
    if let Err(e) = spawned {
        log_warn!("preview", "could not start the preview pre-builder: {e}");
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::model::{Manifest, ManifestEntry};
    use crate::preview::ffmpeg::MediaTools;
    use crate::repo::CommitInfo;
    use crate::repo::{DataDir, MAIN_LINE};
    use crate::store::{ingest_reader, LooseFileStore};
    use std::io::Cursor;
    use std::time::Instant;

    fn png(shade: u8) -> Vec<u8> {
        let img = image::RgbImage::from_pixel(8, 8, image::Rgb([shade, 0, 0]));
        let mut out = Cursor::new(Vec::new());
        img.write_to(&mut out, image::ImageFormat::Png).unwrap();
        out.into_inner()
    }

    struct Env {
        _dir: tempfile::TempDir,
        repo: Arc<Mutex<Repo>>,
        blobs: Arc<dyn BlobStore>,
        svc: PreviewService,
        pid: i64,
    }

    fn env() -> Env {
        let dir = tempfile::tempdir().unwrap();
        let dd = DataDir::init(&dir.path().join("s")).unwrap();
        let mut repo = Repo::open(&dd).unwrap();
        let pid = repo.create_project("art").unwrap();
        let repo = Arc::new(Mutex::new(repo));
        let blobs: Arc<dyn BlobStore> =
            Arc::new(LooseFileStore::new(dd.objects_dir(), dd.tmp_dir()).unwrap());
        let svc = PreviewService::start(
            MediaTools::detect(),
            dd.previews_dir(),
            dd.tmp_dir(),
            blobs.clone(),
            repo.clone(),
        );
        Env {
            _dir: dir,
            repo,
            blobs,
            svc,
            pid,
        }
    }

    fn commit(e: &Env, files: &[(&str, Vec<u8>)]) {
        let entries = files
            .iter()
            .map(|(p, d)| {
                let r = ingest_reader(&*e.blobs, d.as_slice()).unwrap();
                ManifestEntry {
                    path: (*p).into(),
                    size: r.size,
                    executable: false,
                    file_hash: r.file_hash,
                    chunks: r.chunks,
                }
            })
            .collect();
        e.repo
            .lock()
            .unwrap()
            .commit(
                e.pid,
                MAIN_LINE,
                &Manifest::new(entries).unwrap(),
                CommitInfo {
                    author: "t",
                    message: "m",
                },
            )
            .unwrap();
    }

    #[test]
    fn finds_each_missing_image_once_and_skips_everything_else() {
        let e = env();
        let a = png(10);
        commit(
            &e,
            &[
                ("a.png", a.clone()),
                ("copy of a.png", a.clone()),
                ("same.png", a),
                ("notes.txt", b"hello".to_vec()),
                ("data.bin", vec![1, 2, 3]),
            ],
        );
        let mut seen = Seen::default();
        let jobs = discover(&e.repo, &*e.blobs, &e.svc, &mut seen);
        assert_eq!(jobs.len(), 1, "one image content, queued once");
        assert_eq!(jobs[0].ext, "png");
        assert!(
            discover(&e.repo, &*e.blobs, &e.svc, &mut seen).is_empty(),
            "a snapshot is read once"
        );
    }

    #[test]
    fn new_snapshots_are_picked_up_and_recorded_previews_are_not_redone() {
        let e = env();
        let (a, b, c) = (png(10), png(20), png(30));
        commit(&e, &[("a.png", a.clone())]);
        let mut seen = Seen::default();
        assert_eq!(discover(&e.repo, &*e.blobs, &e.svc, &mut seen).len(), 1);

        // b already failed earlier (nothing retries by itself); c is new; a is unchanged.
        e.repo
            .lock()
            .unwrap()
            .preview_set(&crate::model::Hash::of(&b), "thumb256", "failed", None)
            .unwrap();
        e.repo
            .lock()
            .unwrap()
            .preview_set(&crate::model::Hash::of(&b), "thumb1024", "failed", None)
            .unwrap();
        commit(&e, &[("a.png", a), ("b.png", b), ("c.png", c.clone())]);
        let jobs = discover(&e.repo, &*e.blobs, &e.svc, &mut seen);
        assert_eq!(jobs.len(), 1);
        assert_eq!(jobs[0].content, crate::model::Hash::of(&c));
    }

    #[test]
    fn the_thread_builds_thumbnails_without_anyone_asking() {
        let e = env();
        let a = png(40);
        commit(&e, &[("a.png", a.clone())]);
        start(e.svc.clone(), e.repo.clone(), e.blobs.clone());
        let id = crate::model::Hash::of(&a);
        let deadline = Instant::now() + Duration::from_secs(20);
        loop {
            let got = e
                .repo
                .lock()
                .unwrap()
                .preview_get(&id, "thumb1024")
                .unwrap();
            if let Some((status, path)) = got {
                assert_eq!(status, "ok");
                assert!(e.svc.resolve(&path.unwrap()).is_some());
                break;
            }
            assert!(Instant::now() < deadline, "no thumbnail was built");
            std::thread::sleep(Duration::from_millis(100));
        }
    }
}
