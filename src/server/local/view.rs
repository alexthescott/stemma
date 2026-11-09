//! Reading the state of this computer's folders.

use super::super::error::ApiError;
use super::{
    blocking, find_link, look_is_reusable, with_interrupted, DirQuery, LocalState, PAGE_LOOK_REUSE,
};
use crate::client::flow;
use crate::client::links::{self};
use crate::client::resume;
use axum::extract::{Extension, Query};
use axum::Json;
use serde::Deserialize;
use serde_json::{json, Value};

// ---- overview -------------------------------------------------------------------------------

/// Looks at every folder again, off the async threads.
pub(super) async fn refreshed(st: LocalState) -> Result<Json<Value>, ApiError> {
    let v = tokio::task::spawn_blocking(move || st.refresh())
        .await
        .map_err(ApiError::internal)?;
    Ok(Json(v))
}

#[derive(Deserialize)]
pub(super) struct OverviewQuery {
    /// Any value: answer from the last look only, never start a new one. For pages that just want
    /// to decorate themselves (a project list showing which folders follow what).
    peek: Option<String>,
}

pub(super) async fn get_overview(
    Extension(st): Extension<LocalState>,
    Query(q): Query<OverviewQuery>,
) -> Result<Json<Value>, ApiError> {
    if q.peek.is_some() {
        let nothing_yet = json!({ "checked_at": null, "mode": null, "remotes": [], "folders": [], "not_following": [] });
        let last = st.latest();
        if last.is_none() || !st.look_is_current() {
            st.look_in_background(); // nothing yet, or out of date: have something for the next visit
        }
        return Ok(Json(with_interrupted(
            st.cfg(),
            last.unwrap_or(nothing_yet),
        )));
    }
    // The last look is reused for a minute (or until the config changes), so a visit never shows
    // a stale state for long, yet a burst of visits does not look at every folder each time.
    let now = crate::client::now_secs();
    let fresh = |v: &Value| look_is_reusable(v["checked_at"].as_u64(), now, PAGE_LOOK_REUSE);
    match st.latest().filter(|v| fresh(v) && st.look_is_current()) {
        Some(v) => Ok(Json(with_interrupted(st.cfg(), v))),
        None => refreshed_view(st).await,
    }
}

pub(super) async fn check_now(
    Extension(st): Extension<LocalState>,
) -> Result<Json<Value>, ApiError> {
    refreshed_view(st).await
}

async fn refreshed_view(st: LocalState) -> Result<Json<Value>, ApiError> {
    let cfg = st.cfg().to_path_buf();
    let Json(v) = refreshed(st).await?;
    Ok(Json(with_interrupted(&cfg, v)))
}

#[derive(Deserialize)]
pub(super) struct ProjectQuery {
    name: String,
}

/// The folders on this computer that follow the project `name`, each with where it stands against
/// the node: for a project's own page, which shows the node's version and the local one together.
pub(super) async fn get_project(
    Extension(st): Extension<LocalState>,
    Query(q): Query<ProjectQuery>,
) -> Result<Json<Value>, ApiError> {
    let v = blocking(move || {
        let all = links::load(st.cfg())?;
        let folders: Vec<Value> = all
            .links
            .iter()
            .filter(|l| l.project == q.name)
            .map(|l| {
                let mut v = flow::inspect(l, st.cfg()).map_or_else(
                    |e| json!({ "state": "error", "detail": e.to_string() }),
                    |i| i.to_json(),
                );
                v["dir"] = json!(l.dir);
                v["server"] = json!(l.server);
                v["line"] = json!(l.line);
                v
            })
            .collect();
        Ok(json!({ "folders": folders }))
    })
    .await?;
    Ok(Json(v))
}

// ---- one folder -----------------------------------------------------------------------------

pub(super) async fn get_folder(
    Extension(st): Extension<LocalState>,
    Query(q): Query<DirQuery>,
) -> Result<Json<Value>, ApiError> {
    let v = blocking(move || {
        let link = find_link(st.cfg(), &q.dir)?;
        let mut v = flow::inspect(&link, st.cfg())?.to_json();
        // The page needs to know where the folder's project lives, to compare with the node.
        v["server"] = json!(link.server);
        v["project"] = json!(link.project);
        v["line"] = json!(link.line);
        v["interrupted"] =
            resume::load(st.cfg(), &links::link_id(&link.dir)).map_or(Value::Null, |r| r.to_json());
        Ok(v)
    })
    .await?;
    Ok(Json(v))
}
