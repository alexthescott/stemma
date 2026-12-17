use super::args::{
    BackupArgs, Command, MergeArgs, PreviewsCommand, ProjectCommand, ServeArgs, SnapshotArgs,
};
use super::peer;
use super::users::{init, user_command};
use super::{open_repo, short, CliResult};
use crate::ingest::{ingest_dir_reusing, IgnoreRules, Reuse, StatCache};
use crate::repo::CommitInfo;
use crate::repo::{checkout, gc_execute, gc_plan, verify, DataDir, Repo, MAIN_LINE};
use std::error::Error;
use std::path::Path;
use std::time::Duration;

fn sig_text(s: &crate::repo::SigStatus) -> String {
    use crate::repo::SigStatus::*;
    match s {
        ThisNode => "by this node".to_owned(),
        Peer(n) => format!("by peer {n}"),
        UnknownKey(k) => format!(
            "by a key you have not paired with ({})",
            crate::identity::fingerprint(k)
        ),
        Unsigned => "no (nobody vouches for this version)".to_owned(),
    }
}

pub(super) fn store_command(command: Command, root: &Path) -> CliResult {
    match command {
        Command::Login { .. }
        | Command::Logout { .. }
        | Command::Whoami { .. }
        | Command::Projects { .. }
        | Command::Link { .. }
        | Command::Links
        | Command::Unlink { .. }
        | Command::Sync { .. }
        | Command::Reconcile { .. }
        | Command::Purge { .. }
        | Command::Watch { .. }
        | Command::Status { .. }
        | Command::Service { .. }
        | Command::Install { .. }
        | Command::Uninstall { .. }
        | Command::Open
        | Command::Window { .. }
        | Command::Launch
        | Command::Tray { .. } => {
            unreachable!("client commands return before a data directory is resolved")
        }
        Command::Init {
            admin_name,
            password_stdin,
            remember,
        } => init(root, &admin_name, password_stdin, remember),
        Command::User { command } => {
            let (dd, mut repo) = open_repo(root)?;
            user_command(&dd, &mut repo, command)
        }
        Command::Node { command } => {
            let dd = DataDir::open(root)?;
            peer::node_command(&dd, command)
        }
        Command::Peer { command } => {
            let (dd, mut repo) = open_repo(root)?;
            peer::peer_command(&dd, &mut repo, command)
        }
        Command::Project { command } => {
            let (_dd, mut repo) = open_repo(root)?;
            project_command(&mut repo, command)
        }
        Command::Snapshot(args) => snapshot_command(root, args),
        Command::Log { project, line } => log_command(root, &project, &line),
        Command::Fork {
            project,
            from,
            line,
        } => fork_command(root, &project, &from, &line),
        Command::DeleteLine {
            project,
            line,
            confirm,
        } => delete_line_command(root, &project, &line, confirm),
        Command::DeletedLines { project } => deleted_lines_command(root, &project),
        Command::RestoreLine {
            project,
            line,
            as_name,
        } => restore_line_command(root, &project, &line, as_name.as_deref()),
        Command::PurgeLine { project, line } => purge_line_command(root, &project, &line),
        Command::Merge(args) => merge_command(root, args),
        Command::Checkout {
            project,
            reference,
            to,
        } => checkout_command(root, &project, &reference, &to),
        Command::Verify { project, repair } => verify_command(root, project.as_deref(), repair),
        Command::Storage { limit, json } => storage_command(root, limit.as_deref(), json),
        Command::Backup(args) => backup_command(root, &args),
        Command::MoveStore { to, yes } => move_store(root, &to, yes),
        Command::RestoreStore { from, to, yes } => restore_store(&from, &to, yes),
        Command::Serve(args) => serve_command(root, &args),
        Command::Gc { delete, grace_secs } => gc_command(root, delete, grace_secs),
        Command::ShareSpace { dir, yes } => share_space_command(root, &dir, yes),
        Command::Previews {
            command: PreviewsCommand::Prune { max_mb, delete },
        } => prune_previews_command(root, max_mb, delete),
    }
}

fn open_project(
    root: &Path,
    project: &str,
) -> Result<(Repo, crate::repo::ProjectId), Box<dyn std::error::Error>> {
    let (_dd, repo) = open_repo(root)?;
    let pid = repo.project_id(project)?;
    Ok((repo, pid))
}

fn fork_command(root: &Path, project: &str, from: &str, line: &str) -> CliResult {
    let (mut repo, pid) = open_project(root, project)?;
    let snap = repo.fork_line(pid, from, line)?;
    println!("line {line:?} now points at {}", short(&snap));
    Ok(())
}

/// Hides the line for 14 days; needs `confirm` when it holds versions no other line has.
fn delete_line_command(root: &Path, project: &str, line: &str, confirm: bool) -> CliResult {
    let (mut repo, pid) = open_project(root, project)?;
    let only_here = repo
        .line_standings(pid)?
        .into_iter()
        .find(|l| l.name == line)
        .map_or(0, |l| l.only_here);
    if only_here > 0 && !confirm {
        return Err(format!(
            "{line:?} holds {only_here} version(s) no other line has. They stay on the node \
             and the line can be restored for 14 days. Run again with --confirm to delete it."
        )
        .into());
    }
    repo.purge_expired_lines()?;
    repo.delete_line(pid, line, "cli")?;
    println!("line {line:?} deleted; restore it within 14 days with: stemma restore-line {project} {line}");
    Ok(())
}

fn deleted_lines_command(root: &Path, project: &str) -> CliResult {
    let (mut repo, pid) = open_project(root, project)?;
    repo.purge_expired_lines()?;
    for d in repo.deleted_lines(pid)? {
        println!(
            "{}  {} day(s) left  {} version(s) only here{}",
            d.name,
            d.seconds_left.div_ceil(86_400),
            d.only_here,
            d.merged_into
                .map_or(String::new(), |m| format!("  merged into {m}"))
        );
    }
    Ok(())
}

fn restore_line_command(
    root: &Path,
    project: &str,
    line: &str,
    as_name: Option<&str>,
) -> CliResult {
    let (mut repo, pid) = open_project(root, project)?;
    let name = repo.restore_line(pid, line, as_name)?;
    println!("line {name:?} restored");
    Ok(())
}

/// The line's versions stay.
fn purge_line_command(root: &Path, project: &str, line: &str) -> CliResult {
    let (mut repo, pid) = open_project(root, project)?;
    repo.purge_deleted_line(pid, line)?;
    println!("line {line:?} removed for good (no version or file was deleted)");
    Ok(())
}

fn checkout_command(root: &Path, project: &str, reference: &str, to: &Path) -> CliResult {
    let (repo, pid) = open_project(root, project)?;
    let snap = repo.resolve(pid, reference)?;
    let r = checkout(&repo, &snap, to)?;
    println!(
        "restored {} files ({} bytes) to {}",
        r.files,
        r.bytes,
        to.display()
    );
    if r.cloned > 0 {
        println!(
            "  {} of them share disk space with the store (copy-on-write clones)",
            r.cloned
        );
    }
    Ok(())
}

/// `--author`, else the login name ($USER, %USERNAME%), else "unknown".
fn author_or_user(author: Option<String>) -> String {
    author
        .or_else(crate::platform::user_name)
        .unwrap_or_else(|| "unknown".into())
}

fn project_command(repo: &mut Repo, command: ProjectCommand) -> CliResult {
    match command {
        ProjectCommand::Create { name, owner } => {
            let owner_id = repo.cli_owner(owner.as_deref())?;
            repo.create_project_owned(&name, owner_id)?;
            println!("created project {name:?} with line {MAIN_LINE:?}");
        }
        ProjectCommand::Share { name, user, access } => {
            let pid = repo.project_id(&name)?;
            let level = crate::repo::Access::parse_grantable(&access)?;
            repo.set_member(pid, &user, level)?;
            println!("{user} now has {} access to {name:?}", level.as_str());
        }
        ProjectCommand::Unshare { name, user } => {
            let pid = repo.project_id(&name)?;
            repo.remove_member(pid, &user)?;
            println!("{user} no longer has access to {name:?}");
        }
        ProjectCommand::Members { name } => {
            let pid = repo.project_id(&name)?;
            let members = repo.members(pid)?;
            if members.is_empty() {
                println!("(no owners; grant one with `stemma project share {name} <user> --access owner`)");
            }
            for m in members {
                let note = if m.pending {
                    "  (invited, not set up yet)"
                } else {
                    ""
                };
                println!("{:<24} {}{note}", m.user, m.access.as_str());
            }
        }
        ProjectCommand::Archive { name } => {
            let pid = repo.project_id(&name)?;
            repo.archive_project(pid)?;
            println!("archived {name:?}: hidden and read-only; history and files are kept (undo: stemma project restore {name:?})");
        }
        ProjectCommand::Restore { name } => {
            let pid = repo.project_id(&name)?;
            repo.restore_project(pid)?;
            println!("restored {name:?}");
        }
        ProjectCommand::Delete { name, yes } => delete_project(repo, &name, yes)?,
        ProjectCommand::Ignore { name, add } => {
            let pid = repo.project_id(&name)?;
            let mut patterns = repo.ignore_rules(pid)?.patterns().to_vec();
            if !add.is_empty() {
                patterns.extend(add);
                repo.set_ignore_rules(pid, &IgnoreRules::new(patterns.clone()))?;
            }
            for p in repo.ignore_rules(pid)?.patterns() {
                println!("{}", p.escape_debug());
            }
        }
        ProjectCommand::List => {
            for p in repo.projects()? {
                println!("{}", p.name);
            }
            for a in repo.archived_projects_all()? {
                println!("{}  (archived)", a.project.name);
            }
        }
    }
    Ok(())
}

/// `project delete`: a dry run unless `yes`.
fn delete_project(repo: &mut Repo, name: &str, yes: bool) -> CliResult {
    let pid = repo.project_id(name)?;
    let plan = if yes {
        repo.delete_project(pid)?
    } else {
        repo.plan_delete_project(pid)?
    };
    let verb = if yes { "deleted" } else { "would delete" };
    println!(
        "{verb} project {name:?}: {} snapshot(s) removed, {} kept because other projects' history runs through them",
        plan.snapshots_removed, plan.snapshots_kept
    );
    if yes {
        println!("files stay on disk until `stemma gc --delete`");
    } else {
        println!("dry run: nothing deleted (pass --yes to delete)");
    }
    Ok(())
}

/// Where the stat cache for snapshotting `folder` into the store at `data_dir` lives. The name is
/// a hash, so no folder name is ever joined onto a path.
fn snapshot_cache_path(data_dir: &Path, folder: &Path) -> Option<std::path::PathBuf> {
    let canon = |p: &Path| p.canonicalize().unwrap_or_else(|_| p.to_owned());
    let key = format!("{}\0{}", canon(data_dir).display(), canon(folder).display());
    let name = format!("snapshot-{}.json", crate::model::Hash::of(key.as_bytes()));
    crate::platform::cache_dir().map(|d| d.join(name))
}

fn snapshot_command(root: &Path, args: SnapshotArgs) -> CliResult {
    let (dd, mut repo) = open_repo(root)?;
    let pid = repo.project_id(&args.project)?;
    let rules = repo.ignore_rules(pid)?;
    let exclude = [dd.root().to_owned()];
    let started = std::time::SystemTime::now();
    let cache_path = snapshot_cache_path(dd.root(), &args.dir);
    let cache = match (&cache_path, args.rehash) {
        (Some(p), false) => StatCache::load(p),
        _ => StatCache::default(),
    };
    let previous = match repo.line_head(pid, &args.line)? {
        Some(head) if !cache.is_empty() => Some(repo.manifest_of(&head)?),
        _ => None,
    };
    let reuse = Reuse::new(&cache, previous.as_ref(), started);
    if args.within_limit {
        // A dry run first: hash the folder without writing, so a refusal leaves the store as it was.
        let measure = crate::store::Measure::new(repo.blobs());
        ingest_dir_reusing(&measure, &args.dir, &rules, &exclude, &reuse)?;
        crate::repo::storage::capacity_now(repo.blobs(), dd.config.storage_limit_bytes, dd.root())?
            .check(measure.new_bytes())
            .map_err(|why| format!("snapshot refused, nothing stored. {why}"))?;
    }
    let mut out = ingest_dir_reusing(repo.blobs(), &args.dir, &rules, &exclude, &reuse)?;
    for w in &out.warnings {
        eprintln!("warning: {w}");
    }
    if !crate::ingest::TRACKS_EXECUTABLE {
        if let Some(head) = repo.line_head(pid, &args.line)? {
            out.manifest =
                crate::ingest::inherit_executable(out.manifest, &repo.manifest_of(&head)?)?;
        }
    }
    let author = author_or_user(args.author);
    let id = repo.commit(
        pid,
        &args.line,
        &out.manifest,
        CommitInfo {
            author: &author,
            message: &args.message,
        },
    )?;
    println!(
        "{}  {} files, {} bytes, {} unchanged since the last snapshot",
        id, out.files, out.bytes, out.reused
    );
    if out.cloned > 0 {
        repo.note_store_feature(crate::repo::FILE_OBJECTS)?;
    }
    print_sharing(out.cloned, out.clonable > 0 && dd.config.clone_files);
    if let Some(p) = &cache_path {
        // Only a cache: a snapshot that can't save it is still complete.
        let _ = out.cache.save(p);
    }
    // Over the limit is refused only with `--within-limit`; otherwise just reported.
    warn_if_over_limit(repo.blobs(), dd.config.storage_limit_bytes);
    Ok(())
}

/// Says how many big files share disk space with the folder, or why none could.
fn print_sharing(cloned: usize, could_have: bool) {
    if cloned > 0 {
        let (noun, verb) = if cloned == 1 {
            ("file", "shares")
        } else {
            ("files", "share")
        };
        println!("  {cloned} big {noun} {verb} disk space with the folder (copy-on-write clones)");
    } else if could_have {
        println!(
            "  big files were stored as separate copies: the folder and the store are on different \
             drives, or this drive cannot share space (APFS, btrfs, XFS and Windows Dev Drive can; \
             see docs/install.md, \"Sharing disk space\")"
        );
    }
}

fn warn_if_over_limit(blobs: &dyn crate::store::BlobStore, limit: Option<u64>) {
    let Some(limit) = limit else { return };
    let Ok(used) = crate::repo::storage::used_bytes(blobs) else {
        return;
    };
    if used > limit {
        eprintln!(
            "warning: the store now holds {} and its limit is {}. Raise it with `stemma storage --limit`, or free space.",
            crate::human::bytes(used),
            crate::human::bytes(limit)
        );
    }
}

fn storage_command(root: &Path, limit: Option<&str>, json: bool) -> CliResult {
    use crate::human::bytes as hb;
    use crate::repo::storage;
    let (mut dd, repo) = open_repo(root)?;
    if let Some(text) = limit {
        let new = if text.eq_ignore_ascii_case("none") {
            None
        } else {
            Some(storage::parse_size(text)?)
        };
        dd.set_storage_limit(new)?;
        match new {
            Some(n) => println!("Storage limit set to {}.", hb(n)),
            None => println!("Storage limit removed; only the drive's free space limits growth."),
        }
    }
    let report = storage::compute(&repo.storage_inputs()?, repo.blobs())?;
    let drive = crate::platform::disk_space(dd.root());
    let limit = dd.config.storage_limit_bytes;
    if json {
        println!(
            "{}",
            serde_json::json!({
                "bytes": report.bytes, "objects": report.objects,
                "unreferenced_bytes": report.unreferenced_bytes,
                "limit_bytes": limit,
                "drive_total_bytes": drive.map(|d| d.total),
                "drive_free_bytes": drive.map(|d| d.free),
                "projects": report.projects,
            })
        );
        return Ok(());
    }
    match limit {
        Some(l) => println!(
            "Store: {} of {} limit ({}% used)",
            hb(report.bytes),
            hb(l),
            report.bytes.saturating_mul(100) / l.max(1)
        ),
        None => println!("Store: {} (no limit set)", hb(report.bytes)),
    }
    if let Some(d) = drive {
        println!("Drive: {} free of {}", hb(d.free), hb(d.total));
    }
    if report.unreferenced_bytes > 0 {
        println!(
            "Unreferenced: {} (what `stemma gc --delete` would remove)",
            hb(report.unreferenced_bytes)
        );
    }
    let mut projects = report.projects;
    projects.sort_by_key(|p| std::cmp::Reverse(p.total_bytes));
    println!(
        "\n{:<32} {:>10} {:>10} {:>10}",
        "Project", "Total", "Only here", "Shared"
    );
    for p in projects {
        println!(
            "{:<32} {:>10} {:>10} {:>10}",
            p.name,
            hb(p.total_bytes),
            hb(p.unique_bytes),
            hb(p.shared_bytes)
        );
    }
    Ok(())
}

fn log_command(root: &Path, project: &str, line: &str) -> CliResult {
    let (_dd, repo) = open_repo(root)?;
    let pid = repo.project_id(project)?;
    let log = repo.log(pid, line)?;
    if log.is_empty() {
        println!("(no versions yet)");
    }
    let ids: Vec<_> = log.iter().map(|i| i.id).collect();
    let sigs = repo.signature_status(&ids)?;
    for info in log {
        let s = &info.snapshot;
        println!("snapshot {}", info.id);
        println!("author   {}", s.author);
        println!("signed   {}", sig_text(&sigs[&info.id]));
        println!("date     {}", s.timestamp);
        if let Some(first) = s.parents.first() {
            println!("parent   {}", short(first));
        }
        println!("\n    {}\n", s.message);
    }
    Ok(())
}

fn merge_command(root: &Path, args: MergeArgs) -> CliResult {
    use crate::repo::MergeState;
    let (_dd, mut repo) = open_repo(root)?;
    let pid = repo.project_id(&args.project)?;
    let preview = repo.merge_preview(pid, &args.into, &args.from)?;
    let resolutions = merge_resolutions(&args, &preview)?;
    let (from, into) = (&args.from, &args.into);
    match preview.state {
        MergeState::UpToDate => {
            println!("{into:?} already contains everything in {from:?}; nothing to do");
            return Ok(());
        }
        MergeState::FastForward => println!(
            "{into:?} has nothing {from:?} lacks, so it just moves forward to {} (no new version)",
            short(&preview.theirs)
        ),
        MergeState::Diverged => print_divergence(from, into, &preview, &resolutions),
    }
    let unresolved = preview
        .conflicts
        .iter()
        .filter(|c| !resolutions.contains_key(&c.path))
        .count();
    if unresolved > 0 {
        println!(
            "{unresolved} conflict(s) need a choice: --ours/--theirs/--both <path>, or --take ours|theirs|both for all"
        );
    }
    if !args.yes {
        println!("dry run: nothing merged (pass --yes to merge)");
        return Ok(());
    }
    if unresolved > 0 {
        return Err("resolve the conflicts above first".into());
    }
    let author = author_or_user(args.author);
    let message = args
        .message
        .unwrap_or_else(|| format!("Merge {from} into {into}"));
    let out = repo.apply_merge(
        pid,
        into,
        from,
        &resolutions,
        CommitInfo {
            author: &author,
            message: &message,
        },
    )?;
    if out.fast_forward {
        println!("{into:?} moved forward to {}", short(&out.snapshot));
    } else {
        println!("merged into {into:?} as {}", short(&out.snapshot));
    }
    Ok(())
}

/// The per-path choices from --ours/--theirs/--both, with --take filling in the rest.
fn merge_resolutions(
    args: &MergeArgs,
    preview: &crate::repo::MergePreview,
) -> Result<std::collections::HashMap<String, crate::repo::Resolution>, Box<dyn Error>> {
    use crate::repo::Resolution;
    let mut resolutions = std::collections::HashMap::new();
    let default = match args.take.as_deref() {
        None => None,
        Some("ours") => Some(Resolution::Ours),
        Some("theirs") => Some(Resolution::Theirs),
        Some("both") => Some(Resolution::Both),
        Some(other) => {
            return Err(format!("--take must be ours, theirs or both, not {other:?}").into())
        }
    };
    for (paths, r) in [
        (&args.ours, Resolution::Ours),
        (&args.theirs, Resolution::Theirs),
        (&args.both, Resolution::Both),
    ] {
        for p in paths {
            if !preview.conflicts.iter().any(|c| &c.path == p) {
                return Err(format!("{p:?} is not one of the conflicting files").into());
            }
            if resolutions.insert(p.clone(), r).is_some() {
                return Err(format!("{p:?} was given more than one choice").into());
            }
        }
    }
    if let Some(r) = default {
        for c in &preview.conflicts {
            resolutions.entry(c.path.clone()).or_insert(r);
        }
    }
    Ok(resolutions)
}

fn print_divergence(
    from: &str,
    into: &str,
    preview: &crate::repo::MergePreview,
    resolutions: &std::collections::HashMap<String, crate::repo::Resolution>,
) {
    use crate::repo::{AutoKind, Resolution};
    println!("{from:?} and {into:?} both have changes the other lacks.");
    for a in &preview.auto {
        let verb = match a.kind {
            AutoKind::Added => "adds",
            AutoKind::Modified => "changes",
            AutoKind::Deleted => "removes",
        };
        println!("  {from} {verb} {}", a.path);
    }
    let side = |e: &Option<crate::model::ManifestEntry>| match e {
        Some(e) => format!("{} bytes", e.size),
        None => "deleted".to_owned(),
    };
    for c in &preview.conflicts {
        let chosen = match resolutions.get(&c.path) {
            Some(Resolution::Ours) => "-> keep ours",
            Some(Resolution::Theirs) => "-> take theirs",
            Some(Resolution::Both) => "-> keep both",
            None => "-> CHOOSE",
        };
        println!(
            "  CONFLICT {}  (ours: {}, theirs: {})  {chosen}",
            c.path,
            side(&c.ours),
            side(&c.theirs)
        );
    }
}

fn verify_command(root: &Path, project: Option<&str>, repair: bool) -> CliResult {
    let (dd, repo) = open_repo(root)?;
    let pid = project.map(|p| repo.project_id(p)).transpose()?;
    let report = verify(&repo, pid)?;
    for issue in &report.issues {
        println!("PROBLEM: {issue}");
    }
    println!(
        "checked {} snapshots, {} chunk reads: {}",
        report.snapshots,
        report.chunks_checked,
        if report.is_ok() {
            "all OK".to_owned()
        } else {
            format!("{} problem(s)", report.issues.len())
        }
    );
    if report.is_ok() {
        return Ok(());
    }
    let damaged = report.damaged();
    if !damaged.is_empty() && !repair {
        println!(
            "{} damaged object(s) can be set aside with `stemma verify --repair`, so a good copy \
             can take their place",
            damaged.len()
        );
    }
    if repair && !damaged.is_empty() {
        let moved = crate::repo::quarantine(&dd, &damaged)?;
        println!(
            "moved {} damaged object(s) to {} (nothing deleted). To put good copies back, \
             upload the same files again or copy the same names from a backup's objects/ folder, \
             then run `stemma verify` again",
            moved.len(),
            dd.root().join(crate::repo::QUARANTINE).display()
        );
    }
    Err("verification failed".into())
}

fn backup_command(root: &Path, args: &BackupArgs) -> CliResult {
    let dd = DataDir::open(root)?;
    let options = crate::repo::BackupOptions {
        mirror: args.mirror,
        deep: args.deep,
        other_store: args.other_store,
    };
    let report = crate::repo::backup(&dd, &args.to, &options, &mut |p| {
        eprintln!(
            "  {}/{} objects checked, {} copied so far",
            p.done,
            p.total,
            crate::human::bytes(p.copied_bytes)
        );
    })?;
    println!(
        "copied {} objects ({}), {} already in the backup{}",
        report.copied,
        crate::human::bytes(report.copied_bytes),
        report.already_there,
        if args.mirror {
            format!(", {} removed", report.removed)
        } else {
            String::new()
        }
    );
    if !report.missing.is_empty() {
        for id in report.missing.iter().take(20) {
            println!(
                "PROBLEM: object {id} is needed by the store's history but is not in the store"
            );
        }
        if report.missing.len() > 20 {
            println!(
                "PROBLEM: and {} more missing objects",
                report.missing.len() - 20
            );
        }
        return Err(format!(
            "the store is missing {} objects its history needs, so --mirror removed nothing from \
             the backup and kept its previous database (the backup may hold the only good copies). \
             Run `stemma verify`, and check that this is the right store",
            report.missing.len()
        )
        .into());
    }
    if !report.is_ok() {
        for id in &report.corrupt {
            println!("PROBLEM: object {id} in the store is corrupt; not copied");
        }
        return Err(
            "the store has damaged objects, so the backup was not completed (the previous backup is untouched). Run `stemma verify`".into(),
        );
    }
    if args.verify {
        verify_backup(&args.to)
    } else {
        println!(
            "done. Check it any time with: stemma verify --data-dir {}",
            args.to.display()
        );
        Ok(())
    }
}

/// One copying pass of `from` into `to`, as `backup` does it; an error unless it is whole.
fn copy_store(from: &DataDir, to: &Path) -> CliResult {
    let report = crate::repo::backup(from, to, &crate::repo::BackupOptions::default(), &mut |p| {
        eprintln!(
            "  {}/{} objects checked, {} copied so far",
            p.done,
            p.total,
            crate::human::bytes(p.copied_bytes)
        );
    })?;
    if !report.is_ok() {
        return Err(format!(
            "{} has {} damaged object(s), so nothing was switched. Run `stemma verify --data-dir {}`",
            from.root().display(),
            report.corrupt.len(),
            from.root().display()
        )
        .into());
    }
    println!(
        "copied {} objects ({}), {} already there",
        report.copied,
        crate::human::bytes(report.copied_bytes),
        report.already_there
    );
    Ok(())
}

/// Makes `to` the store the user config names, keeping its node id.
fn use_store_from_now_on(to: &Path) -> CliResult {
    let to = crate::platform::canonicalize(to)?;
    let Some(config) = super::user_config_path() else {
        println!("Use it with --data-dir {}", to.display());
        return Ok(());
    };
    crate::repo::set_data_dir(&config, &to)?;
    if let Some(id) = crate::identity::stored_node_id(&to) {
        crate::repo::remember_node_id(&config, &to, &id)?;
    }
    println!(
        "{} is now this computer's store ({}).",
        to.display(),
        config.display()
    );
    Ok(())
}

fn move_store(root: &Path, to: &Path, yes: bool) -> CliResult {
    let dd = DataDir::open(root)?;
    if !yes {
        println!(
            "Would copy the store at {} to {}, check it, and use it from now on.",
            root.display(),
            to.display()
        );
        println!("The old folder is left as it was. Run again with --yes to do it.");
        return Ok(());
    }
    println!(
        "Copying {} to {} (the server can keep running for this part)…",
        root.display(),
        to.display()
    );
    copy_store(&dd, to)?;
    let lock = match dd.lock_exclusive() {
        Ok(l) => l,
        Err(crate::repo::DataDirError::Locked(_)) => {
            println!(
                "Nearly there. The server is still using the store, so the switch waits: quit \
                 Stemma (tray ▸ Quit Stemma, or stop `stemma serve`) and run this same command \
                 again. It copies only what changed since, then switches."
            );
            return Ok(());
        }
        Err(e) => return Err(e.into()),
    };
    println!("Copying the last changes…");
    copy_store(&dd, to)?;
    crate::repo::promote_copy(to)?;
    drop(lock);
    use_store_from_now_on(to)?;
    println!(
        "Moved. The old copy at {} is untouched: delete it yourself once you are happy. Start \
         Stemma again (it starts at next login, or run `stemma install`).",
        root.display()
    );
    Ok(())
}

fn restore_store(from: &Path, to: &Path, yes: bool) -> CliResult {
    let backup = DataDir::open(from)?;
    if !from.join(crate::repo::BACKUP_MARKER).is_file() {
        return Err(format!("{} is not a folder made by `stemma backup`", from.display()).into());
    }
    if !yes {
        println!(
            "Would copy the backup at {} into a new store at {} and use it from now on.",
            from.display(),
            to.display()
        );
        println!("The backup is left as it was. Run again with --yes to do it.");
        return Ok(());
    }
    copy_store(&backup, to)?;
    crate::repo::promote_copy(to)?;
    use_store_from_now_on(to)?;
    println!(
        "Restored. It is the same node as before (same key), so paired nodes know it. Start \
         Stemma again (it starts at next login, or run `stemma install`)."
    );
    Ok(())
}

fn verify_backup(to: &Path) -> CliResult {
    let bdd = DataDir::open(to)?;
    let brepo = Repo::open(&bdd)?;
    let v = verify(&brepo, None)?;
    for issue in &v.issues {
        println!("PROBLEM in backup: {issue}");
    }
    if !v.is_ok() {
        return Err("the backup failed verification".into());
    }
    println!("backup verified: {} snapshots, all OK", v.snapshots);
    Ok(())
}

/// Refuses a non-loopback address without `--allow-remote`, and warns about one with it.
fn check_exposure(args: &ServeArgs) -> CliResult {
    let bind = args.bind;
    if bind.ip().is_loopback() {
        return Ok(());
    }
    if !args.allow_remote {
        return Err(format!(
            "{bind} is not a loopback address; pass --allow-remote to expose Stemma beyond this machine"
        )
        .into());
    }
    eprintln!(
        "WARNING: serving plain HTTP on {bind}. Anyone who can reach this address can attempt to log in. \
         Prefer Tailscale or a TLS-terminating reverse proxy."
    );
    if !args.trust_proxy {
        eprintln!(
            "note: without --trust-proxy every client is counted by the address it connects from. \
             Behind a reverse proxy that is the proxy itself, so failed logins by anyone lock out everyone."
        );
    }
    Ok(())
}

fn serve_command(root: &Path, args: &ServeArgs) -> CliResult {
    let bind = args.bind;
    check_exposure(args)?;
    // Each spell of serving or waiting gets its own runtime: dropping it ends every task the
    // last one started, so nothing keeps a vanished store open.
    let runtime = || {
        tokio::runtime::Builder::new_multi_thread()
            .enable_all()
            .build()
    };
    // A store the user config names is looked for again each time (its drive may come back
    // under another name); one given by flag or environment is used exactly as given.
    let via_config = super::data_root(None).ok().as_deref() == Some(root);
    let find = {
        let root = root.to_owned();
        move || {
            let r = if via_config {
                super::data_root(None).ok()?
            } else {
                root.clone()
            };
            DataDir::is_present(&r).then_some(r)
        }
    };
    let mut root = root.to_owned();
    let mut served = false;
    loop {
        let dd = match DataDir::open(&root) {
            Ok(dd) => dd,
            // Wait only for a store known to have been there, so a mistyped path still fails.
            Err(crate::repo::DataDirError::NotInitialized(_)) if served || known_store(&root) => {
                match runtime()?.block_on(crate::server::waiting::wait_for_store(
                    bind,
                    root.clone(),
                    &find,
                ))? {
                    Some(found) => {
                        root = found;
                        continue;
                    }
                    None => return Ok(()),
                }
            }
            Err(e) => return Err(e.into()),
        };
        let lock = dd.lock_exclusive()?;
        DataDir::record_serving(dd.root(), &lock, bind)?;
        served = true;
        let ended = runtime()?.block_on(crate::server::serve(
            &dd,
            bind,
            crate::server::ServeOptions {
                secure_cookies: args.secure_cookies,
                trust_proxy: args.trust_proxy,
                passkey_localhost_port: None,
                prebuild_previews: !args.no_prebuild,
                local_sync_config: crate::client::creds::config_dir().ok(),
                user_config: super::user_config_path(),
            },
        ))?;
        drop(lock);
        if ended == crate::server::Ended::Stopped {
            return Ok(());
        }
    }
}

/// The user config names `root` and has seen the store there (it recorded its node id).
fn known_store(root: &Path) -> bool {
    super::user_config_path()
        .and_then(|c| crate::repo::remembered_store(&c))
        .is_some_and(|(dir, id)| dir == root && id.is_some())
}

fn share_space_command(root: &Path, dir: &Path, yes: bool) -> CliResult {
    let dd = DataDir::open(root)?;
    // Exclusive: loose copies are removed, so no server may be reading them.
    let _lock = dd.lock_exclusive()?;
    let repo = Repo::open(&dd)?;
    let r = crate::repo::share_space(&dd, &repo, dir, yes)?;
    let hb = crate::human::bytes;
    println!(
        "{} big file{} match stored content; {} do not (new or changed, left alone)",
        r.matched,
        if r.matched == 1 { "" } else { "s" },
        r.not_stored
    );
    if yes {
        println!(
            "freed {} ({} separate copies now share space with the folder)",
            hb(r.bytes),
            r.chunks
        );
    } else {
        println!(
            "would free up to {} ({} separate copies); run again with --yes to do it",
            hb(r.bytes),
            r.chunks
        );
    }
    if r.cannot_clone > 0 {
        println!(
            "{} could not share space: the folder and the store are on different drives, or this \
             drive cannot clone (see docs/install.md, \"Sharing disk space\")",
            r.cannot_clone
        );
    }
    Ok(())
}

fn gc_command(root: &Path, delete: bool, grace_secs: u64) -> CliResult {
    let dd = DataDir::open(root)?;
    // Exclusive: no server may be running while objects are removed.
    let _lock = dd.lock_exclusive()?;
    let repo = Repo::open(&dd)?;
    let plan = gc_plan(&repo, Duration::from_secs(grace_secs))?;
    println!(
        "{} objects reachable; {} unreachable ({} bytes); {} unreachable but too recent to touch",
        plan.reachable,
        plan.garbage.len(),
        plan.garbage_bytes(),
        plan.too_young
    );
    if !delete {
        println!("dry run: nothing deleted (pass --delete to remove the unreachable objects)");
    } else {
        println!("deleted {} objects", gc_execute(&repo, &plan)?);
    }
    Ok(())
}

fn prune_previews_command(root: &Path, max_mb: u64, delete: bool) -> CliResult {
    let dd = DataDir::open(root)?;
    // Exclusive: the server's preview workers must not be writing meanwhile.
    let _lock = dd.lock_exclusive()?;
    let mut repo = Repo::open(&dd)?;
    let plan = crate::preview::prune::plan(&dd.previews_dir(), max_mb.saturating_mul(1 << 20));
    println!(
        "{} preview files ({} bytes); {} to evict ({} bytes)",
        plan.total_files,
        plan.total_bytes,
        plan.evict.len(),
        plan.evict_bytes()
    );
    if !delete {
        println!("dry run: nothing deleted (pass --delete to evict them)");
    } else {
        let n = crate::preview::prune::execute(&mut repo, &plan)?;
        println!("deleted {n} files; they will be regenerated when next viewed");
    }
    Ok(())
}
