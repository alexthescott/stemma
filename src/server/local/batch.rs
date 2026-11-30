//! Safe moves: the pushes and bring-ins that lose nothing, planned together and run only as planned.
//!
//! `plan` looks at every folder again and lists what could be done in one press: a push of a
//! folder whose only change is its own, a bring-in of a folder the node is ahead of, when applying
//! it would replace or delete nothing the person has not seen and ask no question. A diverged
//! folder, a bring-in that would delete files, and a transfer that was cut off are never in it
//! (they are listed as skipped, with the reason). `run` takes the plan the person approved, looks
//! again, and refuses (409) unless every move in it is still exactly what is there now; so a
//! folder that changed since the plan was shown is never moved on the strength of the old one.

use super::super::error::ApiError;
use super::{blocking, with_interrupted, with_link, LocalState};
use crate::client::flow;
use crate::client::reconcile::Op;
use crate::client::sync;
use crate::net::error::ClientError;
use axum::extract::Extension;
use axum::http::StatusCode;
use axum::Json;
use serde::{Deserialize, Serialize};
use serde_json::{json, Value};
use std::collections::BTreeMap;

/// One thing the batch would do. `count` is the files a push sends, or the versions a bring-in
/// takes; it is part of the move's identity, so a folder that changed since is a different move.
#[derive(Serialize, Deserialize, Clone, Debug, PartialEq, Eq)]
pub(super) struct Move {
    dir: String,
    project: String,
    /// `push` or `bring_in`.
    kind: String,
    count: u64,
}

struct Plan {
    moves: Vec<Move>,
    skipped: Vec<Value>,
}

impl Plan {
    fn to_json(&self) -> Value {
        json!({ "moves": self.moves, "skipped": self.skipped })
    }
}

fn skip(dir: &str, project: &str, reason: &str) -> Value {
    json!({ "dir": dir, "project": project, "reason": reason })
}

/// Looks at every folder now and sorts them into moves and reasons not to move.
fn plan(st: &LocalState) -> Result<Plan, ClientError> {
    let view = with_interrupted(st.cfg(), st.refresh());
    let mut out = Plan {
        moves: vec![],
        skipped: vec![],
    };
    for f in view["folders"].as_array().into_iter().flatten() {
        let (Some(dir), Some(state)) = (f["dir"].as_str(), f["state"].as_str()) else {
            continue;
        };
        let project = f["project"].as_str().unwrap_or_default();
        if !matches!(state, "pending" | "behind") {
            continue; // in step, diverged, missing...: not a safe move, and not skipped either
        }
        if !f["interrupted"].is_null() {
            out.skipped.push(skip(
                dir,
                project,
                "a transfer was cut off; resume it first",
            ));
            continue;
        }
        if state == "pending" {
            out.moves.push(Move {
                dir: dir.to_owned(),
                project: project.to_owned(),
                kind: "push".to_owned(),
                count: f["mine"].as_u64().unwrap_or(0),
            });
            continue;
        }
        // Behind: only when bringing the node's versions in replaces nothing of the person's.
        let report = with_link(st.cfg(), dir, |l| {
            flow::apply(l, st.cfg(), &BTreeMap::new(), "theirs", flow::Mode::Preview)
        })?;
        // A file the node moved is a delete whose bytes live on under the new name: copied
        // there, not lost, so it does not make bringing it in need a review.
        let moved = report.here.as_ref().map(|f| &f.moved_away);
        let deletes = report
            .items
            .iter()
            .filter(|i| i.op == Op::Delete && !moved.is_some_and(|m| m.contains(&i.path)))
            .count();
        if deletes > 0 || !report.conflicts.is_empty() || !report.unresolved.is_empty() {
            let why = if deletes > 0 {
                format!(
                    "bringing it in would delete {deletes} file{}; review it",
                    if deletes == 1 { "" } else { "s" }
                )
            } else {
                "bringing it in needs a choice from you".to_owned()
            };
            out.skipped.push(skip(dir, project, &why));
            continue;
        }
        out.moves.push(Move {
            dir: dir.to_owned(),
            project: project.to_owned(),
            kind: "bring_in".to_owned(),
            count: f["behind"].as_u64().unwrap_or(0),
        });
    }
    Ok(out)
}

pub(super) async fn post_batch_plan(
    Extension(st): Extension<LocalState>,
) -> Result<Json<Value>, ApiError> {
    let p = blocking(move || plan(&st)).await?;
    Ok(Json(p.to_json()))
}

#[derive(Deserialize)]
pub(super) struct RunBody {
    moves: Vec<Move>,
}

pub(super) async fn post_batch_run(
    Extension(st): Extension<LocalState>,
    Json(b): Json<RunBody>,
) -> Result<Json<Value>, ApiError> {
    if b.moves.is_empty() {
        return Err(ApiError::bad_request("there is nothing in the plan to run"));
    }
    let stale = || {
        ApiError::new(
            StatusCode::CONFLICT,
            "something changed since the plan was made; look at the new plan",
        )
    };
    let results = blocking(move || {
        let fresh = plan(&st)?;
        if b.moves.iter().any(|m| !fresh.moves.contains(m)) {
            return Ok(None);
        }
        let mut results = Vec::new();
        for m in &b.moves {
            let done = with_link(st.cfg(), &m.dir, |l| {
                if m.kind == "push" {
                    sync::sync_once(
                        l,
                        st.cfg(),
                        &sync::Options {
                            voice: crate::client::Voice::Quiet,
                            force: false,
                            progress: None,
                        },
                    )
                    .map(|_| ())
                } else {
                    flow::apply(l, st.cfg(), &BTreeMap::new(), "theirs", flow::Mode::Apply)
                        .map(|_| ())
                }
            });
            // One folder failing does not stop the rest: each is reported on its own.
            results.push(match done {
                Ok(()) => json!({ "dir": m.dir, "project": m.project, "kind": m.kind, "ok": true }),
                Err(e) => json!({
                    "dir": m.dir, "project": m.project, "kind": m.kind,
                    "ok": false, "error": e.to_string(),
                }),
            });
        }
        st.refresh();
        Ok(Some(results))
    })
    .await?;
    match results {
        Some(r) => Ok(Json(json!({ "results": r }))),
        None => Err(stale()),
    }
}
