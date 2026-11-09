//! Pushing a project's lines to a paired node.
//!
//! Push is pull turned around, with the same rules. The receiver:
//!
//! * accepts it only for a project it has granted this peer **push** access to;
//! * hashes every object before storing it, and checks manifests like a pull does;
//! * records versions and lines only in [`accept_finish`], after every object is stored, so an
//!   interrupted push changes no rows and a rerun skips what is already there;
//! * files the pushed lines as mirrors named `<line>@<sender>`. It never moves, merges or
//!   overwrites a line of its own: the people at the receiving node merge, in the usual dialog.
//!
//! The sender never needs to be reachable from the receiver, which is the point: a laptop behind a
//! router can push to a Mac Mini.

use super::pull::{check_peer_manifest, MAX_CHUNK_BYTES, MAX_MANIFEST_BYTES, MAX_SNAPSHOT_BYTES};
use crate::model::{Hash, Manifest, Snapshot};
use crate::repo::{ProjectId, Repo};
use crate::store::BlobStore;
use serde::{Deserialize, Serialize};
use std::collections::{HashMap, HashSet};

/// Ids per `have` request (a hex id is 64 bytes; the request body is capped at 1 MiB).
pub const HAVE_BATCH: usize = 5000;
const MAX_FINISH_SNAPSHOTS: usize = 200_000;
const MAX_FINISH_LINES: usize = 1000;
const ATTEMPTS: u32 = 3;
const PUSH_THREADS: usize = 4;

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum ObjectKind {
    Snapshot,
    Manifest,
    Chunk,
}

impl ObjectKind {
    pub fn as_str(self) -> &'static str {
        match self {
            Self::Snapshot => "snapshot",
            Self::Manifest => "manifest",
            Self::Chunk => "chunk",
        }
    }

    pub fn parse(s: &str) -> Option<Self> {
        match s {
            "snapshot" => Some(Self::Snapshot),
            "manifest" => Some(Self::Manifest),
            "chunk" => Some(Self::Chunk),
            _ => None,
        }
    }

    /// The most bytes an object of this kind may have.
    pub fn max_bytes(self) -> u64 {
        match self {
            Self::Snapshot => MAX_SNAPSHOT_BYTES,
            Self::Manifest => MAX_MANIFEST_BYTES,
            Self::Chunk => MAX_CHUNK_BYTES,
        }
    }
}

// ---- wire types ----

#[derive(Debug, Default, Serialize, Deserialize)]
pub struct HaveRequest {
    #[serde(default)]
    pub snapshots: Vec<String>,
    #[serde(default)]
    pub chunks: Vec<String>,
}

/// What the receiver lacks, and how much it can still take.
#[derive(Debug, Default, Serialize, Deserialize, PartialEq, Eq)]
pub struct HaveReply {
    pub snapshots: Vec<String>,
    pub chunks: Vec<String>,
    /// Bytes the receiver can still accept (`None`: no limit applies).
    pub room: Option<u64>,
}

#[derive(Debug, Serialize, Deserialize)]
pub struct FinishLine {
    pub name: String,
    pub head: String,
}

#[derive(Debug, Serialize, Deserialize)]
pub struct FinishSig {
    pub snapshot: String,
    pub signer: String,
    pub sig: String,
}

#[derive(Debug, Default, Serialize, Deserialize)]
pub struct FinishBody {
    pub snapshots: Vec<String>,
    pub lines: Vec<FinishLine>,
    #[serde(default)]
    pub signatures: Vec<FinishSig>,
}

#[derive(Debug, Default, Serialize, Deserialize, PartialEq, Eq)]
pub struct FinishReply {
    pub snapshots: usize,
    /// The mirror lines now on the receiver, e.g. `feature@alex`.
    pub lines: Vec<String>,
}

fn parse_hash(s: &str) -> Result<Hash, String> {
    s.parse().map_err(|_| format!("{s:?} is not an object id"))
}

// ---- receiver ----

/// The ids in a `have` request: `(snapshots, chunks)`.
pub fn parse_have(req: &HaveRequest) -> Result<(Vec<Hash>, Vec<Hash>), String> {
    if req.snapshots.len() > HAVE_BATCH || req.chunks.len() > HAVE_BATCH {
        return Err("too many ids in one request".into());
    }
    let parse = |ids: &[String]| {
        ids.iter()
            .map(|s| parse_hash(s))
            .collect::<Result<Vec<_>, _>>()
    };
    Ok((parse(&req.snapshots)?, parse(&req.chunks)?))
}

pub fn snapshots_missing(repo: &Repo, ids: &[Hash]) -> Result<Vec<Hash>, String> {
    let mut missing = Vec::new();
    for id in ids {
        if !repo.has_snapshot(id).map_err(|e| e.to_string())? {
            missing.push(*id);
        }
    }
    Ok(missing)
}

/// Checks the disk for every id, so a server runs this without holding the database.
pub fn chunks_missing(blobs: &dyn BlobStore, ids: &[Hash]) -> Result<Vec<Hash>, String> {
    let mut missing = Vec::new();
    for id in ids {
        if !blobs.has(id).map_err(|e| e.to_string())? {
            missing.push(*id);
        }
    }
    Ok(missing)
}

/// Which of these snapshots and chunks the receiver lacks.
#[cfg(test)]
pub fn receive_have(
    repo: &Repo,
    blobs: &dyn BlobStore,
    req: &HaveRequest,
) -> Result<(Vec<Hash>, Vec<Hash>), String> {
    let (snapshots, chunks) = parse_have(req)?;
    Ok((
        snapshots_missing(repo, &snapshots)?,
        chunks_missing(blobs, &chunks)?,
    ))
}

/// Checks an uploaded object against its id and its kind. Nothing is stored here.
pub fn check_object(kind: ObjectKind, id: &Hash, bytes: &[u8]) -> Result<(), String> {
    if bytes.len() as u64 > kind.max_bytes() {
        return Err(format!("that {} is larger than allowed", kind.as_str()));
    }
    if Hash::of(bytes) != *id {
        return Err("the object's contents do not match its id; it was not stored".into());
    }
    match kind {
        ObjectKind::Snapshot => {
            Snapshot::decode(bytes).map_err(|e| format!("not a version: {e}"))?;
        }
        ObjectKind::Manifest => {
            let m = Manifest::decode(bytes).map_err(|e| format!("not a manifest: {e}"))?;
            check_peer_manifest(&m)?;
        }
        ObjectKind::Chunk => {}
    }
    Ok(())
}

/// Records a finished push: verifies that everything the versions refer to is stored and that
/// every signature holds, then (and only then) adds the versions and the mirror lines.
#[cfg(test)]
pub fn accept_finish(
    repo: &mut Repo,
    pid: ProjectId,
    peer_name: &str,
    peer_pubkey: &str,
    body: &FinishBody,
) -> Result<FinishReply, String> {
    let new = snapshots_to_record(repo, body)?;
    let uploaded = load_uploaded(repo.blobs(), &new)?;
    record_finish(repo, pid, peer_name, peer_pubkey, body, uploaded)
}

/// The versions in a finished push this node does not have yet.
pub fn snapshots_to_record(repo: &Repo, body: &FinishBody) -> Result<Vec<Hash>, String> {
    if body.snapshots.len() > MAX_FINISH_SNAPSHOTS || body.lines.len() > MAX_FINISH_LINES {
        return Err("that push is larger than this node accepts at once".into());
    }
    let ids = body
        .snapshots
        .iter()
        .map(|s| parse_hash(s))
        .collect::<Result<Vec<_>, _>>()?;
    snapshots_missing(repo, &ids)
}

/// Reads and checks what was uploaded for these versions: each version, its file list and every
/// piece the list names. This can touch a million files, so a server runs it without holding the
/// database, which every other request needs.
pub fn load_uploaded(
    blobs: &dyn BlobStore,
    new: &[Hash],
) -> Result<HashMap<Hash, Snapshot>, String> {
    let mut snaps = HashMap::with_capacity(new.len());
    for id in new {
        let bytes = blobs
            .get(id)
            .map_err(|_| format!("version {id} was not uploaded"))?;
        if Hash::of(&bytes) != *id {
            return Err(format!("version {id} is damaged"));
        }
        snaps.insert(*id, Snapshot::decode(&bytes).map_err(|x| x.to_string())?);
    }
    let mut manifests_ok: HashSet<Hash> = HashSet::new();
    for (id, snap) in &snaps {
        if !manifests_ok.insert(snap.manifest_id) {
            continue;
        }
        let bytes = blobs
            .get(&snap.manifest_id)
            .map_err(|_| format!("the file list of version {id} was not uploaded"))?;
        if Hash::of(&bytes) != snap.manifest_id {
            return Err(format!("the file list of version {id} is damaged"));
        }
        let m = Manifest::decode(&bytes).map_err(|x| x.to_string())?;
        check_peer_manifest(&m)?;
        for entry in m.entries() {
            for c in &entry.chunks {
                if !blobs.has(c).map_err(|x| x.to_string())? {
                    return Err(format!(
                        "a piece of {:?} (version {id}) was not uploaded; push again",
                        entry.path
                    ));
                }
            }
        }
    }
    Ok(snaps)
}

/// Checks the history, signatures and line names of a push whose objects are all in place, then
/// records it. Nothing is recorded unless every check passes.
pub fn record_finish(
    repo: &mut Repo,
    pid: ProjectId,
    peer_name: &str,
    peer_pubkey: &str,
    body: &FinishBody,
    snaps: HashMap<Hash, Snapshot>,
) -> Result<FinishReply, String> {
    let e = |x: crate::repo::RepoError| x.to_string();
    for (id, snap) in &snaps {
        for parent in &snap.parents {
            if !snaps.contains_key(parent) && !repo.has_snapshot(parent).map_err(e)? {
                return Err(format!(
                    "version {id} comes after a version ({parent}) that was not sent"
                ));
            }
        }
    }
    let mut sigs: Vec<(Hash, String, String)> = Vec::new();
    for s in &body.signatures {
        let id = parse_hash(&s.snapshot)?;
        if !snaps.contains_key(&id) && !repo.has_snapshot(&id).map_err(e)? {
            continue;
        }
        super::identity::verify_snapshot(&s.signer, &id.to_hex(), &s.sig).map_err(|_| {
            format!("a signature on version {id} does not verify; nothing was recorded")
        })?;
        sigs.push((id, s.signer.clone(), s.sig.clone()));
    }
    let mut lines: Vec<(String, String, Hash)> = Vec::new();
    for l in &body.lines {
        // Line names come from the sender and end up in the database and on terminals.
        if l.name.is_empty() || l.name.len() > 200 || l.name.chars().any(char::is_control) {
            return Err("the push has a line with an unusable name; nothing was recorded".into());
        }
        let head = parse_hash(&l.head)?;
        if !snaps.contains_key(&head) && !repo.has_snapshot(&head).map_err(e)? {
            return Err(format!(
                "line {:?} points at a version that was not sent",
                l.name
            ));
        }
        lines.push((format!("{}@{peer_name}", l.name), l.name.clone(), head));
    }
    // Every check passed. Only now does the database learn about any of it.
    let items: Vec<(Hash, Snapshot)> = snaps.into_iter().collect();
    repo.import_snapshots(pid, &items).map_err(e)?;
    repo.import_signatures(&sigs).map_err(e)?;
    let mut reply = FinishReply {
        snapshots: items.len(),
        lines: Vec::new(),
    };
    for (mirror, remote, head) in lines {
        repo.set_mirror_line(pid, &mirror, &remote, peer_pubkey, &head)
            .map_err(e)?;
        reply.lines.push(mirror);
    }
    Ok(reply)
}

// ---- sender ----

/// The receiving node, over HTTP in real use or in memory in tests.
pub trait Sink: Sync {
    fn have(&self, uid: &str, req: &HaveRequest) -> Result<HaveReply, String>;
    fn put(&self, uid: &str, kind: ObjectKind, id: &Hash, bytes: &[u8]) -> Result<(), String>;
    fn finish(&self, uid: &str, body: &FinishBody) -> Result<FinishReply, String>;
}

/// What a push would send, worked out without sending any object.
#[derive(Debug, Default, PartialEq, Eq, Serialize)]
pub struct PushPlan {
    /// `(line, head)` being pushed.
    pub lines: Vec<(String, String)>,
    /// Versions the receiver lacks (also the order they are listed to `finish`).
    pub snapshots: Vec<String>,
    /// File lists to upload (those of the versions above).
    pub manifests: usize,
    pub chunks: usize,
    /// About how many bytes the chunks add up to.
    pub est_bytes: u64,
    /// How much the receiver says it can take.
    pub room: Option<u64>,
    #[serde(skip)]
    missing_snapshots: Vec<Hash>,
    #[serde(skip)]
    missing_chunks: Vec<Hash>,
}

#[derive(Debug, Default, PartialEq, Eq, Serialize)]
pub struct PushReport {
    pub snapshots: usize,
    pub chunks: usize,
    pub bytes: u64,
    /// Mirror lines the receiver now has.
    pub lines: Vec<String>,
}

/// This node's own lines to push: those named, or every line with a head.
fn pick_lines(
    repo: &Repo,
    pid: ProjectId,
    wanted: &[String],
) -> Result<Vec<(String, Hash)>, String> {
    let own = repo.local_refs(pid).map_err(|e| e.to_string())?;
    if wanted.is_empty() {
        let all: Vec<_> = own.into_iter().filter_map(|(n, h)| Some((n, h?))).collect();
        if all.is_empty() {
            return Err("this project has no versions to push yet".into());
        }
        return Ok(all);
    }
    wanted
        .iter()
        .map(|w| match own.iter().find(|(n, _)| n == w) {
            Some((n, Some(h))) => Ok((n.clone(), *h)),
            Some((_, None)) => Err(format!("line {w:?} has no versions yet")),
            None => Err(format!(
                "no line named {w:?} of your own (copies from other nodes can't be pushed on)"
            )),
        })
        .collect()
}

/// Every version reachable from `heads`.
fn ancestry(repo: &Repo, heads: &[Hash]) -> Result<Vec<Hash>, String> {
    let mut seen: HashSet<Hash> = HashSet::new();
    let mut stack: Vec<Hash> = heads.to_vec();
    let mut out = Vec::new();
    while let Some(id) = stack.pop() {
        if !seen.insert(id) {
            continue;
        }
        stack.extend(
            repo.snapshot(&id)
                .map_err(|e| e.to_string())?
                .snapshot
                .parents,
        );
        out.push(id);
    }
    out.sort();
    Ok(out)
}

/// Asks the receiver what it lacks. Sends no object.
pub fn plan_push(
    repo: &Repo,
    sink: &dyn Sink,
    uid: &str,
    pid: ProjectId,
    wanted_lines: &[String],
) -> Result<PushPlan, String> {
    let picked = pick_lines(repo, pid, wanted_lines)?;
    let heads: Vec<Hash> = picked.iter().map(|(_, h)| *h).collect();
    let all = ancestry(repo, &heads)?;
    let mut missing: Vec<Hash> = Vec::new();
    let mut room = None;
    for batch in all.chunks(HAVE_BATCH) {
        let r = sink.have(
            uid,
            &HaveRequest {
                snapshots: batch.iter().map(|h| h.to_hex()).collect(),
                chunks: Vec::new(),
            },
        )?;
        room = r.room;
        for s in r.snapshots {
            missing.push(parse_hash(&s)?);
        }
    }
    missing.sort();
    // Chunks of the versions being sent, with a size estimate per chunk.
    let mut manifests: HashSet<Hash> = HashSet::new();
    let mut estimate: HashMap<Hash, u64> = HashMap::new();
    for id in &missing {
        let info = repo.snapshot(id).map_err(|e| e.to_string())?;
        if !manifests.insert(info.snapshot.manifest_id) {
            continue;
        }
        let m = repo.manifest_of(id).map_err(|e| e.to_string())?;
        for entry in m.entries() {
            let per_chunk = entry.size / (entry.chunks.len().max(1) as u64);
            for c in &entry.chunks {
                estimate.entry(*c).or_insert(per_chunk);
            }
        }
    }
    let candidates: Vec<Hash> = {
        let mut v: Vec<Hash> = estimate.keys().copied().collect();
        v.sort();
        v
    };
    let mut missing_chunks: Vec<Hash> = Vec::new();
    for batch in candidates.chunks(HAVE_BATCH) {
        let r = sink.have(
            uid,
            &HaveRequest {
                snapshots: Vec::new(),
                chunks: batch.iter().map(|h| h.to_hex()).collect(),
            },
        )?;
        room = r.room.or(room);
        for c in r.chunks {
            missing_chunks.push(parse_hash(&c)?);
        }
    }
    let est_bytes = missing_chunks
        .iter()
        .map(|c| estimate.get(c).copied().unwrap_or(0))
        .sum();
    Ok(PushPlan {
        lines: picked
            .iter()
            .map(|(n, h)| (n.clone(), h.to_hex()))
            .collect(),
        snapshots: missing.iter().map(|h| h.to_hex()).collect(),
        manifests: manifests.len(),
        chunks: missing_chunks.len(),
        est_bytes,
        room,
        missing_snapshots: missing,
        missing_chunks,
    })
}

fn put_retrying(
    sink: &dyn Sink,
    uid: &str,
    kind: ObjectKind,
    id: &Hash,
    bytes: &[u8],
) -> Result<(), String> {
    let mut last = String::new();
    for attempt in 0..ATTEMPTS {
        match sink.put(uid, kind, id, bytes) {
            Ok(()) => return Ok(()),
            Err(e) => {
                // A refusal (no room, not allowed) won't change by asking again.
                if e.starts_with("refused: ") {
                    return Err(e);
                }
                last = e;
                std::thread::sleep(std::time::Duration::from_millis(
                    200 * u64::from(attempt + 1),
                ));
            }
        }
    }
    Err(last)
}

/// Runs `f` over `items` on a few threads and returns the first error.
fn par_try<T: Sync>(
    items: &[T],
    f: impl Fn(&T) -> Result<u64, String> + Sync,
) -> Result<u64, String> {
    use std::sync::atomic::{AtomicUsize, Ordering};
    let next = AtomicUsize::new(0);
    let total = std::sync::atomic::AtomicU64::new(0);
    let failed: std::sync::Mutex<Option<String>> = std::sync::Mutex::new(None);
    std::thread::scope(|s| {
        for _ in 0..PUSH_THREADS.min(items.len().max(1)) {
            s.spawn(|| loop {
                if failed.lock().unwrap_or_else(|e| e.into_inner()).is_some() {
                    return;
                }
                let i = next.fetch_add(1, Ordering::SeqCst);
                let Some(item) = items.get(i) else { return };
                match f(item) {
                    Ok(n) => {
                        total.fetch_add(n, Ordering::SeqCst);
                    }
                    Err(e) => {
                        failed
                            .lock()
                            .unwrap_or_else(|x| x.into_inner())
                            .get_or_insert(e);
                        return;
                    }
                }
            });
        }
    });
    match failed.into_inner().unwrap_or_else(|e| e.into_inner()) {
        Some(e) => Err(e),
        None => Ok(total.load(Ordering::SeqCst)),
    }
}

/// Sends what the plan says is missing, then asks the receiver to record it. The receiver
/// records nothing until every object has arrived and checked out.
pub fn push_with_plan(
    repo: &Repo,
    sink: &dyn Sink,
    uid: &str,
    plan: &PushPlan,
) -> Result<PushReport, String> {
    if let Some(room) = plan.room {
        if plan.est_bytes > room {
            return Err(format!(
                "not enough room on the other node: this push needs about {} and it can take {}; nothing was sent",
                crate::repo::storage::human_bytes(plan.est_bytes),
                crate::repo::storage::human_bytes(room)
            ));
        }
    }
    let blobs = repo.blobs();
    let mut manifest_ids: HashSet<Hash> = HashSet::new();
    for id in &plan.missing_snapshots {
        let bytes = blobs.get(id).map_err(|e| e.to_string())?;
        put_retrying(sink, uid, ObjectKind::Snapshot, id, &bytes)?;
        let manifest = repo
            .snapshot(id)
            .map_err(|e| e.to_string())?
            .snapshot
            .manifest_id;
        if manifest_ids.insert(manifest) {
            let bytes = blobs.get(&manifest).map_err(|e| e.to_string())?;
            put_retrying(sink, uid, ObjectKind::Manifest, &manifest, &bytes)?;
        }
    }
    let bytes = par_try(&plan.missing_chunks, |c| {
        let data = blobs.get(c).map_err(|e| e.to_string())?;
        put_retrying(sink, uid, ObjectKind::Chunk, c, &data)?;
        Ok(data.len() as u64)
    })?;
    let mut signatures = Vec::new();
    for id in &plan.missing_snapshots {
        for (signer, sig) in repo.signatures_of(id).map_err(|e| e.to_string())? {
            signatures.push(FinishSig {
                snapshot: id.to_hex(),
                signer,
                sig,
            });
        }
    }
    let reply = sink.finish(
        uid,
        &FinishBody {
            snapshots: plan.snapshots.clone(),
            lines: plan
                .lines
                .iter()
                .map(|(n, h)| FinishLine {
                    name: n.clone(),
                    head: h.clone(),
                })
                .collect(),
            signatures,
        },
    )?;
    Ok(PushReport {
        snapshots: plan.missing_snapshots.len(),
        chunks: plan.missing_chunks.len(),
        bytes,
        lines: reply.lines,
    })
}

/// Plans and pushes in one go.
#[cfg(test)]
pub fn push_project(
    repo: &Repo,
    sink: &dyn Sink,
    uid: &str,
    pid: ProjectId,
    lines: &[String],
) -> Result<PushReport, String> {
    let plan = plan_push(repo, sink, uid, pid, lines)?;
    push_with_plan(repo, sink, uid, &plan)
}

// ---- HTTP ----

/// Pushes to a paired node over HTTP with signed requests.
pub struct HttpSink<'a> {
    pub http: &'a crate::client::http::Http,
    pub key: &'a super::identity::NodeKey,
}

fn now() -> u64 {
    std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .map_or(0, |d| d.as_secs())
}

fn reply_json<T: serde::de::DeserializeOwned>(r: crate::client::http::Reply) -> Result<T, String> {
    if !r.ok() {
        // 404 is also what an ungranted project looks like; say what to do about it.
        if r.status == 404 {
            return Err("the other node does not accept pushes to this project (ask its admin to allow it under Nodes)".into());
        }
        let msg = r.error_message();
        return Err(if r.status == 507 || r.status == 403 {
            format!("refused: {msg}")
        } else {
            msg
        });
    }
    serde_json::from_value(r.body).map_err(|_| "the other node's answer was not understood".into())
}

impl Sink for HttpSink<'_> {
    fn have(&self, uid: &str, req: &HaveRequest) -> Result<HaveReply, String> {
        let body = serde_json::to_value(req).map_err(|e| e.to_string())?;
        reply_json(self.http.signed(
            "POST",
            &format!("/api/peer/projects/{uid}/push/have"),
            Some(&body),
            self.key,
            now(),
        )?)
    }

    fn put(&self, uid: &str, kind: ObjectKind, id: &Hash, bytes: &[u8]) -> Result<(), String> {
        let target = format!(
            "/api/peer/projects/{uid}/push/objects/{id}?kind={}",
            kind.as_str()
        );
        let r = self
            .http
            .signed_put_bytes(&target, bytes, self.key, now())?;
        reply_json::<serde_json::Value>(r).map(|_| ())
    }

    fn finish(&self, uid: &str, body: &FinishBody) -> Result<FinishReply, String> {
        let body = serde_json::to_value(body).map_err(|e| e.to_string())?;
        reply_json(self.http.signed(
            "POST",
            &format!("/api/peer/projects/{uid}/push/finish"),
            Some(&body),
            self.key,
            now(),
        )?)
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::model::ManifestEntry;
    use crate::repo::DataDir;
    use crate::store::ingest_reader;
    use std::sync::atomic::{AtomicBool, AtomicUsize, Ordering};
    use std::sync::Mutex;
    use tempfile::TempDir;

    fn node(name: &str) -> (TempDir, Repo) {
        let dir = TempDir::new().unwrap();
        let dd = DataDir::init(&dir.path().join(name)).unwrap();
        let repo = Repo::open(&dd).unwrap().with_clock(|| 1_700_000_000);
        (dir, repo)
    }

    fn noise(len: usize, seed: u64) -> Vec<u8> {
        let mut x = seed.wrapping_mul(0x9E37_79B9_7F4A_7C15) | 1;
        (0..len)
            .map(|_| {
                x ^= x << 13;
                x ^= x >> 7;
                x ^= x << 17;
                (x >> 24) as u8
            })
            .collect()
    }

    fn manifest(repo: &Repo, files: &[(&str, Vec<u8>)]) -> Manifest {
        let entries = files
            .iter()
            .map(|(path, data)| {
                let rec = ingest_reader(repo.blobs(), &data[..]).unwrap();
                ManifestEntry {
                    path: (*path).into(),
                    size: rec.size,
                    executable: false,
                    file_hash: rec.file_hash,
                    chunks: rec.chunks,
                }
            })
            .collect();
        Manifest::new(entries).unwrap()
    }

    const SENDER_KEY: &str = "pk-of-alex";

    /// The receiving node, in memory: the same checks the server runs.
    struct Receiver {
        repo: Mutex<Repo>,
        pid: ProjectId,
        room: Option<u64>,
        corrupt: AtomicBool,
        puts: AtomicUsize,
        fail_puts_after: AtomicUsize,
    }

    impl Receiver {
        fn new(repo: Repo, pid: ProjectId) -> Self {
            Self {
                repo: Mutex::new(repo),
                pid,
                room: None,
                corrupt: AtomicBool::new(false),
                puts: AtomicUsize::new(0),
                fail_puts_after: AtomicUsize::new(usize::MAX),
            }
        }
    }

    impl Sink for Receiver {
        fn have(&self, _: &str, req: &HaveRequest) -> Result<HaveReply, String> {
            let r = self.repo.lock().unwrap();
            let (s, c) = receive_have(&r, r.blobs(), req)?;
            Ok(HaveReply {
                snapshots: s.iter().map(|h| h.to_hex()).collect(),
                chunks: c.iter().map(|h| h.to_hex()).collect(),
                room: self.room,
            })
        }
        fn put(&self, _: &str, kind: ObjectKind, id: &Hash, bytes: &[u8]) -> Result<(), String> {
            if self.puts.fetch_add(1, Ordering::SeqCst)
                >= self.fail_puts_after.load(Ordering::SeqCst)
            {
                return Err("connection reset".into());
            }
            let mut b = bytes.to_vec();
            if self.corrupt.load(Ordering::SeqCst) && kind == ObjectKind::Chunk {
                b[0] ^= 1;
            }
            check_object(kind, id, &b)?;
            let r = self.repo.lock().unwrap();
            r.blobs().put(&b).map_err(|e| e.to_string())?;
            Ok(())
        }
        fn finish(&self, _: &str, body: &FinishBody) -> Result<FinishReply, String> {
            let mut r = self.repo.lock().unwrap();
            accept_finish(&mut r, self.pid, "alex", SENDER_KEY, body)
        }
    }

    /// Alex has `album` with two versions on main, plus a `feature` line with one more; Bob has
    /// the same project (matched by uid) with only the first version, pulled earlier.
    struct World {
        _a: TempDir,
        _b: TempDir,
        alex: Repo,
        alex_pid: ProjectId,
        bob: Receiver,
        uid: String,
    }

    fn world() -> World {
        let (da, mut alex) = node("alex");
        let pid = alex.create_project("album").unwrap();
        let m1 = manifest(
            &alex,
            &[
                ("song.wav", noise(3_000_000, 1)),
                ("notes.txt", b"v1".to_vec()),
            ],
        );
        alex.commit(pid, "main", &m1, "alex", "first").unwrap();
        let uid = alex.project_uid("album").unwrap();
        let (db, mut bob) = node("bob");
        let bpid = bob.create_project_with_uid("album", &uid).unwrap();
        // Bob already has the first version: push that from Alex through the same code.
        let first = Receiver::new(bob, bpid);
        push_project(&alex, &first, &uid, pid, &["main".into()]).unwrap();
        let m2 = manifest(
            &alex,
            &[
                ("song.wav", noise(3_000_000, 1)),
                ("notes.txt", b"v2".to_vec()),
            ],
        );
        alex.commit(pid, "main", &m2, "alex", "second").unwrap();
        alex.fork_line(pid, "main", "feature").unwrap();
        let m3 = manifest(
            &alex,
            &[
                ("song.wav", noise(3_000_000, 1)),
                ("extra.wav", noise(2_000_000, 9)),
            ],
        );
        alex.commit(pid, "feature", &m3, "alex", "feature work")
            .unwrap();
        World {
            _a: da,
            _b: db,
            alex,
            alex_pid: pid,
            bob: first,
            uid,
        }
    }

    fn bob_lines(w: &World) -> Vec<String> {
        let r = w.bob.repo.lock().unwrap();
        r.lines(w.bob.pid)
            .unwrap()
            .into_iter()
            .map(|(n, _)| n)
            .collect()
    }

    #[test]
    fn a_push_lands_as_a_mirror_line_and_moves_none_of_the_receivers_own() {
        let w = world();
        let before = {
            let r = w.bob.repo.lock().unwrap();
            r.line_head(w.bob.pid, "main").unwrap()
        };
        let report =
            push_project(&w.alex, &w.bob, &w.uid, w.alex_pid, &["feature".into()]).unwrap();
        // Only what Bob lacked moved: two versions, and the new chunks (not the 3 MB song again).
        assert_eq!(report.snapshots, 2);
        assert!(report.bytes < 2_500_000, "sent {} bytes", report.bytes);
        assert_eq!(report.lines, ["feature@alex"]);
        let r = w.bob.repo.lock().unwrap();
        assert_eq!(
            r.line_head(w.bob.pid, "main").unwrap(),
            before,
            "Bob's own main did not move"
        );
        assert!(r.is_remote_line(w.bob.pid, "feature@alex").unwrap());
        let head = r.line_head(w.bob.pid, "feature@alex").unwrap().unwrap();
        // Everything the version names is readable on Bob's side, byte for byte.
        let m = r.manifest_of(&head).unwrap();
        for e in m.entries() {
            for c in &e.chunks {
                assert_eq!(Hash::of(&r.blobs().get(c).unwrap()), *c);
            }
        }
    }

    #[test]
    fn a_push_never_creates_or_moves_a_line_without_the_senders_name_on_it() {
        let w = world();
        push_project(&w.alex, &w.bob, &w.uid, w.alex_pid, &[]).unwrap();
        let names = bob_lines(&w);
        assert!(names.contains(&"main".to_owned()));
        assert!(names.contains(&"main@alex".to_owned()));
        assert!(names.contains(&"feature@alex".to_owned()));
        assert!(!names.contains(&"feature".to_owned()), "{names:?}");
        let r = w.bob.repo.lock().unwrap();
        // Mirrors are read-only to local work, so Bob can't commit onto what Alex pushed.
        assert!(r.is_remote_line(w.bob.pid, "main@alex").unwrap());
    }

    #[test]
    fn pushing_again_sends_nothing() {
        let w = world();
        push_project(&w.alex, &w.bob, &w.uid, w.alex_pid, &["feature".into()]).unwrap();
        let puts = w.bob.puts.load(Ordering::SeqCst);
        let again = push_project(&w.alex, &w.bob, &w.uid, w.alex_pid, &["feature".into()]).unwrap();
        assert_eq!((again.snapshots, again.chunks, again.bytes), (0, 0, 0));
        assert_eq!(w.bob.puts.load(Ordering::SeqCst), puts);
    }

    #[test]
    fn a_preview_sends_nothing_and_matches_the_push() {
        let w = world();
        let puts_before = w.bob.puts.load(Ordering::SeqCst);
        let plan = plan_push(&w.alex, &w.bob, &w.uid, w.alex_pid, &["feature".into()]).unwrap();
        assert_eq!(plan.snapshots.len(), 2);
        assert!(plan.chunks >= 1 && plan.est_bytes > 0);
        assert!(!bob_lines(&w).contains(&"feature@alex".to_owned()));
        assert_eq!(
            w.bob.puts.load(Ordering::SeqCst),
            puts_before,
            "planning uploaded nothing"
        );
        let report = push_with_plan(&w.alex, &w.bob, &w.uid, &plan).unwrap();
        assert_eq!(
            (report.snapshots, report.chunks),
            (plan.snapshots.len(), plan.chunks)
        );
    }

    #[test]
    fn a_corrupt_object_is_rejected_and_nothing_is_recorded() {
        let w = world();
        w.bob.corrupt.store(true, Ordering::SeqCst);
        let err =
            push_project(&w.alex, &w.bob, &w.uid, w.alex_pid, &["feature".into()]).unwrap_err();
        assert!(err.contains("do not match"), "{err}");
        assert!(!bob_lines(&w).contains(&"feature@alex".to_owned()));
        let r = w.bob.repo.lock().unwrap();
        let head = w.alex.line_head(w.alex_pid, "feature").unwrap().unwrap();
        assert!(!r.has_snapshot(&head).unwrap());
    }

    #[test]
    fn an_interrupted_push_records_nothing_and_a_rerun_finishes_it() {
        let w = world();
        w.bob
            .fail_puts_after
            .store(w.bob.puts.load(Ordering::SeqCst) + 3, Ordering::SeqCst);
        assert!(push_project(&w.alex, &w.bob, &w.uid, w.alex_pid, &["feature".into()]).is_err());
        assert!(
            !bob_lines(&w).contains(&"feature@alex".to_owned()),
            "nothing recorded"
        );
        w.bob.fail_puts_after.store(usize::MAX, Ordering::SeqCst);
        let puts = w.bob.puts.load(Ordering::SeqCst);
        let r = push_project(&w.alex, &w.bob, &w.uid, w.alex_pid, &["feature".into()]).unwrap();
        assert_eq!(r.lines, ["feature@alex"]);
        assert!(w.bob.puts.load(Ordering::SeqCst) > puts);
    }

    #[test]
    fn a_push_that_does_not_fit_is_refused_before_any_object_is_sent() {
        let mut w = world();
        w.bob.room_set(1000);
        let puts = w.bob.puts.load(Ordering::SeqCst);
        let err =
            push_project(&w.alex, &w.bob, &w.uid, w.alex_pid, &["feature".into()]).unwrap_err();
        assert!(err.contains("not enough room"), "{err}");
        assert_eq!(w.bob.puts.load(Ordering::SeqCst), puts, "nothing was sent");
    }

    #[test]
    fn only_your_own_lines_can_be_pushed() {
        let w = world();
        let err = push_project(&w.alex, &w.bob, &w.uid, w.alex_pid, &["nope".into()]).unwrap_err();
        assert!(err.contains("no line named"), "{err}");
    }

    #[test]
    fn finishing_with_a_missing_piece_or_forged_signature_records_nothing() {
        let w = world();
        let plan = plan_push(&w.alex, &w.bob, &w.uid, w.alex_pid, &["feature".into()]).unwrap();
        // Finish without uploading anything.
        let body = FinishBody {
            snapshots: plan.snapshots.clone(),
            lines: plan
                .lines
                .iter()
                .map(|(n, h)| FinishLine {
                    name: n.clone(),
                    head: h.clone(),
                })
                .collect(),
            signatures: vec![],
        };
        assert!(w.bob.finish(&w.uid, &body).is_err());
        assert!(!bob_lines(&w).contains(&"feature@alex".to_owned()));
        // Upload everything, then add a signature that is not a real signature.
        push_with_plan(&w.alex, &w.bob, &w.uid, &plan).unwrap();
        let forged = FinishBody {
            snapshots: vec![],
            lines: vec![FinishLine {
                name: "other".into(),
                head: plan.lines[0].1.clone(),
            }],
            signatures: vec![FinishSig {
                snapshot: plan.lines[0].1.clone(),
                signer: "ab".repeat(32),
                sig: "00".repeat(64),
            }],
        };
        assert!(w.bob.finish(&w.uid, &forged).is_err());
        assert!(!bob_lines(&w).contains(&"other@alex".to_owned()));
    }

    #[test]
    fn a_line_name_with_control_characters_is_refused() {
        let w = world();
        let plan = plan_push(&w.alex, &w.bob, &w.uid, w.alex_pid, &["feature".into()]).unwrap();
        push_with_plan(&w.alex, &w.bob, &w.uid, &plan).unwrap();
        let body = FinishBody {
            snapshots: vec![],
            lines: vec![FinishLine {
                name: "bad\nname".into(),
                head: plan.lines[0].1.clone(),
            }],
            signatures: vec![],
        };
        assert!(w.bob.finish(&w.uid, &body).is_err());
    }

    #[test]
    fn objects_must_match_their_id_and_kind() {
        let id = Hash::of(b"data");
        assert!(check_object(ObjectKind::Chunk, &id, b"data").is_ok());
        assert!(
            check_object(ObjectKind::Chunk, &id, b"dat4").is_err(),
            "wrong contents"
        );
        assert!(
            check_object(ObjectKind::Snapshot, &id, b"data").is_err(),
            "not a version"
        );
        assert!(
            check_object(ObjectKind::Manifest, &id, b"data").is_err(),
            "not a manifest"
        );
        let big = vec![0u8; (MAX_CHUNK_BYTES + 1) as usize];
        assert!(
            check_object(ObjectKind::Chunk, &Hash::of(&big), &big).is_err(),
            "too large"
        );
    }

    impl Receiver {
        fn room_set(&mut self, room: u64) {
            self.room = Some(room);
        }
    }
}
