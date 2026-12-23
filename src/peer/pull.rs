//! Pulling a project's history from a paired node. **A pull only adds** (docs/sync.md, "A pull"):
//! objects are hash-checked and stored before any row refers to them, and the only lines it
//! creates or moves are `<line>@<peer>` mirrors.

use super::PeerRef;
use crate::failure::Failure;
use crate::identity::signin::HomeUser;
use crate::ingest::{normalize_relative, validate_paths};
use crate::model::{Hash, Manifest, Snapshot};
use crate::parallel::{retry, Attempt};
use crate::repo::Who;
use crate::repo::{
    Access, MetaMerge, MetaSet, PeerKind, Picture, PictureMerge, RemovalEvent, RemovalKind, Repo,
    MAX_PICTURE_COVER_BYTES,
};
use crate::store::{BlobStore, MAX_CHUNK};
use std::collections::{HashMap, HashSet};

const FETCH_THREADS: usize = 4;
const ATTEMPTS: u32 = 3;
const RETRY_STEP: std::time::Duration = std::time::Duration::from_millis(200);
pub(crate) const MAX_SNAPSHOT_BYTES: u64 = 1024 * 1024;
pub(crate) const MAX_MANIFEST_BYTES: u64 = 256 * 1024 * 1024;
pub(crate) const MAX_CHUNK_BYTES: u64 = 2 * MAX_CHUNK as u64;
/// A picture reply: the largest cover in base64, plus room for the rest of the record.
const MAX_PICTURE_BYTES: u64 = (MAX_PICTURE_COVER_BYTES as u64).div_ceil(3) * 4 + 64 * 1024;

pub trait Source: Sync {
    /// `(name, uid)` of the projects we may read.
    fn projects(&self) -> Result<Vec<(String, String)>, String>;
    /// The other node's own lines of a project.
    fn refs(&self, uid: &str) -> Result<Vec<(String, Option<Hash>)>, String>;
    /// Snapshot ids we lack, given heads we hold.
    fn since(&self, uid: &str, have: &[Hash]) -> Result<Vec<Hash>, String>;
    /// Signatures the peer holds for these snapshots: `(snapshot, signer, signature)`.
    fn signatures(&self, uid: &str, ids: &[Hash]) -> Result<Vec<(Hash, String, String)>, String>;
    /// One object, readable because of `snapshot`; at most `max` bytes.
    fn object(&self, uid: &str, id: &Hash, snapshot: &Hash, max: u64) -> Result<Vec<u8>, String>;
    /// The project's labels and notes; `None` from a node too old to have them.
    fn file_meta(&self, _uid: &str) -> Result<Option<MetaSet>, String> {
        Ok(None)
    }
    /// Who may use the project over there, by cross-node identity; `None` from a node too old to say.
    fn members(&self, _uid: &str) -> Result<Option<Vec<RemoteMember>>, String> {
        Ok(None)
    }
    /// The project's picture, its cover already checked against its hash; `None` from a node too
    /// old to send one.
    fn picture(&self, _uid: &str) -> Result<Option<Picture>, String> {
        Ok(None)
    }
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct RemoteMember {
    /// Home node public key; `user` is the account id there.
    pub home: String,
    pub user: HomeUser,
    pub name: String,
    pub access: Access,
}

#[derive(Clone, Copy, Debug)]
pub struct RemoteProject<'a> {
    pub name: &'a str,
    pub uid: &'a str,
}

#[derive(Debug, Default, PartialEq, Eq)]
pub struct ProjectPull {
    pub name: String,
    pub created: bool,
    pub snapshots: usize,
    pub chunks: usize,
    pub bytes: u64,
    pub unsigned: usize,
    /// New versions signed only by keys this node has not paired with.
    pub unknown_signer: usize,
    /// Mirror lines now present, with the version each points at.
    pub lines: Vec<(String, Hash)>,
    pub meta: MetaMerge,
    /// Why labels and notes were not synced this time (history still was).
    pub meta_skipped: Option<String>,
    pub picture: PictureMerge,
    /// Why the picture was not brought in step this time (history still was).
    pub picture_skipped: Option<String>,
    /// What the other node removed since the last pull. Everything stays here; this only says so.
    pub removals: Vec<Removed>,
    pub access: AccessChange,
    /// Why access was not brought along (history still was).
    pub access_skipped: Option<String>,
    /// The peer has no version of its own in a project new here, so nothing was made or copied:
    /// a node passes on only its own lines, never its copies of another node's.
    pub nothing_of_its_own: bool,
}

#[derive(Debug, Default, PartialEq, Eq)]
pub struct AccessChange {
    pub set: usize,
    /// People whose access the other node no longer lists, so it ended here.
    pub removed: usize,
    /// People with no account here yet: their access waits for their first sign-in.
    pub waiting: usize,
}

/// Something the other node removed that this pull noticed (and kept here).
#[derive(Debug, PartialEq, Eq)]
pub struct Removed {
    pub kind: RemovalKind,
    /// The line, as the other node names it.
    pub line: Option<String>,
    /// Where the mirror pointed before: kept here.
    pub old_head: Option<Hash>,
    pub new_head: Option<Hash>,
    /// For a rewrite: versions the other node no longer has, all still here.
    pub lost: usize,
}

impl Removed {
    pub fn from_record(repo: &Repo, r: &crate::repo::Removal) -> Result<Self, Failure> {
        let head = |s: &Option<String>| s.as_deref().and_then(|s| s.parse::<Hash>().ok());
        let (old_head, new_head) = (head(&r.old_head), head(&r.new_head));
        let lost = match (old_head, new_head) {
            (Some(o), Some(n)) if r.kind == RemovalKind::HistoryRewritten => {
                repo.versions_only_in(&o, &n)?
            }
            _ => 0,
        };
        Ok(Removed {
            kind: r.kind,
            line: r.line.clone(),
            old_head,
            new_head,
            lost,
        })
    }

    pub fn describe(&self, peer: &str) -> String {
        let short = |h: &Option<Hash>| h.map_or(String::new(), |h| h.to_hex()[..12].to_owned());
        let line = self.line.as_deref().unwrap_or("?");
        match self.kind {
            RemovalKind::LineDeleted => format!(
                "deleted on {peer}: line {line} (kept here at {})",
                short(&self.old_head)
            ),
            RemovalKind::HistoryRewritten => format!(
                "{peer} rewrote {line}: {} version(s) it no longer has are kept here",
                self.lost
            ),
            RemovalKind::Unshared => format!("{peer} no longer shares this project: kept here"),
        }
    }
}

/// Results in item order, or the first failure: after one, nothing more is asked of the peer.
fn par_fetch<T: Sync, R: Send>(
    items: &[T],
    f: impl Fn(&T) -> Result<R, Failure> + Sync,
) -> Result<Vec<R>, Failure> {
    crate::parallel::try_map(items, FETCH_THREADS, f)
        .into_iter()
        .flatten()
        .collect()
}

/// One project on the peer, read through `src`.
#[derive(Clone, Copy)]
struct Remote<'a> {
    src: &'a dyn Source,
    uid: &'a str,
}

impl Remote<'_> {
    /// Fetches one object and proves it is the one asked for. Retries transient failures; an
    /// object whose bytes don't hash to its id is never retried or stored.
    fn object(&self, id: &Hash, snapshot: &Hash, max: u64) -> Result<Vec<u8>, Failure> {
        let bytes = retry(ATTEMPTS, RETRY_STEP, || {
            self.src
                .object(self.uid, id, snapshot, max)
                .map_err(Attempt::Retry)
        })?;
        if Hash::of(&bytes) != *id {
            return Err(format!(
                "the peer sent object {id} with the wrong contents; nothing from it was stored"
            )
            .into());
        }
        Ok(bytes)
    }

    /// The peer's signatures on `ids`. A missing one is only noted later; one that doesn't verify
    /// means the peer is sending something forged or damaged, so the whole pull stops here.
    fn signatures(&self, ids: &[Hash]) -> Result<Vec<(Hash, String, String)>, Failure> {
        let mut sigs = Vec::new();
        // ~15 KB of ML-DSA signature per version: 100 keeps a reply well under the client's limit.
        for batch in ids.chunks(100) {
            for (id, signer, sig) in self.src.signatures(self.uid, batch)? {
                if !batch.contains(&id) {
                    continue;
                }
                if super::keep_signature(&id, &signer, &sig)? {
                    sigs.push((id, signer, sig));
                }
            }
        }
        Ok(sigs)
    }

    /// `todo` is `(chunk, snapshot that makes it readable)`; returns the bytes downloaded.
    fn chunks(
        &self,
        blobs: &dyn BlobStore,
        todo: &[(Hash, Hash)],
        on_done: &(dyn Fn(u64) + Sync),
    ) -> Result<u64, Failure> {
        let total = std::sync::atomic::AtomicU64::new(0);
        let results = par_fetch(todo, |(chunk, via)| {
            let bytes = self.object(chunk, via, MAX_CHUNK_BYTES)?;
            blobs.put(&bytes)?;
            let n = bytes.len() as u64;
            on_done(total.fetch_add(n, std::sync::atomic::Ordering::Relaxed) + n);
            Ok(n)
        })?;
        Ok(results.into_iter().sum())
    }

    /// Also fetches every ancestor not in `here`.
    fn snapshots(
        &self,
        repo: &Repo,
        wanted: Vec<Hash>,
        here: &HashSet<Hash>,
        fetch: Fetch,
    ) -> Result<Vec<(Hash, Snapshot)>, Failure> {
        let mut fetched: HashMap<Hash, Snapshot> = HashMap::new();
        let mut queue: Vec<Hash> = wanted;
        while !queue.is_empty() {
            let mut todo = Vec::new();
            let mut queued: HashSet<Hash> = HashSet::new();
            for id in queue.drain(..) {
                if !fetched.contains_key(&id) && queued.insert(id) && !here.contains(&id) {
                    todo.push(id);
                }
            }
            let results = par_fetch(&todo, |id| {
                self.object(id, id, MAX_SNAPSHOT_BYTES)
                    .and_then(|b| Snapshot::decode(&b).map(|s| (b, s)).map_err(Failure::from))
            })?;
            if fetched.len() + todo.len() > MAX_PULL_SNAPSHOTS {
                return Err(format!(
                    "the peer's history is longer than {MAX_PULL_SNAPSHOTS} versions; nothing was recorded"
                ).into());
            }
            for (id, r) in todo.iter().zip(results) {
                let (bytes, snap) = r;
                if fetch == Fetch::Store {
                    repo.blobs().put(&bytes)?;
                }
                queue.extend(snap.parents.iter().copied());
                fetched.insert(*id, snap);
            }
        }
        Ok(fetched.into_iter().collect())
    }

    /// Downloads and stores every chunk `snaps` need that the store lacks, after checking they
    /// fit in `room`. Returns how many chunks and bytes came in.
    fn store_missing(
        &self,
        blobs: &dyn BlobStore,
        snaps: &[(Hash, Snapshot)],
        room: Option<u64>,
        on_progress: &(dyn Fn(u64, u64) + Sync),
    ) -> Result<(usize, u64), Failure> {
        let (chunk_via, estimate) = self.missing_chunks(blobs, snaps, Fetch::Store)?;
        if let Some(room) = room {
            check_room(&chunk_via, &estimate, room)?;
        }
        let expected: u64 = chunk_via
            .keys()
            .map(|c| estimate.get(c).copied().unwrap_or(0))
            .sum();
        // Version by version: the peer keeps the file lists of only a few versions at hand, and
        // asking in no order makes it read one again for nearly every chunk.
        let order: HashMap<Hash, usize> = snaps
            .iter()
            .enumerate()
            .map(|(i, (id, _))| (*id, i))
            .collect();
        let mut todo: Vec<(Hash, Hash)> = chunk_via.into_iter().collect();
        todo.sort_unstable_by_key(|(_, via)| order.get(via).copied());
        on_progress(0, expected);
        let bytes = self.chunks(blobs, &todo, &|done| on_progress(done, expected))?;
        Ok((todo.len(), bytes))
    }

    /// Returns the chunks we lack, each with a snapshot that makes it readable, and a size estimate
    /// per chunk (file size / chunk count: exact only for single-chunk files).
    #[allow(clippy::type_complexity)]
    fn missing_chunks(
        &self,
        blobs: &dyn BlobStore,
        snaps: &[(Hash, Snapshot)],
        fetch: Fetch,
    ) -> Result<(HashMap<Hash, Hash>, HashMap<Hash, u64>), Failure> {
        let manifests = par_fetch(snaps, |(id, s)| {
            self.object(&s.manifest_id, id, MAX_MANIFEST_BYTES)
                .and_then(|b| {
                    let m = Manifest::decode(&b)?;
                    check_peer_manifest(&m)?;
                    if fetch == Fetch::Store {
                        blobs.put(&b)?;
                    }
                    Ok(m)
                })
        })?;
        let mut chunk_via: HashMap<Hash, Hash> = HashMap::new();
        let mut estimate: HashMap<Hash, u64> = HashMap::new();
        // Versions share most of their chunks; look each one up once, not once per version.
        let mut checked: HashSet<Hash> = HashSet::new();
        for ((id, _), m) in snaps.iter().zip(manifests) {
            for entry in m.entries() {
                let per_chunk = entry.size / (entry.chunks.len().max(1) as u64);
                for c in &entry.chunks {
                    if checked.insert(*c) && !blobs.has(c)? {
                        chunk_via.entry(*c).or_insert(*id);
                        estimate.insert(*c, per_chunk);
                    }
                }
            }
        }
        Ok((chunk_via, estimate))
    }
}

/// With `room`, refuses before downloading when the new data would need more bytes than that.
#[cfg(test)]
pub fn pull_project(
    repo: &mut Repo,
    src: &dyn Source,
    peer: PeerRef,
    project: RemoteProject,
    room: Option<u64>,
) -> Result<ProjectPull, Failure> {
    pull_project_reporting(repo, src, peer, project, room, &|_, _| {})
}

/// `on_progress(done, expected)` runs before the first chunk and after each; `expected` is
/// estimated from file sizes.
pub fn pull_project_reporting(
    repo: &mut Repo,
    src: &dyn Source,
    peer: PeerRef,
    project: RemoteProject,
    room: Option<u64>,
    on_progress: &(dyn Fn(u64, u64) + Sync),
) -> Result<ProjectPull, Failure> {
    let uid = project.uid;
    // Reads first: nothing is created until we know the peer answers.
    let refs = src.refs(uid)?;
    let existing = repo.project_by_uid(uid)?.map(|(pid, _)| pid);
    if existing.is_none() && refs.iter().all(|(_, head)| head.is_none()) {
        return Ok(ProjectPull {
            name: project.name.to_owned(),
            nothing_of_its_own: true,
            ..Default::default()
        });
    }
    let have = match existing {
        Some(pid) => repo.mirror_heads(pid, peer.pubkey)?,
        None => Vec::new(),
    };
    let wanted = src.since(uid, &have)?;
    // Labels and notes are a convenience: failing to read them never stops a pull of history.
    let meta = src.file_meta(uid);
    // So is the picture (docs/sync.md, "Project pictures").
    let picture = src.picture(uid);
    // On a first clone the member list decides who owns the copy, so failing to read it stops
    // the pull; later it only skips bringing access in step.
    let members = src.members(uid);
    if let (None, Err(why)) = (existing, &members) {
        return Err(format!("could not read who may use the project: {why}").into());
    }

    let here = history_here(repo, existing)?;
    let remote = Remote { src, uid };
    let snaps = remote.snapshots(repo, wanted, &here, Fetch::Store)?;
    let ids: Vec<Hash> = snaps.iter().map(|(h, _)| *h).collect();
    check_heads(&refs, &ids, &here)?;
    let sigs = remote.signatures(&ids)?;
    let (chunks, bytes) = remote.store_missing(repo.blobs(), &snaps, room, on_progress)?;

    // Everything is stored and verified: now, and only now, the database learns about it.
    let (pid, name, first_access) = match existing {
        Some(pid) => (pid, project.name.to_owned(), AccessChange::default()),
        None => create_mirrored_project(
            repo,
            peer,
            project,
            members.as_ref().ok().and_then(Option::as_deref),
        )?,
    };
    repo.import_snapshots(pid, &snaps)?;
    repo.import_signatures(&sigs)?;
    let (unsigned, unknown_signer) = count_unverified(repo, &ids)?;
    let known: HashSet<Hash> = ids.into_iter().collect();
    let removals = if existing.is_some() {
        note_removals(repo, pid, peer, &refs)?
    } else {
        Vec::new()
    };
    let known: HashSet<Hash> = known.union(&here).copied().collect();
    let lines = record_mirror_lines(repo, pid, peer, refs, &known)?;
    let mut report = ProjectPull {
        name,
        created: existing.is_none(),
        snapshots: snaps.len(),
        chunks,
        bytes,
        unsigned,
        unknown_signer,
        lines,
        removals,
        access: first_access,
        ..Default::default()
    };
    // Access is kept in step on every pull only between one person's own nodes; from anyone
    // else it was taken once, at the first clone (docs/sync-model.md).
    if existing.is_some() && peer.kind == PeerKind::Same {
        match &members {
            Ok(Some(list)) => {
                report.access = apply_members(repo, pid, peer, list, Unlisted::Remove)?
            }
            Ok(None) => {}
            Err(why) => report.access_skipped = Some(why.clone()),
        }
    }
    // The one merge into local state; nothing can be lost (docs/sync.md, "Labels and notes").
    match meta {
        Ok(Some(set)) => report.meta = repo.file_meta_merge(pid, &set)?,
        Ok(None) => {}
        Err(why) => report.meta_skipped = Some(why),
    }
    match picture.and_then(|p| match p {
        Some(p) => repo.picture_adopt(pid, &p).map_err(|e| e.to_string()),
        None => Ok(PictureMerge::Same),
    }) {
        Ok(merge) => report.picture = merge,
        Err(why) => {
            log_warn!("peer", "picture of {} not synced: {why}", report.name);
            report.picture_skipped = Some(why);
        }
    }
    Ok(report)
}

/// `ReadOnly` is for a preview, which must leave no trace.
#[derive(Clone, Copy, PartialEq, Eq)]
enum Fetch {
    Store,
    ReadOnly,
}

/// Refuses before downloading a byte when the new data can't fit (the storage limit or the
/// drive). The estimate uses file sizes, so it can overstate but never understate by much.
fn check_room(
    chunk_via: &HashMap<Hash, Hash>,
    estimate: &HashMap<Hash, u64>,
    room: u64,
) -> Result<(), Failure> {
    let needed: u64 = chunk_via
        .keys()
        .map(|c| estimate.get(c).copied().unwrap_or(0))
        .sum();
    if needed > room {
        return Err(format!(
            "not enough room: this pull needs about {} and only {} is available under the storage limit; no file data was downloaded",
            crate::human::bytes(needed),
            crate::human::bytes(room)
        )
        .into());
    }
    Ok(())
}

/// A new project for a pulled one, named as the peer names it unless that name is taken here.
fn create_mirrored_project(
    repo: &mut Repo,
    peer: PeerRef,
    project: RemoteProject,
    members: Option<&[RemoteMember]>,
) -> Result<(crate::repo::ProjectId, String, AccessChange), Failure> {
    let name = if repo.project_id(project.name).is_ok() {
        format!("{}@{}", project.name, peer.name)
    } else {
        project.name.to_owned()
    };
    let pid = repo.create_project_with_uid(&name, project.uid)?;
    let change = match members {
        // The source's people own the copy (now, or at first sign-in); this node's admins get at
        // least viewer, so they can always see and remove it.
        Some(list) => {
            let change = apply_members(repo, pid, peer, list, Unlisted::Keep)?;
            for admin in repo
                .list_users()?
                .into_iter()
                .filter(|u| u.role == crate::repo::Role::Admin)
            {
                if repo.access(
                    pid,
                    Who {
                        user_id: admin.id,
                        role: crate::repo::Role::Admin,
                    },
                )? == Access::None
                {
                    repo.set_member_by_id(pid, admin.id, Access::Viewer)?;
                }
            }
            change
        }
        // A node too old to list members: every admin here owns it, or it would be invisible.
        None => {
            repo.grant_admins_owner(pid)?;
            AccessChange::default()
        }
    };
    Ok((pid, name, change))
}

/// What happens to access an earlier pull brought that the peer no longer lists.
#[derive(Clone, Copy, PartialEq, Eq)]
enum Unlisted {
    Remove,
    Keep,
}

/// People are matched by home node and account id, never by name; the rest wait as claims.
/// Local grants are never touched.
fn apply_members(
    repo: &mut Repo,
    pid: crate::repo::ProjectId,
    peer: PeerRef,
    list: &[RemoteMember],
    unlisted: Unlisted,
) -> Result<AccessChange, Failure> {
    let mut change = AccessChange::default();
    let (mut people, mut claims) = (HashSet::new(), HashSet::new());
    for m in list {
        if m.access == Access::None || m.name.is_empty() || m.name.len() > 200 {
            continue;
        }
        if let Some(user) = repo.user_for_identity(&m.home, m.user)? {
            people.insert(user);
            if repo.set_member_via(pid, user, m.access, peer.pubkey)? {
                change.set += 1;
            }
        } else {
            claims.insert((m.home.clone(), m.user));
            let claim = crate::repo::Claim {
                home_node: &m.home,
                home_user: m.user,
                name: &m.name,
                access: m.access,
            };
            repo.add_claim(pid, &claim, peer.pubkey)?;
            change.waiting += 1;
        }
    }
    if unlisted == Unlisted::Remove {
        for (user, _) in repo.members_via(pid, peer.pubkey)? {
            if !people.contains(&user) && repo.remove_member_via(pid, user, peer.pubkey)? {
                change.removed += 1;
            }
        }
        for (home, user) in repo.claims_via(pid, peer.pubkey)? {
            if !claims.contains(&(home.clone(), user)) {
                repo.remove_claim(pid, &home, user)?;
            }
        }
    }
    Ok(change)
}

/// How many of `ids` nobody signed, and how many only keys this node has not paired with signed.
fn count_unverified(repo: &Repo, ids: &[Hash]) -> Result<(usize, usize), Failure> {
    let (mut unsigned, mut unknown_signer) = (0, 0);
    for status in repo.signature_status(ids)?.into_values() {
        match status {
            crate::repo::SigStatus::Unsigned => unsigned += 1,
            crate::repo::SigStatus::UnknownKey(_) => unknown_signer += 1,
            _ => {}
        }
    }
    Ok((unsigned, unknown_signer))
}

/// Records lines the peer deleted or rewrote; the mirrors and old versions stay. Returns only
/// events not seen before, so a second pull is quiet.
fn note_removals(
    repo: &mut Repo,
    pid: crate::repo::ProjectId,
    peer: PeerRef,
    refs: &[(String, Option<Hash>)],
) -> Result<Vec<Removed>, Failure> {
    let theirs: HashMap<&str, Option<Hash>> = refs.iter().map(|(l, h)| (l.as_str(), *h)).collect();
    let mut out = Vec::new();
    for (line, old) in repo.mirror_line_heads(pid, peer.pubkey)? {
        let old_hex = old.to_hex();
        match theirs.get(line.as_str()).copied().flatten() {
            None => {
                if repo.record_removal(
                    peer.pubkey,
                    pid,
                    RemovalEvent::LineDeleted {
                        line: &line,
                        old_head: &old_hex,
                    },
                )? {
                    out.push(Removed {
                        kind: RemovalKind::LineDeleted,
                        line: Some(line),
                        old_head: Some(old),
                        new_head: None,
                        lost: 0,
                    });
                }
            }
            Some(new)
                if new != old && repo.has_snapshot(&new)? && !repo.is_ancestor(&old, &new)? =>
            {
                let new_hex = new.to_hex();
                if repo.record_removal(
                    peer.pubkey,
                    pid,
                    RemovalEvent::HistoryRewritten {
                        line: &line,
                        old_head: &old_hex,
                        new_head: &new_hex,
                    },
                )? {
                    let lost = repo.versions_only_in(&old, &new)?;
                    out.push(Removed {
                        kind: RemovalKind::HistoryRewritten,
                        line: Some(line),
                        old_head: Some(old),
                        new_head: Some(new),
                        lost,
                    });
                }
            }
            Some(_) => {}
        }
    }
    for r in &out {
        log_info!("peer", "{} (project {pid})", r.describe(peer.name));
    }
    Ok(out)
}

/// Projects here that were copied from `peer` but are not in what it lists now: it stopped
/// sharing them or deleted them. Records that once; nothing is touched. Returns their names.
pub fn note_unshared(
    repo: &mut Repo,
    peer: PeerRef,
    listed: &[(String, String)],
) -> Result<Vec<String>, Failure> {
    let uids: HashSet<&str> = listed.iter().map(|(_, u)| u.as_str()).collect();
    let mut names = Vec::new();
    for (pid, name, uid) in repo.projects_mirrored_from(peer.pubkey)? {
        if uids.contains(uid.as_str()) {
            continue;
        }
        if repo.record_removal(peer.pubkey, pid, RemovalEvent::Unshared)? {
            log_info!("peer", "{} no longer shares {name:?}: kept here", peer.name);
            names.push(name);
        }
    }
    Ok(names)
}

/// This project's history only: a version held only by another project must be sent again.
/// why: docs/decisions/2026-11-30-peer-project-scoped-references.md
fn history_here(
    repo: &Repo,
    existing: Option<crate::repo::ProjectId>,
) -> Result<HashSet<Hash>, Failure> {
    Ok(match existing {
        Some(pid) => repo.project_history(pid)?.0,
        None => HashSet::new(),
    })
}

/// Refuses, before anything is recorded, a line name that can't be kept, and a line head the peer
/// neither sent nor that is already in this project.
fn check_heads(
    refs: &[(String, Option<Hash>)],
    sent: &[Hash],
    here: &HashSet<Hash>,
) -> Result<(), Failure> {
    for (line, head) in refs {
        if !super::usable_line_name(line) {
            return Err("the peer sent a line with an unusable name; nothing was recorded".into());
        }
        if let Some(h) = head {
            if !here.contains(h) && !sent.contains(h) {
                return Err(format!(
                    "the peer's line {line:?} points at a version it did not send; nothing was recorded"
                )
                .into());
            }
        }
    }
    Ok(())
}

/// Points a `<line>@<peer>` mirror at each of the peer's line heads, all of which must be in
/// `known` (just pulled, or already in this project).
fn record_mirror_lines(
    repo: &mut Repo,
    pid: crate::repo::ProjectId,
    peer: PeerRef,
    refs: Vec<(String, Option<Hash>)>,
    known: &HashSet<Hash>,
) -> Result<Vec<(String, Hash)>, Failure> {
    let mut lines = Vec::new();
    for (line, head) in refs {
        let Some(head) = head else { continue };
        if !known.contains(&head) {
            return Err(
                format!("the peer's line {line:?} points at a version it did not send").into(),
            );
        }
        let mirror = format!("{line}@{}", peer.name);
        repo.set_mirror_line(pid, &mirror, &line, peer.pubkey, &head)?;
        lines.push((mirror, head));
    }
    Ok(lines)
}

/// What a fetch would bring, worked out without storing or changing anything.
#[derive(Debug, Default, PartialEq, Eq, serde::Serialize)]
pub struct PullPreview {
    pub project: String,
    pub new_project: bool,
    pub snapshots: usize,
    pub chunks: usize,
    /// About how many bytes would be downloaded (see [`Remote::missing_chunks`]).
    pub est_bytes: u64,
    pub lines: Vec<PreviewLine>,
    /// A pull would replace this node's picture with a different one (docs/sync.md, "Project
    /// pictures"). False when the peer can't say.
    pub picture_differs: bool,
    /// As [`ProjectPull::nothing_of_its_own`]: a pull would make and copy nothing.
    pub nothing_of_its_own: bool,
}

#[derive(Debug, PartialEq, Eq, serde::Serialize)]
pub struct PreviewLine {
    pub line: String,
    pub head: String,
    /// `new`, `updated` or `same`, compared with the copy `<line>@<peer>` already held.
    pub change: &'static str,
}

/// Reads only: declining after the preview leaves the node exactly as it was.
pub fn preview_pull(
    repo: &Repo,
    src: &dyn Source,
    peer_pubkey: &crate::identity::PubKey,
    project: RemoteProject,
) -> Result<PullPreview, Failure> {
    let RemoteProject {
        name: remote_name,
        uid,
    } = project;
    let refs = src.refs(uid)?;
    let existing = repo.project_by_uid(uid)?;
    let have = match &existing {
        Some((pid, _)) => repo.mirror_heads(*pid, peer_pubkey)?,
        None => Vec::new(),
    };
    let held: HashMap<String, Hash> = match &existing {
        Some((pid, _)) => repo
            .mirror_line_heads(*pid, peer_pubkey)?
            .into_iter()
            .collect(),
        None => HashMap::new(),
    };
    let wanted = src.since(uid, &have)?;
    let here = history_here(repo, existing.as_ref().map(|(pid, _)| *pid))?;
    let remote = Remote { src, uid };
    let snaps = remote.snapshots(repo, wanted, &here, Fetch::ReadOnly)?;
    let (chunk_via, estimate) = remote.missing_chunks(repo.blobs(), &snaps, Fetch::ReadOnly)?;
    let lines = refs
        .into_iter()
        .filter_map(|(line, head)| {
            let head = head?;
            let change = match held.get(&line) {
                None => "new",
                Some(h) if *h == head => "same",
                Some(_) => "updated",
            };
            Some(PreviewLine {
                line,
                head: head.to_hex(),
                change,
            })
        })
        .collect::<Vec<_>>();
    let nothing_of_its_own = existing.is_none() && lines.is_empty();
    let picture_differs = match &existing {
        Some((pid, _)) => match src.picture(uid) {
            Ok(Some(theirs)) => repo.picture_would_change(*pid, &theirs).unwrap_or(false),
            Ok(None) | Err(_) => false,
        },
        None => false,
    };
    Ok(PullPreview {
        project: remote_name.to_owned(),
        new_project: existing.is_none(),
        snapshots: snaps.len(),
        chunks: chunk_via.len(),
        est_bytes: chunk_via
            .keys()
            .map(|c| estimate.get(c).copied().unwrap_or(0))
            .sum(),
        lines,
        picture_differs,
        nothing_of_its_own,
    })
}

pub struct HttpSource<'a> {
    pub http: &'a crate::net::http::Http,
    pub signer: crate::identity::SignFor<'a>,
}

use crate::net::http::Reply;
use crate::platform::now_secs as now;

/// A project uid as nodes make them (32 lowercase hex digits); it goes into request paths.
fn is_uid(s: &str) -> bool {
    s.len() == 32 && s.bytes().all(|b| matches!(b, b'0'..=b'9' | b'a'..=b'f'))
}

fn parse_projects(b: &serde_json::Value) -> Result<Vec<(String, String)>, String> {
    let list = b["projects"]
        .as_array()
        .ok_or("the peer's project list was not understood")?;
    list.iter()
        .map(|p| match (p["name"].as_str(), p["uid"].as_str()) {
            (Some(name), Some(uid)) if is_uid(uid) => Ok((name.to_owned(), uid.to_owned())),
            _ => Err(format!("the peer's project list was not understood: {p}")),
        })
        .collect()
}

/// An unknown access level (a newer peer) skips that member with a log line; anything else that
/// is not understood fails the list, so a pull never quietly drops a grant.
fn parse_members(list: &[serde_json::Value]) -> Result<Vec<RemoteMember>, String> {
    let mut out = Vec::new();
    for m in list {
        let (Some(home), Some(user), Some(name), Some(access)) = (
            m["home"].as_str(),
            m["user"].as_i64(),
            m["name"].as_str(),
            m["access"].as_str(),
        ) else {
            return Err(format!("the peer's member list was not understood: {m}"));
        };
        let Ok(access) = Access::parse_grantable(access) else {
            log_warn!(
                "peer",
                "skipping member {name} of {home}: unknown access {access:?}"
            );
            continue;
        };
        out.push(RemoteMember {
            home: home.to_owned(),
            user: HomeUser::new(user),
            name: name.to_owned(),
            access,
        });
    }
    Ok(out)
}

impl Source for HttpSource<'_> {
    fn projects(&self) -> Result<Vec<(String, String)>, String> {
        let b = Reply::into_body(self.http.signed(
            "GET",
            "/api/peer/hello",
            None,
            &self.signer,
            now(),
        )?)?;
        parse_projects(&b)
    }

    fn refs(&self, uid: &str) -> Result<Vec<(String, Option<Hash>)>, String> {
        let b = Reply::into_body(self.http.signed(
            "GET",
            &format!("/api/peer/projects/{uid}/refs"),
            None,
            &self.signer,
            now(),
        )?)?;
        b["lines"]
            .as_array()
            .ok_or("the peer's line list was not understood")?
            .iter()
            .map(|l| {
                let name = l["name"].as_str().ok_or("a line had no name")?.to_owned();
                let head = match l["head"].as_str() {
                    Some(h) => Some(
                        h.parse::<Hash>()
                            .map_err(|_| "a line head was not a valid id")?,
                    ),
                    None => None,
                };
                Ok((name, head))
            })
            .collect::<Result<_, &str>>()
            .map_err(str::to_owned)
    }

    fn since(&self, uid: &str, have: &[Hash]) -> Result<Vec<Hash>, String> {
        let body =
            serde_json::json!({ "have": have.iter().map(|h| h.to_hex()).collect::<Vec<_>>() });
        let b = Reply::into_body(self.http.signed(
            "POST",
            &format!("/api/peer/projects/{uid}/since"),
            Some(&body),
            &self.signer,
            now(),
        )?)?;
        b["snapshots"]
            .as_array()
            .ok_or("the peer's snapshot list was not understood")?
            .iter()
            .map(|h| {
                h.as_str()
                    .and_then(|s| s.parse::<Hash>().ok())
                    .ok_or("a snapshot id was not valid")
            })
            .collect::<Result<_, &str>>()
            .map_err(str::to_owned)
    }

    fn signatures(&self, uid: &str, ids: &[Hash]) -> Result<Vec<(Hash, String, String)>, String> {
        let body = serde_json::json!({
            "snapshots": ids.iter().map(|h| h.to_hex()).collect::<Vec<_>>(),
            "algs": crate::identity::Alg::supported_names(),
        });
        let b = Reply::into_body(self.http.signed(
            "POST",
            &format!("/api/peer/projects/{uid}/signatures"),
            Some(&body),
            &self.signer,
            now(),
        )?)?;
        b["signatures"]
            .as_array()
            .ok_or("the peer's signature list was not understood")?
            .iter()
            .map(|x| {
                let id = x["snapshot"].as_str().and_then(|s| s.parse::<Hash>().ok());
                match (id, x["signer"].as_str(), x["sig"].as_str()) {
                    (Some(id), Some(signer), Some(sig)) => {
                        Ok((id, signer.to_owned(), sig.to_owned()))
                    }
                    _ => Err("a signature was not understood".to_owned()),
                }
            })
            .collect()
    }

    fn file_meta(&self, uid: &str) -> Result<Option<MetaSet>, String> {
        let r = self.http.signed(
            "GET",
            &format!("/api/peer/projects/{uid}/filemeta?comments=1"),
            None,
            &self.signer,
            now(),
        )?;
        if r.status == 404 {
            return Ok(None);
        }
        serde_json::from_value(Reply::into_body(r)?)
            .map(Some)
            .map_err(|_| "the peer's labels and notes were not understood".to_owned())
    }

    fn members(&self, uid: &str) -> Result<Option<Vec<RemoteMember>>, String> {
        let r = self.http.signed(
            "GET",
            &format!("/api/peer/projects/{uid}/members"),
            None,
            &self.signer,
            now(),
        )?;
        if r.status == 404 {
            // An older node without the route (an unshared project fails on `refs` instead).
            return Ok(None);
        }
        let body = Reply::into_body(r)?;
        let list = body["members"]
            .as_array()
            .ok_or("the peer's member list was not understood")?;
        Ok(Some(parse_members(list)?))
    }

    fn picture(&self, uid: &str) -> Result<Option<Picture>, String> {
        let got = self.http.signed_get_bytes(
            &format!("/api/peer/projects/{uid}/picture"),
            &self.signer,
            now(),
            MAX_PICTURE_BYTES,
        );
        match got {
            Ok(body) => serde_json::from_slice(&body)
                .map(Some)
                .map_err(|_| "the peer's picture was not understood".to_owned()),
            // An older node without the route (an unshared project fails on `refs` instead).
            Err(crate::net::error::ClientError::Server { status: 404, .. }) => Ok(None),
            Err(e) => Err(e.into()),
        }
    }

    fn object(&self, uid: &str, id: &Hash, snapshot: &Hash, max: u64) -> Result<Vec<u8>, String> {
        self.http
            .signed_get_bytes(
                &format!("/api/peer/projects/{uid}/objects/{id}?in={snapshot}"),
                &self.signer,
                now(),
                max,
            )
            .map_err(String::from)
    }
}

/// Most versions one pull will fetch. A peer can make up endless valid ancestors, each of which
/// must hash correctly but costs us a request and some memory.
const MAX_PULL_SNAPSHOTS: usize = 200_000;

/// Untrusted: its paths reach checkouts and zips, so the whole pull fails unless they pass the
/// cross-platform path rules (docs/spec.md §8) that ingest and upload enforce.
pub(crate) fn check_peer_manifest(m: &Manifest) -> Result<(), Failure> {
    let mut paths: Vec<String> = Vec::with_capacity(m.entries().len() + m.dirs().len());
    for e in m.entries() {
        paths.push(e.path.clone());
        // Sizes can only be fully checked once chunks arrive; this catches the impossible ones.
        let max = (e.chunks.len() as u64).saturating_mul(u64::from(MAX_CHUNK));
        if (e.size == 0) != e.chunks.is_empty() || e.size > max {
            return Err(format!(
                "the peer sent a manifest whose file {:?} has an impossible size; nothing was recorded",
                e.path
            ).into());
        }
    }
    paths.extend(m.dirs().iter().cloned());
    for p in &paths {
        match normalize_relative(p) {
            Ok(n) if n == *p => {}
            _ => {
                return Err(format!(
                    "the peer sent a manifest with an unsafe path {p:?}; nothing was recorded"
                )
                .into())
            }
        }
    }
    if let Some(problem) = validate_paths(&paths).into_iter().next() {
        return Err(format!(
            "the peer sent a manifest that cannot be checked out on every platform ({problem}); nothing was recorded"
        ).into());
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::super::testkit::{manifest, node, noise};
    use super::*;
    use crate::identity::PubKey;
    use crate::model::ManifestEntry;
    use crate::repo::testkit::by;

    #[test]
    fn a_peer_project_list_with_a_bad_entry_is_refused_not_trimmed() {
        let uid = "0123456789abcdef0123456789abcdef";
        let ok = serde_json::json!({"projects": [{"name": "album", "uid": uid}]});
        assert_eq!(
            parse_projects(&ok).unwrap(),
            [("album".to_owned(), uid.to_owned())]
        );
        for bad in [
            serde_json::json!({"projects": [{"name": "album"}]}),
            serde_json::json!({"projects": [{"name": "album", "uid": "../../api/x"}]}),
            serde_json::json!({}),
        ] {
            assert!(parse_projects(&bad).is_err(), "{bad}");
        }
    }

    #[test]
    fn a_peer_member_list_fails_on_a_broken_entry_and_skips_only_unknown_access() {
        let m = |access: serde_json::Value| serde_json::json!({"home": "h", "user": 1, "name": "Ana", "access": access});
        assert_eq!(parse_members(&[m("editor".into())]).unwrap().len(), 1);
        assert_eq!(
            parse_members(&[m("some-future-level".into())])
                .unwrap()
                .len(),
            0
        );
        assert!(parse_members(&[m(serde_json::Value::Null)]).is_err());
        assert!(parse_members(&[
            serde_json::json!({"home": "h", "name": "Ana", "access": "editor"})
        ])
        .is_err());
    }
    use crate::repo::ProjectId;
    use crate::repo::UserId;
    use crate::repo::Who;

    use std::sync::atomic::AtomicBool;
    use std::sync::atomic::{AtomicUsize, Ordering};
    use std::sync::Mutex;
    use tempfile::TempDir;

    static KEY: std::sync::LazyLock<PubKey> =
        std::sync::LazyLock::new(|| PubKey::for_test("pk-of-a"));

    fn manifest_of(paths: &[&str]) -> Manifest {
        let entries = paths
            .iter()
            .map(|p| ManifestEntry {
                path: (*p).to_owned(),
                size: 1,
                executable: false,
                file_hash: Hash::of(p.as_bytes()),
                chunks: vec![Hash::of(p.as_bytes())],
            })
            .collect();
        Manifest::new(entries).unwrap()
    }

    #[test]
    fn peer_manifests_with_unsafe_paths_are_rejected() {
        assert!(check_peer_manifest(&manifest_of(&["a/b.wav", "c.txt"])).is_ok());
        for bad in [
            "../evil", "/etc/x", "a/../b", "a\\b", "C:/x", "con.txt", "x:stream", "trail.",
        ] {
            assert!(
                check_peer_manifest(&manifest_of(&[bad])).is_err(),
                "{bad} should be rejected"
            );
        }
        assert!(check_peer_manifest(&manifest_of(&["Kick.wav", "kick.wav"])).is_err());
    }

    struct Fake {
        repo: Mutex<Repo>,
        uid: String,
        corrupt_chunks: AtomicBool,
        /// Chunk requests served before every later one fails.
        fail_chunks_after: AtomicUsize,
        chunk_requests: AtomicUsize,
        fail_all_chunks: AtomicBool,
        forge_signatures: AtomicBool,
        drop_signatures: AtomicBool,
        /// Adds a signature in an algorithm no build knows yet, beside each real one.
        future_signatures: AtomicBool,
        fail_meta: AtomicBool,
        picture: Mutex<FakePicture>,
        /// Members as told to a pairing of this kind; `None` is a node without the route.
        members_kind: Mutex<Option<PeerKind>>,
        extra_ref: Mutex<Option<(String, Hash)>>,
    }

    #[derive(Clone, Copy, PartialEq, Eq)]
    enum FakePicture {
        Served,
        Missing,
        Unreadable,
        NotPng,
    }

    impl Fake {
        fn new(repo: Repo, project: &str) -> Self {
            let uid = repo.project_uid(project).unwrap();
            Self {
                repo: Mutex::new(repo),
                uid,
                corrupt_chunks: AtomicBool::new(false),
                fail_chunks_after: AtomicUsize::new(usize::MAX),
                chunk_requests: AtomicUsize::new(0),
                fail_all_chunks: AtomicBool::new(false),
                forge_signatures: AtomicBool::new(false),
                drop_signatures: AtomicBool::new(false),
                future_signatures: AtomicBool::new(false),
                fail_meta: AtomicBool::new(false),
                picture: Mutex::new(FakePicture::Served),
                members_kind: Mutex::new(None),
                extra_ref: Mutex::new(None),
            }
        }
        fn pid(&self, r: &Repo) -> ProjectId {
            r.project_by_uid(&self.uid).unwrap().unwrap().0
        }
    }

    impl Source for Fake {
        fn projects(&self) -> Result<Vec<(String, String)>, String> {
            let r = self.repo.lock().unwrap();
            Ok(vec![(
                r.project_by_uid(&self.uid).unwrap().unwrap().1,
                self.uid.clone(),
            )])
        }
        fn refs(&self, _: &str) -> Result<Vec<(String, Option<Hash>)>, String> {
            let r = self.repo.lock().unwrap();
            let mut refs = r.local_refs(self.pid(&r)).map_err(|e| e.to_string())?;
            if let Some((name, head)) = self.extra_ref.lock().unwrap().clone() {
                refs.push((name, Some(head)));
            }
            Ok(refs)
        }
        fn since(&self, _: &str, have: &[Hash]) -> Result<Vec<Hash>, String> {
            let r = self.repo.lock().unwrap();
            r.snapshots_since(self.pid(&r), have)
                .map_err(|e| e.to_string())
        }
        fn signatures(&self, _: &str, ids: &[Hash]) -> Result<Vec<(Hash, String, String)>, String> {
            let r = self.repo.lock().unwrap();
            let mut out = Vec::new();
            for id in ids {
                if self.drop_signatures.load(Ordering::SeqCst) {
                    continue;
                }
                for (signer, sig) in r.signatures_of(id).map_err(|e| e.to_string())? {
                    let sig = if self.forge_signatures.load(Ordering::SeqCst) {
                        "00".repeat(64)
                    } else {
                        sig
                    };
                    out.push((*id, signer, sig));
                }
                if self.future_signatures.load(Ordering::SeqCst) {
                    out.push((*id, "future9:abcd".into(), "00".repeat(64)));
                }
            }
            Ok(out)
        }
        fn members(&self, _: &str) -> Result<Option<Vec<RemoteMember>>, String> {
            let Some(kind) = *self.members_kind.lock().unwrap() else {
                return Ok(None);
            };
            let r = self.repo.lock().unwrap();
            let list = r
                .members_for_peer(self.pid(&r), kind)
                .map_err(|e| e.to_string())?;
            Ok(Some(
                list.into_iter()
                    .map(|(home, user, name, access)| RemoteMember {
                        home,
                        user,
                        name,
                        access,
                    })
                    .collect(),
            ))
        }
        fn picture(&self, _: &str) -> Result<Option<Picture>, String> {
            let r = self.repo.lock().unwrap();
            let mut p = r.picture_export(self.pid(&r)).map_err(|e| e.to_string())?;
            match *self.picture.lock().unwrap() {
                FakePicture::Served => Ok(Some(p)),
                FakePicture::Missing => Ok(None),
                FakePicture::Unreadable => Err("connection reset".into()),
                FakePicture::NotPng => {
                    p.version += 10;
                    p.cover = Some(b"GIF89a".to_vec());
                    Ok(Some(p))
                }
            }
        }
        fn file_meta(&self, _: &str) -> Result<Option<MetaSet>, String> {
            if self.fail_meta.load(Ordering::SeqCst) {
                return Err("connection reset".into());
            }
            let r = self.repo.lock().unwrap();
            r.file_meta_export(self.pid(&r))
                .map(Some)
                .map_err(|e| e.to_string())
        }
        fn object(&self, _: &str, id: &Hash, snap: &Hash, _: u64) -> Result<Vec<u8>, String> {
            let r = self.repo.lock().unwrap();
            let info = r.snapshot(snap).map_err(|e| e.to_string())?;
            let is_chunk = *id != *snap && *id != info.snapshot.manifest_id;
            if is_chunk {
                let n = self.chunk_requests.fetch_add(1, Ordering::SeqCst);
                if self.fail_all_chunks.load(Ordering::SeqCst)
                    || n >= self.fail_chunks_after.load(Ordering::SeqCst)
                {
                    return Err("connection reset".into());
                }
            }
            let mut b = r.blobs().get(id).map_err(|e| e.to_string())?;
            if is_chunk && self.corrupt_chunks.load(Ordering::SeqCst) {
                b[0] ^= 1;
            }
            Ok(b)
        }
    }

    fn at_alice() -> PeerRef<'static> {
        PeerRef {
            name: "alice",
            pubkey: &KEY,
            kind: PeerKind::Other,
        }
    }

    fn album(src: &Fake) -> RemoteProject<'_> {
        RemoteProject {
            name: "album",
            uid: &src.uid,
        }
    }

    fn pull(local: &mut Repo, src: &Fake) -> Result<ProjectPull, Failure> {
        pull_project(local, src, at_alice(), album(src), None)
    }

    /// Alice has `album` with two versions on main and one more line.
    fn alice() -> (TempDir, Fake, Hash) {
        let (d, mut r) = node("alice");
        let p = r.create_project("album").unwrap();
        let m1 = manifest(
            &r,
            &[
                ("song.wav", noise(3_000_000, 1)),
                ("notes.txt", b"v1".to_vec()),
            ],
        );
        r.commit(p, "main", &m1, by("alice", "first")).unwrap();
        let m2 = manifest(
            &r,
            &[
                ("song.wav", noise(3_000_000, 1)),
                ("notes.txt", b"v2".to_vec()),
            ],
        );
        let head = r.commit(p, "main", &m2, by("alice", "second")).unwrap();
        r.fork_line(p, "main", "alt").unwrap();
        (d, Fake::new(r, "album"), head)
    }

    fn bob_has_nothing_of(local: &Repo, uid: &str) -> bool {
        local.project_by_uid(uid).unwrap().is_none()
    }

    #[test]
    fn a_line_name_that_cannot_be_kept_is_refused_before_anything_is() {
        let head = Hash::of(b"v1");
        let refs = [
            ("main".into(), Some(head)),
            ("a\u{1b}[2J".into(), Some(head)),
        ];
        let e = check_heads(&refs, &[head], &HashSet::new()).unwrap_err();
        assert!(e.to_string().contains("unusable name"), "{e}");
        assert!(check_heads(&refs[..1], &[head], &HashSet::new()).is_ok());
    }

    #[test]
    fn a_first_pull_clones_history_under_the_same_uid_as_mirrors() {
        let (_a, src, head) = alice();
        let (_b, mut bob) = node("bob");
        let r = pull(&mut bob, &src).unwrap();
        assert!(r.created && r.snapshots == 2);
        let (pid, name) = bob.project_by_uid(&src.uid).unwrap().unwrap();
        assert_eq!(name, "album");
        let lines: Vec<_> = bob.lines(pid).unwrap();
        let names: Vec<_> = lines.iter().map(|(n, _)| n.as_str()).collect();
        assert_eq!(names, ["alt@alice", "main", "main@alice"]);
        assert_eq!(bob.line_head(pid, "main").unwrap(), None);
        assert_eq!(bob.line_head(pid, "main@alice").unwrap(), Some(head));
        assert!(bob.is_remote_line(pid, "main@alice").unwrap());
        assert!(!bob.is_remote_line(pid, "main").unwrap());
        let m = bob.manifest_of(&head).unwrap();
        for e in m.entries() {
            for c in &e.chunks {
                assert_eq!(Hash::of(&bob.blobs().get(c).unwrap()), *c);
            }
        }
        assert_eq!(bob.log(pid, "main@alice").unwrap().len(), 2);
    }

    #[test]
    fn a_node_holding_only_copies_passes_on_nothing_and_no_empty_project_is_made() {
        // mini -> laptop -> studio: the laptop holds `main@alice` and an empty `main` of its own.
        // Its copies are never passed on, so the studio once got an empty project.
        let (_a, src, _) = alice();
        let (_b, mut laptop) = node("bob");
        pull(&mut laptop, &src).unwrap();
        let relay = Fake::new(laptop, "album");
        let (_c, mut studio) = node("carol");
        let preview = preview_pull(
            &studio,
            &relay,
            &PubKey::for_test("laptop-key"),
            album(&relay),
        )
        .unwrap();
        assert!(preview.nothing_of_its_own && preview.new_project);
        let r = pull(&mut studio, &relay).unwrap();
        assert!(r.nothing_of_its_own && !r.created && r.snapshots == 0);
        assert!(bob_has_nothing_of(&studio, &relay.uid));
        // Once the laptop has a version of its own, it travels.
        {
            let mut l = relay.repo.lock().unwrap();
            let pid = relay.pid(&l);
            let m = manifest(&l, &[("notes.txt", b"laptop".to_vec())]);
            l.commit(pid, "main", &m, by("bob", "mine")).unwrap();
        }
        let r = pull(&mut studio, &relay).unwrap();
        assert!(!r.nothing_of_its_own && r.created && r.snapshots >= 1);
    }

    fn object_count(r: &Repo) -> usize {
        r.blobs().list().unwrap().len()
    }

    #[test]
    fn a_preview_reports_what_a_pull_brings_and_leaves_no_trace() {
        let (_a, src, _head) = alice();
        let (_b, mut bob) = node("bob");
        let before = object_count(&bob);
        let p = preview_pull(&bob, &src, &KEY, album(&src)).unwrap();
        assert!(p.new_project);
        assert_eq!(p.snapshots, 2);
        let lines: Vec<_> = p
            .lines
            .iter()
            .map(|l| (l.line.as_str(), l.change))
            .collect();
        assert_eq!(lines, [("alt", "new"), ("main", "new")]);
        assert_eq!(object_count(&bob), before);
        assert!(bob_has_nothing_of(&bob, &src.uid));
        assert_eq!(
            src.chunk_requests.load(Ordering::SeqCst),
            0,
            "a preview downloads no chunks"
        );

        let r = pull(&mut bob, &src).unwrap();
        assert_eq!(p.snapshots, r.snapshots);
        assert_eq!(p.chunks, r.chunks);
        // The estimate is within one chunk-sized rounding of the real download.
        assert!(
            p.est_bytes.abs_diff(r.bytes) < 4 * 1024 * 1024,
            "{} vs {}",
            p.est_bytes,
            r.bytes
        );

        let again = preview_pull(&bob, &src, &KEY, album(&src)).unwrap();
        assert_eq!(
            (again.new_project, again.snapshots, again.chunks),
            (false, 0, 0)
        );
        assert!(again.lines.iter().all(|l| l.change == "same"));
        {
            let mut a = src.repo.lock().unwrap();
            let pid = src.pid(&a);
            let m = manifest(
                &a,
                &[
                    ("song.wav", noise(3_000_000, 1)),
                    ("notes.txt", b"v3".to_vec()),
                ],
            );
            a.commit(pid, "main", &m, by("alice", "third")).unwrap();
        }
        let next = preview_pull(&bob, &src, &KEY, album(&src)).unwrap();
        assert_eq!(next.snapshots, 1);
        let changed: Vec<_> = next
            .lines
            .iter()
            .filter(|l| l.change != "same")
            .map(|l| (l.line.as_str(), l.change))
            .collect();
        assert_eq!(changed, [("main", "updated")]);
    }

    #[test]
    fn a_preview_says_when_only_the_picture_would_change() {
        let (_a, src, _head) = alice();
        let (_b, mut bob) = node("bob");
        assert!(
            !preview_pull(&bob, &src, &KEY, album(&src))
                .unwrap()
                .picture_differs
        );
        pull(&mut bob, &src).unwrap();
        assert!(
            !preview_pull(&bob, &src, &KEY, album(&src))
                .unwrap()
                .picture_differs
        );
        {
            let mut a = src.repo.lock().unwrap();
            let pid = src.pid(&a);
            a.reroll_plate(pid).unwrap();
        }
        let before = picture_of(&bob, &src.uid);
        let p = preview_pull(&bob, &src, &KEY, album(&src)).unwrap();
        assert!(p.picture_differs);
        assert_eq!(p.snapshots, 0);
        assert_eq!(
            picture_of(&bob, &src.uid),
            before,
            "a preview changes nothing"
        );

        for quiet in [
            FakePicture::Missing,
            FakePicture::Unreadable,
            FakePicture::NotPng,
        ] {
            *src.picture.lock().unwrap() = quiet;
            assert!(
                !preview_pull(&bob, &src, &KEY, album(&src))
                    .unwrap()
                    .picture_differs
            );
        }
        *src.picture.lock().unwrap() = FakePicture::Served;
        assert_eq!(
            pull(&mut bob, &src).unwrap().picture,
            PictureMerge::Replaced
        );
        assert!(
            !preview_pull(&bob, &src, &KEY, album(&src))
                .unwrap()
                .picture_differs
        );
    }

    #[test]
    fn a_pull_that_does_not_fit_is_refused_before_any_chunk_downloads() {
        let (_a, src, _head) = alice();
        let (_b, mut bob) = node("bob");
        let err = pull_project(&mut bob, &src, at_alice(), album(&src), Some(1000)).unwrap_err();
        assert!(err.contains("not enough room"), "{err}");
        assert_eq!(src.chunk_requests.load(Ordering::SeqCst), 0);
        assert!(bob_has_nothing_of(&bob, &src.uid), "nothing was recorded");
        let r = pull_project(&mut bob, &src, at_alice(), album(&src), Some(10_000_000)).unwrap();
        assert_eq!(r.snapshots, 2);
    }

    #[test]
    fn a_pull_stops_asking_once_the_other_node_is_gone() {
        let (_a, src, _) = alice();
        {
            let mut r = src.repo.lock().unwrap();
            let p = src.pid(&r);
            let names: Vec<String> = (0..60).map(|i| format!("{i:02}.txt")).collect();
            let files: Vec<_> = names
                .iter()
                .map(|n| (n.as_str(), n.clone().into_bytes()))
                .collect();
            let m = manifest(&r, &files);
            r.commit(p, "main", &m, by("alice", "many")).unwrap();
        }
        let (_b, mut bob) = node("bob");
        src.fail_all_chunks.store(true, Ordering::SeqCst);
        assert!(pull(&mut bob, &src).is_err());
        let first = src.chunk_requests.load(Ordering::SeqCst);
        src.fail_all_chunks.store(false, Ordering::SeqCst);
        src.chunk_requests.store(0, Ordering::SeqCst);
        pull(&mut bob, &src).unwrap();
        let needed = src.chunk_requests.load(Ordering::SeqCst);
        // Each worker may be retrying one piece when the first one gives up.
        assert!(first <= FETCH_THREADS * ATTEMPTS as usize, "{first} asked");
        assert!(needed >= 60, "{needed} needed");
    }

    #[test]
    fn a_pulled_line_cannot_point_at_another_projects_version() {
        let (_a, src, _) = alice();
        let (_b, mut bob) = node("bob");
        let secret = bob.create_project("secret").unwrap();
        let m = manifest(&bob, &[("private.txt", b"private".to_vec())]);
        let foreign = bob
            .commit(secret, "main", &m, by("bob", "private"))
            .unwrap();
        // Snapshot ids resolve across projects: a line in the mirrored project pointing here
        // would let anyone who can see `album` read `secret`.
        *src.extra_ref.lock().unwrap() = Some(("stolen".into(), foreign));
        let err = pull(&mut bob, &src).unwrap_err();
        assert!(err.to_string().contains("did not send"), "{err}");
        assert!(bob_has_nothing_of(&bob, &src.uid));

        *src.extra_ref.lock().unwrap() = None;
        pull(&mut bob, &src).unwrap();
        *src.extra_ref.lock().unwrap() = Some(("stolen".into(), foreign));
        assert!(pull(&mut bob, &src).is_err());
        let pid = bob.project_by_uid(&src.uid).unwrap().unwrap().0;
        assert!(bob.line_head(pid, "stolen@alice").is_err(), "no such line");
    }

    #[test]
    fn a_second_pull_fetches_only_what_is_new() {
        let (_a, src, _) = alice();
        let (_b, mut bob) = node("bob");
        pull(&mut bob, &src).unwrap();
        let again = pull(&mut bob, &src).unwrap();
        assert_eq!((again.snapshots, again.chunks), (0, 0), "nothing new");

        let new_head = {
            let mut r = src.repo.lock().unwrap();
            let p = src.pid(&r);
            let m = manifest(
                &r,
                &[
                    ("song.wav", noise(3_000_000, 1)),
                    ("notes.txt", b"v3".to_vec()),
                    ("cover.png", noise(5000, 9)),
                ],
            );
            r.commit(p, "main", &m, by("alice", "third")).unwrap()
        };
        let r = pull(&mut bob, &src).unwrap();
        assert_eq!(r.snapshots, 1);
        assert!(
            r.chunks <= 3,
            "only the changed files' chunks, got {}",
            r.chunks
        );
        let pid = bob.project_by_uid(&src.uid).unwrap().unwrap().0;
        assert_eq!(bob.line_head(pid, "main@alice").unwrap(), Some(new_head));
        assert_eq!(bob.log(pid, "main@alice").unwrap().len(), 3);
    }

    #[test]
    fn a_pull_never_moves_local_work() {
        let (_a, src, _) = alice();
        let (_b, mut bob) = node("bob");
        pull(&mut bob, &src).unwrap();
        let pid = bob.project_by_uid(&src.uid).unwrap().unwrap().0;
        let mine = manifest(&bob, &[("my.txt", b"mine".to_vec())]);
        let my_head = bob
            .commit(pid, "main", &mine, by("bob", "my take"))
            .unwrap();
        {
            let mut r = src.repo.lock().unwrap();
            let p = src.pid(&r);
            let m = manifest(&r, &[("other.txt", b"x".to_vec())]);
            r.commit(p, "main", &m, by("alice", "diverge")).unwrap();
        }
        pull(&mut bob, &src).unwrap();
        assert_eq!(
            bob.line_head(pid, "main").unwrap(),
            Some(my_head),
            "local line untouched"
        );
        assert_ne!(bob.line_head(pid, "main@alice").unwrap(), Some(my_head));
        assert_eq!(bob.log(pid, "main").unwrap().len(), 1);
    }

    #[test]
    fn mirrors_cannot_be_committed_to_and_are_not_passed_on() {
        let (_a, src, _) = alice();
        let (_b, mut bob) = node("bob");
        pull(&mut bob, &src).unwrap();
        let pid = bob.project_by_uid(&src.uid).unwrap().unwrap().0;
        let m = manifest(&bob, &[("x.txt", b"x".to_vec())]);
        let err = bob
            .commit(pid, "main@alice", &m, by("bob", "nope"))
            .unwrap_err();
        assert!(err.to_string().contains("mirrors another node"), "{err}");
        let head = bob.line_head(pid, "main@alice").unwrap();
        assert!(bob.fast_forward(pid, "main@alice", &head.unwrap()).is_err());
        // What Bob would advertise to a third node: only his own lines.
        let advertised: Vec<_> = bob
            .local_refs(pid)
            .unwrap()
            .into_iter()
            .map(|(n, _)| n)
            .collect();
        assert_eq!(advertised, ["main"]);
    }

    #[test]
    fn a_corrupt_object_is_rejected_and_nothing_is_recorded() {
        let (_a, src, _) = alice();
        let (_b, mut bob) = node("bob");
        src.corrupt_chunks.store(true, Ordering::SeqCst);
        let err = pull(&mut bob, &src).unwrap_err();
        assert!(err.contains("wrong contents"), "{err}");
        assert!(
            bob_has_nothing_of(&bob, &src.uid),
            "no project, no lines, no snapshots"
        );
        assert_empty!(bob.all_snapshot_ids().unwrap());
        let stored = bob.blobs().list().unwrap();
        for id in stored {
            assert_eq!(Hash::of(&bob.blobs().get(&id).unwrap()), id);
        }
        src.corrupt_chunks.store(false, Ordering::SeqCst);
        pull(&mut bob, &src).unwrap();
    }

    #[test]
    fn an_interrupted_pull_resumes_without_refetching() {
        let (_a, src, head) = alice();
        let (_b, mut bob) = node("bob");
        // Let two chunk requests through, then the connection dies for good.
        src.fail_chunks_after.store(2, Ordering::SeqCst);
        assert!(pull(&mut bob, &src).is_err());
        assert!(
            bob_has_nothing_of(&bob, &src.uid),
            "the database was not touched"
        );
        let partial = bob.blobs().list().unwrap().len();

        src.fail_chunks_after.store(usize::MAX, Ordering::SeqCst);
        src.chunk_requests.store(0, Ordering::SeqCst);
        let r = pull(&mut bob, &src).unwrap();
        let total_chunks = {
            let m = bob.manifest_of(&head).unwrap();
            m.entries().iter().map(|e| e.chunks.len()).sum::<usize>()
        };
        assert!(
            src.chunk_requests.load(Ordering::SeqCst) < total_chunks,
            "chunks already stored were skipped ({} requested of {total_chunks})",
            src.chunk_requests.load(Ordering::SeqCst)
        );
        assert!(r.snapshots == 2 && bob.blobs().list().unwrap().len() > partial);
    }

    #[test]
    fn a_taken_name_gets_the_peers_name_attached() {
        let (_a, src, _) = alice();
        let (_b, mut bob) = node("bob");
        let own = bob.create_project("album").unwrap();
        let r = pull(&mut bob, &src).unwrap();
        assert_eq!(r.name, "album@alice");
        assert_eq!(bob.project_id("album").unwrap(), own);
        assert!(bob.line_head(own, "main").unwrap().is_none());
        assert_eq!(
            bob.project_by_uid(&src.uid).unwrap().unwrap().1,
            "album@alice"
        );
    }

    #[test]
    fn a_name_that_belongs_to_a_local_line_is_not_overwritten() {
        let (_a, src, _) = alice();
        let (_b, mut bob) = node("bob");
        pull(&mut bob, &src).unwrap();
        let pid = bob.project_by_uid(&src.uid).unwrap().unwrap().0;
        bob.fork_line(pid, "main@alice", "alt-copy").unwrap();
        let m = manifest(&bob, &[("z.txt", b"z".to_vec())]);
        bob.commit(pid, "alt-copy", &m, by("bob", "mine")).unwrap();
        // A different peer's key can't take over alice's mirror.
        let head = bob.line_head(pid, "alt-copy").unwrap().unwrap();
        assert!(bob
            .set_mirror_line(
                pid,
                "main@alice",
                "main",
                &PubKey::for_test("other-key"),
                &head
            )
            .is_err());
        assert!(bob
            .set_mirror_line(pid, "alt-copy", "alt-copy", &KEY, &head)
            .is_err());
    }

    fn states(bob: &Repo, pid: ProjectId) -> Vec<(String, crate::repo::LineSync)> {
        bob.mirror_status(pid)
            .unwrap()
            .into_iter()
            .map(|m| (m.mirror, m.state))
            .collect()
    }

    #[test]
    fn mirrors_are_compared_with_the_local_line_of_the_same_name() {
        use crate::repo::LineSync::*;
        use std::collections::HashMap;
        let (_a, src, _) = alice();
        let (_b, mut bob) = node("bob");
        pull(&mut bob, &src).unwrap();
        let pid = bob.project_by_uid(&src.uid).unwrap().unwrap().0;
        // Bob's main is empty and Alice's has two versions: Bob can move forward. `alt` is new.
        assert_eq!(
            states(&bob, pid),
            [
                ("alt@alice".to_owned(), New),
                ("main@alice".to_owned(), FastForward)
            ]
        );
        let st = bob.mirror_status(pid).unwrap();
        assert_eq!(st[1].local.as_deref(), Some("main"));
        assert_eq!(st[1].remote_line, "main");
        assert_eq!(st[1].peer_name.as_deref(), None, "unpaired in this fixture");

        bob.apply_merge(pid, "main", "main@alice", &HashMap::new(), by("bob", "ff"))
            .unwrap();
        assert_eq!(states(&bob, pid)[1].1, InSync);
        let m = manifest(&bob, &[("mine.txt", b"x".to_vec())]);
        bob.commit(pid, "main", &m, by("bob", "mine")).unwrap();
        assert_eq!(states(&bob, pid)[1].1, Ahead);
        {
            let mut r = src.repo.lock().unwrap();
            let p = src.pid(&r);
            let m = manifest(&r, &[("hers.txt", b"y".to_vec())]);
            r.commit(p, "main", &m, by("alice", "hers")).unwrap();
        }
        pull(&mut bob, &src).unwrap();
        assert_eq!(states(&bob, pid)[1].1, Diverged);
        assert_eq!(
            bob.log(pid, "main").unwrap().len(),
            3,
            "Bob's line is exactly as he left it"
        );
        bob.fork_line(pid, "alt@alice", "alt").unwrap();
        assert_eq!(states(&bob, pid)[0].1, InSync);
    }

    #[test]
    fn the_same_file_added_on_both_sides_is_not_a_conflict() {
        use crate::repo::MergeState;
        let (_a, src, _) = alice();
        let (_b, mut bob) = node("bob");
        pull(&mut bob, &src).unwrap();
        let pid = bob.project_by_uid(&src.uid).unwrap().unwrap().0;
        bob.apply_merge(
            pid,
            "main",
            "main@alice",
            &std::collections::HashMap::new(),
            by("bob", "ff"),
        )
        .unwrap();
        let cover = noise(900_000, 77);
        {
            let mut r = src.repo.lock().unwrap();
            let p = src.pid(&r);
            let m = manifest(
                &r,
                &[
                    ("song.wav", noise(3_000_000, 1)),
                    ("notes.txt", b"v2".to_vec()),
                    ("cover.png", cover.clone()),
                ],
            );
            r.commit(p, "main", &m, by("alice", "cover")).unwrap();
        }
        let m = manifest(
            &bob,
            &[
                ("song.wav", noise(3_000_000, 1)),
                ("notes.txt", b"v2".to_vec()),
                ("cover.png", cover),
            ],
        );
        bob.commit(pid, "main", &m, by("bob", "cover")).unwrap();
        let before = bob.blobs().list().unwrap().len();
        let r = pull(&mut bob, &src).unwrap();
        assert_eq!(
            r.chunks, 0,
            "the cover art was already here: no chunk fetched"
        );
        // Same files, so even the manifest is the same object: only Alice's version record is new.
        assert_eq!(bob.blobs().list().unwrap().len(), before + 1);
        // Different version ids (author, time), so the lines diverge, but merging is trivial.
        let pv = bob.merge_preview(pid, "main", "main@alice").unwrap();
        assert_eq!(pv.state, MergeState::Diverged);
        assert!(
            pv.conflicts.is_empty(),
            "identical content on both sides is not a conflict"
        );
        bob.apply_merge(
            pid,
            "main",
            "main@alice",
            &std::collections::HashMap::new(),
            by("bob", "merge"),
        )
        .unwrap();
        assert_eq!(states(&bob, pid)[1].1, crate::repo::LineSync::Ahead);
    }

    #[test]
    fn signatures_travel_with_versions_and_are_labelled_by_who_made_them() {
        use crate::repo::SigStatus;
        let (_a, src, head) = alice();
        let (_b, mut bob) = node("bob");
        // Bob has not paired with Alice's key: signed, but by a stranger.
        let r = pull(&mut bob, &src).unwrap();
        assert_eq!((r.unsigned, r.unknown_signer), (0, 2));
        let alice_key = src.repo.lock().unwrap().node_pubkey();
        assert_eq!(
            bob.signature_status(&[head]).unwrap()[&head],
            SigStatus::UnknownKey(alice_key.to_string())
        );
        bob.add_peer("alice", &alice_key, None).unwrap();
        assert_eq!(
            bob.signature_status(&[head]).unwrap()[&head],
            SigStatus::Peer("alice".into())
        );
    }

    #[test]
    fn unsigned_versions_are_accepted_but_counted() {
        let (_a, src, head) = alice();
        let (_b, mut bob) = node("bob");
        src.drop_signatures.store(true, Ordering::SeqCst);
        let r = pull(&mut bob, &src).unwrap();
        assert_eq!((r.unsigned, r.unknown_signer), (2, 0));
        assert_eq!(
            bob.signature_status(&[head]).unwrap()[&head],
            crate::repo::SigStatus::Unsigned
        );
    }

    #[test]
    fn a_signature_in_an_algorithm_this_build_does_not_know_is_skipped_not_fatal() {
        let (_a, src, head) = alice();
        let (_b, mut bob) = node("bob");
        src.future_signatures.store(true, Ordering::SeqCst);
        let r = pull(&mut bob, &src).unwrap();
        assert_eq!((r.unsigned, r.unknown_signer), (0, 2));
        let alice = src.repo.lock().unwrap().node_signers();
        let mut kept: Vec<String> = bob
            .signatures_of(&head)
            .unwrap()
            .into_iter()
            .map(|s| s.0)
            .collect();
        kept.sort();
        assert_eq!(kept, alice);
    }

    #[test]
    fn a_forged_signature_stops_the_pull_and_records_nothing() {
        let (_a, src, _) = alice();
        let (_b, mut bob) = node("bob");
        src.forge_signatures.store(true, Ordering::SeqCst);
        let err = pull(&mut bob, &src).unwrap_err();
        assert!(err.contains("does not verify"), "{err}");
        assert!(bob_has_nothing_of(&bob, &src.uid));
        assert_empty!(bob.all_snapshot_ids().unwrap());
    }

    #[test]
    fn labels_and_notes_come_along_and_merge_into_the_local_project() {
        let (_a, src, head) = alice();
        let song = {
            let mut r = src.repo.lock().unwrap();
            let pid = src.pid(&r);
            let song = r.manifest_of(&head).unwrap().entries()[1].file_hash;
            r.set_label(pid, &song, Some("green"), "alice").unwrap();
            let alice = r
                .create_user_with_role("alice", "$argon2id$x", crate::repo::Role::Member)
                .unwrap();
            r.add_note(pid, &song, alice, "alice", "final take")
                .unwrap();
            song
        };
        let (_b, mut bob) = node("bob");
        let first = pull(&mut bob, &src).unwrap();
        assert_eq!(first.meta.labels, 1);
        assert_eq!(first.meta.notes_added, 1);
        let (pid, _) = bob.project_by_uid(&src.uid).unwrap().unwrap();
        let v = bob.file_meta_view(pid, UserId::for_test(0)).unwrap();
        assert_eq!(v.labels[0].hash, song);
        assert_eq!(v.labels[0].color.as_deref(), Some("green"));
        assert_eq!(v.notes[0].0.text, "final take");

        // Bob's own later label is not undone by pulling Alice's older one again.
        bob.set_label(pid, &song, Some("red"), "bob").unwrap();
        let again = pull(&mut bob, &src).unwrap();
        assert_eq!(again.meta, MetaMerge::default());
        assert_eq!(
            bob.file_meta_view(pid, UserId::for_test(0)).unwrap().labels[0]
                .color
                .as_deref(),
            Some("red")
        );
    }

    #[test]
    fn comments_and_their_replies_survive_a_pull() {
        let (_a, src, head) = alice();
        {
            let mut r = src.repo.lock().unwrap();
            let pid = src.pid(&r);
            let song = r.manifest_of(&head).unwrap().entries()[1].file_hash;
            let alice = r
                .create_user_with_role("alice", "$argon2id$x", crate::repo::Role::Member)
                .unwrap();
            let c = r
                .add_comment(pid, &song, alice, "alice", "here", Some(30_000), None)
                .unwrap();
            r.add_comment(pid, &song, alice, "alice", "a reply", None, Some(&c.id))
                .unwrap();
        }
        let (_b, mut bob) = node("bob");
        let first = pull(&mut bob, &src).unwrap();
        assert_eq!(first.meta.notes_added, 2);
        let (pid, _) = bob.project_by_uid(&src.uid).unwrap().unwrap();
        let notes = bob.file_meta_view(pid, UserId::for_test(0)).unwrap().notes;
        let top = notes.iter().find(|(n, _)| n.at_ms == Some(30_000)).unwrap();
        assert!(notes
            .iter()
            .any(|(n, _)| n.parent.as_deref() == Some(top.0.id.as_str())));
    }

    #[test]
    fn failing_to_read_labels_never_stops_a_pull_of_history() {
        let (_a, src, head) = alice();
        src.fail_meta.store(true, Ordering::SeqCst);
        let (_b, mut bob) = node("bob");
        let r = pull(&mut bob, &src).unwrap();
        assert_eq!(r.snapshots, 2);
        assert!(r.meta_skipped.is_some());
        let (pid, _) = bob.project_by_uid(&src.uid).unwrap().unwrap();
        assert_eq!(bob.line_head(pid, "main@alice").unwrap(), Some(head));
    }

    fn picture_of(r: &Repo, uid: &str) -> (Picture, u32) {
        let pid = r.project_by_uid(uid).unwrap().unwrap().0;
        (r.picture_export(pid).unwrap(), r.plate(pid).unwrap())
    }

    #[test]
    fn a_pull_brings_the_cover_and_roll_so_both_nodes_show_the_same_picture() {
        let (_a, src, _) = alice();
        let png = crate::repo::test_png(b"alice's cover");
        {
            let mut a = src.repo.lock().unwrap();
            let pid = src.pid(&a);
            a.reroll_plate(pid).unwrap();
            a.reroll_plate(pid).unwrap();
            a.set_cover(pid, &png).unwrap();
        }
        let (_b, mut bob) = node("bob");
        let r = pull(&mut bob, &src).unwrap();
        assert_eq!(r.picture, PictureMerge::Replaced);
        assert_eq!(r.picture_skipped, None);
        let theirs = picture_of(&src.repo.lock().unwrap(), &src.uid);
        let ours = picture_of(&bob, &src.uid);
        assert_eq!(ours, theirs);
        assert_eq!(ours.0.plate_roll, 2);
        assert_eq!(ours.0.cover, Some(png));

        let again = pull(&mut bob, &src).unwrap();
        assert_eq!(again.picture, PictureMerge::Same);
    }

    #[test]
    fn a_node_without_pictures_is_pulled_from_without_a_word() {
        let (_a, src, _) = alice();
        {
            let mut a = src.repo.lock().unwrap();
            let pid = src.pid(&a);
            a.reroll_plate(pid).unwrap();
        }
        *src.picture.lock().unwrap() = FakePicture::Missing;
        let (_b, mut bob) = node("bob");
        let r = pull(&mut bob, &src).unwrap();
        assert_eq!(r.snapshots, 2);
        assert_eq!(r.picture, PictureMerge::Same);
        assert_eq!(r.picture_skipped, None);
        assert_eq!(picture_of(&bob, &src.uid).0.plate_roll, 0);
    }

    #[test]
    fn a_picture_that_cannot_be_read_or_used_never_stops_a_pull_of_history() {
        for bad in [FakePicture::Unreadable, FakePicture::NotPng] {
            let (_a, src, head) = alice();
            *src.picture.lock().unwrap() = bad;
            let (_b, mut bob) = node("bob");
            let r = pull(&mut bob, &src).unwrap();
            assert_eq!(r.snapshots, 2);
            assert!(r.picture_skipped.is_some());
            assert_eq!(r.picture, PictureMerge::Same);
            let (pid, _) = bob.project_by_uid(&src.uid).unwrap().unwrap();
            assert_eq!(bob.line_head(pid, "main@alice").unwrap(), Some(head));
            let (p, _) = picture_of(&bob, &src.uid);
            assert_eq!((p.version, p.cover), (1, None));
        }
    }

    fn picture_over_http(reply: Vec<u8>) -> Result<Option<Picture>, String> {
        use std::io::{Read, Write};
        let listener = std::net::TcpListener::bind("127.0.0.1:0").unwrap();
        let port = listener.local_addr().unwrap().port();
        std::thread::spawn(move || {
            if let Ok((mut sock, _)) = listener.accept() {
                // The signed headers are large: read them all, or closing resets the reply.
                let mut got = Vec::new();
                let mut buf = [0u8; 4096];
                while !got.windows(4).any(|w| w == b"\r\n\r\n") {
                    match sock.read(&mut buf) {
                        Ok(0) | Err(_) => break,
                        Ok(n) => got.extend_from_slice(&buf[..n]),
                    }
                }
                let _ = sock.write_all(&reply);
            }
        });
        let server =
            crate::net::host::parse_server_url(&format!("http://127.0.0.1:{port}")).unwrap();
        let http = crate::net::http::Http::new(&server, None);
        let key = crate::identity::NodeKey::generate();
        let src = HttpSource {
            http: &http,
            signer: crate::identity::SignFor {
                key: &key,
                to: "them",
            },
        };
        src.picture(&"ab".repeat(16))
    }

    fn reply(status: &str, body: &[u8]) -> Vec<u8> {
        let mut r = format!(
            "HTTP/1.1 {status}\r\nContent-Type: application/json\r\nContent-Length: {}\r\nConnection: close\r\n\r\n",
            body.len()
        )
        .into_bytes();
        r.extend_from_slice(body);
        r
    }

    #[test]
    fn a_picture_over_http_is_checked_and_a_node_without_the_route_is_none() {
        assert_eq!(picture_over_http(reply("404 Not Found", b"")), Ok(None));

        let good = Picture {
            version: 3,
            changed_at: 5,
            plate_roll: 2,
            cover: Some(b"\x89PNG\r\n\x1a\ncover".to_vec()),
        };
        let body = serde_json::to_vec(&good).unwrap();
        assert_eq!(picture_over_http(reply("200 OK", &body)), Ok(Some(good)));

        let mut v: serde_json::Value = serde_json::from_slice(&body).unwrap();
        v["cover"]["hash"] = serde_json::json!("00".repeat(32));
        let err = picture_over_http(reply("200 OK", &serde_json::to_vec(&v).unwrap()));
        assert!(err.is_err(), "{err:?}");

        let huge = vec![b' '; usize::try_from(MAX_PICTURE_BYTES).unwrap() + 1];
        let err = picture_over_http(reply("200 OK", &huge)).unwrap_err();
        assert!(err.contains("larger than allowed"), "{err}");

        assert!(picture_over_http(reply("500 Internal Server Error", b"{}")).is_err());
    }

    #[test]
    fn a_line_deleted_there_keeps_its_mirror_and_is_reported_once() {
        let (_a, src, head) = alice();
        let (_b, mut bob) = node("bob");
        assert_empty!(pull(&mut bob, &src).unwrap().removals);
        let (pid, _) = bob.project_by_uid(&src.uid).unwrap().unwrap();
        let alt = bob.line_head(pid, "alt@alice").unwrap();
        {
            let mut a = src.repo.lock().unwrap();
            let apid = src.pid(&a);
            a.delete_line(apid, "alt", "alice").unwrap();
        }
        let r = pull(&mut bob, &src).unwrap();
        assert_eq!(r.removals.len(), 1);
        assert_eq!(r.removals[0].kind, RemovalKind::LineDeleted);
        assert_eq!(r.removals[0].line.as_deref(), Some("alt"));
        assert_eq!(r.removals[0].old_head, alt);
        assert!(r.removals[0].describe("alice").contains("deleted on alice"));
        assert_eq!(bob.line_head(pid, "alt@alice").unwrap(), alt);
        assert_eq!(bob.line_head(pid, "main@alice").unwrap(), Some(head));
        assert_empty!(pull(&mut bob, &src).unwrap().removals);
        let kept = bob.removals(pid).unwrap();
        assert_eq!(kept.len(), 1);
        assert_eq!(kept[0].kind, RemovalKind::LineDeleted);
        assert_eq!(kept[0].peer_key, *KEY);
    }

    #[test]
    fn a_purge_there_keeps_every_old_version_here_and_says_what_it_no_longer_has() {
        let (_a, src, old_head) = alice();
        let (_b, mut bob) = node("bob");
        pull(&mut bob, &src).unwrap();
        let (pid, _) = bob.project_by_uid(&src.uid).unwrap().unwrap();
        let before = bob.all_snapshot_ids().unwrap();
        {
            let mut a = src.repo.lock().unwrap();
            let apid = src.pid(&a);
            a.purge(
                crate::repo::Confirmed::for_test(apid),
                &["notes.txt".to_owned()],
                &HashSet::new(),
                std::time::Duration::from_secs(0),
            )
            .unwrap();
        }
        let r = pull(&mut bob, &src).unwrap();
        let rewrote: Vec<_> = r
            .removals
            .iter()
            .filter(|x| x.kind == RemovalKind::HistoryRewritten)
            .collect();
        assert!(!rewrote.is_empty(), "{:?}", r.removals);
        assert!(rewrote
            .iter()
            .any(|x| x.old_head == Some(old_head) && x.lost >= 1));
        assert!(rewrote[0].describe("alice").contains("rewrote"));
        let after = bob.all_snapshot_ids().unwrap();
        assert!(before.iter().all(|h| after.contains(h)));
        assert!(bob.manifest_of(&old_head).is_ok());
        assert_ne!(bob.line_head(pid, "main@alice").unwrap(), Some(old_head));
        let plan = crate::repo::gc_plan(&bob, std::time::Duration::from_secs(0)).unwrap();
        assert!(plan.garbage.is_empty(), "{} objects", plan.garbage.len());
        assert_empty!(pull(&mut bob, &src).unwrap().removals);
    }

    #[test]
    fn a_project_the_peer_stopped_sharing_keeps_everything_and_is_reported_once() {
        let (_a, src, head) = alice();
        let (_b, mut bob) = node("bob");
        pull(&mut bob, &src).unwrap();
        let (pid, _) = bob.project_by_uid(&src.uid).unwrap().unwrap();
        let listed = src.projects().unwrap();
        assert_empty!(note_unshared(&mut bob, at_alice(), &listed).unwrap());
        assert_eq!(note_unshared(&mut bob, at_alice(), &[]).unwrap(), ["album"]);
        assert_empty!(note_unshared(&mut bob, at_alice(), &[]).unwrap());
        assert_eq!(bob.line_head(pid, "main@alice").unwrap(), Some(head));
        assert!(bob.manifest_of(&head).is_ok());
        let kept = bob.removals(pid).unwrap();
        assert_eq!(kept.len(), 1);
        assert_eq!(kept[0].kind, RemovalKind::Unshared);
    }

    fn set_kind(src: &Fake, kind: Option<PeerKind>) {
        *src.members_kind.lock().unwrap() = kind;
    }

    fn peer_ref(kind: PeerKind) -> PeerRef<'static> {
        PeerRef { kind, ..at_alice() }
    }

    fn pull_as(local: &mut Repo, src: &Fake, kind: PeerKind) -> ProjectPull {
        pull_project(local, src, peer_ref(kind), album(src), None).unwrap()
    }

    fn access_of(r: &Repo, project: &str, user: &str) -> Access {
        let pid = r.project_id(project).unwrap();
        let id = r.user_by_name(user).unwrap().unwrap().id;
        r.access(
            pid,
            Who {
                user_id: id,
                role: crate::repo::Role::Member,
            },
        )
        .unwrap()
    }

    /// A is where the person (alex) and eve have access; B and C each vouch for alex.
    struct Three {
        _dirs: Vec<TempDir>,
        src: Fake,
        alex_on: [String; 2],
        a_key: PubKey,
        eve: UserId,
        b: Repo,
        c: Repo,
    }

    fn three() -> Three {
        let (da, mut a) = node("alice");
        let alex = a
            .create_user_with_role("alex", "$argon2id$x", crate::repo::Role::Admin)
            .unwrap();
        let eve = a
            .create_user_with_role("eve", "$argon2id$x", crate::repo::Role::Member)
            .unwrap();
        let pid = a.create_project("album").unwrap();
        a.set_creator(pid, alex).unwrap();
        a.set_member_by_id(pid, alex, Access::Owner).unwrap();
        a.set_member_by_id(pid, eve, Access::Editor).unwrap();
        let m = manifest(&a, &[("notes.txt", b"v1".to_vec())]);
        a.commit(pid, "main", &m, by("alex", "first")).unwrap();
        let a_key = PubKey::for_test(&a.identity_of(alex).unwrap().0);
        let src = Fake::new(a, "album");
        let mut names = Vec::new();
        let mut make = |name: &str| {
            let (d, mut r) = node(name);
            r.create_user_with_role(
                &format!("{name}-admin"),
                "$argon2id$x",
                crate::repo::Role::Admin,
            )
            .unwrap();
            let (_, n) = r
                .linked_user(&a_key, alex.at_home(), "alex", "alice")
                .unwrap();
            names.push(n);
            (d, r)
        };
        let ((db, b), (dc, c)) = (make("bee"), make("cee"));
        Three {
            _dirs: vec![da, db, dc],
            src,
            alex_on: [names[0].clone(), names[1].clone()],
            a_key,
            eve,
            b,
            c,
        }
    }

    #[test]
    fn a_clone_takes_its_project_admins_from_the_source() {
        let mut t = three();
        // Same person's node: all access comes, matched by home node and account id.
        set_kind(&t.src, Some(PeerKind::Same));
        let r = pull_as(&mut t.b, &t.src, PeerKind::Same);
        assert_eq!((r.access.set, r.access.waiting), (1, 1), "{:?}", r.access);
        assert_eq!(access_of(&t.b, "album", &t.alex_on[0]), Access::Owner);
        assert_eq!(
            access_of(&t.b, "album", "bee-admin"),
            Access::Viewer,
            "the node admin can see it"
        );
        let pid = t.b.project_id("album").unwrap();
        assert_eq!(
            t.b.claims_via(pid, &KEY).unwrap(),
            [(t.a_key.to_string(), t.eve.at_home())]
        );

        // C is someone else's node: only the owners come, and eve is not even named to it.
        set_kind(&t.src, Some(PeerKind::Other));
        let r = pull_as(&mut t.c, &t.src, PeerKind::Other);
        assert_eq!((r.access.set, r.access.waiting), (1, 0), "{:?}", r.access);
        assert_eq!(access_of(&t.c, "album", &t.alex_on[1]), Access::Owner);
        assert_eq!(access_of(&t.c, "album", "cee-admin"), Access::Viewer);
        let pid_c = t.c.project_id("album").unwrap();
        assert_empty!(t.c.claims_via(pid_c, &KEY).unwrap());

        let id = |r: &Repo, n: &str| {
            r.identity_of(r.user_by_name(n).unwrap().unwrap().id)
                .unwrap()
        };
        assert_eq!(id(&t.b, &t.alex_on[0]), id(&t.c, &t.alex_on[1]));

        // Eve signs in to B through her home node later: her access is waiting for her.
        let (eve_b, _) =
            t.b.linked_user(&t.a_key, t.eve.at_home(), "eve", "alice")
                .unwrap();
        assert_eq!(
            t.b.access(
                pid,
                Who {
                    user_id: eve_b,
                    role: crate::repo::Role::Member
                }
            )
            .unwrap(),
            Access::Editor
        );
    }

    #[test]
    fn between_one_persons_nodes_access_stays_in_step_and_local_grants_are_never_touched() {
        let mut t = three();
        set_kind(&t.src, Some(PeerKind::Same));
        pull_as(&mut t.b, &t.src, PeerKind::Same);
        let pid = t.b.project_id("album").unwrap();
        let friend =
            t.b.create_user_with_role("friend", "$argon2id$x", crate::repo::Role::Member)
                .unwrap();
        t.b.set_member_by_id(pid, friend, Access::Viewer).unwrap();
        let (eve_b, _) =
            t.b.linked_user(&t.a_key, t.eve.at_home(), "eve", "alice")
                .unwrap();
        let level = |r: &Repo, u: UserId| {
            r.access(
                pid,
                Who {
                    user_id: u,
                    role: crate::repo::Role::Member,
                },
            )
            .unwrap()
        };
        assert_eq!(level(&t.b, eve_b), Access::Editor);

        {
            let mut a = t.src.repo.lock().unwrap();
            let apid = t.src.pid(&a);
            a.set_member_by_id(apid, t.eve, Access::Viewer).unwrap();
        }
        pull_as(&mut t.b, &t.src, PeerKind::Same);
        assert_eq!(level(&t.b, eve_b), Access::Viewer);
        {
            let mut a = t.src.repo.lock().unwrap();
            let apid = t.src.pid(&a);
            a.remove_member(apid, "eve").unwrap();
        }
        let r = pull_as(&mut t.b, &t.src, PeerKind::Same);
        assert_eq!(r.access.removed, 1);
        assert_eq!(level(&t.b, eve_b), Access::None);
        assert_eq!(level(&t.b, friend), Access::Viewer);
        assert_eq!(access_of(&t.b, "album", "bee-admin"), Access::Viewer);
        assert_eq!(access_of(&t.b, "album", &t.alex_on[0]), Access::Owner);

        // From someone else's node, later changes never arrive: each node's list is its own.
        set_kind(&t.src, Some(PeerKind::Other));
        pull_as(&mut t.c, &t.src, PeerKind::Other);
        let pid_c = t.c.project_id("album").unwrap();
        {
            let mut a = t.src.repo.lock().unwrap();
            let apid = t.src.pid(&a);
            let zed = a
                .create_user_with_role("zed", "$argon2id$x", crate::repo::Role::Member)
                .unwrap();
            a.set_member_by_id(apid, zed, Access::Owner).unwrap();
        }
        let r = pull_as(&mut t.c, &t.src, PeerKind::Other);
        assert_eq!(r.access, AccessChange::default());
        assert_empty!(t.c.claims_via(pid_c, &KEY).unwrap());
        assert_eq!(t.c.owners(pid_c).unwrap().len(), 1);
    }

    #[test]
    fn a_source_too_old_to_say_keeps_the_old_behaviour() {
        let (_a, src, _head) = alice();
        set_kind(&src, None);
        let (_b, mut bob) = node("bob");
        bob.create_user_with_role("boss", "$argon2id$x", crate::repo::Role::Admin)
            .unwrap();
        bob.create_user_with_role("second", "$argon2id$x", crate::repo::Role::Admin)
            .unwrap();
        let r = pull(&mut bob, &src).unwrap();
        assert_eq!(r.access, AccessChange::default());
        assert_eq!(access_of(&bob, "album", "boss"), Access::Owner);
        assert_eq!(access_of(&bob, "album", "second"), Access::Owner);
    }
}
