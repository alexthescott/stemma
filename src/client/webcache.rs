//! What a computer with no store keeps of the node's answers, so its web UI is quick and still
//! shows what was already seen when no node answers.
//!
//! Only listings and small previews are kept, and only those named in [`classify`]: anything else
//! (account data, original files, playback copies) always goes to the node. Everything here can be
//! fetched again, so it lives in the system's cache folder and may vanish at any time.
//!
//! ```text
//! <cache>/web/<account>/urls/<hash of path and query>.json   what that address last answered
//! <cache>/web/<account>/bodies/ab/cdef...                    the bytes
//! <cache>/web/<account>/tmp/                                 bodies still arriving
//! ```
//!
//! An account is one person on one node. Every name on disk is a hash, so nothing from a URL
//! becomes part of a path, and a preview reached from two versions is stored once.

use super::creds;
use serde::{Deserialize, Serialize};
use std::fs::{self, File};
use std::io::{Read, Write};
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicU32, AtomicU64, Ordering};
use std::time::{Duration, SystemTime};

/// How much all accounts together may keep.
pub const BUDGET: u64 = 512 * 1024 * 1024;
/// A body larger than this is passed on but not kept.
const MAX_BODY: u64 = 64 * 1024 * 1024;
/// Writes between looks at the budget (one look also happens at startup).
const SWEEP_EVERY: u32 = 200;
/// A temp file this old was left by a server that stopped mid-write.
const STALE_TMP: Duration = Duration::from_secs(3600);
/// The previews worth keeping. Playback copies are large and only worth having for a file you open.
const PREVIEW_KINDS: [&str; 3] = ["thumb256", "thumb1024", "waveform"];

/// How an address may be kept.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Class {
    /// Has a content ETag: asked about every time, and the bytes reused when the node says unchanged.
    Validated,
    /// No ETag: always fetched fresh, and the last answer is only used when no node answers.
    LastReceived,
    /// Always goes to the node.
    Never,
}

fn query_param<'a>(query: Option<&'a str>, name: &str) -> Option<&'a str> {
    query?.split('&').find_map(|p| match p.split_once('=') {
        Some((k, v)) if k == name => Some(v),
        None if p == name => Some(""),
        _ => None,
    })
}

/// Decides how a request may be kept. A list of what is allowed, so a new endpoint is never kept
/// until someone adds it here.
pub fn classify(is_get: bool, has_range: bool, path: &str, query: Option<&str>) -> Class {
    if !is_get || has_range {
        return Class::Never;
    }
    let parts: Vec<&str> = path.trim_start_matches('/').split('/').collect();
    match parts.as_slice() {
        ["api", "projects"] | ["api", "projects", _] | ["api", "projects", _, "log"] => {
            Class::LastReceived
        }
        // The account's settings and the sync overview: kept so an offline page still opens as it was.
        ["api", "me", "prefs"] | ["api", "sync", "overview"] => Class::LastReceived,
        ["api", "projects", _, "tree" | "cover"] | ["api", "users" | "people", _, "avatar"] => {
            Class::Validated
        }
        ["api", "projects", _, "preview"]
            if query_param(query, "retry").is_none()
                && query_param(query, "kind").is_some_and(|k| PREVIEW_KINDS.contains(&k)) =>
        {
            Class::Validated
        }
        _ => Class::Never,
    }
}

/// What is remembered about one address.
#[derive(Serialize, Deserialize, Clone, Debug, PartialEq, Eq)]
pub struct Entry {
    pub etag: Option<String>,
    pub content_type: Option<String>,
    pub cache_control: Option<String>,
    body: String,
}

/// A kept answer, with its bytes already open so eviction cannot take them away.
pub struct Hit {
    pub entry: Entry,
    pub file: File,
    pub size: u64,
}

fn hash_hex(parts: &[&str]) -> String {
    let mut h = blake3::Hasher::new();
    for p in parts {
        h.update(p.as_bytes());
        h.update(&[0]);
    }
    h.finalize().to_hex().to_string()
}

fn modified(meta: &fs::Metadata) -> SystemTime {
    meta.modified().unwrap_or(SystemTime::UNIX_EPOCH)
}

fn children(dir: &Path) -> impl Iterator<Item = fs::DirEntry> {
    fs::read_dir(dir).into_iter().flatten().flatten()
}

pub struct Store {
    root: PathBuf,
    writes: AtomicU32,
    tmp_seq: AtomicU64,
    budget: u64,
    /// When each address was last forgotten, by its entry file: a write that began before then
    /// is not kept (see [`Writer::publish`]). Held while an entry is saved or removed.
    forgotten: std::sync::Mutex<std::collections::HashMap<PathBuf, u64>>,
    /// Orders writes and forgets.
    clock: AtomicU64,
}

impl Store {
    /// A store under `cache`, the folder from [`creds::cache_dir`]. Nothing is created until
    /// something is written.
    pub fn new(cache: &Path) -> Self {
        Self::with_budget(cache, BUDGET)
    }

    fn with_budget(cache: &Path, budget: u64) -> Self {
        Self {
            root: cache.join("web"),
            writes: AtomicU32::new(0),
            tmp_seq: AtomicU64::new(0),
            budget,
            forgotten: std::sync::Mutex::default(),
            clock: AtomicU64::new(0),
        }
    }

    fn account(&self, server: &str, user: &str) -> PathBuf {
        self.root.join(&hash_hex(&[server, user])[..32])
    }

    fn entry_path(account: &Path, url: &str) -> PathBuf {
        account
            .join("urls")
            .join(format!("{}.json", hash_hex(&[url])))
    }

    fn body_path(account: &Path, body: &str) -> Option<PathBuf> {
        let valid = body.len() == 64 && body.bytes().all(|b| b.is_ascii_hexdigit());
        valid.then(|| account.join("bodies").join(&body[..2]).join(&body[2..]))
    }

    /// What this address last answered, if it is still here. Counts as a use, for eviction.
    pub fn lookup(&self, server: &str, user: &str, url: &str) -> Option<Hit> {
        let account = self.account(server, user);
        let text = fs::read_to_string(Self::entry_path(&account, url)).ok()?;
        let entry: Entry = serde_json::from_str(&text).ok()?;
        let path = Self::body_path(&account, &entry.body)?;
        let file = File::open(&path).ok()?;
        let size = file.metadata().ok()?.len();
        // Opened separately because setting a time needs write access on Windows.
        if let Ok(f) = fs::OpenOptions::new().write(true).open(&path) {
            let _ = f.set_modified(SystemTime::now());
        }
        Some(Hit { entry, file, size })
    }

    /// Drops an address the node no longer gives this person. Its bytes go at the next sweep, or
    /// stay if another address still uses them.
    pub fn forget(&self, server: &str, user: &str, url: &str) {
        let path = Self::entry_path(&self.account(server, user), url);
        let mut forgotten = self.forgotten.lock().unwrap_or_else(|e| e.into_inner());
        // A refusal is rare; a long-running page still shouldn't grow this without end.
        if forgotten.len() > 1000 {
            forgotten.clear();
        }
        forgotten.insert(path.clone(), self.clock.fetch_add(1, Ordering::SeqCst));
        let _ = fs::remove_file(path);
    }

    /// Starts keeping an answer. `None` when the cache cannot be written, which only means this
    /// answer is not kept.
    pub fn writer(&self, key: Key<'_>, meta: Meta) -> Option<Writer<'_>> {
        let account = self.account(key.server, key.user);
        let tmp_dir = account.join("tmp");
        creds::create_private_dir(&tmp_dir).ok()?;
        let tmp = self.fresh_tmp(&tmp_dir);
        let file = creds::private_file(&tmp).ok()?;
        // Keyed by the content when it has an identity, so two addresses share one copy.
        let body = match meta.etag.as_deref() {
            Some(etag) => hash_hex(&[etag]),
            None => hash_hex(&[key.url]),
        };
        Some(Writer {
            store: self,
            account,
            url: key.url.to_owned(),
            tmp,
            file,
            written: 0,
            began: self.clock.fetch_add(1, Ordering::SeqCst),
            entry: Entry {
                etag: meta.etag,
                content_type: meta.content_type,
                cache_control: meta.cache_control,
                body,
            },
        })
    }

    fn fresh_tmp(&self, dir: &Path) -> PathBuf {
        let n = self.tmp_seq.fetch_add(1, Ordering::Relaxed);
        dir.join(format!("{}-{n}", std::process::id()))
    }

    fn save_entry(&self, account: &Path, url: &str, entry: &Entry) -> Option<()> {
        let tmp_dir = account.join("tmp");
        let path = Self::entry_path(account, url);
        creds::create_private_dir(path.parent()?).ok()?;
        let tmp = self.fresh_tmp(&tmp_dir);
        let mut file = creds::private_file(&tmp).ok()?;
        let written = file
            .write_all(serde_json::to_string(entry).ok()?.as_bytes())
            .and_then(|()| file.sync_all())
            .and_then(|()| fs::rename(&tmp, &path));
        if written.is_err() {
            let _ = fs::remove_file(&tmp);
            return None;
        }
        Some(())
    }

    fn wrote_one(&self) {
        if self.writes.fetch_add(1, Ordering::Relaxed) % SWEEP_EVERY == SWEEP_EVERY - 1 {
            self.sweep();
        }
    }

    /// Evicts the least recently used bodies until the cache fits, then clears what that orphaned.
    pub fn sweep(&self) {
        let mut bodies = Vec::new();
        let mut total = 0u64;
        for account in children(&self.root) {
            for tmp in children(&account.path().join("tmp")) {
                let old = tmp
                    .metadata()
                    .ok()
                    .is_some_and(|m| modified(&m).elapsed().is_ok_and(|age| age > STALE_TMP));
                if old {
                    let _ = fs::remove_file(tmp.path());
                }
            }
            for shard in children(&account.path().join("bodies")) {
                for body in children(&shard.path()) {
                    if let Ok(m) = body.metadata() {
                        total += m.len();
                        bodies.push((modified(&m), m.len(), body.path()));
                    }
                }
            }
        }
        if total > self.budget {
            bodies.sort_by_key(|(at, _, _)| *at);
            for (_, size, path) in bodies {
                if total <= self.budget {
                    break;
                }
                if fs::remove_file(path).is_ok() {
                    total -= size;
                }
            }
        }
        for account in children(&self.root) {
            for url in children(&account.path().join("urls")) {
                let orphaned = fs::read_to_string(url.path())
                    .ok()
                    .and_then(|t| serde_json::from_str::<Entry>(&t).ok())
                    .and_then(|e| Self::body_path(&account.path(), &e.body))
                    .is_none_or(|p| !p.exists());
                if orphaned {
                    let _ = fs::remove_file(url.path());
                }
            }
        }
    }

    /// Removes everything kept for one account, when this computer signs out of that node.
    pub fn purge(&self, server: &str, user: &str) {
        let _ = fs::remove_dir_all(self.account(server, user));
    }
}

/// Whose answer this is, and to which address.
#[derive(Clone, Copy)]
pub struct Key<'a> {
    pub server: &'a str,
    pub user: &'a str,
    pub url: &'a str,
}

/// The headers worth keeping with an answer.
#[derive(Default)]
pub struct Meta {
    pub etag: Option<String>,
    pub content_type: Option<String>,
    pub cache_control: Option<String>,
}

/// An answer on its way to the cache. Only [`Writer::finish`] makes it visible; dropped before
/// that (the node stopped, the browser left), nothing of it remains.
pub struct Writer<'a> {
    store: &'a Store,
    account: PathBuf,
    url: String,
    tmp: PathBuf,
    file: File,
    written: u64,
    entry: Entry,
    /// When the write began (on the store's clock).
    began: u64,
}

impl Writer<'_> {
    /// Adds bytes. `false` means this answer will not be kept and the writer can be dropped.
    pub fn write(&mut self, bytes: &[u8]) -> bool {
        self.written += bytes.len() as u64;
        self.written <= MAX_BODY && self.file.write_all(bytes).is_ok()
    }

    /// Publishes the answer if it arrived whole: `expected` is the length the node announced.
    pub fn finish(self, expected: Option<u64>) {
        if expected.is_some_and(|n| n != self.written) || self.publish().is_none() {
            return;
        }
        self.store.wrote_one();
    }

    fn publish(&self) -> Option<()> {
        self.file.sync_all().ok()?;
        let path = Store::body_path(&self.account, &self.entry.body)?;
        creds::create_private_dir(path.parent()?).ok()?;
        fs::rename(&self.tmp, &path).ok()?;
        // The node refused this address while the answer was still arriving (a project deleted,
        // access taken away): what arrived before that must not come back as a kept answer.
        let forgotten = self
            .store
            .forgotten
            .lock()
            .unwrap_or_else(|e| e.into_inner());
        let entry = Store::entry_path(&self.account, &self.url);
        if forgotten.get(&entry).is_some_and(|&at| at > self.began) {
            return None;
        }
        self.store.save_entry(&self.account, &self.url, &self.entry)
    }
}

impl Drop for Writer<'_> {
    fn drop(&mut self) {
        // Already renamed away when the answer was published; then this does nothing.
        let _ = fs::remove_file(&self.tmp);
    }
}

/// Reads a kept answer whole, for a response that is not streamed.
pub fn read_all(hit: &mut Hit) -> Option<Vec<u8>> {
    let mut out = Vec::with_capacity(usize::try_from(hit.size).unwrap_or(0));
    hit.file.read_to_end(&mut out).ok()?;
    Some(out)
}

#[cfg(test)]
mod tests {
    use super::*;

    const SRV: &str = "https://node.example";

    fn key<'a>(user: &'a str, url: &'a str) -> Key<'a> {
        Key {
            server: SRV,
            user,
            url,
        }
    }

    fn meta(etag: Option<&str>) -> Meta {
        Meta {
            etag: etag.map(str::to_owned),
            content_type: Some("image/webp".into()),
            cache_control: None,
        }
    }

    fn put(s: &Store, k: Key<'_>, etag: Option<&str>, bytes: &[u8]) {
        let mut w = s.writer(k, meta(etag)).unwrap();
        assert!(w.write(bytes));
        w.finish(None);
    }

    fn got(s: &Store, k: Key<'_>) -> Option<Vec<u8>> {
        read_all(&mut s.lookup(k.server, k.user, k.url)?)
    }

    /// An answer still arriving when the node refused the address (the project was deleted) is
    /// not kept: offline, the page would otherwise show what the node no longer gives.
    #[test]
    fn a_refusal_wins_over_an_answer_still_being_kept() {
        let d = tempfile::tempdir().unwrap();
        let s = Store::new(d.path());
        let url = "/api/projects/gone/log?line=main";
        let mut w = s.writer(key("ann", url), meta(None)).unwrap();
        assert!(w.write(b"{\"snapshots\":[]}"));
        s.forget(SRV, "ann", url);
        w.finish(None);
        assert_eq!(got(&s, key("ann", url)), None);
        // A new answer after the refusal is kept as usual.
        put(&s, key("ann", url), None, b"{\"snapshots\":[1]}");
        assert_eq!(
            got(&s, key("ann", url)).as_deref(),
            Some(&b"{\"snapshots\":[1]}"[..])
        );
    }

    #[test]
    fn only_listings_and_small_previews_are_kept() {
        use Class::{LastReceived, Never, Validated};
        fn c(p: &str, q: Option<&str>) -> Class {
            classify(true, false, p, q)
        }
        assert_eq!(c("/api/projects", None), LastReceived);
        assert_eq!(c("/api/projects/song", None), LastReceived);
        assert_eq!(c("/api/projects/song/log", Some("line=main")), LastReceived);
        assert_eq!(c("/api/projects/song/tree", Some("ref=main")), Validated);
        assert_eq!(c("/api/projects/song/cover", Some("v=3")), Validated);
        assert_eq!(c("/api/users/7/avatar", None), Validated);
        assert_eq!(c("/api/people/vera/avatar", None), Validated);
        for kind in PREVIEW_KINDS {
            let q = format!("ref=main&path=a.wav&kind={kind}");
            assert_eq!(c("/api/projects/song/preview", Some(&q)), Validated);
        }
        // Account data, original files, playback copies, and anything not named.
        for p in [
            "/api/me",
            "/api/status",
            "/api/projects/song/file",
            "/api/projects/song/zip",
            "/api/projects/song/uploads",
            "/api/local/overview",
        ] {
            assert_eq!(c(p, Some("ref=main&path=a.wav")), Never, "{p}");
        }
        assert_eq!(c("/api/me/prefs", None), LastReceived);
        assert_eq!(c("/api/sync/overview", None), LastReceived);
        let preview = "/api/projects/song/preview";
        assert_eq!(c(preview, Some("ref=main&path=a&kind=audio")), Never);
        assert_eq!(c(preview, Some("ref=main&path=a")), Never);
        // A retry changes state on the node, so it must reach it as asked.
        assert_eq!(c(preview, Some("path=a&kind=waveform&retry=1")), Never);
        assert_eq!(c(preview, Some("path=a&kind=waveform&retry")), Never);
    }

    #[test]
    fn range_requests_and_changes_are_never_kept() {
        let tree = "/api/projects/song/tree";
        assert_eq!(classify(true, true, tree, None), Class::Never);
        assert_eq!(classify(false, false, tree, None), Class::Never);
        assert_eq!(classify(false, false, "/api/projects", None), Class::Never);
    }

    #[test]
    fn an_answer_comes_back_with_its_headers() {
        let d = tempfile::tempdir().unwrap();
        let s = Store::new(d.path());
        put(&s, key("ann", "/u"), Some("\"e1\""), b"thumb");
        let hit = s.lookup(SRV, "ann", "/u").unwrap();
        assert_eq!(hit.entry.etag.as_deref(), Some("\"e1\""));
        assert_eq!(hit.entry.content_type.as_deref(), Some("image/webp"));
        assert_eq!(hit.size, 5);
        assert_eq!(got(&s, key("ann", "/u")).unwrap(), b"thumb");
    }

    #[test]
    fn accounts_never_see_each_others_answers() {
        let d = tempfile::tempdir().unwrap();
        let s = Store::new(d.path());
        put(&s, key("ann", "/u"), None, b"ann's");
        assert!(s.lookup(SRV, "bob", "/u").is_none());
        assert!(s.lookup("https://other.example", "ann", "/u").is_none());
    }

    #[test]
    fn the_same_content_from_two_addresses_is_stored_once() {
        let d = tempfile::tempdir().unwrap();
        let s = Store::new(d.path());
        put(&s, key("ann", "/a"), Some("\"same\""), b"bytes");
        put(&s, key("ann", "/b"), Some("\"same\""), b"bytes");
        assert_eq!(got(&s, key("ann", "/a")).unwrap(), b"bytes");
        assert_eq!(got(&s, key("ann", "/b")).unwrap(), b"bytes");
        let account = s.account(SRV, "ann");
        let bodies: usize = children(&account.join("bodies"))
            .map(|shard| children(&shard.path()).count())
            .sum();
        assert_eq!(bodies, 1);
    }

    #[test]
    fn an_interrupted_answer_leaves_nothing_behind() {
        let d = tempfile::tempdir().unwrap();
        let s = Store::new(d.path());
        {
            let mut w = s.writer(key("ann", "/u"), meta(Some("\"e\""))).unwrap();
            assert!(w.write(b"half of it"));
        }
        assert!(s.lookup(SRV, "ann", "/u").is_none());
        let account = s.account(SRV, "ann");
        assert_eq!(children(&account.join("tmp")).count(), 0);
    }

    #[test]
    fn an_answer_shorter_than_announced_is_not_kept() {
        let d = tempfile::tempdir().unwrap();
        let s = Store::new(d.path());
        let mut w = s.writer(key("ann", "/u"), meta(Some("\"e\""))).unwrap();
        assert!(w.write(b"short"));
        w.finish(Some(100));
        assert!(s.lookup(SRV, "ann", "/u").is_none());
    }

    #[test]
    fn a_new_answer_replaces_the_last_one() {
        let d = tempfile::tempdir().unwrap();
        let s = Store::new(d.path());
        put(&s, key("ann", "/log"), None, b"old");
        put(&s, key("ann", "/log"), None, b"newer");
        assert_eq!(got(&s, key("ann", "/log")).unwrap(), b"newer");
    }

    #[test]
    fn forgetting_an_address_hides_it() {
        let d = tempfile::tempdir().unwrap();
        let s = Store::new(d.path());
        put(&s, key("ann", "/u"), None, b"x");
        s.forget(SRV, "ann", "/u");
        assert!(s.lookup(SRV, "ann", "/u").is_none());
    }

    #[test]
    fn eviction_goes_oldest_first_and_stays_within_budget() {
        let d = tempfile::tempdir().unwrap();
        let s = Store::with_budget(d.path(), 250);
        for (url, age) in [("/old", 300u64), ("/mid", 200), ("/new", 100)] {
            put(&s, key("ann", url), None, &[0u8; 100]);
            let hit = s.lookup(SRV, "ann", url).unwrap();
            let body = Store::body_path(&s.account(SRV, "ann"), &hit.entry.body).unwrap();
            fs::OpenOptions::new()
                .write(true)
                .open(body)
                .unwrap()
                .set_modified(SystemTime::now() - Duration::from_secs(age))
                .unwrap();
        }
        s.sweep();
        assert!(s.lookup(SRV, "ann", "/old").is_none());
        assert!(s.lookup(SRV, "ann", "/mid").is_some());
        assert!(s.lookup(SRV, "ann", "/new").is_some());
        // The address of an evicted body is cleared too.
        let urls = children(&s.account(SRV, "ann").join("urls")).count();
        assert_eq!(urls, 2);
    }

    #[test]
    fn a_use_keeps_an_answer_from_being_evicted() {
        let d = tempfile::tempdir().unwrap();
        let s = Store::with_budget(d.path(), 150);
        for url in ["/a", "/b"] {
            put(&s, key("ann", url), None, &[0u8; 100]);
            let hit = s.lookup(SRV, "ann", url).unwrap();
            let body = Store::body_path(&s.account(SRV, "ann"), &hit.entry.body).unwrap();
            fs::OpenOptions::new()
                .write(true)
                .open(body)
                .unwrap()
                .set_modified(SystemTime::now() - Duration::from_secs(1000))
                .unwrap();
        }
        assert!(s.lookup(SRV, "ann", "/a").is_some());
        s.sweep();
        assert!(s.lookup(SRV, "ann", "/b").is_none());
        assert!(s.lookup(SRV, "ann", "/a").is_some());
    }

    #[test]
    fn purging_clears_only_that_account() {
        let d = tempfile::tempdir().unwrap();
        let s = Store::new(d.path());
        put(&s, key("ann", "/u"), None, b"a");
        put(&s, key("bob", "/u"), None, b"b");
        s.purge(SRV, "ann");
        assert!(s.lookup(SRV, "ann", "/u").is_none());
        assert_eq!(got(&s, key("bob", "/u")).unwrap(), b"b");
    }

    #[cfg(unix)]
    #[test]
    fn kept_answers_are_readable_only_by_their_owner() {
        use std::os::unix::fs::PermissionsExt;
        let d = tempfile::tempdir().unwrap();
        let s = Store::new(d.path());
        put(&s, key("ann", "/u"), None, b"x");
        let hit = s.lookup(SRV, "ann", "/u").unwrap();
        assert_eq!(
            hit.file.metadata().unwrap().permissions().mode() & 0o777,
            0o600
        );
        let account = s.account(SRV, "ann");
        let mode = fs::metadata(account).unwrap().permissions().mode();
        assert_eq!(mode & 0o777, 0o700);
    }
}
