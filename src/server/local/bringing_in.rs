//! Bringing a project into a folder, or resuming that.

use super::super::error::ApiError;
use super::linking::main_line;
use super::reconciling::{parse_choices, DirBody};
use super::{blocking, find_link, LocalState};
use crate::client::flow;
use crate::client::links::{self};
use crate::client::resume;
use crate::net::error::ClientError;
use axum::extract::{Extension, Query};
use axum::Json;
use serde::Deserialize;
use serde_json::{json, Value};
use std::collections::BTreeMap;
use std::path::Path;

/// Carries on with a transfer that was cut off. `GET /api/local/job` reports how far it has got.
pub(super) async fn post_resume(
    Extension(st): Extension<LocalState>,
    Json(b): Json<DirBody>,
) -> Result<Json<Value>, ApiError> {
    let id = blocking(move || {
        let link = find_link(st.cfg(), &b.dir)?;
        let record = resume::load(st.cfg(), &links::link_id(&link.dir)).ok_or_else(|| {
            ClientError::Refused("this folder has no interrupted transfer to resume".into())
        })?;
        Ok(st.start_resume(link, record))
    })
    .await?;
    Ok(Json(json!({ "job": id })))
}

#[derive(Deserialize)]
pub(super) struct CompareQuery {
    server: String,
    project: String,
    dir: String,
    #[serde(default = "main_line")]
    line: String,
}

#[derive(Deserialize)]
pub(super) struct AdoptBody {
    dir: String,
    #[serde(default)]
    choices: BTreeMap<String, String>,
}

/// Brings the node's line into a linked folder that has never been synced, in the background.
/// The choices settle the files that differ. Refused once the folder has been synced, since it
/// then follows the ordinary pull and push. `GET /api/local/job` reports how far it has got.
pub(super) async fn post_adopt(
    Extension(st): Extension<LocalState>,
    Json(b): Json<AdoptBody>,
) -> Result<Json<Value>, ApiError> {
    let choices = parse_choices(&b.choices)?;
    let project = blocking({
        let st = st.clone();
        let dir = b.dir.clone();
        move || {
            let link = find_link(st.cfg(), &dir)?;
            if link.last_synced.is_some() {
                return Err(ClientError::Refused(
                    "this folder has been synced before; pull and merge from its page instead"
                        .into(),
                ));
            }
            Ok(link.project)
        }
    })
    .await?;
    let id = st.start_adopt(project, b.dir, choices);
    Ok(Json(json!({ "job": id })))
}

/// Every file of a folder that is not followed yet, against a node line. Read-only.
pub(super) async fn get_compare(
    Extension(st): Extension<LocalState>,
    Query(q): Query<CompareQuery>,
) -> Result<Json<Value>, ApiError> {
    let v = blocking(move || {
        let c = flow::compare_new(st.cfg(), &q.server, &q.project, Path::new(&q.dir), &q.line)?;
        Ok(comparison_json(&c))
    })
    .await?;
    Ok(Json(v))
}

/// Each path once, with how the folder and the node have it: `same`, `node_only`, `local_only`
/// or `differs` (a conflict that needs a choice).
fn comparison_json(c: &flow::NewComparison) -> Value {
    let theirs: BTreeMap<&str, &str> = c
        .theirs
        .iter()
        .map(|e| (e.path.as_str(), e.hash.as_str()))
        .collect();
    let mut paths: std::collections::BTreeSet<&str> = theirs.keys().copied().collect();
    paths.extend(c.local.keys().map(String::as_str));
    let files: Vec<Value> = paths
        .into_iter()
        .map(|p| {
            let (mine, node) = (c.local.get(p), theirs.get(p).copied());
            let status = match (mine.map(String::as_str), node) {
                (Some(a), Some(b)) if a == b => "same",
                (Some(_), Some(_)) => "differs",
                (None, Some(_)) => "node_only",
                _ => "local_only",
            };
            json!({ "path": p, "status": status })
        })
        .collect();
    json!({ "head": c.head, "files": files })
}
