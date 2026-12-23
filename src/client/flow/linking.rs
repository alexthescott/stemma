use super::super::creds;
use super::super::down::line_head;
use super::super::down::{self, ApplyOptions, Entry, HttpSource, TRASH_DIR};
use super::super::error::{ClientError, ClientResult};
use super::super::http::enc;
use super::super::links::{link_id, Link};
use super::super::lock::with_fresh_link;
use super::super::mergeapply::{apply_plan, Target};
use super::super::progress::Progress;
use super::super::reconcile::{self, Choice};
use super::super::resume;
use super::super::scan;
use super::super::stash::{self};
use super::super::sync::connect;
use super::inspecting::{cache_name, line_exists, save_base_cache_with, scan_local};
use super::reconciling::{settle, stamp, Mode};
use std::collections::BTreeMap;
use std::fs;
use std::path::Path;

/// The per-folder files kept in the config directory, named by the folder's id: the hash cache,
/// the base version's file list, a waiting stash, and an unfinished download's journal.
pub(super) fn state_files(id: &str) -> [String; 6] {
    [
        scan::cache_name(id),
        cache_name(id),
        stash::record_name(id),
        down::journal_name(id),
        resume::record_name(id),
        resume::upload_name(id),
    ]
}

/// Forgets the folder's saved state in the config directory; the folder itself is not touched.
pub fn forget(cfg: &Path, link: &Link) {
    for name in state_files(&link_id(&link.dir)) {
        crate::client::remove_logged(&cfg.join(name));
    }
}

/// A file that did not move would leave the relinked folder without its resume or stash record.
pub(super) fn move_state(cfg: &Path, from: &str, to: &str) -> ClientResult<()> {
    for (old, new) in state_files(from).into_iter().zip(state_files(to)) {
        match fs::rename(cfg.join(&old), cfg.join(new)) {
            Err(e) if e.kind() != std::io::ErrorKind::NotFound => {
                return Err(ClientError::local(
                    format!("cannot move the folder's state {old}"),
                    e,
                ));
            }
            _ => {}
        }
    }
    Ok(())
}

fn followed(cfg: &Path, dir: &str) -> ClientResult<Link> {
    super::super::links::load(cfg)?
        .links
        .into_iter()
        .find(|l| l.dir == dir)
        .ok_or_else(|| not_followed(dir))
}

fn not_followed(dir: &str) -> ClientError {
    ClientError::Invalid(format!("{dir} is not a followed folder"))
}

/// Keeps the version the folder last matched, which is in both lines' history, so the usual
/// three-way rules apply. Changes no file.
pub fn follow_line(cfg: &Path, dir: &str, line: &str) -> ClientResult<Link> {
    let link = followed(cfg, dir)?;
    let (_, detail, _) = connect(&link, cfg)?;
    if !line_exists(&detail, line) {
        return Err(ClientError::Refused(format!(
            "the project has no line {line:?} on the node"
        )));
    }
    super::super::links::update(cfg, |all| {
        let l = all
            .links
            .iter_mut()
            .find(|l| l.dir == dir)
            .ok_or_else(|| not_followed(dir))?;
        l.line = line.to_owned();
        Ok(l.clone())
    })
}

/// Asks the node to bring back this folder's deleted line (allowed for 14 days).
pub fn restore_deleted_line(cfg: &Path, dir: &str) -> ClientResult<()> {
    let link = followed(cfg, dir)?;
    let (http, _, _) = connect(&link, cfg)?;
    let r = http.post_json(
        &format!("/api/projects/{}/restore-line", enc(&link.project)),
        &serde_json::json!({ "line": link.line }),
    )?;
    if r.ok() {
        Ok(())
    } else {
        Err(r.error())
    }
}

/// The new place must exist and hold files: an empty one would look like every file had been
/// deleted (starting over is "stop following" and bringing the project in again).
pub fn relink(cfg: &Path, old_dir: &str, new_dir: &Path) -> ClientResult<Link> {
    use super::super::links;
    let new_dir = &crate::platform::typed_path(new_dir);
    let new = crate::platform::canonicalize(new_dir)
        .map_err(|e| ClientError::local(format!("cannot use {}", new_dir.display()), e))?;
    if !new.is_dir() {
        return Err(ClientError::Invalid(format!(
            "{} is not a folder",
            new.display()
        )));
    }
    let holds_files = fs::read_dir(&new)
        .map_err(|e| ClientError::local(format!("cannot read {}", new.display()), e))?
        .flatten()
        .any(|e| e.file_name() != TRASH_DIR);
    if !holds_files {
        return Err(ClientError::Refused(format!(
            "{} is empty, so it would look as if every file had been deleted. Choose the folder that \
             holds the files, or stop following and bring the project in again to start over.",
            new.display()
        )));
    }
    let new_str = new
        .to_str()
        .ok_or_else(|| ClientError::Invalid("the folder's path is not valid UTF-8".into()))?
        .to_owned();
    let relinked = links::update(cfg, |all| {
        all.relink(old_dir, &new_str)?;
        all.links
            .iter()
            .find(|l| l.dir == new_str)
            .cloned()
            .ok_or_else(|| ClientError::Local("the link was lost while saving".into()))
    })?;
    move_state(cfg, &link_id(old_dir), &link_id(&new_str))?;
    Ok(relinked)
}

/// What a folder that is not followed yet has against a line on the node. Read-only.
pub struct NewComparison {
    /// The line's newest version on the node; `None` for a project nothing was saved to yet,
    /// where every file in the folder is its own (the first push makes the first version).
    pub head: Option<String>,
    pub theirs: Vec<Entry>,
    /// Path to hash; empty when the folder does not exist yet.
    pub local: BTreeMap<String, String>,
}

/// Compares a folder with a line on the node before following it. Changes nothing.
pub fn compare_new(
    cfg: &Path,
    server: &str,
    project: &str,
    dir: &Path,
    line: &str,
) -> ClientResult<NewComparison> {
    let dir = &crate::platform::typed_path(dir);
    let server = &super::super::nodes::signed_in_as(&creds::load(cfg)?, server);
    let server_url = super::super::parse_server_url(server)?;
    let link = Link {
        dir: dir.to_string_lossy().into_owned(),
        server: server_url.base,
        project: project.to_owned(),
        line: line.to_owned(),
        last_synced: None,
        last_synced_at: None,
    };
    let (http, detail, _) = connect(&link, cfg)?;
    if !line_exists(&detail, line) {
        return Err(ClientError::Refused(format!(
            "the project has no line {line:?} on the node"
        )));
    }
    let head = line_head(&detail, line);
    let theirs = match &head {
        Some(h) => down::fetch_manifest(&http, project, h)?,
        None => Vec::new(),
    };
    let local = if dir.is_dir() {
        scan_local(&link, cfg, Some(&detail["ignore"]))?.hashes
    } else {
        BTreeMap::new()
    };
    Ok(NewComparison {
        head,
        theirs,
        local,
    })
}

/// Judged against no base: missing files come in, identical ones match, files only here stay as
/// this folder's own work, and differing ones need a choice in `choices`. Afterwards the folder
/// counts as being at the node's version.
pub fn adopt(
    link: &mut Link,
    cfg: &Path,
    choices: &BTreeMap<String, Choice>,
    progress: Option<std::sync::Arc<Progress>>,
) -> ClientResult<()> {
    with_fresh_link(cfg, link, "linking", |link| {
        adopt_held(link, cfg, choices, progress)
    })
}

fn adopt_held(
    link: &mut Link,
    cfg: &Path,
    choices: &BTreeMap<String, Choice>,
    progress: Option<std::sync::Arc<Progress>>,
) -> ClientResult<()> {
    let id = link_id(&link.dir);
    let progress = progress.unwrap_or_default();
    let _mirror = super::super::progress::mirror_for(cfg, &id, "down", &progress);
    let (http, detail, _) = connect(link, cfg)?;
    let head = line_head(&detail, &link.line).ok_or_else(|| {
        ClientError::Refused(format!("the line {:?} has no versions yet", link.line))
    })?;
    let (theirs, theirs_dirs) = down::fetch_tree(&http, &link.project, &head)?;
    let local = scan_local(link, cfg, Some(&detail["ignore"]))?.hashes;
    let p = reconcile::plan(&[], &theirs, &local);
    let (items, _open) = settle(&p, choices, "node", &local, &theirs, Mode::Apply)?;
    let root = Path::new(&link.dir);
    let trash = root.join(TRASH_DIR).join(stamp());
    let src = HttpSource {
        http: &http,
        project: &link.project,
    };
    let op = resume::Op::Adopt {
        choices: choices.clone(),
    };
    resume::track(cfg, &id, op, &progress, || {
        apply_plan(
            &Target {
                root,
                local: &local,
                base: &[],
                snapshot: &head,
                src: &src,
                trash: &trash,
                opts: &ApplyOptions::reporting_to(&progress),
            },
            &items,
        )
        .map_err(ClientError::from)?;
        down::apply_folders(root, &[], &theirs_dirs).map_err(ClientError::from)?;
        Ok(())
    })?;
    save_base_cache_with(cfg, &id, &head, &theirs, Some(&theirs_dirs));
    link.mark_synced(head);
    Ok(())
}

#[derive(Clone, Copy, Debug)]
pub struct Follow<'a> {
    pub server: &'a str,
    pub project: &'a str,
    pub line: &'a str,
    pub dir: &'a Path,
}

/// An empty or new folder is downloaded; one with files is reconciled with `choices`.
pub fn follow(
    cfg: &Path,
    what: &Follow,
    choices: &BTreeMap<String, Choice>,
    progress: Option<std::sync::Arc<Progress>>,
) -> ClientResult<Link> {
    use super::super::links;
    let server = &super::super::nodes::signed_in_as(&creds::load(cfg)?, what.server);
    let server_url = super::super::parse_server_url(server)?;
    let (folder, nonempty) = open_folder(what.dir)?;
    let line = what.line;
    let mut link = Link {
        dir: folder,
        server: server_url.base,
        project: what.project.to_owned(),
        line: line.to_owned(),
        last_synced: None,
        last_synced_at: None,
    };
    // A project nothing was saved to yet has nothing to bring in: the folder just follows it,
    // and whatever is in it goes up as the first version when the person pushes.
    let (_, detail, _) = connect(&link, cfg)?;
    if !line_exists(&detail, line) {
        return Err(ClientError::Refused(format!(
            "the project has no line {line:?} on the node"
        )));
    }
    links::update(cfg, |all| all.add(link.clone()))?;
    if line_head(&detail, line).is_none() {
        return Ok(link);
    }
    let done = if nonempty {
        adopt(&mut link, cfg, choices, progress)
    } else {
        down::pull_with(&mut link, cfg, crate::client::Voice::Quiet, progress).map(|_| ())
    };
    match done {
        Ok(_) => Ok(link),
        Err(e) => {
            // A transfer that was cut off keeps its link, so the folder shows what it has and can
            // carry on. Anything else leaves no half-made link behind.
            if resume::load(cfg, &link_id(&link.dir)).is_none() {
                let _ = links::update(cfg, |all| {
                    all.links.retain(|l| l.dir != link.dir);
                    Ok(())
                });
            }
            Err(e)
        }
    }
}

/// The folder to follow in, created if it is new, as a canonical UTF-8 path, and whether it
/// already has anything in it.
fn open_folder(dir: &Path) -> ClientResult<(String, bool)> {
    let dir = &crate::platform::typed_path(dir);
    // The page's server runs somewhere the person never sees: a bare name would land there.
    if !dir.is_absolute() {
        return Err(ClientError::Invalid(format!(
            "{} is not a whole path. Give all of it, for example {}",
            dir.display(),
            crate::platform::home_dir()
                .join("Music")
                .join("song")
                .display()
        )));
    }
    if !dir.exists() {
        fs::create_dir_all(dir)
            .map_err(|e| ClientError::local(format!("cannot create {}", dir.display()), e))?;
    }
    let folder = crate::platform::canonicalize(dir)
        .map_err(|e| ClientError::local(format!("cannot use {}", dir.display()), e))?;
    let nonempty = fs::read_dir(&folder)
        .map_err(|e| ClientError::local(format!("cannot read {}", folder.display()), e))?
        .next()
        .is_some();
    let folder = folder
        .to_str()
        .ok_or_else(|| ClientError::Invalid("the folder's path is not valid UTF-8".into()))?
        .to_owned();
    Ok((folder, nonempty))
}
