//! Per-file labels, notes and favorites (see `repo::filemeta`). Anyone who can see the project may
//! favorite and note; labels need editor access; a note is deleted by its author here or an owner.
//! Archived projects are read-only.

use super::error::{ApiError, ApiResult};
use super::session::Session;
use super::AppState;
use crate::model::Hash;
use crate::repo::{Access, RepoError, LABEL_COLORS, MAX_NOTE_CHARS};
use crate::server::error::ok_reply;
use axum::extract::{Path, State};
use axum::{Extension, Json};
use serde::Deserialize;
use serde_json::{json, Map, Value};

fn parse_hash(s: &str) -> ApiResult<Hash> {
    s.parse()
        .map_err(|_| ApiError::bad_request("bad file hash"))
}

fn note_json(n: &crate::repo::Note, mine: bool) -> Value {
    json!({
        "id": n.id, "author": n.author, "at": n.at, "text": n.text, "mine": mine,
        "at_ms": n.at_ms, "parent": n.parent,
    })
}

/// Everything the caller sees for the project's files, keyed by content hash:
/// `{labels: {hash: {color, by, at}}, notes: {hash: [note]}, favorites: [hash], colors, can_label}`.
pub async fn get(
    State(state): State<AppState>,
    Extension(sess): Extension<Session>,
    Path(project): Path<String>,
) -> ApiResult<Json<Value>> {
    let (view, access) = state
        .with_read(move |r| {
            let pid = r.require_incl_archived(&project, sess.who(), Access::Viewer)?;
            let access = if r.is_archived(pid)? {
                Access::Viewer
            } else {
                r.access(pid, sess.who())?
            };
            Ok((r.file_meta_view(pid, sess.user_id)?, access))
        })
        .await?;
    let mut labels = Map::new();
    for l in &view.labels {
        labels.insert(
            l.hash.to_hex(),
            json!({ "color": l.color, "by": l.by, "at": l.at }),
        );
    }
    let mut notes: Map<String, Value> = Map::new();
    for (n, mine) in &view.notes {
        if let Value::Array(a) = notes
            .entry(n.hash.to_hex())
            .or_insert_with(|| Value::Array(vec![]))
        {
            a.push(note_json(n, *mine));
        }
    }
    let listens: Map<String, Value> = view
        .listens
        .iter()
        .map(|(h, n)| (h.to_hex(), json!(n)))
        .collect();
    Ok(Json(json!({
        "labels": labels,
        "notes": notes,
        "listens": listens,
        "favorites": view.favorites.iter().map(|h| h.to_hex()).collect::<Vec<_>>(),
        "colors": LABEL_COLORS,
        "max_note_chars": MAX_NOTE_CHARS,
        "can_label": access >= Access::Editor,
        "is_owner": access >= Access::Owner,
    })))
}

#[derive(Deserialize)]
pub struct LabelBody {
    hash: String,
    /// `null` clears the label.
    color: Option<String>,
}

pub async fn set_label(
    State(state): State<AppState>,
    Extension(sess): Extension<Session>,
    Path(project): Path<String>,
    Json(body): Json<LabelBody>,
) -> ApiResult<Json<Value>> {
    let hash = parse_hash(&body.hash)?;
    let color = body.color.clone();
    state
        .with_repo(move |r| {
            let pid = r.require(&project, sess.who(), Access::Editor)?;
            r.set_label(pid, &hash, color.as_deref(), &sess.name)
        })
        .await?;
    Ok(Json(json!({ "ok": true, "color": body.color })))
}

#[derive(Deserialize)]
pub struct FavoriteBody {
    hash: String,
    on: bool,
}

pub async fn set_favorite(
    State(state): State<AppState>,
    Extension(sess): Extension<Session>,
    Path(project): Path<String>,
    Json(body): Json<FavoriteBody>,
) -> ApiResult<Json<Value>> {
    let hash = parse_hash(&body.hash)?;
    let on = body.on;
    state
        .with_repo(move |r| {
            let pid = r.require(&project, sess.who(), Access::Viewer)?;
            r.set_favorite(pid, sess.user_id, &hash, on)
        })
        .await?;
    Ok(Json(json!({ "ok": true, "on": on })))
}

#[derive(Deserialize)]
pub struct ListenBody {
    hash: String,
}

/// Counts one play for the file's content. Anyone who can see the project may; no name is kept.
pub async fn add_listen(
    State(state): State<AppState>,
    Extension(sess): Extension<Session>,
    Path(project): Path<String>,
    Json(body): Json<ListenBody>,
) -> ApiResult<Json<Value>> {
    let hash = parse_hash(&body.hash)?;
    state
        .with_repo(move |r| {
            let pid = r.require(&project, sess.who(), Access::Viewer)?;
            r.add_listen(pid, &hash)
        })
        .await?;
    Ok(Json(json!({ "ok": true })))
}

#[derive(Deserialize)]
pub struct NoteBody {
    hash: String,
    text: String,
    /// Where in the track a comment sits, in milliseconds.
    at_ms: Option<i64>,
    /// The comment a reply answers.
    parent_id: Option<String>,
}

/// Seconds as whole milliseconds, rounded up; nothing negative, infinite or past a day.
#[allow(clippy::cast_possible_truncation)] // checked to fit just above
fn ceil_ms(seconds: f64) -> Option<i64> {
    let ms = (seconds * 1000.0).ceil();
    (0.0..=crate::repo::MAX_COMMENT_AT_MS as f64)
        .contains(&ms)
        .then_some(ms as i64)
}

/// The track's length in milliseconds, if its waveform has been made (it carries the duration).
async fn track_length_ms(state: &AppState, hash: Hash) -> Option<i64> {
    let rel = state
        .with_read(move |r| r.preview_get(&hash, "waveform"))
        .await
        .ok()??;
    let (status, path) = rel;
    let path = path.filter(|_| status == "ok")?;
    let full = state.0.previews.resolve(&path)?;
    let json: Value = super::error::blocking(move || {
        std::fs::read(&full)
            .map_err(|e| e.to_string())
            .and_then(|b| serde_json::from_slice(&b).map_err(|e| e.to_string()))
    })
    .await
    .ok()?
    .map_err(|e| {
        log_warn!(
            "comments",
            "a waveform could not be read, so a comment's moment isn't checked: {e}"
        )
    })
    .ok()?;
    // Rounded up: a comment on the very last moment is still on the track.
    let ms = json["duration"].as_f64().and_then(ceil_ms);
    if ms.is_none() {
        log_warn!(
            "comments",
            "a waveform has no usable duration, so a comment's moment isn't checked"
        );
    }
    ms
}

pub async fn add_note(
    State(state): State<AppState>,
    Extension(sess): Extension<Session>,
    Path(project): Path<String>,
    Json(body): Json<NoteBody>,
) -> ApiResult<Json<Value>> {
    let hash = parse_hash(&body.hash)?;
    if let Some(at) = body.at_ms {
        // Only someone who can see the project learns how long a track is.
        let (p, who) = (project.clone(), sess.who());
        state
            .with_repo(move |r| r.require(&p, who, Access::Viewer).map(|_| ()))
            .await?;
        if track_length_ms(&state, hash).await.is_some_and(|l| at > l) {
            return Err(ApiError::bad_request(
                "that moment is past the end of the track",
            ));
        }
    }
    let note = state
        .with_repo(move |r| {
            let pid = r.require(&project, sess.who(), Access::Viewer)?;
            r.add_comment(
                pid,
                &hash,
                sess.user_id,
                &sess.name,
                &body.text,
                body.at_ms,
                body.parent_id.as_deref(),
            )
        })
        .await?;
    Ok(Json(json!({ "note": note_json(&note, true) })))
}

pub async fn delete_note(
    State(state): State<AppState>,
    Extension(sess): Extension<Session>,
    Path((project, id)): Path<(String, String)>,
) -> ApiResult<Json<Value>> {
    state
        .with_repo(move |r| {
            let pid = r.require(&project, sess.who(), Access::Viewer)?;
            let author = r
                .note_author(pid, &id)?
                .ok_or_else(|| RepoError::NotFound("note".into()))?;
            if author != Some(sess.user_id) && r.access(pid, sess.who())? < Access::Owner {
                return Err(RepoError::Forbidden(
                    "only its author or a project owner can delete a note".into(),
                ));
            }
            r.delete_note(pid, &id)
        })
        .await?;
    ok_reply()
}
