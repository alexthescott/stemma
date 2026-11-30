//! Pulling a project's history from a paired node.
//!
//! The rule that matters: **a pull only adds.** Every object is checked against its hash before
//! it is stored, objects go in before any database row refers to them, and the only lines a pull
//! ever creates or moves are mirrors named `<line>@<peer>`. Local lines, files and snapshots are
//! never changed. A pull cut short leaves extra objects at worst, and running it again skips
//! whatever is already stored.

use super::PeerRef;
use crate::failure::Failure;
use crate::ingest::{normalize_relative, validate_paths};
use crate::model::{Hash, Manifest, Snapshot};
use crate::repo::Who;
use crate::repo::{Access, MetaMerge, MetaSet, PeerKind, RemovalEvent, RemovalKind, Repo};
use crate::store::{BlobStore, MAX_CHUNK};
use std::collections::{HashMap, HashSet};

const FETCH_THREADS: usize = 4;
const ATTEMPTS: u32 = 3;
pub(crate) const MAX_SNAPSHOT_BYTES: u64 = 1024 * 1024;
pub(crate) const MAX_MANIFEST_BYTES: u64 = 256 * 1024 * 1024;
pub(crate) const MAX_CHUNK_BYTES: u64 = 2 * MAX_CHUNK as u64;

/// What a pull needs from the other node (HTTP in real use, a fake in tests).
pub trait Source: Sync {
    /// The projects we may read: `(name, uid)`.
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
}

/// One person's access to a project on the other node.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct RemoteMember {
    /// The person's home node (public key) and their account id there.
    pub home: String,
    pub user: i64,
    pub name: String,
    pub access: Access,
}

/// A project on the other node, as it names it there.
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
    /// New versions nobody signed (made before signing existed, or by software that doesn't).
    pub unsigned: usize,
    /// New versions signed only by keys this node has not paired with.
    pub unknown_signer: usize,
    /// Mirror lines now present, with the version each points at.
    pub lines: Vec<(String, Hash)>,
    /// Labels and notes taken from the peer.
    pub meta: MetaMerge,
    /// Why labels and notes were not synced this time (history still was).
    pub meta_skipped: Option<String>,
    /// What the other node removed since the last pull. Everything stays here; this only says so.
    pub removals: Vec<Removed>,
    /// Access that came from the other node this time.
    pub access: AccessChange,
    /// Why access was not brought along (history still was).
    pub access_skipped: Option<String>,
}

/// What a pull changed about who may use the project here.
#[derive(Debug, Default, PartialEq, Eq)]
pub struct AccessChange {
    /// People given (or moved to) the level the other node lists.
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
    /// The same thing from what was recorded earlier (for `peer status` and the project page).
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

    /// One line for a person: "deleted on MacMini: line demo (kept here at 3f2a...)".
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

/// Runs `f` over `items` on a few threads; results come back in order.
fn par_map<T: Sync, R: Send>(items: &[T], f: impl Fn(&T) -> R + Sync) -> Vec<R> {
    crate::parallel::map(items, FETCH_THREADS, f)
}

/// Fetches one object and proves it is the one asked for. Retries transient failures; an
/// object whose bytes don't hash to its id is never retried or stored.
fn fetch_verified(
    src: &dyn Source,
    uid: &str,
    id: &Hash,
    snapshot: &Hash,
    max: u64,
) -> Result<Vec<u8>, Failure> {
    let mut last = String::new();
    for attempt in 0..ATTEMPTS {
        match src.object(uid, id, snapshot, max) {
            Ok(bytes) => {
                if Hash::of(&bytes) != *id {
                    return Err(format!(
                        "the peer sent object {id} with the wrong contents; nothing from it was stored"
                    ).into());
                }
                return Ok(bytes);
            }
            Err(e) => {
                last = e;
                std::thread::sleep(std::time::Duration::from_millis(
                    200 * u64::from(attempt + 1),
                ));
            }
        }
    }
    Err(last.into())
}

/// Pulls `project`'s history from `peer` into a mirror here (see the module notes). With `room`,
/// refuses before downloading when the new data would need more than that many bytes.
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

/// Like [`pull_project`], and says how far the download is: `on_progress(bytes done, bytes
/// expected)`, once before the first chunk and after each one. The expected figure comes from
/// file sizes, so it can be a little off; it only drives a progress bar.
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
    let have = match existing {
        Some(pid) => repo.mirror_heads(pid, peer.pubkey)?,
        None => Vec::new(),
    };
    let wanted = src.since(uid, &have)?;
    // Labels and notes are a convenience: failing to read them never stops a pull of history.
    let meta = src.file_meta(uid);
    // Who may use the project over there. For a first clone it decides who owns the copy, so a
    // failure stops the pull before anything is created; later it only means access is not
    // brought in step this time.
    let members = src.members(uid);
    if let (None, Err(why)) = (existing, &members) {
        return Err(format!("could not read who may use the project: {why}").into());
    }

    // Objects first, each checked against its hash: snapshots (parents included), their
    // signatures, manifests, then every chunk we don't hold.
    let here = history_here(repo, existing)?;
    let snaps = fetch_snapshots(repo, src, uid, wanted, &here, Fetch::Store)?;
    let ids: Vec<Hash> = snaps.iter().map(|(h, _)| *h).collect();
    check_heads(&refs, &ids, &here)?;
    let sigs = fetch_signatures(src, uid, &ids)?;
    let (chunk_via, estimate) = missing_chunks(repo.blobs(), src, uid, &snaps, Fetch::Store)?;
    if let Some(room) = room {
        check_room(&chunk_via, &estimate, room)?;
    }
    let expected: u64 = chunk_via
        .keys()
        .map(|c| estimate.get(c).copied().unwrap_or(0))
        .sum();
    let todo: Vec<(Hash, Hash)> = chunk_via.into_iter().collect();
    on_progress(0, expected);
    let bytes = fetch_chunks(repo.blobs(), src, uid, &todo, &|done| {
        on_progress(done, expected);
    })?;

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
        chunks: todo.len(),
        bytes,
        unsigned,
        unknown_signer,
        lines,
        removals,
        access: first_access,
        ..Default::default()
    };
    // Labels and notes are the one thing a pull merges into local state rather than mirroring:
    // the later label wins and notes are only ever added or deleted (docs/ideas.md), so there is
    // nothing to lose and nothing for a person to decide.
    // Between one person's own nodes access is kept in step on every pull; from anyone else it
    // was only taken when the project was first cloned.
    if existing.is_some() && peer.kind == PeerKind::Same {
        match &members {
            Ok(Some(list)) => report.access = apply_members(repo, pid, peer, list, true)?,
            Ok(None) => {}
            Err(why) => report.access_skipped = Some(why.clone()),
        }
    }
    match meta {
        Ok(Some(set)) => report.meta = repo.file_meta_merge(pid, &set)?,
        Ok(None) => {}
        Err(why) => report.meta_skipped = Some(why),
    }
    Ok(report)
}

/// Whether fetched objects are written to the store (a pull) or only read (a preview, which
/// must leave no trace).
#[derive(Clone, Copy, PartialEq, Eq)]
enum Fetch {
    Store,
    ReadOnly,
}

/// The peer's signatures on `ids`. A missing one is only noted later; one that doesn't verify
/// means the peer is sending something forged or damaged, so the whole pull stops here.
fn fetch_signatures(
    src: &dyn Source,
    uid: &str,
    ids: &[Hash],
) -> Result<Vec<(Hash, String, String)>, Failure> {
    let mut sigs = Vec::new();
    for batch in ids.chunks(500) {
        for (id, signer, sig) in src.signatures(uid, batch)? {
            if !batch.contains(&id) {
                continue;
            }
            crate::identity::verify_snapshot(&signer, &id.to_hex(), &sig).map_err(|_| {
                format!("the peer sent a signature on version {id} that does not verify; nothing was recorded")
            })?;
            sigs.push((id, signer, sig));
        }
    }
    Ok(sigs)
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

/// Fetches and stores each `(chunk, via snapshot)`, verified; returns the bytes downloaded.
fn fetch_chunks(
    blobs: &dyn BlobStore,
    src: &dyn Source,
    uid: &str,
    todo: &[(Hash, Hash)],
    on_done: &(dyn Fn(u64) + Sync),
) -> Result<u64, Failure> {
    let total = std::sync::atomic::AtomicU64::new(0);
    let results = par_map(todo, |(chunk, via)| {
        let bytes = fetch_verified(src, uid, chunk, via, MAX_CHUNK_BYTES)?;
        blobs.put(&bytes)?;
        let n = bytes.len() as u64;
        on_done(total.fetch_add(n, std::sync::atomic::Ordering::Relaxed) + n);
        Ok::<u64, Failure>(n)
    });
    results.into_iter().sum()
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
        // The other node says who runs the project: they own the copy (those with an account here
        // now, the rest when they first sign in through their home node). The node's admins,
        // one of whom pulled it, can see it, and can always remove it.
        Some(list) => {
            let change = apply_members(repo, pid, peer, list, false)?;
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
        // A node too old to say: as before, every admin here owns it, or it would be invisible.
        None => {
            repo.grant_admins_owner(pid)?;
            AccessChange::default()
        }
    };
    Ok((pid, name, change))
}

/// Brings the access the other node lists into this project: each person found here (by their home
/// node and account id there, never by name) gets that level, marked as coming from `peer`; the
/// others wait as claims for their first sign-in. With `prune`, what an earlier pull brought and
/// the other node no longer lists is taken away again. Access made here is never touched.
fn apply_members(
    repo: &mut Repo,
    pid: crate::repo::ProjectId,
    peer: PeerRef,
    list: &[RemoteMember],
    prune: bool,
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
            repo.add_claim(pid, &m.home, m.user, &m.name, m.access, peer.pubkey)?;
            change.waiting += 1;
        }
    }
    if prune {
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

/// Compares the mirrors made from `peer` with what it lists now and records what it removed: a
/// line it no longer has, or a line whose new head does not descend from the old one (history
/// rewritten). Nothing is changed here: the mirror stays, old versions stay. Only events not seen
/// before are returned, so a second pull is quiet.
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

/// Every version already in this project's history. Snapshot ids resolve across projects, so a
/// version that is here only in another project counts as missing: the peer must send it.
/// Otherwise a peer could name a version of a project it can't see and have it read through
/// the mirrored one (by pointing a line at it, or naming it as a parent).
fn history_here(
    repo: &Repo,
    existing: Option<crate::repo::ProjectId>,
) -> Result<HashSet<Hash>, Failure> {
    Ok(match existing {
        Some(pid) => repo.project_history(pid)?.0,
        None => HashSet::new(),
    })
}

/// Refuses, before anything is recorded, a line head the peer neither sent nor that is already
/// in this project.
fn check_heads(
    refs: &[(String, Option<Hash>)],
    sent: &[Hash],
    here: &HashSet<Hash>,
) -> Result<(), Failure> {
    for (line, head) in refs {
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
        if !super::usable_line_name(&line) {
            return Err("the peer sent a line with an unusable name; nothing was recorded".into());
        }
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

/// Fetches the snapshots in `wanted` and every ancestor we don't hold, each checked against its
/// hash, written to the store or only read as `fetch` says.
fn fetch_snapshots(
    repo: &Repo,
    src: &dyn Source,
    uid: &str,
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
        let results = par_map(&todo, |id| {
            fetch_verified(src, uid, id, id, MAX_SNAPSHOT_BYTES)
                .and_then(|b| Snapshot::decode(&b).map(|s| (b, s)).map_err(Failure::from))
        });
        if fetched.len() + todo.len() > MAX_PULL_SNAPSHOTS {
            return Err(format!(
                "the peer's history is longer than {MAX_PULL_SNAPSHOTS} versions; nothing was recorded"
            ).into());
        }
        for (id, r) in todo.iter().zip(results) {
            let (bytes, snap) = r?;
            if fetch == Fetch::Store {
                repo.blobs().put(&bytes)?;
            }
            queue.extend(snap.parents.iter().copied());
            fetched.insert(*id, snap);
        }
    }
    Ok(fetched.into_iter().collect())
}

/// Reads each snapshot's manifest (checking it) and returns the chunks we lack, each with one
/// snapshot that makes it readable, plus a size estimate per chunk (its file's size divided by
/// the file's chunk count: exact for single-chunk files). Manifests are stored when `fetch` says so.
#[allow(clippy::type_complexity)]
fn missing_chunks(
    blobs: &dyn BlobStore,
    src: &dyn Source,
    uid: &str,
    snaps: &[(Hash, Snapshot)],
    fetch: Fetch,
) -> Result<(HashMap<Hash, Hash>, HashMap<Hash, u64>), Failure> {
    let manifests = par_map(snaps, |(id, s)| {
        fetch_verified(src, uid, &s.manifest_id, id, MAX_MANIFEST_BYTES).and_then(|b| {
            let m = Manifest::decode(&b)?;
            check_peer_manifest(&m)?;
            if fetch == Fetch::Store {
                blobs.put(&b)?;
            }
            Ok::<Manifest, Failure>(m)
        })
    });
    let mut chunk_via: HashMap<Hash, Hash> = HashMap::new();
    let mut estimate: HashMap<Hash, u64> = HashMap::new();
    // Versions share most of their chunks; look each one up once, not once per version.
    let mut checked: HashSet<Hash> = HashSet::new();
    for ((id, _), m) in snaps.iter().zip(manifests) {
        for entry in m?.entries() {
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

/// What a fetch would bring, worked out without storing or changing anything.
#[derive(Debug, Default, PartialEq, Eq, serde::Serialize)]
pub struct PullPreview {
    pub project: String,
    /// The first pull of this project: it would be created here.
    pub new_project: bool,
    pub snapshots: usize,
    pub chunks: usize,
    /// About how many bytes would be downloaded (see [`missing_chunks`]).
    pub est_bytes: u64,
    /// The peer's lines and whether each would be new here, moved, or unchanged.
    pub lines: Vec<PreviewLine>,
}

#[derive(Debug, PartialEq, Eq, serde::Serialize)]
pub struct PreviewLine {
    pub line: String,
    pub head: String,
    /// `new`, `updated` or `same`, compared with the copy `<line>@<peer>` already held.
    pub change: &'static str,
}

/// Asks the peer what it has and reports what a pull would fetch. Reads only; nothing is
/// stored, so declining after the preview leaves the node exactly as it was.
pub fn preview_pull(
    repo: &Repo,
    src: &dyn Source,
    peer_pubkey: &str,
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
    let snaps = fetch_snapshots(repo, src, uid, wanted, &here, Fetch::ReadOnly)?;
    let (chunk_via, estimate) = missing_chunks(repo.blobs(), src, uid, &snaps, Fetch::ReadOnly)?;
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
        .collect();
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
    })
}

/// Talks to a paired node over HTTP with signed requests.
pub struct HttpSource<'a> {
    pub http: &'a crate::net::http::Http,
    pub signer: crate::identity::SignFor<'a>,
}

use crate::platform::now_secs as now;

fn ok_json(r: crate::net::http::Reply) -> Result<serde_json::Value, String> {
    if r.ok() {
        Ok(r.body)
    } else {
        Err(r.error_message())
    }
}

impl Source for HttpSource<'_> {
    fn projects(&self) -> Result<Vec<(String, String)>, String> {
        let b = ok_json(
            self.http
                .signed("GET", "/api/peer/hello", None, &self.signer, now())?,
        )?;
        Ok(b["projects"]
            .as_array()
            .map(|a| {
                a.iter()
                    .filter_map(|p| {
                        Some((
                            p["name"].as_str()?.to_owned(),
                            p["uid"].as_str()?.to_owned(),
                        ))
                    })
                    .collect()
            })
            .unwrap_or_default())
    }

    fn refs(&self, uid: &str) -> Result<Vec<(String, Option<Hash>)>, String> {
        let b = ok_json(self.http.signed(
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
        let b = ok_json(self.http.signed(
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
        let body =
            serde_json::json!({ "snapshots": ids.iter().map(|h| h.to_hex()).collect::<Vec<_>>() });
        let b = ok_json(self.http.signed(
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
            &format!("/api/peer/projects/{uid}/filemeta"),
            None,
            &self.signer,
            now(),
        )?;
        if r.status == 404 {
            return Ok(None);
        }
        serde_json::from_value(ok_json(r)?)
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
            // A node that does not have the route yet (or does not share the project: then the
            // pull fails on its own refs).
            return Ok(None);
        }
        let body = ok_json(r)?;
        let list = body["members"]
            .as_array()
            .ok_or("the peer's member list was not understood")?;
        Ok(Some(
            list.iter()
                .filter_map(|m| {
                    Some(RemoteMember {
                        home: m["home"].as_str()?.to_owned(),
                        user: m["user"].as_i64()?,
                        name: m["name"].as_str()?.to_owned(),
                        access: Access::parse_grantable(m["access"].as_str()?).ok()?,
                    })
                })
                .collect(),
        ))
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

/// A manifest from a peer is untrusted input: its paths end up in checkouts and zip downloads.
/// Ingest and upload enforce the cross-platform path rules (docs/spec.md §8); a peer that skips them
/// could otherwise plant `../x`, absolute or drive-qualified names, or paths that collide on
/// macOS and Windows. Reject the whole pull rather than store such a manifest.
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
    use crate::model::ManifestEntry;
    use crate::repo::CommitInfo;
    use crate::repo::ProjectId;
    use crate::repo::Who;

    use std::sync::atomic::AtomicBool;
    use std::sync::atomic::{AtomicUsize, Ordering};
    use std::sync::Mutex;
    use tempfile::TempDir;

    const KEY: &str = "pk-of-a";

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

    /// Serves another in-process repo, with switches to break things.
    struct Fake {
        repo: Mutex<Repo>,
        uid: String,
        /// Flip a bit in every chunk served.
        corrupt_chunks: AtomicBool,
        /// Fail this many chunk requests (after retries) before behaving.
        fail_chunks_after: AtomicUsize,
        chunk_requests: AtomicUsize,
        fail_all_chunks: AtomicBool,
        forge_signatures: AtomicBool,
        drop_signatures: AtomicBool,
        fail_meta: AtomicBool,
        /// Answers who may use the project as a pairing of this kind would be told; `None` is a
        /// node too old to have the route.
        members_kind: Mutex<Option<PeerKind>>,
        /// One more line to report, pointing wherever the test says.
        extra_ref: Mutex<Option<(String, Hash)>>,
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
                fail_meta: AtomicBool::new(false),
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

    const ALICE: PeerRef = PeerRef {
        name: "alice",
        pubkey: KEY,
        kind: PeerKind::Other,
    };

    fn album(src: &Fake) -> RemoteProject<'_> {
        RemoteProject {
            name: "album",
            uid: &src.uid,
        }
    }

    fn pull(local: &mut Repo, src: &Fake) -> Result<ProjectPull, Failure> {
        pull_project(local, src, ALICE, album(src), None)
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
        r.commit(
            p,
            "main",
            &m1,
            CommitInfo {
                author: "alice",
                message: "first",
            },
        )
        .unwrap();
        let m2 = manifest(
            &r,
            &[
                ("song.wav", noise(3_000_000, 1)),
                ("notes.txt", b"v2".to_vec()),
            ],
        );
        let head = r
            .commit(
                p,
                "main",
                &m2,
                CommitInfo {
                    author: "alice",
                    message: "second",
                },
            )
            .unwrap();
        r.fork_line(p, "main", "alt").unwrap();
        (d, Fake::new(r, "album"), head)
    }

    fn bob_has_nothing_of(local: &Repo, uid: &str) -> bool {
        local.project_by_uid(uid).unwrap().is_none()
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
        // The local main is untouched and empty; the mirror holds Alice's work.
        assert_eq!(bob.line_head(pid, "main").unwrap(), None);
        assert_eq!(bob.line_head(pid, "main@alice").unwrap(), Some(head));
        assert!(bob.is_remote_line(pid, "main@alice").unwrap());
        assert!(!bob.is_remote_line(pid, "main").unwrap());
        // Every file is readable here: all chunks arrived and hash correctly.
        let m = bob.manifest_of(&head).unwrap();
        for e in m.entries() {
            for c in &e.chunks {
                assert_eq!(Hash::of(&bob.blobs().get(c).unwrap()), *c);
            }
        }
        assert_eq!(bob.log(pid, "main@alice").unwrap().len(), 2);
    }

    fn object_count(r: &Repo) -> usize {
        r.blobs().list().unwrap().len()
    }

    #[test]
    fn a_preview_reports_what_a_pull_brings_and_leaves_no_trace() {
        let (_a, src, _head) = alice();
        let (_b, mut bob) = node("bob");
        let before = object_count(&bob);
        let p = preview_pull(&bob, &src, KEY, album(&src)).unwrap();
        assert!(p.new_project);
        assert_eq!(p.snapshots, 2);
        let lines: Vec<_> = p
            .lines
            .iter()
            .map(|l| (l.line.as_str(), l.change))
            .collect();
        assert_eq!(lines, [("alt", "new"), ("main", "new")]);
        // Nothing stored, nothing recorded: declining after the preview changes nothing.
        assert_eq!(object_count(&bob), before);
        assert!(bob_has_nothing_of(&bob, &src.uid));
        assert_eq!(
            src.chunk_requests.load(Ordering::SeqCst),
            0,
            "a preview downloads no chunks"
        );

        // And it matches the pull that follows.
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

        // After the pull nothing is new; once the peer adds a version only that shows up.
        let again = preview_pull(&bob, &src, KEY, album(&src)).unwrap();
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
            a.commit(
                pid,
                "main",
                &m,
                CommitInfo {
                    author: "alice",
                    message: "third",
                },
            )
            .unwrap();
        }
        let next = preview_pull(&bob, &src, KEY, album(&src)).unwrap();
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
    fn a_pull_that_does_not_fit_is_refused_before_any_chunk_downloads() {
        let (_a, src, _head) = alice();
        let (_b, mut bob) = node("bob");
        let err = pull_project(&mut bob, &src, ALICE, album(&src), Some(1000)).unwrap_err();
        assert!(err.contains("not enough room"), "{err}");
        assert_eq!(src.chunk_requests.load(Ordering::SeqCst), 0);
        assert!(bob_has_nothing_of(&bob, &src.uid), "nothing was recorded");
        // With enough room the same pull works, including exactly-enough.
        let r = pull_project(&mut bob, &src, ALICE, album(&src), Some(10_000_000)).unwrap();
        assert_eq!(r.snapshots, 2);
    }

    #[test]
    fn a_pulled_line_cannot_point_at_another_projects_version() {
        let (_a, src, _) = alice();
        let (_b, mut bob) = node("bob");
        let secret = bob.create_project("secret").unwrap();
        let m = manifest(&bob, &[("private.txt", b"private".to_vec())]);
        let foreign = bob
            .commit(
                secret,
                "main",
                &m,
                CommitInfo {
                    author: "bob",
                    message: "private",
                },
            )
            .unwrap();
        // Snapshot ids resolve across projects: a line in the mirrored project pointing here
        // would let anyone who can see `album` read `secret`.
        *src.extra_ref.lock().unwrap() = Some(("stolen".into(), foreign));
        let err = pull(&mut bob, &src).unwrap_err();
        assert!(err.to_string().contains("did not send"), "{err}");
        assert!(bob_has_nothing_of(&bob, &src.uid));

        // Nor on a later pull, once the project is here.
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
            r.commit(
                p,
                "main",
                &m,
                CommitInfo {
                    author: "alice",
                    message: "third",
                },
            )
            .unwrap()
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
            .commit(
                pid,
                "main",
                &mine,
                CommitInfo {
                    author: "bob",
                    message: "my take",
                },
            )
            .unwrap();
        // Alice moves on; Bob pulls again.
        {
            let mut r = src.repo.lock().unwrap();
            let p = src.pid(&r);
            let m = manifest(&r, &[("other.txt", b"x".to_vec())]);
            r.commit(
                p,
                "main",
                &m,
                CommitInfo {
                    author: "alice",
                    message: "diverge",
                },
            )
            .unwrap();
        }
        pull(&mut bob, &src).unwrap();
        assert_eq!(
            bob.line_head(pid, "main").unwrap(),
            Some(my_head),
            "local line untouched"
        );
        assert_ne!(bob.line_head(pid, "main@alice").unwrap(), Some(my_head));
        // Diverged work is simply two heads.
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
            .commit(
                pid,
                "main@alice",
                &m,
                CommitInfo {
                    author: "bob",
                    message: "nope",
                },
            )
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
        // None of the damaged chunks were stored under any name.
        let stored = bob.blobs().list().unwrap();
        for id in stored {
            assert_eq!(Hash::of(&bob.blobs().get(&id).unwrap()), id);
        }
        // Once the peer is fine again, the same pull works.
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
        // Bob's own project is exactly as it was.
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
        // Bob has a device-style local line that happens to look like a mirror name.
        bob.fork_line(pid, "main@alice", "alt-copy").unwrap();
        let m = manifest(&bob, &[("z.txt", b"z".to_vec())]);
        bob.commit(
            pid,
            "alt-copy",
            &m,
            CommitInfo {
                author: "bob",
                message: "mine",
            },
        )
        .unwrap();
        // A different peer's key can't take over alice's mirror.
        let head = bob.line_head(pid, "alt-copy").unwrap().unwrap();
        assert!(bob
            .set_mirror_line(pid, "main@alice", "main", "other-key", &head)
            .is_err());
        assert!(bob
            .set_mirror_line(pid, "alt-copy", "alt-copy", KEY, &head)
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

        // Move forward: in sync.
        bob.apply_merge(
            pid,
            "main",
            "main@alice",
            &HashMap::new(),
            CommitInfo {
                author: "bob",
                message: "ff",
            },
        )
        .unwrap();
        assert_eq!(states(&bob, pid)[1].1, InSync);
        // Bob works on: ahead.
        let m = manifest(&bob, &[("mine.txt", b"x".to_vec())]);
        bob.commit(
            pid,
            "main",
            &m,
            CommitInfo {
                author: "bob",
                message: "mine",
            },
        )
        .unwrap();
        assert_eq!(states(&bob, pid)[1].1, Ahead);
        // Alice works on too: diverged, and nothing was moved by pulling.
        {
            let mut r = src.repo.lock().unwrap();
            let p = src.pid(&r);
            let m = manifest(&r, &[("hers.txt", b"y".to_vec())]);
            r.commit(
                p,
                "main",
                &m,
                CommitInfo {
                    author: "alice",
                    message: "hers",
                },
            )
            .unwrap();
        }
        pull(&mut bob, &src).unwrap();
        assert_eq!(states(&bob, pid)[1].1, Diverged);
        assert_eq!(
            bob.log(pid, "main").unwrap().len(),
            3,
            "Bob's line is exactly as he left it"
        );
        // Adopt `alt` as a line of his own with the existing fork.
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
            CommitInfo {
                author: "bob",
                message: "ff",
            },
        )
        .unwrap();
        // Both sides add byte-identical cover art on their own.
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
            r.commit(
                p,
                "main",
                &m,
                CommitInfo {
                    author: "alice",
                    message: "cover",
                },
            )
            .unwrap();
        }
        let m = manifest(
            &bob,
            &[
                ("song.wav", noise(3_000_000, 1)),
                ("notes.txt", b"v2".to_vec()),
                ("cover.png", cover),
            ],
        );
        bob.commit(
            pid,
            "main",
            &m,
            CommitInfo {
                author: "bob",
                message: "cover",
            },
        )
        .unwrap();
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
            CommitInfo {
                author: "bob",
                message: "merge",
            },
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
            SigStatus::UnknownKey(alice_key.clone())
        );
        // Once Bob pairs with her, the same stored signatures read as hers.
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
        let v = bob.file_meta_view(pid, 0).unwrap();
        assert_eq!(v.labels[0].hash, song);
        assert_eq!(v.labels[0].color.as_deref(), Some("green"));
        assert_eq!(v.notes[0].0.text, "final take");

        // Bob's own later label is not undone by pulling Alice's older one again.
        bob.set_label(pid, &song, Some("red"), "bob").unwrap();
        let again = pull(&mut bob, &src).unwrap();
        assert_eq!(again.meta, MetaMerge::default());
        assert_eq!(
            bob.file_meta_view(pid, 0).unwrap().labels[0]
                .color
                .as_deref(),
            Some("red")
        );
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
        // The mirror is exactly where it was, and the others are untouched.
        assert_eq!(bob.line_head(pid, "alt@alice").unwrap(), alt);
        assert_eq!(bob.line_head(pid, "main@alice").unwrap(), Some(head));
        // A second pull says nothing new, but the record stays for the project page.
        assert_empty!(pull(&mut bob, &src).unwrap().removals);
        let kept = bob.removals(pid, false).unwrap();
        assert_eq!(kept.len(), 1);
        assert_eq!(kept[0].kind, RemovalKind::LineDeleted);
        assert_eq!(kept[0].peer_key, KEY);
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
                apid,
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
        // Every version Bob had is still here and readable, and the mirror has moved on.
        let after = bob.all_snapshot_ids().unwrap();
        assert!(before.iter().all(|h| after.contains(h)));
        assert!(bob.manifest_of(&old_head).is_ok());
        assert_ne!(bob.line_head(pid, "main@alice").unwrap(), Some(old_head));
        // Nothing the old versions need is garbage.
        let plan = crate::repo::gc_plan(&bob, std::time::Duration::from_secs(0)).unwrap();
        assert!(plan.garbage.is_empty(), "{} objects", plan.garbage.len());
        // Reported once.
        assert_empty!(pull(&mut bob, &src).unwrap().removals);
    }

    #[test]
    fn a_project_the_peer_stopped_sharing_keeps_everything_and_is_reported_once() {
        let (_a, src, head) = alice();
        let (_b, mut bob) = node("bob");
        pull(&mut bob, &src).unwrap();
        let (pid, _) = bob.project_by_uid(&src.uid).unwrap().unwrap();
        let listed = src.projects().unwrap();
        assert_empty!(note_unshared(&mut bob, ALICE, &listed).unwrap());
        assert_eq!(note_unshared(&mut bob, ALICE, &[]).unwrap(), ["album"]);
        assert_empty!(note_unshared(&mut bob, ALICE, &[]).unwrap());
        assert_eq!(bob.line_head(pid, "main@alice").unwrap(), Some(head));
        assert!(bob.manifest_of(&head).is_ok());
        let kept = bob.removals(pid, false).unwrap();
        assert_eq!(kept.len(), 1);
        assert_eq!(kept[0].kind, RemovalKind::Unshared);
    }

    // ---- access travels with a clone ----

    fn set_kind(src: &Fake, kind: Option<PeerKind>) {
        *src.members_kind.lock().unwrap() = kind;
    }

    fn peer_ref(kind: PeerKind) -> PeerRef<'static> {
        PeerRef { kind, ..ALICE }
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
        a_key: String,
        eve: i64,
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
        a.commit(
            pid,
            "main",
            &m,
            CommitInfo {
                author: "alex",
                message: "first",
            },
        )
        .unwrap();
        let a_key = a.identity_of(alex).unwrap().0;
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
            let (_, n) = r.linked_user(&a_key, alex, "alex", "alice").unwrap();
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
        // B is the same person's node: everyone's access comes, with the person matched by their
        // home node and account id, so the vouched alex owns the copy.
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
            t.b.claims_via(pid, KEY).unwrap(),
            [(t.a_key.clone(), t.eve)]
        );

        // C is someone else's node: only the owners come, and eve is not even named to it.
        set_kind(&t.src, Some(PeerKind::Other));
        let r = pull_as(&mut t.c, &t.src, PeerKind::Other);
        assert_eq!((r.access.set, r.access.waiting), (1, 0), "{:?}", r.access);
        assert_eq!(access_of(&t.c, "album", &t.alex_on[1]), Access::Owner);
        assert_eq!(access_of(&t.c, "album", "cee-admin"), Access::Viewer);
        let pid_c = t.c.project_id("album").unwrap();
        assert_empty!(t.c.claims_via(pid_c, KEY).unwrap());

        // The same person is the same account on both copies, by identity.
        let id = |r: &Repo, n: &str| {
            r.identity_of(r.user_by_name(n).unwrap().unwrap().id)
                .unwrap()
        };
        assert_eq!(id(&t.b, &t.alex_on[0]), id(&t.c, &t.alex_on[1]));

        // Eve signs in to B through her home node later: her access is waiting for her.
        let (eve_b, _) = t.b.linked_user(&t.a_key, t.eve, "eve", "alice").unwrap();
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
        // Someone B's admin shared the copy with, and eve, who signs in on B.
        let friend =
            t.b.create_user_with_role("friend", "$argon2id$x", crate::repo::Role::Member)
                .unwrap();
        t.b.set_member_by_id(pid, friend, Access::Viewer).unwrap();
        let (eve_b, _) = t.b.linked_user(&t.a_key, t.eve, "eve", "alice").unwrap();
        let level = |r: &Repo, u: i64| {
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

        // A lowers eve to viewer: B follows. Then A removes her: she loses it on B too.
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
        // What B's admin granted, and B's own admin's view, stay.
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
        assert_empty!(t.c.claims_via(pid_c, KEY).unwrap());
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
