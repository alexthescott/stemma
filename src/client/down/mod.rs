//! `stemma sync --down`. Safety rules (docs/decisions/2026-11-30-client-down-sync-safety.md):
//! * Only onto a clean folder; any local edit, new or missing file leaves it alone.
//! * Divergence changes nothing on either side.
//! * Every needed file is fetched and verified before the first real file is touched.
//! * Files arrive by rename or no-clobber hard link; nothing outside the previous synced version
//!   is deleted, and nothing is removed recursively.
//! * A journal in the config directory (never the folder) lets a rerun finish the job; a file
//!   neither old nor new stops the run and is never overwritten.

use super::error::ClientError;
use serde::{Deserialize, Serialize};
use std::fmt;
use std::io::Read;

mod applying;
mod folders;
mod localfiles;
mod mirror;
mod pulling;
mod swaps;
mod transfer;
pub use applying::*;
pub use folders::*;
pub use localfiles::*;
pub use mirror::*;
pub use pulling::*;
pub(in crate::client) use swaps::*;
pub(in crate::client) use transfer::*;

/// Every temporary download ends with this.
pub(in crate::client) const PART_SUFFIX: &str = ".stemma-part.tmp";

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct Entry {
    pub path: String,
    pub size: u64,
    pub hash: String,
    pub executable: bool,
}

/// Where file bytes come from (the server, or a fake in tests).
pub trait Source {
    fn open(&self, snapshot: &str, entry: &Entry) -> Result<Box<dyn Read + Send>, String>;

    /// The file from byte `offset` on, or `None` if this source cannot do that.
    fn open_from(
        &self,
        _snapshot: &str,
        _entry: &Entry,
        _offset: u64,
    ) -> Result<Option<Box<dyn Read + Send>>, String> {
        Ok(None)
    }

    /// Puts the file at `tmp` (which this removes first) as a copy-on-write clone of the server's
    /// own, when the server is on this computer and keeps one. `false`: download it. The caller
    /// checks the result like any download.
    fn clone_into(&self, _snapshot: &str, _entry: &Entry, _tmp: &std::path::Path) -> bool {
        false
    }
}

#[derive(Debug)]
pub enum DownError {
    /// The folder or the situation is not safe to change; nothing (further) was touched.
    Refused(String),
    /// Something went wrong (network, disk); safe to run again.
    Failed(String),
    /// Test hook: stopped on purpose to simulate a crash.
    Interrupted,
}

impl fmt::Display for DownError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            DownError::Refused(m) | DownError::Failed(m) => f.write_str(m),
            DownError::Interrupted => f.write_str("interrupted"),
        }
    }
}

/// Refusals stay refusals; anything else is a local failure that is safe to retry.
impl From<DownError> for ClientError {
    fn from(e: DownError) -> Self {
        match e {
            DownError::Refused(m) => ClientError::Refused(m),
            DownError::Failed(m) => ClientError::Local(m),
            DownError::Interrupted => ClientError::Local(e.to_string()),
        }
    }
}

pub(in crate::client) fn failed(what: &str, e: impl fmt::Display) -> DownError {
    DownError::Failed(format!("{what}: {e}"))
}

#[derive(Default)]
pub struct ApplyOptions {
    /// Stop (as if the process died) after this many files were changed. Tests only.
    pub stop_after: Option<usize>,
    pub progress: Option<std::sync::Arc<super::progress::Progress>>,
}

impl ApplyOptions {
    /// Counts what it does into `progress`.
    pub fn reporting_to(progress: &std::sync::Arc<super::progress::Progress>) -> Self {
        Self {
            progress: Some(std::sync::Arc::clone(progress)),
            ..Self::default()
        }
    }
}

/// Stops after [`ApplyOptions::stop_after`] changes, the way tests simulate a crash part-way.
pub(in crate::client) struct Changes {
    stop_after: Option<usize>,
    made: usize,
}

impl Changes {
    pub(in crate::client) fn new(opts: &ApplyOptions) -> Self {
        Changes {
            stop_after: opts.stop_after,
            made: 0,
        }
    }

    pub(in crate::client) fn count(&mut self) -> Result<(), DownError> {
        self.made += 1;
        if self.stop_after == Some(self.made) {
            return Err(DownError::Interrupted);
        }
        Ok(())
    }
}

#[derive(Debug, Default, PartialEq, Eq)]
pub struct Applied {
    pub written: usize,
    /// Of those written, copied from a moved or renamed file instead of downloaded.
    pub moved: usize,
    pub removed: usize,
    pub bytes: u64,
    /// Empty folders made and removed.
    pub folders_made: usize,
    pub folders_removed: usize,
}

#[cfg(test)]
mod tests {
    use super::super::testkit::*;
    use super::*;

    use super::super::progress::Progress;

    use std::collections::BTreeMap;

    use std::fs::{self};
    use std::io::Read;
    use std::path::{Path, PathBuf};

    use std::io::Cursor;

    #[cfg(unix)]
    #[test]
    fn nothing_is_written_through_a_symlinked_folder() {
        let outside = tempfile::tempdir().unwrap();
        let root = tempfile::tempdir().unwrap();
        std::os::unix::fs::symlink(outside.path(), root.path().join("Samples")).unwrap();
        let err = write_path(root.path(), "Samples/kick.wav").unwrap_err();
        assert!(matches!(err, DownError::Refused(_)), "{err}");
        // Deeper down too, and a real folder or one not made yet is fine.
        assert!(write_path(root.path(), "Samples/a/b.wav").is_err());
        fs::create_dir(root.path().join("real")).unwrap();
        assert!(write_path(root.path(), "real/kick.wav").is_ok());
        assert!(write_path(root.path(), "later/kick.wav").is_ok());
        // The file's own name being a link is a different matter: only the link gets replaced.
        std::os::unix::fs::symlink("nowhere", root.path().join("loop.wav")).unwrap();
        assert!(write_path(root.path(), "loop.wav").is_ok());
    }

    fn run(
        root: &Path,
        base: &[Entry],
        target: &[Entry],
        src: &Fake,
        resuming: bool,
        opts: &ApplyOptions,
    ) -> Result<Applied, DownError> {
        apply(
            root,
            &local_of(root),
            Transition {
                base,
                target,
                target_snapshot: "snap",
                resuming,
            },
            src,
            opts,
            &mut || Ok(()),
        )
    }

    /// Old version: a, b, sub/c.   New version: a edited, b gone, sub/c gone, d new, sub2/e new.
    fn scenario() -> (tempfile::TempDir, Vec<Entry>, Vec<Entry>, Fake) {
        let d = tempfile::tempdir().unwrap();
        write(d.path(), "a.txt", b"a-old");
        write(d.path(), "b.txt", b"b-old");
        write(d.path(), "sub/c.txt", b"c-old");
        let base = vec![
            entry("a.txt", b"a-old"),
            entry("b.txt", b"b-old"),
            entry("sub/c.txt", b"c-old"),
        ];
        let target = vec![
            entry("a.txt", b"a-new!"),
            entry("d.txt", b"d-new"),
            entry("sub2/e.txt", b"e-new"),
        ];
        let src = fake(&[b"a-new!", b"d-new", b"e-new"]);
        (d, base, target, src)
    }

    fn expected_new() -> BTreeMap<String, Vec<u8>> {
        [
            ("a.txt", b"a-new!".to_vec()),
            ("d.txt", b"d-new".to_vec()),
            ("sub2/e.txt", b"e-new".to_vec()),
        ]
        .into_iter()
        .map(|(k, v)| (k.to_owned(), v))
        .collect()
    }

    /// Serves files whole, or fails `broken` files after `cut` bytes, and can carry on from a byte.
    struct Flaky {
        blobs: BTreeMap<String, Vec<u8>>,
        broken: std::sync::Mutex<Vec<String>>,
        cut: usize,
        ranged: bool,
        opened: std::sync::Mutex<Vec<(String, u64)>>,
    }

    /// Gives `cut` bytes, then a dropped connection.
    struct CutOff(Cursor<Vec<u8>>);
    impl Read for CutOff {
        fn read(&mut self, buf: &mut [u8]) -> std::io::Result<usize> {
            match self.0.read(buf)? {
                0 => Err(std::io::Error::other("timed out")),
                n => Ok(n),
            }
        }
    }

    impl Flaky {
        fn new(files: &[&[u8]], cut: usize, ranged: bool) -> Self {
            Self {
                blobs: files.iter().map(|f| (hash(f), f.to_vec())).collect(),
                broken: std::sync::Mutex::new(Vec::new()),
                cut,
                ranged,
                opened: std::sync::Mutex::new(Vec::new()),
            }
        }
        fn serve(&self, e: &Entry, offset: u64) -> Result<Box<dyn Read + Send>, String> {
            self.opened.lock().unwrap().push((e.path.clone(), offset));
            let data = self.blobs[&e.hash][usize::try_from(offset).unwrap()..].to_vec();
            if self.broken.lock().unwrap().contains(&e.path) {
                return Ok(Box::new(CutOff(Cursor::new(data[..self.cut].to_vec()))));
            }
            Ok(Box::new(Cursor::new(data)))
        }
        fn opened(&self) -> Vec<(String, u64)> {
            self.opened.lock().unwrap().clone()
        }
    }

    impl Source for Flaky {
        fn open(&self, _s: &str, e: &Entry) -> Result<Box<dyn Read + Send>, String> {
            self.serve(e, 0)
        }
        fn open_from(
            &self,
            _s: &str,
            e: &Entry,
            offset: u64,
        ) -> Result<Option<Box<dyn Read + Send>>, String> {
            if self.ranged {
                self.serve(e, offset).map(Some)
            } else {
                Ok(None)
            }
        }
    }

    /// A node on this computer that lends clones: `lend` is what it puts at `tmp` (the right
    /// bytes, or wrong ones), and it can also be downloaded from.
    struct Lender {
        data: Vec<u8>,
        lend: Vec<u8>,
        downloads: std::sync::atomic::AtomicUsize,
    }

    impl Source for Lender {
        fn open(&self, _s: &str, _e: &Entry) -> Result<Box<dyn Read + Send>, String> {
            self.downloads
                .fetch_add(1, std::sync::atomic::Ordering::Relaxed);
            Ok(Box::new(Cursor::new(self.data.clone())))
        }
        fn clone_into(&self, _s: &str, _e: &Entry, tmp: &Path) -> bool {
            std::fs::write(tmp, &self.lend).unwrap();
            true
        }
    }

    #[test]
    fn a_lent_clone_is_used_only_when_it_checks_out() {
        let data = vec![5u8; 4096];
        let e = entry("take.wav", &data);
        for (lend, want_got, want_downloads) in [
            (data.clone(), Got::Cloned, 0),
            (vec![6u8; 4096], Got::Downloaded, 1),
            (vec![5u8; 100], Got::Downloaded, 1),
        ] {
            let d = tempfile::tempdir().unwrap();
            let src = Lender {
                data: data.clone(),
                lend,
                downloads: std::sync::atomic::AtomicUsize::new(0),
            };
            let tmp = temp_of(d.path(), &e);
            let got = fetcher(&src, None).fetch_one(&e, &tmp, None).unwrap();
            assert_eq!(got, want_got);
            assert_eq!(
                src.downloads.load(std::sync::atomic::Ordering::Relaxed),
                want_downloads
            );
            assert_eq!(std::fs::read(&tmp).unwrap(), data, "always the right bytes");
        }
    }

    fn fetcher<'a>(src: &'a dyn Source, progress: Option<&'a Progress>) -> Fetcher<'a> {
        Fetcher {
            src,
            snapshot: "s",
            progress,
        }
    }

    fn temp_of(root: &Path, e: &Entry) -> PathBuf {
        temp_path(&root.join(&e.path), e)
    }

    #[test]
    fn a_pull_copies_a_moved_file_from_where_it_was() {
        let d = tempfile::tempdir().unwrap();
        let data = vec![4u8; 2048];
        write(d.path(), "kick.wav", &data);
        let base = vec![entry("kick.wav", &data)];
        let target = vec![entry("drums/kick.wav", &data)];
        let src = fake(&[&data]);
        let progress = std::sync::Arc::new(Progress::default());
        let opts = ApplyOptions::reporting_to(&progress);
        let done = run(d.path(), &base, &target, &src, false, &opts).unwrap();
        assert_eq!(src.served(), 0);
        assert_eq!((done.written, done.moved, done.removed), (1, 1, 1));
        assert_eq!(
            every_file(d.path()).keys().collect::<Vec<_>>(),
            ["drums/kick.wav"]
        );
        // Counted as bytes already here, so no download speed is made up from it.
        let v = progress.view();
        assert_eq!(
            (v.bytes_done, v.bytes_resumed, v.files_done),
            (2048, 2048, 1)
        );
    }

    /// A temporary file can share its bytes with a file in the folder (a moved file, linked while
    /// a run was cut off). Carrying on a download in it must never write into that file.
    #[cfg(unix)]
    #[test]
    fn a_download_never_writes_into_a_temporary_file_that_shares_its_bytes() {
        let d = tempfile::tempdir().unwrap();
        let data = vec![6u8; 1000];
        let e = entry("new.wav", &data);
        write(d.path(), "mine.wav", b"my own take, shorter");
        let tmp = temp_of(d.path(), &e);
        fs::hard_link(d.path().join("mine.wav"), &tmp).unwrap();
        let src = Flaky::new(&[&data], 0, true);
        fetcher(&src, None).fetch_one(&e, &tmp, None).unwrap();
        assert_eq!(fs::read(&tmp).unwrap(), data);
        assert_eq!(
            fs::read(d.path().join("mine.wav")).unwrap(),
            b"my own take, shorter"
        );
        assert_eq!(
            src.opened(),
            vec![("new.wav".to_owned(), 0)],
            "started over"
        );
    }

    #[test]
    fn a_partly_downloaded_file_carries_on_from_where_it_stopped() {
        let d = tempfile::tempdir().unwrap();
        let data = vec![7u8; 1000];
        let e = entry("big.wav", &data);
        let src = Flaky::new(&[&data], 300, true);
        src.broken.lock().unwrap().push("big.wav".into());
        let tmp = temp_of(d.path(), &e);
        assert!(fetcher(&src, None).fetch_one(&e, &tmp, None).is_err());
        let kept = fs::metadata(&tmp).expect("what arrived is kept").len();
        assert!(kept > 0 && kept < 1000, "{kept}");

        src.broken.lock().unwrap().clear();
        let progress = Progress::default();
        fetcher(&src, Some(&progress))
            .fetch_one(&e, &tmp, None)
            .unwrap();
        assert_eq!(fs::read(&tmp).unwrap(), data);
        assert_eq!(
            src.opened().last().unwrap().1,
            kept,
            "carried on, not restarted"
        );
        let v = progress.view();
        assert_eq!((v.bytes_done, v.bytes_resumed), (1000, kept));
    }

    #[test]
    fn a_server_that_cannot_send_part_of_a_file_sends_it_whole() {
        let d = tempfile::tempdir().unwrap();
        let data = vec![9u8; 500];
        let e = entry("a.wav", &data);
        let tmp = temp_of(d.path(), &e);
        fs::write(&tmp, &data[..200]).unwrap();
        let src = Flaky::new(&[&data], 0, false);
        let progress = Progress::default();
        fetcher(&src, Some(&progress))
            .fetch_one(&e, &tmp, None)
            .unwrap();
        assert_eq!(fs::read(&tmp).unwrap(), data);
        assert_eq!(progress.view().bytes_done, 500);
    }

    #[test]
    fn bad_bytes_left_by_an_earlier_run_are_thrown_away_and_fetched_again() {
        let d = tempfile::tempdir().unwrap();
        let data = vec![5u8; 800];
        let e = entry("a.wav", &data);
        let tmp = temp_of(d.path(), &e);
        fs::write(&tmp, vec![1u8; 300]).unwrap();
        let src = Flaky::new(&[&data], 0, true);
        fetcher(&src, None).fetch_one(&e, &tmp, None).unwrap();
        assert_eq!(fs::read(&tmp).unwrap(), data);
        assert_eq!(
            src.opened(),
            vec![("a.wav".to_owned(), 300), ("a.wav".to_owned(), 0)]
        );
    }

    #[test]
    fn a_timeout_keeps_every_finished_file_for_the_next_run() {
        let d = tempfile::tempdir().unwrap();
        let (one, two): (&[u8], &[u8]) = (b"the first file", b"the second file");
        let target = vec![entry("a.wav", one), entry("b.wav", two)];
        let src = Flaky::new(&[one, two], 3, true);
        src.broken.lock().unwrap().push("b.wav".into());
        let run = |src: &Flaky| {
            apply(
                d.path(),
                &BTreeMap::new(),
                Transition {
                    base: &[],
                    target: &target,
                    target_snapshot: "s",
                    resuming: false,
                },
                src,
                &ApplyOptions::default(),
                &mut || Ok(()),
            )
        };
        assert!(run(&src).is_err());
        assert!(!d.path().join("a.wav").exists(), "nothing real was touched");
        assert!(
            temp_of(d.path(), &target[0]).exists(),
            "the finished one is kept"
        );

        src.broken.lock().unwrap().clear();
        let before = src.opened().len();
        run(&src).unwrap();
        assert_eq!(fs::read(d.path().join("a.wav")).unwrap(), one);
        assert_eq!(fs::read(d.path().join("b.wav")).unwrap(), two);
        let again = src.opened();
        assert!(
            again[before..].iter().all(|(p, _)| p == "b.wav"),
            "the finished file was not fetched again: {again:?}"
        );
    }

    #[test]
    fn temporary_downloads_nothing_will_use_are_cleared_and_other_files_are_not() {
        let d = tempfile::tempdir().unwrap();
        let e = entry("sub/a.wav", b"x");
        fs::create_dir_all(d.path().join("sub")).unwrap();
        let wanted = temp_of(d.path(), &e);
        let stale = d.path().join("sub/abcdef01-0123456789ab.stemma-part.tmp");
        let mine = d.path().join("sub/my-notes.stemma-part.tmp");
        for f in [&wanted, &stale, &mine] {
            fs::write(f, b"x").unwrap();
        }
        clear_stale_parts(d.path(), &parts_for(d.path(), [&e].into_iter()));
        assert!(wanted.exists());
        assert!(!stale.exists());
        assert!(mine.exists(), "a name we did not make is left alone");
    }

    #[test]
    fn fast_forwards_a_clean_folder_and_tidies_empty_directories() {
        let (d, base, target, src) = scenario();
        let r = run(
            d.path(),
            &base,
            &target,
            &src,
            false,
            &ApplyOptions::default(),
        )
        .unwrap();
        assert_eq!((r.written, r.removed), (3, 2));
        assert_eq!(every_file(d.path()), expected_new());
        assert!(!d.path().join("sub").exists(), "emptied folder is removed");
        assert!(every_file(d.path())
            .keys()
            .all(|k| !k.contains("stemma-part")));
    }

    #[test]
    fn progress_counts_every_file_and_byte_that_is_fetched() {
        let (d, base, target, src) = scenario();
        let progress = std::sync::Arc::new(Progress::default());
        let opts = ApplyOptions::reporting_to(&progress);
        run(d.path(), &base, &target, &src, false, &opts).unwrap();
        let v = progress.view();
        // Three files are fetched: a.txt (6 bytes), d.txt (5) and sub2/e.txt (5).
        assert_eq!((v.files_total, v.files_done), (3, 3));
        assert_eq!((v.bytes_total, v.bytes_done), (16, 16));
    }

    #[test]
    fn a_failed_download_is_not_counted_twice_when_it_is_retried() {
        let (d, base, target, mut src) = scenario();
        // The first copy of a.txt is corrupt on every attempt, so the run fails; what each
        // attempt counted must have been taken back, never left over the file's size.
        src.corrupt.push(hash(b"a-new!"));
        let progress = std::sync::Arc::new(Progress::default());
        let opts = ApplyOptions::reporting_to(&progress);
        assert!(run(d.path(), &base, &target, &src, false, &opts).is_err());
        let v = progress.view();
        assert!(v.bytes_done <= v.bytes_total, "{v:?}");
    }

    #[test]
    fn a_folder_with_local_changes_is_left_completely_alone() {
        for change in ["edit", "add", "delete"] {
            let (d, base, target, src) = scenario();
            match change {
                "edit" => write(d.path(), "b.txt", b"my edit"),
                "add" => write(d.path(), "mine.wav", b"unsynced take"),
                _ => fs::remove_file(d.path().join("a.txt")).unwrap(),
            }
            let before = every_file(d.path());
            let e = run(
                d.path(),
                &base,
                &target,
                &src,
                false,
                &ApplyOptions::default(),
            )
            .unwrap_err();
            assert!(matches!(e, DownError::Refused(_)), "{change}: {e}");
            assert!(e.to_string().contains("stemma sync"), "{e}");
            assert_eq!(every_file(d.path()), before, "{change}: folder untouched");
        }
    }

    #[test]
    fn something_unseen_where_a_new_file_goes_is_never_overwritten() {
        let (d, base, target, src) = scenario();
        // An empty folder is invisible to the scan (only files are recorded), so only a look at
        // the disk notices it is in the way of the new d.txt.
        fs::create_dir(d.path().join("d.txt")).unwrap();
        let e = run(
            d.path(),
            &base,
            &target,
            &src,
            false,
            &ApplyOptions::default(),
        )
        .unwrap_err();
        assert!(matches!(e, DownError::Refused(_)), "{e}");
        assert!(e.to_string().contains("d.txt"), "{e}");
        assert_eq!(
            fs::read(d.path().join("a.txt")).unwrap(),
            b"a-old",
            "nothing changed"
        );
    }

    #[test]
    fn a_corrupt_download_changes_nothing() {
        let (d, base, target, mut src) = scenario();
        src.corrupt.push(hash(b"d-new"));
        let before = every_file(d.path());
        let e = run(
            d.path(),
            &base,
            &target,
            &src,
            false,
            &ApplyOptions::default(),
        )
        .unwrap_err();
        assert!(matches!(e, DownError::Failed(_)), "{e}");
        assert!(e.to_string().contains("did not match"), "{e}");
        let real = |t: BTreeMap<String, Vec<u8>>| -> BTreeMap<String, Vec<u8>> {
            t.into_iter()
                .filter(|(k, _)| !k.ends_with(PART_SUFFIX))
                .collect()
        };
        assert_eq!(real(every_file(d.path())), before, "no real file changed");
        // Bad bytes are not kept to carry on from. (A finished, checked file before it may be.)
        for (name, bytes) in every_file(d.path()) {
            if name.ends_with(PART_SUFFIX) {
                assert!(
                    target.iter().any(|e| e.hash == hash(&bytes)),
                    "{name} holds bytes that do not match any wanted file"
                );
            }
        }
    }

    #[test]
    fn a_crash_midway_is_finished_by_running_again() {
        for stop in 1..=4 {
            let (d, base, target, src) = scenario();
            let r = run(
                d.path(),
                &base,
                &target,
                &src,
                false,
                &ApplyOptions {
                    stop_after: Some(stop),
                    ..Default::default()
                },
            );
            assert!(matches!(r, Err(DownError::Interrupted)), "stop {stop}");
            // Whatever state it died in, every file is old or new, never torn.
            for (p, data) in every_file(d.path()) {
                if p.contains("stemma-part") {
                    continue;
                }
                let ok = [
                    &b"a-old"[..],
                    b"a-new!",
                    b"b-old",
                    b"c-old",
                    b"d-new",
                    b"e-new",
                ]
                .contains(&data.as_slice());
                assert!(ok, "stop {stop}: {p} is torn: {data:?}");
            }
            // Without the journal's say-so a half-applied folder is not "clean"...
            let e = run(
                d.path(),
                &base,
                &target,
                &src,
                false,
                &ApplyOptions::default(),
            )
            .unwrap_err();
            assert!(matches!(e, DownError::Refused(_)), "stop {stop}: {e}");
            // ...but resuming finishes the same job.
            let r = run(
                d.path(),
                &base,
                &target,
                &src,
                true,
                &ApplyOptions::default(),
            )
            .unwrap();
            assert!(r.written + r.removed <= 5);
            assert_eq!(every_file(d.path()), expected_new(), "stop {stop}");
        }
    }

    #[test]
    fn a_local_edit_during_the_apply_is_never_overwritten() {
        let (d, base, target, src) = scenario();
        let root = d.path().to_path_buf();
        // The person edits b.txt after the downloads are verified but before they are applied.
        // a.txt (earlier in order) is replaced; deleting b.txt is then refused.
        let r = apply(
            &root,
            &local_of(&root),
            Transition {
                base: &base,
                target: &target,
                target_snapshot: "snap",
                resuming: false,
            },
            &src,
            &ApplyOptions::default(),
            &mut || {
                fs::write(root.join("b.txt"), b"edited while syncing").unwrap();
                Ok(())
            },
        );
        let e = r.unwrap_err();
        assert!(matches!(e, DownError::Refused(_)), "{e}");
        assert!(e.to_string().contains("b.txt"), "{e}");
        assert_eq!(
            fs::read(root.join("b.txt")).unwrap(),
            b"edited while syncing"
        );
        assert_eq!(
            fs::read(root.join("sub/c.txt")).unwrap(),
            b"c-old",
            "stopped there"
        );
        // Running again (resuming) still refuses and still keeps the edit.
        let e = run(&root, &base, &target, &src, true, &ApplyOptions::default()).unwrap_err();
        assert!(matches!(e, DownError::Refused(_)), "{e}");
        assert_eq!(
            fs::read(root.join("b.txt")).unwrap(),
            b"edited while syncing"
        );
    }

    #[test]
    fn a_file_replaced_during_the_apply_is_never_overwritten() {
        let (d, base, target, src) = scenario();
        let root = d.path().to_path_buf();
        let e = apply(
            &root,
            &local_of(&root),
            Transition {
                base: &base,
                target: &target,
                target_snapshot: "snap",
                resuming: false,
            },
            &src,
            &ApplyOptions::default(),
            &mut || {
                fs::write(root.join("a.txt"), b"my newer a").unwrap();
                Ok(())
            },
        )
        .unwrap_err();
        assert!(matches!(e, DownError::Refused(_)), "{e}");
        assert_eq!(fs::read(root.join("a.txt")).unwrap(), b"my newer a");
        assert_eq!(fs::read(root.join("b.txt")).unwrap(), b"b-old");
    }

    #[test]
    fn a_file_that_appears_where_a_new_one_goes_during_the_apply_is_never_overwritten() {
        let (d, base, target, src) = scenario();
        let root = d.path().to_path_buf();
        let e = apply(
            &root,
            &local_of(&root),
            Transition {
                base: &base,
                target: &target,
                target_snapshot: "snap",
                resuming: false,
            },
            &src,
            &ApplyOptions::default(),
            &mut || {
                fs::write(root.join("d.txt"), b"mine, made just now").unwrap();
                Ok(())
            },
        )
        .unwrap_err();
        assert!(matches!(e, DownError::Refused(_)), "{e}");
        assert!(e.to_string().contains("d.txt"), "{e}");
        assert_eq!(
            fs::read(root.join("d.txt")).unwrap(),
            b"mine, made just now"
        );
        assert_eq!(
            fs::read(root.join("b.txt")).unwrap(),
            b"b-old",
            "nothing is removed after a refusal"
        );
    }

    #[test]
    fn a_first_download_into_an_empty_folder_works_and_empty_means_empty() {
        let d = tempfile::tempdir().unwrap();
        let target = vec![entry("x/y.txt", b"hi"), entry("z.txt", b"yo")];
        let src = fake(&[b"hi", b"yo"]);
        let r = run(
            d.path(),
            &[],
            &target,
            &src,
            false,
            &ApplyOptions::default(),
        )
        .unwrap();
        assert_eq!(r.written, 2);
        // A non-empty folder that was never synced is not clean.
        let d2 = tempfile::tempdir().unwrap();
        write(d2.path(), "mine.txt", b"mine");
        let e = run(
            d2.path(),
            &[],
            &target,
            &src,
            false,
            &ApplyOptions::default(),
        )
        .unwrap_err();
        assert!(matches!(e, DownError::Refused(_)));
    }

    #[test]
    fn executable_bit_is_restored() {
        #[cfg(unix)]
        {
            use std::os::unix::fs::PermissionsExt;
            let d = tempfile::tempdir().unwrap();
            let mut e = entry("run.sh", b"#!/bin/sh");
            e.executable = true;
            let src = fake(&[b"#!/bin/sh"]);
            run(d.path(), &[], &[e], &src, false, &ApplyOptions::default()).unwrap();
            let mode = fs::metadata(d.path().join("run.sh"))
                .unwrap()
                .permissions()
                .mode();
            assert_eq!(mode & 0o111, 0o111);
        }
    }

    #[test]
    fn leftover_temp_files_are_invisible_to_a_sync_scan() {
        let d = tempfile::tempdir().unwrap();
        let e = entry("a.txt", b"x");
        let tmp = temp_path(&d.path().join("a.txt"), &e);
        fs::write(&tmp, b"partial").unwrap();
        assert!(local_of(d.path()).is_empty());
    }
}

#[cfg(test)]
mod mirror_tests {
    use super::super::testkit::*;
    use super::*;

    use std::collections::BTreeMap;

    use std::fs::{self};

    use std::path::Path;

    /// The server's version: a.txt, dir/b.txt, c.txt.
    fn target() -> Vec<Entry> {
        vec![
            entry("a.txt", b"A"),
            entry("c.txt", b"C"),
            entry("dir/b.txt", b"B"),
        ]
    }

    fn run(
        root: &Path,
        synced: &BTreeMap<String, String>,
        src: &Fake,
        opts: &ApplyOptions,
    ) -> Result<(MirrorPlan, Mirrored), DownError> {
        let local = local_of(root);
        let plan = plan_mirror(&local, synced, &target());
        let trash = root.join(TRASH_DIR).join("t1");
        let done = mirror_apply(root, &local, &plan, "snap", src, &trash, opts)?;
        Ok((plan, done))
    }

    #[test]
    fn a_hard_pull_copies_a_moved_file_instead_of_downloading_it() {
        let d = tempfile::tempdir().unwrap();
        let root = d.path();
        write(root, "a.txt", b"A");
        write(root, "c.txt", b"C");
        write(root, "b-old-name.txt", b"B"); // dir/b.txt, under its old name
        let synced: BTreeMap<String, String> = local_of(root);
        let src = fake(&[b"A", b"B", b"C"]);
        let (_, done) = run(root, &synced, &src, &ApplyOptions::default()).unwrap();
        assert_eq!(src.served(), 0);
        assert_eq!((done.written, done.moved, done.trashed), (1, 1, 1));
        assert_eq!(tree(root)["dir/b.txt"], b"B");
        assert_eq!(
            trashed(root)["b-old-name.txt"],
            b"B",
            "the old name still goes to the trash"
        );
    }

    #[test]
    fn a_hard_pull_makes_the_folder_identical_and_trashes_what_it_replaces() {
        let d = tempfile::tempdir().unwrap();
        let root = d.path();
        write(root, "a.txt", b"A"); // already right
        write(root, "c.txt", b"C-edited locally"); // differs
        write(root, "extra/new.wav", b"never synced"); // not on the server
        write(root, "old.txt", b"was synced once"); // not on the server
                                                    // b.txt is missing locally.
        let synced: BTreeMap<String, String> = [
            ("a.txt".to_owned(), hash(b"A")),
            ("c.txt".to_owned(), hash(b"C")),
            ("old.txt".to_owned(), hash(b"was synced once")),
        ]
        .into();

        let (plan, done) = run(
            root,
            &synced,
            &fake(&[b"A", b"B", b"C"]),
            &ApplyOptions::default(),
        )
        .unwrap();
        assert_eq!(plan.new_files.len(), 1);
        assert_eq!(plan.overwrites.len(), 1);
        assert_eq!(plan.extras, ["extra/new.wav", "old.txt"]);
        // The edited file and the never-synced file are flagged; the once-synced one is not.
        assert_eq!(plan.unsynced, ["c.txt", "extra/new.wav"]);
        assert_eq!((done.written, done.trashed), (2, 3));

        let expect: BTreeMap<String, Vec<u8>> = [
            ("a.txt", b"A".to_vec()),
            ("c.txt", b"C".to_vec()),
            ("dir/b.txt", b"B".to_vec()),
        ]
        .into_iter()
        .map(|(k, v)| (k.to_owned(), v))
        .collect();
        assert_eq!(
            tree(root),
            expect,
            "the folder now matches the version exactly"
        );
        // Nothing was deleted: every replaced or removed file is in the trash, byte for byte.
        let trash = trashed(root);
        assert_eq!(trash["c.txt"], b"C-edited locally");
        assert_eq!(trash["extra/new.wav"], b"never synced");
        assert_eq!(trash["old.txt"], b"was synced once");
        assert!(!root.join("extra").exists(), "the emptied folder is pruned");
        // The trash is invisible to the next scan, so it is never synced or re-trashed.
        assert!(local_of(root).keys().all(|k| !k.starts_with(TRASH_DIR)));
        let again = plan_mirror(&local_of(root), &BTreeMap::new(), &target());
        assert!(again.is_empty());
    }

    #[test]
    fn a_corrupt_download_changes_nothing() {
        let d = tempfile::tempdir().unwrap();
        let root = d.path();
        write(root, "c.txt", b"mine");
        write(root, "extra.txt", b"mine too");
        let mut src = fake(&[b"A", b"B", b"C"]);
        src.corrupt.push(hash(b"B"));
        let before = tree(root);
        let r = run(root, &BTreeMap::new(), &src, &ApplyOptions::default());
        assert!(matches!(r, Err(DownError::Failed(_))));
        let real: BTreeMap<_, _> = tree(root)
            .into_iter()
            .filter(|(k, _)| !k.ends_with(PART_SUFFIX))
            .collect();
        assert_eq!(real, before, "nothing touched");
        assert!(!root.join(TRASH_DIR).exists());
        // The corrupt file's bytes are not kept; the good one fetched before it is, for next time.
        let good = hash(b"B");
        assert!(
            tree(root)
                .iter()
                .filter(|(k, _)| k.ends_with(PART_SUFFIX))
                .all(|(_, b)| hash(b) != good && !b.is_empty()),
            "a temp file holds the corrupt download"
        );
    }

    #[test]
    fn a_file_edited_after_the_scan_is_left_alone() {
        let d = tempfile::tempdir().unwrap();
        let root = d.path();
        write(root, "extra.txt", b"as scanned");
        write(root, "c.txt", b"as scanned too");
        let local = local_of(root);
        let plan = plan_mirror(&local, &BTreeMap::new(), &target());
        // Edited between the scan and the apply.
        write(root, "extra.txt", b"edited just now");
        let r = mirror_apply(
            root,
            &local,
            &plan,
            "snap",
            &fake(&[b"A", b"B", b"C"]),
            &root.join(TRASH_DIR).join("t1"),
            &ApplyOptions::default(),
        );
        assert!(matches!(r, Err(DownError::Refused(_))), "{r:?}");
        assert_eq!(
            fs::read(root.join("extra.txt")).unwrap(),
            b"edited just now"
        );
    }

    #[test]
    fn an_interrupted_hard_pull_finishes_when_run_again() {
        let d = tempfile::tempdir().unwrap();
        let root = d.path();
        write(root, "c.txt", b"mine");
        write(root, "extra.txt", b"extra");
        let src = fake(&[b"A", b"B", b"C"]);
        let r = run(
            root,
            &BTreeMap::new(),
            &src,
            &ApplyOptions {
                stop_after: Some(2),
                ..Default::default()
            },
        );
        assert!(matches!(r, Err(DownError::Interrupted)));
        // Run again from whatever state it was left in.
        run(root, &BTreeMap::new(), &src, &ApplyOptions::default()).unwrap();
        let t = tree(root);
        assert_eq!(t.len(), 3);
        assert_eq!(t["c.txt"], b"C");
        let trash = trashed(root);
        assert_eq!(trash["c.txt"], b"mine");
        assert_eq!(trash["extra.txt"], b"extra");
    }

    #[test]
    fn utc_stamp_formats_known_instants() {
        assert_eq!(utc_stamp(0), "19700101-000000");
        assert_eq!(utc_stamp(951_782_400 + 3_661), "20000229-010101");
        assert_eq!(utc_stamp(1_762_128_000), "20251103-000000");
        assert_eq!(utc_stamp(1_762_129_000), "20251103-001640");
    }
}
