//! Per-user interface preferences over HTTP, plus `/theme.js`, which applies them before the
//! page paints.
//!
//! `/theme.js` is a tiny classic script loaded from `<head>`. It reads the session cookie and
//! sets the theme and highlight on `<html>`, so a dark-theme user never sees a white flash and a
//! cobalt user never sees orange first. (A script, not inline markup: the CSP allows neither
//! inline scripts nor style attributes, but setting properties through the CSSOM is fine.)
//! Signed out, it applies the defaults. It reveals nothing but the caller's own two settings.

use super::error::ApiResult;
use super::session::{self, Session};
use super::AppState;
use crate::repo::prefs::{hex, Palette, Prefs, Shades, Theme, PRESETS};
use axum::extract::State;
use axum::http::{header, HeaderMap};
use axum::response::{IntoResponse, Response};
use axum::{Extension, Json};
use serde::Deserialize;
use serde_json::{json, Value};
use std::collections::BTreeMap;

fn shades_json(s: &Shades) -> Value {
    json!({ "fill": hex(s.fill), "text": hex(s.text), "on": hex(s.on) })
}

fn palette_json(p: &Palette) -> Value {
    json!({ "light": shades_json(&p.light), "dark": shades_json(&p.dark) })
}

fn prefs_json(p: &Prefs) -> Value {
    json!({
        "accent": p.accent,
        "theme": p.theme.as_str(),
        "ui": p.ui,
        "palette": palette_json(&p.palette()),
        "presets": PRESETS.iter().map(|x| json!({
            "id": x.id,
            "name": x.name,
            "palette": palette_json(&x.palette),
        })).collect::<Vec<_>>(),
    })
}

/// The CSS custom properties `style.css` reads the highlight from.
pub(super) fn css_vars(p: &Palette) -> Vec<(&'static str, String)> {
    vec![
        ("--sig-l", hex(p.light.fill)),
        ("--sig-text-l", hex(p.light.text)),
        ("--on-sig-l", hex(p.light.on)),
        ("--sig-d", hex(p.dark.fill)),
        ("--sig-text-d", hex(p.dark.text)),
        ("--on-sig-d", hex(p.dark.on)),
    ]
}

pub async fn get(
    State(state): State<AppState>,
    Extension(sess): Extension<Session>,
) -> ApiResult<Json<Value>> {
    let p = state.with_read(move |r| r.prefs(sess.user_id)).await?;
    Ok(Json(prefs_json(&p)))
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
pub struct PrefsBody {
    accent: Option<String>,
    theme: Option<String>,
    /// Device-independent settings, by name (see `repo::prefs::UI_KEYS`).
    ui: Option<BTreeMap<String, String>>,
}

pub async fn set(
    State(state): State<AppState>,
    Extension(sess): Extension<Session>,
    Json(body): Json<PrefsBody>,
) -> ApiResult<Json<Value>> {
    let p = state
        .with_repo(move |r| {
            let p = r.set_prefs(sess.user_id, body.accent.as_deref(), body.theme.as_deref())?;
            match &body.ui {
                Some(ui) => r.set_ui_prefs(sess.user_id, ui),
                None => Ok(p),
            }
        })
        .await?;
    Ok(Json(prefs_json(&p)))
}

/// Public: the signed-in caller's preferences as a script, or the defaults.
pub async fn theme_js(State(state): State<AppState>, headers: HeaderMap) -> Response {
    let prefs = match session::cookie_token(&headers) {
        Some(token) => {
            let hash = session::token_hash(&token);
            state
                .with_read(move |r| match r.session_user(&hash)? {
                    Some((user_id, _, _)) => r.prefs(user_id),
                    None => Ok(Prefs::default()),
                })
                .await
                .unwrap_or_default()
        }
        None => Prefs::default(),
    };
    let vars: serde_json::Map<String, Value> = css_vars(&prefs.palette())
        .into_iter()
        .map(|(k, v)| (k.to_owned(), Value::String(v)))
        .collect();
    let theme = match prefs.theme {
        Theme::System => Value::Null,
        t => Value::String(t.as_str().to_owned()),
    };
    let body = format!(
        "// Generated per user: applies the theme and highlight before first paint.\n\
         (function(d,t,v){{if(t)d.setAttribute('data-theme',t);for(var k in v)d.style.setProperty(k,v[k]);}})\
         (document.documentElement,{},{});\n",
        theme,
        Value::Object(vars)
    );
    (
        [
            (header::CONTENT_TYPE, "text/javascript; charset=utf-8"),
            (header::CACHE_CONTROL, "no-store"),
            (header::VARY, "Cookie"),
        ],
        body,
    )
        .into_response()
}
