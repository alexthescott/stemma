use super::super::error::{ApiError, ApiResult};
use super::super::session::Session;
use super::super::AppState;
use super::{snapshot_of, Upload, EXAMPLES};
use crate::ingest::{file_folder_clashes, validate_paths};
use crate::model::{Manifest, ManifestEntry};
use crate::repo::Access;
use axum::extract::{Path, Query, State};
use axum::{Extension, Json};
use serde::Deserialize;
use serde_json::{json, Value};
use std::collections::HashMap;
use std::sync::Arc;

#[derive(Clone, Copy, PartialEq, Eq)]
pub(super) enum Mode {
    /// The new version is exactly what was uploaded (like `stemma snapshot <folder>`).
    Replace,
    /// Uploaded files are added or overwritten; everything else is kept.
    Merge,
}

impl Mode {
    pub(super) fn parse(s: Option<&str>) -> ApiResult<Self> {
        match s.unwrap_or("replace") {
            "replace" => Ok(Self::Replace),
            "merge" => Ok(Self::Merge),
            other => Err(ApiError::bad_request(format!("unknown mode {other:?}"))),
        }
    }
}

#[derive(Default)]
pub(super) struct Diff {
    pub(super) added: Vec<String>,
    pub(super) modified: Vec<String>,
    pub(super) removed: Vec<String>,
    pub(super) unchanged: usize,
    /// Empty folders the version gains or loses.
    pub(super) dirs_added: Vec<String>,
    pub(super) dirs_removed: Vec<String>,
}

impl Diff {
    pub(super) fn changed(&self) -> bool {
        !(self.added.is_empty()
            && self.modified.is_empty()
            && self.removed.is_empty()
            && self.dirs_added.is_empty()
            && self.dirs_removed.is_empty())
    }
}

pub(super) struct Plan {
    pub(super) entries: Vec<ManifestEntry>,
    /// Empty folders carried over from the version this upload is added to.
    pub(super) dirs: Vec<String>,
    pub(super) diff: Diff,
    pub(super) problems: Vec<String>,
}

pub(super) fn plan(base: Option<&Manifest>, up: &Upload, mode: Mode) -> Plan {
    let base_map: HashMap<&str, &ManifestEntry> = base
        .map(|m| m.entries().iter().map(|e| (e.path.as_str(), e)).collect())
        .unwrap_or_default();
    let mut diff = Diff::default();
    let mut entries = Vec::new();
    for (path, st) in &up.files {
        // Browsers can't tell us the executable bit, so keep it when the content is unchanged.
        let (executable, status) = match base_map.get(path.as_str()) {
            None => (false, 0),
            Some(b) if b.file_hash == st.file_hash => (b.executable, 1),
            Some(_) => (false, 2),
        };
        match status {
            0 => diff.added.push(path.clone()),
            1 => diff.unchanged += 1,
            _ => diff.modified.push(path.clone()),
        }
        entries.push(ManifestEntry {
            path: path.clone(),
            size: st.size,
            executable,
            file_hash: st.file_hash,
            chunks: st.chunks.clone(),
        });
    }
    for (path, e) in &base_map {
        if !up.files.contains_key(*path) {
            match mode {
                Mode::Replace => diff.removed.push((*path).to_owned()),
                Mode::Merge => entries.push((*e).clone()),
            }
        }
    }
    diff.removed.sort();
    let mut problems = up.problems.clone();
    let base_dirs = base.map(Manifest::dirs).unwrap_or_default();
    let mut wanted = up.dirs.clone();
    if mode == Mode::Merge {
        wanted.extend(base_dirs.iter().cloned());
    }
    let dirs = leaf_dirs(crate::repo::fit_dirs(wanted, &entries), &entries);
    let all_paths: Vec<String> = entries
        .iter()
        .map(|e| e.path.clone())
        .chain(dirs.iter().cloned())
        .collect();
    problems.extend(validate_paths(&all_paths).iter().map(ToString::to_string));
    let files: Vec<String> = entries.iter().map(|e| e.path.clone()).collect();
    problems.extend(
        file_folder_clashes(&files, &dirs)
            .iter()
            .map(ToString::to_string),
    );
    diff.dirs_added = dirs
        .iter()
        .filter(|d| !base_dirs.contains(d))
        .cloned()
        .collect();
    diff.dirs_removed = base_dirs
        .iter()
        .filter(|d| !dirs.contains(d))
        .cloned()
        .collect();
    Plan {
        entries,
        dirs,
        diff,
        problems,
    }
}

/// Only the folders with nothing under them, byte-sorted, as a manifest keeps them.
fn leaf_dirs(mut dirs: Vec<String>, entries: &[ManifestEntry]) -> Vec<String> {
    let mut has_content: std::collections::HashSet<String> = std::collections::HashSet::new();
    for p in entries
        .iter()
        .map(|e| e.path.as_str())
        .chain(dirs.iter().map(String::as_str))
    {
        has_content.extend(p.match_indices('/').map(|(i, _)| p[..i].to_owned()));
    }
    dirs.retain(|d| !has_content.contains(d));
    dirs.sort_by(|a, b| a.as_bytes().cmp(b.as_bytes()));
    dirs.dedup();
    dirs
}

async fn base_manifest(
    state: &AppState,
    who: super::super::session::Who,
    up: &Upload,
) -> ApiResult<Option<Arc<Manifest>>> {
    let (project, line) = (up.project.clone(), up.line.clone());
    let head = state
        .with_read(move |r| {
            let pid = r.require(&project, who, Access::Editor)?;
            r.line_head(pid, &line)
        })
        .await?;
    Ok(match head {
        Some(head) => Some(state.snapshot_manifest(head).await?),
        None => None,
    })
}

#[derive(Deserialize)]
pub struct ModeParam {
    mode: Option<String>,
}

fn examples(v: &[String]) -> Vec<&String> {
    v.iter().take(EXAMPLES).collect()
}

pub async fn summary(
    State(state): State<AppState>,
    Extension(sess): Extension<Session>,
    Path(id): Path<String>,
    Query(q): Query<ModeParam>,
) -> ApiResult<Json<Value>> {
    let mode = Mode::parse(q.mode.as_deref())?;
    let up = snapshot_of(&state, &id, sess.user_id)?;
    let base = base_manifest(&state, sess.who(), &up).await?;
    let p = plan(base.as_deref(), &up, mode);
    Ok(Json(json!({
        "files": up.files.len(),
        "bytes": up.files.values().map(|f| f.size).sum::<u64>(),
        "skipped": up.skipped,
        "warnings": up.warnings,
        "stripped_root": up.stripped_root,
        "line": up.line,
        "added": p.diff.added.len(),
        "modified": p.diff.modified.len(),
        "unchanged": p.diff.unchanged,
        "removed": p.diff.removed.len(),
        "folders_added": p.diff.dirs_added.len(),
        "folders_removed": p.diff.dirs_removed.len(),
        // Every removed path (capped), so a client can offer to erase them from history too.
        "removed_paths": p.diff.removed.iter().take(20_000).collect::<Vec<_>>(),
        "examples": {
            "added": examples(&p.diff.added),
            "modified": examples(&p.diff.modified),
            "removed": examples(&p.diff.removed),
        },
        "problems": p.problems,
        "can_commit": p.problems.is_empty() && p.diff.changed(),
    })))
}
