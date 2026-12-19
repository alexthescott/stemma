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
    json!({ "id": n.id, "author": n.author, "at": n.at, "text": n.text, "mine": mine })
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
}

pub async fn add_note(
    State(state): State<AppState>,
    Extension(sess): Extension<Session>,
    Path(project): Path<String>,
    Json(body): Json<NoteBody>,
) -> ApiResult<Json<Value>> {
    let hash = parse_hash(&body.hash)?;
    let note = state
        .with_repo(move |r| {
            let pid = r.require(&project, sess.who(), Access::Viewer)?;
            r.add_note(pid, &hash, sess.user_id, &sess.name, &body.text)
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
