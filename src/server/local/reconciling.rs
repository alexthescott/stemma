//! Settling a folder that has diverged from its node.

use super::super::error::ApiError;
use super::{blocking, find_link, with_link, LocalState};
use crate::client::flow;
use crate::client::links::Link;
use crate::client::reconcile::Choice;
use crate::client::sync;
use crate::net::error::ClientError;
use axum::extract::Extension;
use axum::Json;
use serde::Deserialize;
use serde_json::{json, Value};
use std::collections::BTreeMap;
use std::path::Path;

#[derive(Deserialize)]
pub(super) struct ChoicesBody {
    dir: String,
    #[serde(default)]
    choices: BTreeMap<String, String>,
    #[serde(default)]
    label: Option<String>,
    #[serde(default)]
    yes: bool,
}

pub(super) fn parse_choices(
    raw: &BTreeMap<String, String>,
) -> Result<BTreeMap<String, Choice>, ApiError> {
    raw.iter()
        .map(|(path, what)| {
            flow::parse_choice(&format!("{path}={what}")).map_err(ApiError::bad_request)
        })
        .collect()
}

/// Brings changes into a folder: a preview unless the body says `yes`. `op` is `flow::apply` or
/// `flow::reapply`.
type Reconcile = fn(
    &mut Link,
    &Path,
    &BTreeMap<String, Choice>,
    &str,
    flow::Mode,
) -> Result<flow::ApplyReport, ClientError>;

async fn reconcile(st: LocalState, b: ChoicesBody, op: Reconcile) -> Result<Json<Value>, ApiError> {
    let choices = parse_choices(&b.choices)?;
    let label = b.label.unwrap_or_else(|| "theirs".to_owned());
    let v = blocking(move || {
        let r = with_link(st.cfg(), &b.dir, |l| {
            op(l, st.cfg(), &choices, &label, flow::Mode::from_yes(b.yes))
        })?;
        if b.yes {
            st.refresh();
        }
        Ok(r.to_json())
    })
    .await?;
    Ok(Json(v))
}

pub(super) async fn post_apply(
    Extension(st): Extension<LocalState>,
    Json(b): Json<ChoicesBody>,
) -> Result<Json<Value>, ApiError> {
    reconcile(st, b, flow::apply).await
}

pub(super) async fn post_reapply(
    Extension(st): Extension<LocalState>,
    Json(b): Json<ChoicesBody>,
) -> Result<Json<Value>, ApiError> {
    reconcile(st, b, |l, cfg, choices, _label, mode| {
        flow::reapply(l, cfg, choices, mode)
    })
    .await
}

#[derive(Deserialize)]
pub(super) struct DirBody {
    pub(super) dir: String,
}

pub(super) async fn post_stash(
    Extension(st): Extension<LocalState>,
    Json(b): Json<DirBody>,
) -> Result<Json<Value>, ApiError> {
    let v = blocking(move || {
        let rec = with_link(st.cfg(), &b.dir, |l| flow::stash_update(l, st.cfg()))?;
        st.refresh();
        Ok(json!({ "stashed": rec.files.len() + rec.removed.len() }))
    })
    .await?;
    Ok(Json(v))
}

pub(super) async fn post_discard_stash(
    Extension(st): Extension<LocalState>,
    Json(b): Json<DirBody>,
) -> Result<Json<Value>, ApiError> {
    let v = blocking(move || {
        let link = find_link(st.cfg(), &b.dir)?;
        flow::discard_stash(&link, st.cfg());
        st.refresh();
        Ok(json!({ "discarded": true }))
    })
    .await?;
    Ok(Json(v))
}

#[derive(Deserialize)]
pub(super) struct TakeTheirsBody {
    dir: String,
    /// Push this folder's changes to the node first (the default).
    #[serde(default = "yes")]
    push_first: bool,
}

fn yes() -> bool {
    true
}

pub(super) async fn post_take_theirs(
    Extension(st): Extension<LocalState>,
    Json(b): Json<TakeTheirsBody>,
) -> Result<Json<Value>, ApiError> {
    let v = blocking(move || {
        let r = with_link(st.cfg(), &b.dir, |l| {
            flow::take_theirs(l, st.cfg(), b.push_first)
        })?;
        st.refresh();
        Ok(json!({
            "snapshot": r.snapshot,
            "kept": r.trash.map(|p| p.display().to_string()),
        }))
    })
    .await?;
    Ok(Json(v))
}

#[derive(Deserialize)]
pub(super) struct PushBody {
    dir: String,
    /// Go ahead even if this would remove most of the files (the person has been asked).
    #[serde(default)]
    force: bool,
}

pub(super) async fn post_push(
    Extension(st): Extension<LocalState>,
    Json(b): Json<PushBody>,
) -> Result<Json<Value>, ApiError> {
    let v = blocking(move || {
        let r = with_link(st.cfg(), &b.dir, |l| {
            sync::sync_once(
                l,
                st.cfg(),
                &sync::Options {
                    voice: crate::client::Voice::Quiet,
                    force: b.force,
                    progress: None,
                },
            )
        })?;
        st.refresh();
        Ok(json!({
            "snapshot": r.snapshot,
            "line": r.line,
            "branched": r.branched,
            "up_to_date": r.up_to_date,
            "added": r.added,
            "modified": r.modified,
            "removed": r.removed,
            "uploaded_bytes": r.uploaded_bytes,
            "warnings": r.warnings,
        }))
    })
    .await?;
    Ok(Json(v))
}

#[cfg(test)]
mod busy_tests {
    use super::*;
    use crate::client::links::{self, link_id};
    use crate::client::lock;
    use axum::http::StatusCode;
    use axum::response::IntoResponse;
    use std::time::{Duration, Instant};

    /// Opening the plan page while an apply was still writing files used to wait 10 s for the
    /// lock and then answer a plain error, which the page showed as "something went wrong".
    #[tokio::test]
    async fn a_plan_asked_for_while_another_sync_runs_is_busy_at_once() {
        crate::logging::capture();
        let cfg = tempfile::tempdir().unwrap();
        let folder = tempfile::tempdir().unwrap();
        let dir = folder.path().to_string_lossy().into_owned();
        links::update(cfg.path(), |all| {
            all.add(Link {
                dir: dir.clone(),
                server: "http://127.0.0.1:9".into(),
                project: "p".into(),
                line: "main".into(),
                last_synced: Some("v1".into()),
                last_synced_at: None,
            })
        })
        .unwrap();
        let holder = "applying a plan (busy test 5d1f)";
        let _held = lock::lock_link(cfg.path(), &link_id(&dir), holder).unwrap();

        let st = LocalState::new(cfg.path().to_path_buf());
        let body = ChoicesBody {
            dir: dir.clone(),
            choices: [("secret-choice-91ac.wav".to_owned(), "mine".to_owned())].into(),
            label: None,
            yes: false,
        };
        let began = Instant::now();
        let err = post_apply(Extension(st), Json(body)).await.unwrap_err();
        let took = began.elapsed();
        assert!(took < Duration::from_secs(2), "answered in {took:?}");
        assert_eq!(err.status, StatusCode::CONFLICT);
        // Not a refusal for the request log: the lock's own line is the only one.
        assert_eq!(
            crate::server::request_log::level_for(err.status, true, err.expected, took),
            crate::logging::Level::Debug
        );

        let res = err.into_response();
        let bytes = axum::body::to_bytes(res.into_body(), 1 << 16)
            .await
            .unwrap();
        let v: Value = serde_json::from_slice(&bytes).unwrap();
        assert_eq!(v["busy"], true, "{v}");
        assert_eq!(v["what"], holder, "{v}");
        assert!(v["by"].is_string() && v["started"].is_u64(), "{v}");
        assert!(
            v["error"].as_str().unwrap().contains("already running"),
            "{v}"
        );

        let lines = crate::logging::captured();
        let ours: Vec<_> = lines
            .iter()
            .filter(|l| l.contains("busy test 5d1f"))
            .collect();
        assert_eq!(ours.len(), 1, "one line for the busy answer: {ours:#?}");
        assert!(ours[0].contains(" INFO "), "{}", ours[0]);
        assert!(
            !lines.iter().any(|l| l.contains("secret-choice-91ac")),
            "the request's body is never logged"
        );
    }
}
