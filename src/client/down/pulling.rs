use super::super::creds;
use super::super::error::{ClientError, ClientResult};
use super::super::links::{link_id, Link};
use super::super::lock::with_fresh_link;
use super::super::progress::Progress;
use super::super::resume;
use super::super::scan;
use super::super::sync::connect;
use super::super::Voice;
use super::apply_folders;
use super::applying::{apply, clear_journal, read_journal, write_journal, Journal, Transition};
use super::transfer::{fetch_tree, line_head, HttpSource};
use super::{Applied, ApplyOptions};
use std::path::Path;

#[derive(Debug, Default)]
pub struct Report {
    pub up_to_date: bool,
    pub line: String,
    pub applied: Applied,
    /// An interrupted download was finished (the line may have moved on since).
    pub resumed: bool,
    pub more_on_server: bool,
}

/// The version to download, and whether it resumes an interrupted download of `last`.
fn pick_target(
    cfg: &Path,
    id: &str,
    last: &str,
    head: Option<&str>,
    line: &str,
) -> ClientResult<(String, bool)> {
    let journal = read_journal(cfg, id);
    match journal {
        Some(j) if j.base == last => return Ok((j.target, true)),
        // Syncing up (or another download) moved on since: the journal is stale.
        Some(_) => {
            clear_journal(cfg, id);
        }
        None => {}
    }
    match head {
        Some(h) => Ok((h.to_owned(), false)),
        None => Err(ClientError::Refused(format!(
            "the line {line:?} has no versions on the server yet, so there is nothing to download"
        ))),
    }
}

pub fn pull_once(link: &mut Link, cfg: &Path, voice: Voice) -> ClientResult<Report> {
    pull_with(link, cfg, voice, None)
}

pub fn pull_with(
    link: &mut Link,
    cfg: &Path,
    voice: Voice,
    progress: Option<std::sync::Arc<Progress>>,
) -> ClientResult<Report> {
    with_fresh_link(cfg, link, "a pull", |link| {
        pull_with_held(link, cfg, voice, progress)
    })
}

fn pull_with_held(
    link: &mut Link,
    cfg: &Path,
    voice: Voice,
    progress: Option<std::sync::Arc<Progress>>,
) -> ClientResult<Report> {
    let id = link_id(&link.dir);
    // Interrupted writes of the hash cache (or any config file) leave temp files behind.
    creds::sweep_stale_tmp(cfg, creds::STALE_TMP_AGE);
    // Whatever the transfer counts is also written for the tray and `status`, while it runs.
    let progress = progress.unwrap_or_default();
    let _mirror = super::super::progress::mirror_for(cfg, &id, "down", &progress);
    let (http, detail, _) = connect(link, cfg)?;
    super::super::sync::follow_purges(&http, link);

    let head = line_head(&detail, &link.line);
    let last = link.last_synced.clone().unwrap_or_default();
    let (target, resuming) = pick_target(cfg, &id, &last, head.as_deref(), &link.line)?;
    if !resuming && link.last_synced.as_deref() == Some(target.as_str()) {
        return Ok(Report {
            up_to_date: true,
            line: link.line.clone(),
            ..Default::default()
        });
    }

    let (base, base_dirs) = if last.is_empty() {
        (Vec::new(), Vec::new())
    } else {
        fetch_tree(&http, &link.project, &last)?
    };
    let (target_entries, target_dirs) = fetch_tree(&http, &link.project, &target)?;

    let root = Path::new(&link.dir);
    voice.say(&format!("Checking {} ...", link.dir));
    // The project's own rules, as syncing up uses: a file it skips is not unsynced work.
    let rules = scan::project_rules(detail.get("ignore"));
    let (_, local) = scan::scan_and_hash(root, &rules, cfg, &id)?;

    voice.say(&format!(
        "Downloading {} ...",
        crate::platform::short12(&target)
    ));
    let source = HttpSource {
        http: &http,
        project: &link.project,
    };
    let applied = resume::track(cfg, &id, resume::Op::Pull, &progress, || {
        let mut applied = apply(
            root,
            &local,
            Transition {
                base: &base,
                target: &target_entries,
                target_snapshot: &target,
                resuming,
            },
            &source,
            &ApplyOptions::reporting_to(&progress),
            &mut || {
                let j = Journal {
                    base: last.clone(),
                    target: target.clone(),
                };
                write_journal(cfg, &id, &j)
            },
        )
        .map_err(ClientError::from)?;
        let folders = apply_folders(root, &base_dirs, &target_dirs).map_err(ClientError::from)?;
        applied.folders_made = folders.made;
        applied.folders_removed = folders.removed;
        Ok(applied)
    })?;

    clear_journal(cfg, &id);
    link.mark_synced(target.clone());
    Ok(Report {
        up_to_date: false,
        more_on_server: head.as_deref().is_some_and(|h| h != target),
        line: link.line.clone(),
        applied,
        resumed: resuming,
    })
}

pub fn print_report(link: &Link, r: &Report) {
    if r.up_to_date {
        println!(
            "Up to date: {} already has the latest of {:?}.",
            link.dir, r.line
        );
        return;
    }
    println!(
        "Downloaded into {}: {} file{} written ({}{}), {} removed{}.{}",
        link.dir,
        r.applied.written,
        if r.applied.written == 1 { "" } else { "s" },
        crate::human::bytes(r.applied.bytes),
        moved_note(r.applied.moved),
        r.applied.removed,
        folders_note(&r.applied),
        if r.resumed {
            " (finished an interrupted download)"
        } else {
            ""
        }
    );
    if r.more_on_server {
        println!("The line has moved on again meanwhile; run `stemma sync --down` once more to catch up.");
    }
}

pub(in crate::client) fn moved_note(moved: usize) -> String {
    match moved {
        0 => String::new(),
        n => format!(", {n} moved here without downloading"),
    }
}

/// ", 2 empty folders made, 1 removed", or nothing when no folder changed.
pub(in crate::client) fn folders_note(a: &Applied) -> String {
    match (a.folders_made, a.folders_removed) {
        (0, 0) => String::new(),
        (m, r) => format!(", empty folders: {m} made, {r} removed"),
    }
}
