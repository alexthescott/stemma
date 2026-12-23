//! Pushing a project's lines to a paired node: a pull turned around, with the same rules
//! (docs/sync.md, "A push"). The receiver records nothing before [`record_finish`], accepts only
//! references within [`Holdings`], and files lines as `<line>@<sender>` mirrors.

use super::pull::{check_peer_manifest, MAX_CHUNK_BYTES, MAX_MANIFEST_BYTES, MAX_SNAPSHOT_BYTES};
use super::PeerRef;
use crate::failure::Failure;
use crate::identity::Alg;
use crate::model::{Hash, Manifest, Snapshot};
use crate::parallel::{retry, Attempt};
use crate::repo::{ProjectId, RemovalEvent, Repo};
use crate::store::BlobStore;
use serde::{Deserialize, Serialize};
use std::collections::{HashMap, HashSet};

/// Ids per `have` request (a hex id is 64 bytes; the request body is capped at 1 MiB).
pub const HAVE_BATCH: usize = 5000;
const MAX_FINISH_SNAPSHOTS: usize = 200_000;
const MAX_FINISH_LINES: usize = 1000;
const ATTEMPTS: u32 = 3;
const RETRY_STEP: std::time::Duration = std::time::Duration::from_millis(200);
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

    pub fn max_bytes(self) -> u64 {
        match self {
            Self::Snapshot => MAX_SNAPSHOT_BYTES,
            Self::Manifest => MAX_MANIFEST_BYTES,
            Self::Chunk => MAX_CHUNK_BYTES,
        }
    }
}

#[derive(Debug, Default, Serialize, Deserialize)]
pub struct HaveRequest {
    #[serde(default)]
    pub snapshots: Vec<String>,
    #[serde(default)]
    pub chunks: Vec<String>,
}

#[derive(Debug, Default, Serialize, Deserialize, PartialEq, Eq)]
pub struct HaveReply {
    pub snapshots: Vec<String>,
    pub chunks: Vec<String>,
    /// Bytes the receiver can still accept (`None`: no limit applies).
    pub room: Option<u64>,
    /// Signature algorithms the receiver accepts; empty from a node older than the list.
    #[serde(default)]
    pub sig_algs: Vec<String>,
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
    /// More finishes of this push follow (a long history is recorded in batches, parents first,
    /// so its signatures fit a request); the receiver keeps what was uploaded until the last.
    #[serde(default, skip_serializing_if = "std::ops::Not::not")]
    pub more: bool,
}

/// Versions recorded per finish: with ML-DSA a version carries ~15 KB of signatures, so 2,000
/// stay near 30 MB, well under the receiver's 128 MB finish body.
const FINISH_BATCH: usize = 2000;

#[derive(Debug, Default, Serialize, Deserialize, PartialEq, Eq)]
pub struct FinishReply {
    pub snapshots: usize,
    pub lines: Vec<String>,
}

fn parse_hash(s: &str) -> Result<Hash, Failure> {
    s.parse()
        .map_err(|_| Failure::new(format!("{s:?} is not an object id")))
}

/// `(snapshots, chunks)`.
pub fn parse_have(req: &HaveRequest) -> Result<(Vec<Hash>, Vec<Hash>), Failure> {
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

/// What a push may refer to without sending it: this project's objects or this sender's uploads,
/// never another project's. why: docs/decisions/2026-11-30-peer-project-scoped-references.md
pub struct Holdings<'a> {
    /// File lists and chunks of this project's versions.
    pub objects: &'a HashSet<Hash>,
    /// Objects this sender has sent for this push.
    pub received: &'a HashSet<Hash>,
}

impl Holdings<'_> {
    fn may_use(&self, id: &Hash) -> bool {
        self.objects.contains(id) || self.received.contains(id)
    }
}

/// The file lists and chunks named by these file lists. A list that cannot be read counts for
/// nothing, so at worst a sender is asked for bytes again.
pub fn objects_of(blobs: &dyn BlobStore, manifests: &[Hash]) -> HashSet<Hash> {
    let mut out = HashSet::new();
    for id in manifests {
        let manifest = match blobs.get(id) {
            Ok(bytes) => Manifest::decode_stored(&bytes, id).map_err(|e| e.to_string()),
            Err(crate::store::StoreError::Missing(_)) => continue,
            Err(e) => Err(e.to_string()),
        };
        let manifest = match manifest {
            Ok(m) => m,
            Err(e) => {
                // Still skipped (the sender is asked again), but a damaged store is worth a line.
                log_warn_once!(
                    "push",
                    "file list {id} is unreadable ({e}); run `stemma verify`"
                );
                continue;
            }
        };
        out.insert(*id);
        for entry in manifest.entries() {
            out.extend(entry.chunks.iter().copied());
        }
    }
    out
}

pub fn snapshots_missing(known: &HashSet<Hash>, ids: &[Hash]) -> Vec<Hash> {
    ids.iter()
        .filter(|id| !known.contains(id))
        .copied()
        .collect()
}

/// Reads only the disk, so a server runs it without holding the database.
pub fn chunks_missing(
    blobs: &dyn BlobStore,
    holdings: &Holdings<'_>,
    ids: &[Hash],
) -> Result<Vec<Hash>, Failure> {
    let mut missing = Vec::new();
    for id in ids {
        if !holdings.may_use(id) || !blobs.has(id)? {
            missing.push(*id);
        }
    }
    Ok(missing)
}

/// Checks an uploaded object against its id and its kind. Nothing is stored here.
pub fn check_object(kind: ObjectKind, id: &Hash, bytes: &[u8]) -> Result<(), Failure> {
    if bytes.len() as u64 > kind.max_bytes() {
        return Err(format!("that {} is larger than allowed", kind.as_str()).into());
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

pub fn snapshots_to_record(known: &HashSet<Hash>, body: &FinishBody) -> Result<Vec<Hash>, Failure> {
    if body.snapshots.len() > MAX_FINISH_SNAPSHOTS || body.lines.len() > MAX_FINISH_LINES {
        return Err("that push is larger than this node accepts at once".into());
    }
    let ids = body
        .snapshots
        .iter()
        .map(|s| parse_hash(s))
        .collect::<Result<Vec<_>, _>>()?;
    Ok(snapshots_missing(known, &ids))
}

/// Can touch a million files, so a server runs it without holding the database, which every
/// other request needs.
pub fn load_uploaded(
    blobs: &dyn BlobStore,
    holdings: &Holdings<'_>,
    new: &[Hash],
) -> Result<HashMap<Hash, Snapshot>, Failure> {
    let mut snaps = HashMap::with_capacity(new.len());
    for id in new {
        if !holdings.received.contains(id) {
            return Err(format!("version {id} was not uploaded").into());
        }
        let bytes = blobs
            .get(id)
            .map_err(|_| format!("version {id} was not uploaded"))?;
        if Hash::of(&bytes) != *id {
            return Err(format!("version {id} is damaged").into());
        }
        snaps.insert(*id, Snapshot::decode(&bytes)?);
    }
    let mut manifests_ok: HashSet<Hash> = HashSet::new();
    for (id, snap) in &snaps {
        if !manifests_ok.insert(snap.manifest_id) {
            continue;
        }
        if !holdings.may_use(&snap.manifest_id) {
            return Err(format!("the file list of version {id} was not uploaded").into());
        }
        let bytes = blobs
            .get(&snap.manifest_id)
            .map_err(|_| format!("the file list of version {id} was not uploaded"))?;
        if Hash::of(&bytes) != snap.manifest_id {
            return Err(format!("the file list of version {id} is damaged").into());
        }
        let m = Manifest::decode(&bytes)?;
        check_peer_manifest(&m)?;
        for entry in m.entries() {
            for c in &entry.chunks {
                if !holdings.may_use(c) || !blobs.has(c)? {
                    return Err(format!(
                        "a piece of {:?} (version {id}) was not uploaded; push again",
                        entry.path
                    )
                    .into());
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
    peer: PeerRef,
    body: &FinishBody,
    known: &HashSet<Hash>,
    snaps: HashMap<Hash, Snapshot>,
) -> Result<FinishReply, Failure> {
    let belongs = |id: &Hash| snaps.contains_key(id) || known.contains(id);
    check_parents(&snaps, &belongs)?;
    let sigs = verified_signatures(body, &belongs)?;
    let lines = checked_lines(body, peer, &belongs)?;
    // Every check passed. Only now does the database learn about any of it.
    let items: Vec<(Hash, Snapshot)> = snaps.into_iter().collect();
    repo.import_snapshots(pid, &items)?;
    repo.import_signatures(&sigs)?;
    let mut reply = FinishReply {
        snapshots: items.len(),
        lines: Vec::new(),
    };
    let before: HashMap<String, Hash> = repo
        .mirror_line_heads(pid, peer.pubkey)?
        .into_iter()
        .collect();
    for (mirror, remote, head) in lines {
        // The mirror follows the sender, as a pull does; a head that does not come after the old
        // one (a purge, a line made again) is noted the same way. The old versions stay.
        if let Some(old) = before.get(&remote) {
            if *old != head
                && !repo.is_ancestor(old, &head)?
                && repo.record_removal(
                    peer.pubkey,
                    pid,
                    RemovalEvent::HistoryRewritten {
                        line: &remote,
                        old_head: &old.to_hex(),
                        new_head: &head.to_hex(),
                    },
                )?
            {
                log_info!(
                    "peer",
                    "{} pushed {remote} with its history rewritten (project {pid})",
                    peer.name
                );
            }
        }
        repo.set_mirror_line(pid, &mirror, &remote, peer.pubkey, &head)?;
        reply.lines.push(mirror);
    }
    Ok(reply)
}

/// Every pushed version comes after versions that were sent or are already here.
fn check_parents(
    snaps: &HashMap<Hash, Snapshot>,
    belongs: &dyn Fn(&Hash) -> bool,
) -> Result<(), Failure> {
    for (id, snap) in snaps {
        if let Some(parent) = snap.parents.iter().find(|p| !belongs(p)) {
            return Err(
                format!("version {id} comes after a version ({parent}) that was not sent").into(),
            );
        }
    }
    Ok(())
}

/// The signatures on this push's versions, each verified: `(version, signer, signature)`.
fn verified_signatures(
    body: &FinishBody,
    belongs: &dyn Fn(&Hash) -> bool,
) -> Result<Vec<(Hash, String, String)>, Failure> {
    let mut sigs = Vec::new();
    for s in &body.signatures {
        let id = parse_hash(&s.snapshot)?;
        if !belongs(&id) {
            continue;
        }
        if super::keep_signature(&id, &s.signer, &s.sig)? {
            sigs.push((id, s.signer.clone(), s.sig.clone()));
        }
    }
    Ok(sigs)
}

/// The pushed lines, checked: `(mirror line here, line on the sender, head)`.
fn checked_lines(
    body: &FinishBody,
    peer: PeerRef,
    belongs: &dyn Fn(&Hash) -> bool,
) -> Result<Vec<(String, String, Hash)>, Failure> {
    let mut lines = Vec::new();
    for l in &body.lines {
        if !super::usable_line_name(&l.name) {
            return Err("the push has a line with an unusable name; nothing was recorded".into());
        }
        let head = parse_hash(&l.head)?;
        if !belongs(&head) {
            return Err(format!("line {:?} points at a version that was not sent", l.name).into());
        }
        lines.push((format!("{}@{}", l.name, peer.name), l.name.clone(), head));
    }
    Ok(lines)
}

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
    pub manifests: usize,
    pub chunks: usize,
    /// Estimated from file sizes.
    pub est_bytes: u64,
    pub room: Option<u64>,
    #[serde(skip)]
    sig_algs: Vec<Alg>,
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
    pub lines: Vec<String>,
}

/// This node's own lines to push: those named, or every line with a head.
fn pick_lines(
    repo: &Repo,
    pid: ProjectId,
    wanted: &[String],
) -> Result<Vec<(String, Hash)>, Failure> {
    let own = repo.local_refs(pid)?;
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
            Some((_, None)) => Err(format!("line {w:?} has no versions yet").into()),
            None => Err(format!(
                "no line named {w:?} of your own (copies from other nodes can't be pushed on)"
            )
            .into()),
        })
        .collect()
}

fn ancestry(repo: &Repo, heads: &[Hash]) -> Result<Vec<Hash>, Failure> {
    let mut seen: HashSet<Hash> = HashSet::new();
    let mut stack: Vec<Hash> = heads.to_vec();
    let mut out = Vec::new();
    while let Some(id) = stack.pop() {
        if !seen.insert(id) {
            continue;
        }
        stack.extend(repo.snapshot(&id)?.snapshot.parents);
        out.push(id);
    }
    out.sort();
    Ok(out)
}

struct Lacking {
    snapshots: Vec<Hash>,
    /// The receiver's room as of its last answer.
    room: Option<u64>,
    sig_algs: Vec<Alg>,
}

/// Which of `all` the receiver lacks, sorted, asked a batch at a time.
fn snapshots_lacking(sink: &dyn Sink, uid: &str, all: &[Hash]) -> Result<Lacking, Failure> {
    let mut out = Lacking {
        snapshots: Vec::new(),
        room: None,
        sig_algs: Vec::new(),
    };
    for batch in all.chunks(HAVE_BATCH) {
        let r = sink.have(
            uid,
            &HaveRequest {
                snapshots: batch.iter().map(|h| h.to_hex()).collect(),
                chunks: Vec::new(),
            },
        )?;
        out.room = r.room;
        out.sig_algs = Alg::accepted_by(&r.sig_algs);
        for s in r.snapshots {
            out.snapshots.push(parse_hash(&s)?);
        }
    }
    out.snapshots.sort();
    Ok(out)
}

/// The distinct manifests of `snapshots`, counted, and the size of each of their chunks
/// (estimated from file sizes).
fn chunk_estimate(repo: &Repo, snapshots: &[Hash]) -> Result<(usize, HashMap<Hash, u64>), Failure> {
    let mut manifests: HashSet<Hash> = HashSet::new();
    let mut estimate: HashMap<Hash, u64> = HashMap::new();
    for id in snapshots {
        let info = repo.snapshot(id)?;
        if !manifests.insert(info.snapshot.manifest_id) {
            continue;
        }
        let m = repo.manifest_of(id)?;
        for entry in m.entries() {
            let per_chunk = entry.size / (entry.chunks.len().max(1) as u64);
            for c in &entry.chunks {
                estimate.entry(*c).or_insert(per_chunk);
            }
        }
    }
    Ok((manifests.len(), estimate))
}

/// Which of the estimated chunks the receiver lacks, and the last room it reported, if any.
fn chunks_lacking(
    sink: &dyn Sink,
    uid: &str,
    estimate: &HashMap<Hash, u64>,
) -> Result<(Vec<Hash>, Option<u64>), Failure> {
    let mut candidates: Vec<Hash> = estimate.keys().copied().collect();
    candidates.sort();
    let mut lacking = Vec::new();
    let mut room = None;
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
            lacking.push(parse_hash(&c)?);
        }
    }
    Ok((lacking, room))
}

/// Asks the receiver what it lacks. Sends no object.
pub fn plan_push(
    repo: &Repo,
    sink: &dyn Sink,
    uid: &str,
    pid: ProjectId,
    wanted_lines: &[String],
) -> Result<PushPlan, Failure> {
    let picked = pick_lines(repo, pid, wanted_lines)?;
    let heads: Vec<Hash> = picked.iter().map(|(_, h)| *h).collect();
    let all = ancestry(repo, &heads)?;
    let lacking = snapshots_lacking(sink, uid, &all)?;
    let missing = lacking.snapshots;
    let (manifests, estimate) = chunk_estimate(repo, &missing)?;
    let (missing_chunks, chunk_room) = chunks_lacking(sink, uid, &estimate)?;
    let room = chunk_room.or(lacking.room);
    let sig_algs = lacking.sig_algs;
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
        manifests,
        chunks: missing_chunks.len(),
        est_bytes,
        room,
        sig_algs,
        missing_snapshots: missing,
        missing_chunks,
    })
}

/// Records the pushed versions `batch` at a time, parents first, each with its own signatures;
/// the lines move with the last. One batch is exactly the single finish of before.
fn finish_in_batches(
    repo: &Repo,
    sink: &dyn Sink,
    uid: &str,
    plan: &PushPlan,
    batch: usize,
) -> Result<FinishReply, Failure> {
    let order = parents_first(repo, &plan.missing_snapshots)?;
    let batches: Vec<&[Hash]> = if order.is_empty() {
        vec![&[]]
    } else {
        order.chunks(batch.max(1)).collect()
    };
    let last = batches.len() - 1;
    let mut reply = FinishReply::default();
    for (i, ids) in batches.into_iter().enumerate() {
        let mut signatures = Vec::new();
        for id in ids {
            for (signer, sig) in repo.signatures_of(id)? {
                if crate::identity::sendable(&signer, &plan.sig_algs) {
                    signatures.push(FinishSig {
                        snapshot: id.to_hex(),
                        signer,
                        sig,
                    });
                }
            }
        }
        let lines = if i == last {
            plan.lines
                .iter()
                .map(|(n, h)| FinishLine {
                    name: n.clone(),
                    head: h.clone(),
                })
                .collect()
        } else {
            Vec::new()
        };
        reply = sink.finish(
            uid,
            &FinishBody {
                snapshots: ids.iter().map(|h| h.to_hex()).collect(),
                lines,
                signatures,
                more: i != last,
            },
        )?;
    }
    Ok(reply)
}

/// `ids` ordered so every version comes after those of its parents that are among them.
fn parents_first(repo: &Repo, ids: &[Hash]) -> Result<Vec<Hash>, Failure> {
    let wanted: HashSet<Hash> = ids.iter().copied().collect();
    let mut done: HashSet<Hash> = HashSet::with_capacity(ids.len());
    let mut out = Vec::with_capacity(ids.len());
    for &start in ids {
        let mut stack = vec![(start, false)];
        while let Some((id, expanded)) = stack.pop() {
            if done.contains(&id) {
                continue;
            }
            if expanded {
                done.insert(id);
                out.push(id);
                continue;
            }
            stack.push((id, true));
            for p in repo.snapshot(&id)?.snapshot.parents {
                if wanted.contains(&p) && !done.contains(&p) {
                    stack.push((p, false));
                }
            }
        }
    }
    Ok(out)
}

fn put_retrying(
    sink: &dyn Sink,
    uid: &str,
    kind: ObjectKind,
    id: &Hash,
    bytes: &[u8],
) -> Result<(), Failure> {
    retry(ATTEMPTS, RETRY_STEP, || {
        sink.put(uid, kind, id, bytes).map_err(|e| {
            // A refusal (no room, not allowed) won't change by asking again.
            if e.starts_with("refused: ") {
                Attempt::Stop(e)
            } else {
                Attempt::Retry(e)
            }
        })
    })
    .map_err(Into::into)
}

/// Stops at the first error (the earliest item's, when several fail together).
fn par_try<T: Sync>(
    items: &[T],
    f: impl Fn(&T) -> Result<u64, Failure> + Sync,
) -> Result<u64, Failure> {
    let mut total = 0;
    let results = crate::parallel::try_map(items, PUSH_THREADS, f);
    for r in results.into_iter().flatten() {
        total += r?;
    }
    Ok(total)
}

/// The receiver records nothing until every object has arrived and checked out.
pub fn push_with_plan(
    repo: &Repo,
    sink: &dyn Sink,
    uid: &str,
    plan: &PushPlan,
) -> Result<PushReport, Failure> {
    if let Some(room) = plan.room {
        if plan.est_bytes > room {
            return Err(format!(
                "not enough room on the other node: this push needs about {} and it can take {}; nothing was sent",
                crate::human::bytes(plan.est_bytes),
                crate::human::bytes(room)
            ).into());
        }
    }
    let blobs = repo.blobs();
    let mut manifest_ids: HashSet<Hash> = HashSet::new();
    for id in &plan.missing_snapshots {
        let bytes = blobs.get(id)?;
        put_retrying(sink, uid, ObjectKind::Snapshot, id, &bytes)?;
        let manifest = repo.snapshot(id)?.snapshot.manifest_id;
        if manifest_ids.insert(manifest) {
            let bytes = blobs.get(&manifest)?;
            put_retrying(sink, uid, ObjectKind::Manifest, &manifest, &bytes)?;
        }
    }
    let bytes = par_try(&plan.missing_chunks, |c| {
        let data = blobs.get(c)?;
        put_retrying(sink, uid, ObjectKind::Chunk, c, &data)?;
        Ok(data.len() as u64)
    })?;
    let reply = finish_in_batches(repo, sink, uid, plan, FINISH_BATCH)?;
    Ok(PushReport {
        snapshots: plan.missing_snapshots.len(),
        chunks: plan.missing_chunks.len(),
        bytes,
        lines: reply.lines,
    })
}

#[cfg(test)]
pub fn push_project(
    repo: &Repo,
    sink: &dyn Sink,
    uid: &str,
    pid: ProjectId,
    lines: &[String],
) -> Result<PushReport, Failure> {
    let plan = plan_push(repo, sink, uid, pid, lines)?;
    push_with_plan(repo, sink, uid, &plan)
}

pub struct HttpSink<'a> {
    pub http: &'a crate::net::http::Http,
    pub signer: crate::identity::SignFor<'a>,
}

use crate::platform::now_secs as now;

fn reply_json<T: serde::de::DeserializeOwned>(r: crate::net::http::Reply) -> Result<T, String> {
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
            &self.signer,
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
            .signed_put_bytes(&target, bytes, &self.signer, now())?;
        reply_json::<serde_json::Value>(r).map(|_| ())
    }

    fn finish(&self, uid: &str, body: &FinishBody) -> Result<FinishReply, String> {
        let body = serde_json::to_value(body).map_err(|e| e.to_string())?;
        reply_json(self.http.signed(
            "POST",
            &format!("/api/peer/projects/{uid}/push/finish"),
            Some(&body),
            &self.signer,
            now(),
        )?)
    }
}

#[cfg(test)]
mod tests {
    use super::super::testkit::{manifest, node, noise};
    use super::*;
    use crate::identity::PubKey;
    use crate::repo::testkit::by;

    use std::sync::atomic::{AtomicBool, AtomicUsize, Ordering};
    use std::sync::Mutex;
    use tempfile::TempDir;

    static SENDER_KEY: std::sync::LazyLock<PubKey> =
        std::sync::LazyLock::new(|| PubKey::for_test("pk-of-alex"));

    /// The receiving node, in memory: the same checks the server runs.
    struct Receiver {
        repo: Mutex<Repo>,
        pid: ProjectId,
        room: Option<u64>,
        corrupt: AtomicBool,
        puts: AtomicUsize,
        fail_puts_after: AtomicUsize,
        received: Mutex<HashSet<Hash>>,
        finishes: AtomicUsize,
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
                received: Mutex::new(HashSet::new()),
                finishes: AtomicUsize::new(0),
            }
        }
    }

    impl Sink for Receiver {
        fn have(&self, _: &str, req: &HaveRequest) -> Result<HaveReply, String> {
            let r = self.repo.lock().unwrap();
            let (s, c) = parse_have(req)?;
            let (known, manifests) = r.project_history(self.pid).map_err(|e| e.to_string())?;
            let objects = objects_of(r.blobs(), &manifests);
            let received = self.received.lock().unwrap();
            let holdings = Holdings {
                objects: &objects,
                received: &received,
            };
            let c = chunks_missing(r.blobs(), &holdings, &c)?;
            let s = snapshots_missing(&known, &s);
            Ok(HaveReply {
                snapshots: s.iter().map(|h| h.to_hex()).collect(),
                chunks: c.iter().map(|h| h.to_hex()).collect(),
                room: self.room,
                sig_algs: Alg::supported_names(),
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
            self.received.lock().unwrap().insert(*id);
            Ok(())
        }
        fn finish(&self, _: &str, body: &FinishBody) -> Result<FinishReply, String> {
            let mut r = self.repo.lock().unwrap();
            let (known, manifests) = r.project_history(self.pid).map_err(|e| e.to_string())?;
            let objects = objects_of(r.blobs(), &manifests);
            let received = self.received.lock().unwrap();
            let holdings = Holdings {
                objects: &objects,
                received: &received,
            };
            let new = snapshots_to_record(&known, body)?;
            let uploaded = load_uploaded(r.blobs(), &holdings, &new)?;
            self.finishes.fetch_add(1, Ordering::SeqCst);
            let done = record_finish(
                &mut r,
                self.pid,
                PeerRef {
                    name: "alex",
                    pubkey: &SENDER_KEY,
                    kind: crate::repo::PeerKind::Other,
                },
                body,
                &known,
                uploaded,
            )
            .map_err(String::from);
            drop(received);
            if !body.more {
                self.received.lock().unwrap().clear();
            }
            done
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
        alex.commit(pid, "main", &m1, by("alex", "first")).unwrap();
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
        alex.commit(pid, "main", &m2, by("alex", "second")).unwrap();
        alex.fork_line(pid, "main", "feature").unwrap();
        let m3 = manifest(
            &alex,
            &[
                ("song.wav", noise(3_000_000, 1)),
                ("extra.wav", noise(2_000_000, 9)),
            ],
        );
        alex.commit(pid, "feature", &m3, by("alex", "feature work"))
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

    /// Sends Alex's latest `feature` version to Bob, except for the chunks, then finishes.
    fn push_without_chunks(w: &World) -> (Result<FinishReply, String>, Vec<Hash>) {
        let head = w.alex.line_head(w.alex_pid, "feature").unwrap().unwrap();
        let info = w.alex.snapshot(&head).unwrap();
        let parent = info.snapshot.parents[0];
        let parent_info = w.alex.snapshot(&parent).unwrap();
        for (id, manifest) in [
            (parent, parent_info.snapshot.manifest_id),
            (head, info.snapshot.manifest_id),
        ] {
            let s = w.alex.blobs().get(&id).unwrap();
            w.bob.put("", ObjectKind::Snapshot, &id, &s).unwrap();
            let m = w.alex.blobs().get(&manifest).unwrap();
            w.bob.put("", ObjectKind::Manifest, &manifest, &m).unwrap();
        }
        let chunks: Vec<Hash> = w
            .alex
            .manifest_of(&head)
            .unwrap()
            .entries()
            .iter()
            .flat_map(|e| e.chunks.iter().copied())
            .collect();
        let finished = w.bob.finish(
            "",
            &FinishBody {
                snapshots: vec![parent.to_hex(), head.to_hex()],
                lines: vec![FinishLine {
                    name: "feature".into(),
                    head: head.to_hex(),
                }],
                signatures: Vec::new(),
                more: false,
            },
        );
        (finished, chunks)
    }

    #[test]
    fn a_push_cannot_claim_chunks_another_project_holds() {
        let w = world();
        // Bob's private project holds every chunk of Alex's new version.
        {
            let mut r = w.bob.repo.lock().unwrap();
            let secret = r.create_project("secret").unwrap();
            let m = manifest(
                &r,
                &[
                    ("song.wav", noise(3_000_000, 1)),
                    ("extra.wav", noise(2_000_000, 9)),
                ],
            );
            r.commit(secret, "main", &m, by("bob", "private")).unwrap();
        }
        let (finished, chunks) = push_without_chunks(&w);
        let err = finished.unwrap_err();
        assert!(err.contains("was not uploaded"), "{err}");
        // Asked what it lacks, Bob asks for the private bytes rather than confirming he has them.
        let reply = w
            .bob
            .have(
                "",
                &HaveRequest {
                    snapshots: Vec::new(),
                    chunks: chunks.iter().map(|c| c.to_hex()).collect(),
                },
            )
            .unwrap();
        let extra = w
            .alex
            .manifest_of(&w.alex.line_head(w.alex_pid, "feature").unwrap().unwrap())
            .unwrap()
            .entries()
            .iter()
            .find(|e| e.path == "extra.wav")
            .unwrap()
            .chunks[0];
        assert!(reply.chunks.contains(&extra.to_hex()));
    }

    #[test]
    fn a_line_cannot_point_at_another_projects_version() {
        let w = world();
        let foreign = {
            let mut r = w.bob.repo.lock().unwrap();
            let secret = r.create_project("secret").unwrap();
            let m = manifest(&r, &[("private.txt", b"private".to_vec())]);
            r.commit(secret, "main", &m, by("bob", "private")).unwrap()
        };
        let err = w
            .bob
            .finish(
                "",
                &FinishBody {
                    snapshots: Vec::new(),
                    lines: vec![FinishLine {
                        name: "stolen".into(),
                        head: foreign.to_hex(),
                    }],
                    signatures: Vec::new(),
                    more: false,
                },
            )
            .unwrap_err();
        assert!(err.contains("was not sent"), "{err}");
    }

    #[test]
    fn a_chunk_already_in_the_project_is_not_sent_again() {
        let w = world();
        let head = w.alex.line_head(w.alex_pid, "feature").unwrap().unwrap();
        let shared = w
            .alex
            .manifest_of(&head)
            .unwrap()
            .entries()
            .iter()
            .find(|e| e.path == "song.wav")
            .unwrap()
            .chunks[0];
        let reply = w
            .bob
            .have(
                "",
                &HaveRequest {
                    snapshots: Vec::new(),
                    chunks: vec![shared.to_hex()],
                },
            )
            .unwrap();
        assert_empty!(reply.chunks);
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
        let m = r.manifest_of(&head).unwrap();
        for e in m.entries() {
            for c in &e.chunks {
                assert_eq!(Hash::of(&r.blobs().get(c).unwrap()), *c);
            }
        }
    }

    #[test]
    fn a_push_that_rewrote_history_is_noted_like_a_pull_and_followed() {
        let mut w = world();
        push_project(&w.alex, &w.bob, &w.uid, w.alex_pid, &["main".into()]).unwrap();
        let old = w.alex.line_head(w.alex_pid, "main").unwrap().unwrap();
        w.alex
            .purge(
                crate::repo::Confirmed::for_test(w.alex_pid),
                &["notes.txt".to_owned()],
                &HashSet::new(),
                std::time::Duration::from_secs(0),
            )
            .unwrap();
        let new = w.alex.line_head(w.alex_pid, "main").unwrap().unwrap();
        assert_ne!(old, new);
        push_project(&w.alex, &w.bob, &w.uid, w.alex_pid, &["main".into()]).unwrap();

        let r = w.bob.repo.lock().unwrap();
        assert_eq!(r.line_head(w.bob.pid, "main@alex").unwrap(), Some(new));
        let noted: Vec<_> = r
            .removals(w.bob.pid)
            .unwrap()
            .into_iter()
            .filter(|x| x.kind == crate::repo::RemovalKind::HistoryRewritten)
            .collect();
        assert_eq!(noted.len(), 1, "{noted:?}");
        assert_eq!(noted[0].old_head.as_deref(), Some(old.to_hex().as_str()));
        assert!(
            r.manifest_of(&old).is_ok(),
            "the old version stays readable"
        );
        drop(r);
        // Pushing the same again is quiet.
        push_project(&w.alex, &w.bob, &w.uid, w.alex_pid, &["main".into()]).unwrap();
        let r = w.bob.repo.lock().unwrap();
        assert_eq!(r.removals(w.bob.pid).unwrap().len(), 1);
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
    fn a_long_history_is_finished_in_batches_parents_first_with_its_signatures() {
        let (_da, mut alex) = node("alex");
        let pid = alex.create_project("album").unwrap();
        for i in 0..7u8 {
            let m = manifest(&alex, &[("take.txt", vec![i; 10])]);
            alex.commit(pid, "main", &m, by("alex", "take")).unwrap();
        }
        let uid = alex.project_uid("album").unwrap();
        let (_db, mut bob) = node("bob");
        let bpid = bob.create_project_with_uid("album", &uid).unwrap();
        let bob = Receiver::new(bob, bpid);
        let plan = plan_push(&alex, &bob, &uid, pid, &["main".into()]).unwrap();
        // Two at a time: four finishes, each needing only parents sent before it.
        let reply = finish_in_batches_after_objects(&alex, &bob, &uid, &plan, 2);
        assert_eq!(bob.finishes.load(Ordering::SeqCst), 4);
        assert_eq!(reply.lines, ["main@alex"]);
        let head = alex.line_head(pid, "main").unwrap().unwrap();
        let r = bob.repo.lock().unwrap();
        assert_eq!(r.line_head(bpid, "main@alex").unwrap(), Some(head));
        for id in alex.all_snapshot_ids().unwrap() {
            assert_eq!(
                r.signatures_of(&id).unwrap().len(),
                alex.node_signers().len(),
                "{id}"
            );
        }
    }

    /// Sends the plan's objects as `push_with_plan` does, then finishes `batch` versions at a time.
    fn finish_in_batches_after_objects(
        repo: &Repo,
        sink: &Receiver,
        uid: &str,
        plan: &PushPlan,
        batch: usize,
    ) -> FinishReply {
        for id in &plan.missing_snapshots {
            sink.put(
                uid,
                ObjectKind::Snapshot,
                id,
                &repo.blobs().get(id).unwrap(),
            )
            .unwrap();
            let m = repo.snapshot(id).unwrap().snapshot.manifest_id;
            sink.put(
                uid,
                ObjectKind::Manifest,
                &m,
                &repo.blobs().get(&m).unwrap(),
            )
            .unwrap();
        }
        for c in &plan.missing_chunks {
            sink.put(uid, ObjectKind::Chunk, c, &repo.blobs().get(c).unwrap())
                .unwrap();
        }
        finish_in_batches(repo, sink, uid, plan, batch).unwrap()
    }

    #[test]
    fn only_signatures_the_receiver_can_verify_are_sent() {
        let mut w = world();
        let head = w.alex.line_head(w.alex_pid, "feature").unwrap().unwrap();
        w.alex
            .store_signature_unchecked(&head, "future9:abcd", &"00".repeat(64))
            .unwrap();
        push_project(&w.alex, &w.bob, &w.uid, w.alex_pid, &["feature".into()]).unwrap();
        let r = w.bob.repo.lock().unwrap();
        let mut signers: Vec<String> = r
            .signatures_of(&head)
            .unwrap()
            .into_iter()
            .map(|s| s.0)
            .collect();
        signers.sort();
        assert_eq!(signers, w.alex.node_signers());
    }

    #[test]
    fn a_pushed_signature_in_an_unknown_algorithm_is_skipped_and_a_forged_one_refused() {
        let id = Hash::of(b"v");
        let sig = |signer: &str| FinishSig {
            snapshot: id.to_hex(),
            signer: signer.into(),
            sig: "00".repeat(64),
        };
        let future = FinishBody {
            signatures: vec![sig("future9:abcd")],
            ..Default::default()
        };
        assert_empty!(verified_signatures(&future, &|_| true).unwrap());
        let key = crate::identity::NodeKey::generate().public_key();
        let forged = FinishBody {
            signatures: vec![sig(&key)],
            ..Default::default()
        };
        assert!(verified_signatures(&forged, &|_| true).is_err());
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
            more: false,
        };
        assert!(w.bob.finish(&w.uid, &body).is_err());
        assert!(!bob_lines(&w).contains(&"feature@alex".to_owned()));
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
            more: false,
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
            more: false,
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
        let big = vec![0u8; usize::try_from(MAX_CHUNK_BYTES + 1).unwrap()];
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
