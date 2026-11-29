//! One pull: fetch what changed and apply it.

use super::super::creds;
use super::super::error::{ClientError, ClientResult};
use super::super::links::{link_id, Link};
use super::super::lock::lock_link;
use super::super::progress::Progress;
use super::super::resume;
use super::super::scan;
use super::super::sync::connect;
use super::applying::{apply, journal_name, read_journal, Journal, Transition};
use super::transfer::{fetch_manifest, line_head, HttpSource};
use super::{Applied, ApplyOptions};
use std::fs::{self};
use std::path::Path;

#[derive(Debug, Default)]
pub struct Report {
    pub up_to_date: bool,
    pub line: String,
    pub applied: Applied,
    /// An interrupted download was finished (the line may have moved on since).
    pub resumed: bool,
    /// The line has newer work than what was just applied; run again for it.
    pub more_on_server: bool,
}

/// The version to download, and whether it finishes an interrupted download of the version
/// `last` we are on (`head` is the line's newest on the node).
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
            let _ = fs::remove_file(cfg.join(journal_name(id)));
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

pub fn pull_once(link: &mut Link, cfg: &Path, quiet: bool) -> ClientResult<Report> {
    pull_with(link, cfg, quiet, None)
}

/// `pull_once`, reporting how far the download has got into `progress`.
pub fn pull_with(
    link: &mut Link,
    cfg: &Path,
    quiet: bool,
    progress: Option<std::sync::Arc<Progress>>,
) -> ClientResult<Report> {
    let say = |msg: String| {
        if !quiet {
            eprintln!("{msg}");
        }
    };
    let id = link_id(&link.dir);
    let _lock = lock_link(cfg, &id, "a pull")?;
    // Interrupted writes of the hash cache (or any config file) leave temp files behind.
    creds::sweep_stale_tmp(cfg, creds::STALE_TMP_AGE);
    // Whatever the transfer counts is also written for the tray and `status`, while it runs.
    let progress = progress.unwrap_or_default();
    let _mirror = super::super::progress::mirror(
        super::super::progress::mirror_path(cfg, &id),
        "down",
        std::sync::Arc::clone(&progress),
    );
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

    let base = if last.is_empty() {
        Vec::new()
    } else {
        fetch_manifest(&http, &link.project, &last)?
    };
    let target_entries = fetch_manifest(&http, &link.project, &target)?;

    // What is in the folder right now.
    let root = Path::new(&link.dir);
    say(format!("Checking {} ...", link.dir));
    // The project's own rules, as syncing up uses: a file it skips is not unsynced work.
    let rules = scan::project_rules(detail.get("ignore"));
    let (_, local) = scan::scan_and_hash(root, &rules, cfg, &id)?;

    say(format!(
        "Downloading {} ...",
        crate::platform::short12(&target)
    ));
    let source = HttpSource {
        http: &http,
        project: &link.project,
    };
    let applied = resume::track(cfg, &id, resume::Op::Pull, &progress, || {
        apply(
            root,
            &local,
            Transition {
                base: &base,
                target: &target_entries,
                target_snapshot: &target,
                resuming,
            },
            &source,
            &ApplyOptions {
                progress: Some(std::sync::Arc::clone(&progress)),
                ..Default::default()
            },
            &mut || {
                let j = Journal {
                    base: last.clone(),
                    target: target.clone(),
                };
                let text = serde_json::to_string(&j).map_err(|e| e.to_string())?;
                Ok(creds::write_private(cfg, &journal_name(&id), &text)?)
            },
        )
        .map_err(ClientError::from)
    })?;

    let _ = fs::remove_file(cfg.join(journal_name(&id)));
    link.last_synced = Some(target.clone());
    link.last_synced_at = Some(super::super::now_secs());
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
        "Downloaded into {}: {} file{} written ({}{}), {} removed.{}",
        link.dir,
        r.applied.written,
        if r.applied.written == 1 { "" } else { "s" },
        crate::human::bytes(r.applied.bytes),
        moved_note(r.applied.moved),
        r.applied.removed,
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

/// ", 3 moved here without downloading" when files were copied from elsewhere in the folder.
pub(in crate::client) fn moved_note(moved: usize) -> String {
    match moved {
        0 => String::new(),
        n => format!(", {n} moved here without downloading"),
    }
}
