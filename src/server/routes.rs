use super::signin::{login, logout, me, status};
use super::state::AppState;
use super::{
    account_move, accounts, api, assets, avatar, convert, edit, events, filemeta, local, locality,
    node_info, node_proxy, nodes, peer, prefs, reach, session, sharelinks, storage, tokens, upload,
    vouch, webauthn,
};
use axum::extract::DefaultBodyLimit;
use axum::extract::State;
use axum::http::StatusCode;
use axum::response::{IntoResponse, Response};
use axum::routing::{get, post, put};
use axum::{middleware, Json, Router};
use serde_json::json;

/// Liveness probe for containers and uptime checks. Public, and says nothing but ok/not ok.
async fn healthz(State(state): State<AppState>) -> Response {
    match state.with_read(crate::repo::Repo::user_count).await {
        Ok(_) => (StatusCode::OK, Json(json!({ "ok": true }))).into_response(),
        Err(_) => (
            StatusCode::SERVICE_UNAVAILABLE,
            Json(json!({ "ok": false })),
        )
            .into_response(),
    }
}

/// The local sync routes, for a node host's own linked folders. These act on the host computer's
/// disk with the host's sign-ins, so unlike the rest of the app they are for its admin only.
fn local_routes(state: &AppState) -> Router<AppState> {
    let Some(config) = state.0.opts.local_sync_config.clone() else {
        return Router::new();
    };
    // The set-up screen also lists and orders the nodes this computer signs in to.
    let nodes = std::sync::Arc::new(node_proxy::Nodes::new(
        config.clone(),
        crate::client::creds::cache_dir(),
    ));
    let local_state = local::LocalState::new(config);
    local_state.start_looking();
    local::routes(local_state)
        .merge(node_proxy::local_routes(nodes))
        .route_layer(middleware::from_fn_with_state(
            state.clone(),
            session::require_machine_admin,
        ))
        .route_layer(middleware::from_fn(session::require_host_admin))
}

/// Changing these needs an admin at this computer who confirmed with a passkey
/// (`session::require_machine_admin`).
fn machine_routes(state: &AppState) -> Router<AppState> {
    Router::new()
        .route(
            "/api/users",
            get(accounts::list_users).post(accounts::add_user),
        )
        .route(
            "/api/users/{name}",
            axum::routing::delete(accounts::remove_user),
        )
        .route("/api/users/{name}/invite", post(accounts::reinvite))
        .route("/api/users/{name}/role", post(accounts::set_role))
        .route("/api/nodes", get(nodes::list))
        .route("/api/nodes/invite", post(nodes::invite))
        .route("/api/nodes/key-export", post(nodes::export_key))
        .route("/api/nodes/join", post(nodes::join))
        .route("/api/nodes/jobs/{id}", get(nodes::job))
        .route("/api/nodes/{peer}", axum::routing::delete(nodes::remove))
        .route("/api/nodes/{peer}/grants", post(nodes::set_grants))
        .route("/api/nodes/{peer}/cloning", post(nodes::set_cloning))
        .route("/api/nodes/{peer}/kind", post(nodes::set_kind))
        .route(
            "/api/nodes/{peer}/same-account/start",
            post(nodes::same_account_start),
        )
        .route(
            "/api/nodes/{peer}/same-account/finish",
            post(nodes::same_account_finish),
        )
        .route("/api/nodes/{peer}/address", post(nodes::set_address))
        .route("/api/nodes/{peer}/signin", post(nodes::set_signin))
        .route("/api/nodes/{peer}/remote", get(nodes::remote))
        .route("/api/nodes/{peer}/jobs", post(nodes::start_job))
        .route("/api/reach", get(reach::get).post(reach::set))
        .route("/api/storage", get(storage::get))
        .route("/api/storage/copies", get(storage::copies))
        .route(
            "/api/storage/copies/{uid}/remove",
            post(storage::remove_copy),
        )
        .route("/api/storage/limit", post(storage::set_limit))
        .route("/api/storage/previews", get(storage::previews))
        .route("/api/storage/previews/clear", post(storage::clear_previews))
        .route(
            "/api/storage/previews/settings",
            post(storage::set_preview_settings),
        )
        .route_layer(middleware::from_fn_with_state(
            state.clone(),
            session::require_machine_admin,
        ))
}

/// Which kind of page this is (see `locality`). Public: it says only what the page may offer.
async fn instance(State(state): State<AppState>, parts: axum::http::request::Parts) -> Response {
    let here = locality::is_local(parts.extensions.get(), &parts.headers);
    let body = locality::Instance {
        kind: if here {
            locality::Kind::Host
        } else {
            locality::Kind::Remote
        },
        store: true,
        local_folders: here && state.0.opts.local_sync_config.is_some(),
        node: Some(state.node().public_hex()),
    };
    (
        [(axum::http::header::CACHE_CONTROL, "no-store")],
        Json(body),
    )
        .into_response()
}

fn public_routes() -> Router<AppState> {
    Router::new()
        .route("/healthz", get(healthz))
        .route("/api/instance", get(instance))
        .route("/theme.js", get(prefs::theme_js))
        .route("/api/login", post(login))
        .route("/api/token-login", post(tokens::token_login))
        .route("/api/webauthn/available", get(webauthn::available))
        .route("/api/webauthn/login/start", post(webauthn::login_start))
        .route("/api/webauthn/login/finish", post(webauthn::login_finish))
        .route("/api/signin/homes", get(vouch::homes))
        .route("/api/signin/elsewhere", post(vouch::start))
        .route("/api/signin/from", post(vouch::finish))
        .route("/s/{token}", get(sharelinks::page))
        .route("/s/{token}/unlock", post(sharelinks::unlock))
        .route("/s/{token}/info", get(sharelinks::info))
        .route("/s/{token}/file", get(sharelinks::file))
        .route(
            "/api/invites/{token}",
            get(accounts::invite_info).post(accounts::accept_invite),
        )
}

/// Uploads, from opening one to committing it. Bodies are streamed to disk, never buffered, so
/// the routes that take a file's bytes have no size cap.
fn upload_routes() -> Router<AppState> {
    let streaming = Router::new()
        .route("/api/uploads/{id}/file", put(upload::put_file))
        .route("/api/uploads/{id}/zip", post(upload::zip))
        .route(
            "/api/uploads/{id}/parts/{part}",
            axum::routing::patch(upload::part_append),
        )
        .layer(DefaultBodyLimit::disable());
    Router::new()
        .merge(streaming)
        .route("/api/projects/{project}/uploads", post(upload::create))
        .route(
            "/api/uploads/{id}",
            get(upload::summary).delete(upload::abort),
        )
        .route("/api/uploads/{id}/declare", post(upload::declare))
        .route("/api/uploads/{id}/drop", post(upload::drop_create))
        .route("/api/uploads/{id}/drop/{slot}", post(upload::drop_finish))
        .route("/api/projects/{project}/clone-out", post(upload::clone_out))
        .route(
            "/api/clone-out/{slot}",
            axum::routing::delete(upload::clone_out_done),
        )
        .route("/api/uploads/{id}/commit", post(upload::commit))
        .route("/api/uploads/{id}/parts", post(upload::part_create))
        .route(
            "/api/uploads/{id}/parts/{part}",
            get(upload::part_status).delete(upload::part_abort),
        )
        .route(
            "/api/uploads/{id}/parts/{part}/finish",
            post(upload::part_finish),
        )
}

fn me_routes() -> Router<AppState> {
    Router::new()
        .route("/api/me", get(me))
        .route("/api/node", get(node_info::get))
        .route("/api/me/prefs", get(prefs::get).post(prefs::set))
        .route("/api/project-folders", post(api::create_folder))
        .route(
            "/api/project-folders/{id}",
            post(api::rename_folder).delete(api::delete_folder),
        )
        .route(
            "/api/me/avatar",
            axum::routing::put(avatar::put_mine).delete(avatar::delete_mine),
        )
        .route("/api/users/{id}/avatar", get(avatar::get_for_user))
        .route("/api/people/{name}/avatar", get(avatar::get_for_name))
        .route("/api/webauthn/credentials", get(webauthn::list_credentials))
        .route(
            "/api/webauthn/credentials/{id}",
            axum::routing::delete(webauthn::delete_credential),
        )
        .route(
            "/api/webauthn/register/start",
            post(webauthn::register_start),
        )
        .route(
            "/api/webauthn/register/finish",
            post(webauthn::register_finish),
        )
        .route("/api/webauthn/confirm/leave", post(webauthn::confirm_leave))
        .route("/api/webauthn/confirm/start", post(webauthn::confirm_start))
        .route(
            "/api/webauthn/confirm/finish",
            post(webauthn::confirm_finish),
        )
        .route("/api/tokens", get(tokens::list))
        .route("/api/tokens/{id}", axum::routing::delete(tokens::revoke))
        .route("/api/logout", post(logout))
        .route("/api/signin/vouch", post(vouch::vouch))
        .route("/api/account/move/start", post(account_move::start))
        .route("/api/account/move/finish", post(account_move::finish))
        .route("/api/me/password", post(accounts::change_password))
        .route("/api/me/name", post(accounts::change_name))
}

fn share_routes() -> Router<AppState> {
    Router::new()
        .route(
            "/api/projects/{project}/shares",
            get(sharelinks::list).post(sharelinks::create),
        )
        .route(
            "/api/projects/{project}/shares/enable",
            post(sharelinks::enable),
        )
        .route(
            "/api/projects/{project}/shares/{id}",
            axum::routing::delete(sharelinks::revoke),
        )
}

fn filemeta_routes() -> Router<AppState> {
    Router::new()
        .route("/api/projects/{project}/filemeta", get(filemeta::get))
        .route(
            "/api/projects/{project}/filemeta/label",
            post(filemeta::set_label),
        )
        .route(
            "/api/projects/{project}/filemeta/favorite",
            post(filemeta::set_favorite),
        )
        .route(
            "/api/projects/{project}/filemeta/listen",
            post(filemeta::add_listen),
        )
        .route(
            "/api/projects/{project}/filemeta/notes",
            post(filemeta::add_note),
        )
        .route(
            "/api/projects/{project}/filemeta/notes/{id}",
            axum::routing::delete(filemeta::delete_note),
        )
}

fn project_routes() -> Router<AppState> {
    Router::new()
        .merge(filemeta_routes())
        .merge(share_routes())
        .route("/api/status", get(status))
        .route("/api/events", get(events::stream))
        .route("/api/update-check", post(node_info::update_check))
        .route(
            "/api/projects",
            get(api::list_projects).post(api::create_project),
        )
        .route(
            "/api/projects/{project}",
            get(api::project_detail).delete(api::delete_project),
        )
        .route("/api/archived-projects", get(api::list_archived))
        .route("/api/projects/{project}/folder", post(api::place_project))
        .route("/api/projects/{project}/plate", post(api::reroll_plate))
        .route("/api/sync/overview", get(api::sync_overview))
        .route("/api/projects/{project}/purge", post(api::purge_history))
        .route("/api/projects/{project}/remove", post(api::remove_paths))
        .route("/api/projects/{project}/alias", get(api::snapshot_alias))
        .route(
            "/api/projects/{project}/archive",
            post(api::archive_project),
        )
        .route(
            "/api/projects/{project}/cover",
            get(api::get_cover)
                .put(api::put_cover)
                .delete(api::delete_cover),
        )
        .route(
            "/api/projects/{project}/restore",
            post(api::restore_project),
        )
        .route("/api/projects/{project}/log", get(api::log))
        .route("/api/projects/{project}/tree", get(api::tree))
        .route("/api/projects/{project}/dates", get(api::dates))
        .route("/api/projects/{project}/file", get(api::file))
        .route("/api/projects/{project}/zip", get(api::zip))
        .route("/api/projects/{project}/preview", get(api::preview))
        .route("/api/projects/{project}/fork-line", post(api::fork_line))
        .route(
            "/api/projects/{project}/delete-line",
            post(api::delete_line),
        )
        .route(
            "/api/projects/{project}/deleted-lines",
            get(api::deleted_lines),
        )
        .route(
            "/api/projects/{project}/restore-line",
            post(api::restore_line),
        )
        .route("/api/projects/{project}/purge-line", post(api::purge_line))
        .route(
            "/api/projects/{project}/peer-sync",
            get(peer::sync_status).post(peer::sync_now),
        )
        .route(
            "/api/projects/{project}/merge-preview",
            get(api::merge_preview),
        )
        .route("/api/projects/{project}/merge", post(api::merge))
        .route("/api/projects/{project}/undo-merge", post(api::undo_merge))
        .route(
            "/api/projects/{project}/edit",
            post(edit::edit).layer(DefaultBodyLimit::max(edit::MAX_EDIT_BODY)),
        )
        .route("/api/projects/{project}/convert", post(convert::start))
        .route("/api/conversions/{id}", get(convert::status))
        .route("/api/conversions/{id}/file", get(convert::download))
        .route("/api/projects/{project}/nodes", get(api::nodes))
        .route("/api/projects/{project}/nodes/{peer}", post(api::set_node))
        .route(
            "/api/projects/{project}/removals/{id}/dismiss",
            post(api::dismiss_removal),
        )
        .route("/api/arriving", get(nodes::arriving))
        .route("/api/people", get(api::people))
        .route(
            "/api/projects/{project}/members",
            get(api::members).post(api::set_member),
        )
        .route("/api/projects/{project}/access", get(api::access_summary))
        .route(
            "/api/projects/{project}/members/{user}",
            axum::routing::delete(api::remove_member),
        )
}

pub fn router(state: AppState) -> Router {
    let private = Router::new()
        .merge(upload_routes())
        .merge(me_routes())
        .merge(local_routes(&state))
        .merge(machine_routes(&state))
        .merge(project_routes())
        .layer(middleware::from_fn_with_state(
            state.clone(),
            session::require_auth,
        ));

    Router::new()
        .merge(public_routes())
        .merge(peer::routes(state.clone()))
        .merge(private)
        .fallback(assets::serve_asset)
        .layer(middleware::from_fn_with_state(
            state.clone(),
            events::announce_changes,
        ))
        // A moderate level: brotli's default (11) runs around 1 MB/s, which on a big file tree
        // listing costs seconds of CPU per request for a few percent smaller output.
        .layer(
            tower_http::compression::CompressionLayer::new()
                .quality(tower_http::CompressionLevel::Precise(4))
                .compress_when(TextOnly),
        )
        .layer(middleware::from_fn_with_state(
            state.clone(),
            session::security_headers,
        ))
        .layer(middleware::from_fn_with_state(
            state.clone(),
            session::client_ip,
        ))
        .layer(middleware::from_fn(super::request_log::log_requests))
        // Outermost: a request for an address this node does not answer at goes no further.
        .layer(middleware::from_fn_with_state(
            state.clone(),
            super::exposure::guard,
        ))
        .with_state(state)
}

/// Compress only text-like responses (JS, CSS, HTML, JSON, SVG). Media, zips and
/// ranged file bodies are already compressed or must keep exact byte offsets.
#[derive(Clone, Copy)]
struct TextOnly;

impl tower_http::compression::predicate::Predicate for TextOnly {
    fn should_compress<B>(&self, response: &axum::http::Response<B>) -> bool
    where
        B: axum::body::HttpBody,
    {
        if response.status() != StatusCode::OK
            || response
                .headers()
                .contains_key(axum::http::header::CONTENT_RANGE)
        {
            return false;
        }
        response
            .headers()
            .get(axum::http::header::CONTENT_TYPE)
            .and_then(|v| v.to_str().ok())
            .is_some_and(|ct| {
                // An event stream is sent as it happens; compressing it would hold events back.
                (ct.starts_with("text/") && !ct.starts_with("text/event-stream"))
                    || ct.starts_with("application/json")
                    || ct.starts_with("image/svg+xml")
            })
    }
}
