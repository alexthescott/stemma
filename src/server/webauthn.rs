//! Passkey ceremonies: registration for a signed-in user, and discoverable login.
//! In-flight ceremonies live in memory, keyed by an opaque single-use state id.

use super::error::{ApiError, ApiResult};
use super::locality::Browser;
use super::session::{self, ClientIp, Session};
use super::{issue_session, AppState};
use crate::model::to_hex as hex;
use crate::server::error::blocking;
use crate::server::error::ok_reply;
use axum::extract::{Path, State};
use axum::http::{HeaderMap, StatusCode};
use axum::response::Response;
use axum::{Extension, Json};
use serde::Deserialize;
use serde_json::{json, Value};
use std::time::{Duration, Instant};
use webauthn_rs::prelude::*;

/// The relying party of a browser on this computer.
pub(crate) const LOCAL_RP_ID: &str = "localhost";

/// How long a started ceremony stays valid before it is pruned.
const CEREMONY_TTL: Duration = Duration::from_secs(300);
/// Keeps a floods-worth of abandoned challenges from growing without bound.
const MAX_CEREMONIES: usize = 256;

/// Falls back to `http://localhost:<port>` when no passkey host is configured; bad config gives a
/// readable error.
pub(super) fn build_webauthn(
    config: &crate::repo::StoreConfig,
    localhost_port: u16,
) -> Result<Webauthn, String> {
    let (rp_id, origins): (String, Vec<String>) = if config.passkeys_configured() {
        (
            config.passkey_rp_id.clone().unwrap_or_default(),
            config.passkey_origins.clone(),
        )
    } else {
        (
            LOCAL_RP_ID.to_owned(),
            vec![format!("http://localhost:{localhost_port}")],
        )
    };
    relying_party(&rp_id, &origins)
}

/// The relying party for a browser on this computer, at `http://localhost:<port>`. Passkeys made
/// for it work nowhere else, which is what lets them confirm changes to this computer.
pub(super) fn build_local_webauthn(localhost_port: u16) -> Result<Webauthn, String> {
    relying_party(LOCAL_RP_ID, &[format!("http://localhost:{localhost_port}")])
}

fn relying_party(rp_id: &str, origins: &[String]) -> Result<Webauthn, String> {
    let urls: Vec<Url> = origins
        .iter()
        .map(|o| Url::parse(o).map_err(|e| format!("bad passkey origin {o:?}: {e}")))
        .collect::<Result<_, _>>()?;
    let first = urls
        .first()
        .ok_or("at least one passkey origin is required")?;
    let mut builder = WebauthnBuilder::new(rp_id, first).map_err(|e| {
        format!("passkey config: rp_id {rp_id:?} is not a parent of origin {first}: {e}")
    })?;
    for extra in &urls[1..] {
        builder = builder.append_allowed_origin(extra);
    }
    builder
        .rp_name("Stemma")
        .build()
        .map_err(|e| format!("could not build passkey relying party: {e}"))
}

enum Ceremony {
    Register {
        user_id: i64,
        state: PasskeyRegistration,
    },
    Login {
        state: DiscoverableAuthentication,
    },
    /// An admin at this computer proving it is them before changing its settings.
    Confirm {
        user_id: i64,
        state: PasskeyAuthentication,
    },
}

struct Pending {
    created: Instant,
    ceremony: Ceremony,
}

#[derive(Default)]
pub(crate) struct Ceremonies(std::collections::HashMap<String, Pending>);

impl Ceremonies {
    fn prune(&mut self) {
        let now = Instant::now();
        self.0
            .retain(|_, p| now.duration_since(p.created) < CEREMONY_TTL);
    }

    fn insert(&mut self, ceremony: Ceremony) -> String {
        self.prune();
        if self.0.len() >= MAX_CEREMONIES {
            // Drop the oldest to bound memory under a flood of abandoned challenges.
            if let Some(oldest) = self
                .0
                .iter()
                .min_by_key(|(_, p)| p.created)
                .map(|(k, _)| k.clone())
            {
                self.0.remove(&oldest);
            }
        }
        let id = session::generate_token();
        self.0.insert(
            id.clone(),
            Pending {
                created: Instant::now(),
                ceremony,
            },
        );
        id
    }

    fn take(&mut self, id: &str) -> Option<Ceremony> {
        self.prune();
        self.0.remove(id).map(|p| p.ceremony)
    }
}

fn clean_label(label: Option<String>) -> String {
    let label = label.unwrap_or_default();
    let label: String = label
        .trim()
        .chars()
        .filter(|c| !c.is_control())
        .take(64)
        .collect();
    if label.is_empty() {
        "Passkey".to_owned()
    } else {
        label
    }
}

/// Logs the detail of a passkey failure server-side while the client gets a generic message.
fn log_webauthn(context: &str, e: &WebauthnError) {
    log_warn!("passkey", "{context}: {e}");
}

pub(super) async fn available(
    State(state): State<AppState>,
    browser: Browser,
    headers: HeaderMap,
) -> ApiResult<Json<Value>> {
    let enabled = state.passkey_host_allowed(&headers, browser);
    let rp_id = state.rp_id_for(browser).to_owned();
    // why: docs/architecture.md, "Passkeys (WebAuthn)"
    let registered = enabled && state.with_repo(move |r| r.any_passkey_for(&rp_id)).await?;
    Ok(Json(
        json!({ "enabled": enabled, "registered": registered }),
    ))
}

pub(super) async fn login_start(
    State(state): State<AppState>,
    browser: Browser,
    headers: HeaderMap,
) -> ApiResult<Json<Value>> {
    if !session::origin_matches_host(&headers) {
        return Err(ApiError::forbidden("cross-site login refused"));
    }
    let (rcr, ceremony) = state
        .webauthn_for(browser)
        .start_discoverable_authentication()
        .map_err(|e| {
            log_webauthn("login/start", &e);
            ApiError::internal("passkey start failed")
        })?;
    let state_id = state
        .ceremonies()
        .insert(Ceremony::Login { state: ceremony });
    Ok(Json(json!({ "state_id": state_id, "options": rcr })))
}

#[derive(Deserialize)]
pub(super) struct LoginFinish {
    state_id: String,
    credential: PublicKeyCredential,
}

pub(super) async fn login_finish(
    State(state): State<AppState>,
    Extension(ip): Extension<ClientIp>,
    browser: Browser,
    headers: HeaderMap,
    Json(body): Json<LoginFinish>,
) -> ApiResult<Response> {
    let key = format!("pk:{}", ip.0);
    if let Err(wait) = state.limiter().check(&key, Instant::now()) {
        return Err(ApiError::too_many(
            format!("too many passkey attempts; try again in {wait}s"),
            wait,
        ));
    }
    if !session::origin_matches_host(&headers) {
        return Err(ApiError::forbidden("cross-site login refused"));
    }

    let fail = |state: &AppState| {
        state.limiter().record_failure(&key, Instant::now());
        ApiError::new(StatusCode::UNAUTHORIZED, "passkey sign-in failed")
    };

    let Some(Ceremony::Login { state: ceremony }) = state.ceremonies().take(&body.state_id) else {
        return Err(ApiError::bad_request(
            "no such passkey challenge (it may have expired); try again",
        ));
    };

    let wa = state.webauthn_for(browser).clone();
    let cred = body.credential;
    let (handle, cred_id) = wa
        .identify_discoverable_authentication(&cred)
        .map_err(|e| {
            log_webauthn("login/identify", &e);
            fail(&state)
        })?;
    let handle = handle.as_simple().to_string();
    let cred_hex = hex(cred_id);

    let lookup_hex = cred_hex.clone();
    let found = state
        .with_repo(move |r| {
            let Some((uid, uname, _role)) = r.user_by_webauthn_handle(&handle)? else {
                return Ok(None);
            };
            let stored = r.stored_passkeys_for_user(uid)?;
            let json = stored.into_iter().find(|s| s.cred_id == lookup_hex);
            Ok(json.map(|s| (uid, uname, s.passkey_json)))
        })
        .await?;
    let Some((user_id, name, passkey_json)) = found else {
        return Err(fail(&state));
    };

    let mut passkey: Passkey = serde_json::from_str(&passkey_json).map_err(ApiError::internal)?;
    let auth = wa
        .finish_discoverable_authentication_v2(&cred, ceremony, DiscoverableKey::from(&passkey))
        .map_err(|e| {
            log_webauthn("login/finish", &e);
            fail(&state)
        })?;

    // Persist the signature counter when it advanced; otherwise just record the use.
    if passkey.update_credential(&auth) == Some(true) {
        let updated = serde_json::to_string(&passkey).map_err(ApiError::internal)?;
        let hex = cred_hex.clone();
        state
            .with_repo(move |r| r.update_credential(&hex, &updated))
            .await?;
    } else {
        let hex = cred_hex.clone();
        state.with_repo(move |r| r.touch_credential(&hex)).await?;
    }

    state.limiter().reset(&key);
    issue_session(&state, user_id, &name, &headers).await
}

#[derive(Deserialize)]
pub(super) struct RegisterStart {
    /// The account password again. Adding a passkey is a standing way back into the account, so
    /// a stolen cookie alone must not be enough to add one.
    password: String,
}

pub(super) async fn register_start(
    State(state): State<AppState>,
    Extension(s): Extension<Session>,
    browser: Browser,
    Json(body): Json<RegisterStart>,
) -> ApiResult<Json<Value>> {
    if s.token_id.is_some() {
        return Err(ApiError::forbidden(
            "passkeys can only be added from a signed-in browser",
        ));
    }
    let key = format!("pw:{}", s.user_id);
    if let Err(wait) = state.limiter().check(&key, std::time::Instant::now()) {
        return Err(ApiError::too_many(
            format!("too many attempts; try again in {wait}s"),
            wait,
        ));
    }
    let name = s.name.clone();
    let stored = state.with_repo(move |r| r.user_for_login(&name)).await?;
    let Some((_, phc)) = stored else {
        return Err(ApiError::unauthorized());
    };
    let password = body.password;
    let ok = blocking(move || super::auth::verify_password(&password, &phc)).await?;
    if !ok {
        state
            .limiter()
            .record_failure(&key, std::time::Instant::now());
        return Err(ApiError::forbidden("password is wrong"));
    }
    state.limiter().reset(&key);
    let user_id = s.user_id;
    let (handle, stored) = state
        .with_repo(move |r| {
            let handle = r.ensure_webauthn_handle(user_id)?;
            let stored = r.stored_passkeys_for_user(user_id)?;
            Ok((handle, stored))
        })
        .await?;
    let handle = Uuid::parse_str(&handle).map_err(ApiError::internal)?;
    // Don't let the same authenticator register twice.
    let exclude: Vec<CredentialID> = stored
        .iter()
        .filter_map(|s| serde_json::from_str::<Passkey>(&s.passkey_json).ok())
        .map(|p| p.cred_id().clone())
        .collect();

    let (ccr, ceremony) = state
        .webauthn_for(browser)
        .start_passkey_registration(handle, &s.name, &s.name, Some(exclude))
        .map_err(|e| {
            log_webauthn("register/start", &e);
            ApiError::internal("passkey start failed")
        })?;
    let state_id = state.ceremonies().insert(Ceremony::Register {
        user_id,
        state: ceremony,
    });
    Ok(Json(json!({ "state_id": state_id, "options": ccr })))
}

#[derive(Deserialize)]
pub(super) struct RegisterFinish {
    state_id: String,
    credential: RegisterPublicKeyCredential,
    label: Option<String>,
}

pub(super) async fn register_finish(
    State(state): State<AppState>,
    Extension(s): Extension<Session>,
    browser: Browser,
    Json(body): Json<RegisterFinish>,
) -> ApiResult<Json<Value>> {
    if s.token_id.is_some() {
        return Err(ApiError::forbidden(
            "passkeys can only be added from a signed-in browser",
        ));
    }
    let Some(Ceremony::Register {
        user_id,
        state: ceremony,
    }) = state.ceremonies().take(&body.state_id)
    else {
        return Err(ApiError::bad_request(
            "no such passkey registration (it may have expired); try again",
        ));
    };
    // A registration challenge belongs to the user who started it.
    if user_id != s.user_id {
        return Err(ApiError::forbidden("wrong account"));
    }

    let passkey = state
        .webauthn_for(browser)
        .finish_passkey_registration(&body.credential, &ceremony)
        .map_err(|e| {
            log_webauthn("register/finish", &e);
            ApiError::bad_request("could not register this passkey")
        })?;
    let cred_hex = hex(passkey.cred_id());
    let passkey_json = serde_json::to_string(&passkey).map_err(ApiError::internal)?;
    let label = clean_label(body.label);
    let name = label.clone();
    let rp_id = state.rp_id_for(browser).to_owned();
    state
        .with_repo(move |r| r.add_credential(user_id, &cred_hex, &passkey_json, &label, &rp_id))
        .await?;
    Ok(Json(json!({ "ok": true, "name": name })))
}

pub(super) async fn list_credentials(
    State(state): State<AppState>,
    Extension(s): Extension<Session>,
) -> ApiResult<Json<Value>> {
    let user_id = s.user_id;
    let (creds, keys) = state
        .with_repo(move |r| Ok((r.credentials_for_user(user_id)?, r.passkeys_by_id(user_id)?)))
        .await?;
    // The algorithm only, never the key: a passkey's public key is what a quantum attacker
    // would need (docs/crypto.md, "Passkeys").
    let algorithms: std::collections::HashMap<i64, &'static str> = keys
        .iter()
        .filter_map(|(id, json)| {
            let p: Passkey = serde_json::from_str(json).ok()?;
            Some((*id, algorithm_name(p.cred_algorithm())))
        })
        .collect();
    Ok(Json(json!({
        "passkeys": creds.iter().map(|c| json!({
            "id": c.id, "name": c.name, "created_at": c.created_at, "last_used": c.last_used,
            "algorithm": algorithms.get(&c.id),
        })).collect::<Vec<_>>()
    })))
}

/// How a passkey's algorithm is shown. Every one an authenticator offers today is classical.
fn algorithm_name(a: &webauthn_rs::prelude::COSEAlgorithm) -> &'static str {
    use webauthn_rs::prelude::COSEAlgorithm as A;
    match a {
        A::ES256 => "ES256",
        A::ES384 => "ES384",
        A::ES521 => "ES521",
        A::EDDSA => "EdDSA",
        A::RS256 | A::RS384 | A::RS512 => "RSA",
        A::PS256 | A::PS384 | A::PS512 => "RSA-PSS",
        _ => "other",
    }
}

pub(super) async fn delete_credential(
    State(state): State<AppState>,
    Extension(s): Extension<Session>,
    Path(id): Path<i64>,
) -> ApiResult<Json<Value>> {
    let user_id = s.user_id;
    let removed = state
        .with_repo(move |r| r.delete_credential(user_id, id))
        .await?;
    if !removed {
        return Err(ApiError::not_found("passkey"));
    }
    ok_reply()
}

/// Only an admin, signed in at a browser on this computer, confirms changes to it.
fn confirm_allowed(s: &Session, browser: Browser) -> ApiResult<()> {
    super::accounts::require_admin_browser(s)?;
    if browser != Browser::OnThisComputer {
        return Err(ApiError::forbidden(
            "this computer's settings can only be changed from a browser on it",
        ));
    }
    Ok(())
}

/// Starts a passkey check with the `localhost` relying party. Passkeys the admin made anywhere
/// else are offered too, but the browser and the signature check only accept one made here.
pub(super) async fn confirm_start(
    State(state): State<AppState>,
    Extension(s): Extension<Session>,
    browser: Browser,
) -> ApiResult<Json<Value>> {
    confirm_allowed(&s, browser)?;
    let user_id = s.user_id;
    let stored = state
        .with_repo(move |r| r.stored_passkeys_for_user(user_id))
        .await?;
    let passkeys: Vec<Passkey> = stored
        .iter()
        .filter_map(|s| serde_json::from_str(&s.passkey_json).ok())
        .collect();
    if passkeys.is_empty() {
        // An admin another node vouches for has no passkey made here; signing in again through
        // that node, at this computer, is its confirmation.
        if let Some(home) = state.with_read(move |r| r.home_of(user_id)).await? {
            return Err(ApiError::conflict(format!(
                "sign in again through {home} on this computer to confirm"
            )));
        }
        return Err(ApiError::conflict(
            "add a passkey on this computer first (settings, then passkeys)",
        ));
    }
    let (rcr, ceremony) = state
        .local_webauthn()
        .start_passkey_authentication(&passkeys)
        .map_err(|e| {
            log_webauthn("confirm/start", &e);
            ApiError::internal("passkey start failed")
        })?;
    let state_id = state.ceremonies().insert(Ceremony::Confirm {
        user_id,
        state: ceremony,
    });
    Ok(Json(json!({ "state_id": state_id, "options": rcr })))
}

#[derive(Deserialize)]
pub(super) struct ConfirmFinish {
    state_id: String,
    credential: PublicKeyCredential,
}

pub(super) async fn confirm_leave(
    State(state): State<AppState>,
    Extension(s): Extension<Session>,
) -> Json<Value> {
    state.drop_confirmed(&s.csrf);
    Json(json!({ "ok": true }))
}

/// Checks the passkey and, if it is one made on this computer, lets this browser session change
/// this computer's settings for `CONFIRMATION_TTL`.
pub(super) async fn confirm_finish(
    State(state): State<AppState>,
    Extension(s): Extension<Session>,
    browser: Browser,
    Json(body): Json<ConfirmFinish>,
) -> ApiResult<Json<Value>> {
    confirm_allowed(&s, browser)?;
    let key = format!("confirm:{}", s.user_id);
    if let Err(wait) = state.limiter().check(&key, Instant::now()) {
        return Err(ApiError::too_many(
            format!("too many passkey attempts; try again in {wait}s"),
            wait,
        ));
    }
    let Some(Ceremony::Confirm {
        user_id,
        state: ceremony,
    }) = state.ceremonies().take(&body.state_id)
    else {
        return Err(ApiError::bad_request(
            "no such passkey check (it may have expired); try again",
        ));
    };
    if user_id != s.user_id {
        return Err(ApiError::forbidden("wrong account"));
    }
    let auth = state
        .local_webauthn()
        .finish_passkey_authentication(&body.credential, &ceremony)
        .map_err(|e| {
            log_webauthn("confirm/finish", &e);
            state.limiter().record_failure(&key, Instant::now());
            ApiError::forbidden("that passkey was not accepted")
        })?;
    let cred_hex = hex(auth.cred_id());
    let stored = state
        .with_repo(move |r| r.stored_passkeys_for_user(user_id))
        .await?;
    if let Some(found) = stored.into_iter().find(|p| p.cred_id == cred_hex) {
        let mut passkey: Passkey =
            serde_json::from_str(&found.passkey_json).map_err(ApiError::internal)?;
        if passkey.update_credential(&auth) == Some(true) {
            let updated = serde_json::to_string(&passkey).map_err(ApiError::internal)?;
            state
                .with_repo(move |r| r.update_credential(&cred_hex, &updated))
                .await?;
        } else {
            state
                .with_repo(move |r| r.touch_credential(&cred_hex))
                .await?;
        }
    }
    state.limiter().reset(&key);
    state.mark_confirmed(&s.csrf);
    Ok(Json(json!({
        "ok": true,
        "seconds": super::state::CONFIRMATION_TTL.as_secs(),
    })))
}
