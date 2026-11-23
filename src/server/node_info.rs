//! Who this node is and where it can be reached.
//!
//! A node can be reached at several addresses (a tailnet name, a public name, a LAN address).
//! Computers that sign in remember the node by its key, not by the address they typed, so that
//! when one address stops answering they can try another one that leads to the same node.

use super::error::ApiResult;
use super::session::Session;
use super::AppState;
use crate::net::reach::{self, Reach};
use axum::extract::State;
use axum::{Extension, Json};
use serde_json::{json, Value};

/// Every address this node answers on, widest reach first, read now (so it follows the address
/// `stemma serve` is bound to at the moment).
pub(super) fn addresses(state: &AppState) -> Vec<reach::Address> {
    let bind = crate::repo::DataDir::serving_addr(&state.0.data_root).or_else(|| {
        let port = state.0.opts.passkey_localhost_port.unwrap_or(8080);
        Some(std::net::SocketAddr::from(([127, 0, 0, 1], port)))
    });
    let lan = bind
        .filter(|b| b.ip().is_unspecified())
        .and_then(|_| reach::lan_ip());
    reach::addresses(&state.public_urls(), bind, lan)
}

/// The addresses another computer could use: everything but this computer's own loopback, which
/// on another computer would lead to whatever that computer runs.
pub(super) fn advertised(state: &AppState) -> Vec<String> {
    addresses(state)
        .into_iter()
        .filter(|a| a.reach != Reach::ThisComputer)
        .map(|a| a.url)
        .collect()
}

/// This node's key, name and the addresses other computers can use.
pub(super) fn describe(state: &AppState) -> Value {
    json!({
        "node": state.node().public_hex(),
        "node_name": state.node_name(),
        "addresses": advertised(state),
    })
}

/// Tells every paired node with an address on record where this node answers now, on its own
/// thread. Quiet about peers that don't answer; they hear it at the next start or change.
pub(super) fn announce_to_peers(state: &AppState) {
    let addresses = advertised(state);
    if addresses.is_empty() {
        return;
    }
    let st = state.clone();
    tokio::spawn(async move {
        let peers = match st.with_read(crate::repo::Repo::list_peers).await {
            Ok(p) => p,
            Err(e) => {
                log_warn!("peer", "cannot list peers to tell them our address: {e:?}");
                return;
            }
        };
        let _ = tokio::task::spawn_blocking(move || {
            for p in peers {
                let Some(url) = p.url.as_deref() else {
                    continue;
                };
                match crate::peer::announce::announce(st.node(), url, &p.pubkey, &addresses) {
                    Ok(()) => log_info!(
                        "peer",
                        "told {} we answer at {}",
                        p.name,
                        addresses.join(", ")
                    ),
                    Err(e) => log_debug!("peer", "could not tell {} our address: {e}", p.name),
                }
            }
        })
        .await;
    });
}

/// `GET /api/node`: for a signed-in computer to learn (again) which node this is and where else
/// it answers.
pub(super) async fn get(
    State(state): State<AppState>,
    Extension(_s): Extension<Session>,
) -> ApiResult<Json<Value>> {
    Ok(Json(describe(&state)))
}

/// `POST /api/update-check`: asks GitHub once whether a newer release exists, because an admin
/// pressed the button. It answers with the version and the release page; nothing is downloaded.
pub(super) async fn update_check(
    Extension(s): Extension<Session>,
) -> super::error::ApiResult<Json<Value>> {
    super::accounts::require_admin(&s)?;
    let latest = super::error::blocking(|| crate::net::update::check(env!("CARGO_PKG_VERSION")))
        .await?
        .map_err(|e| super::error::ApiError::new(axum::http::StatusCode::BAD_GATEWAY, e))?;
    Ok(Json(json!({
        "current": env!("CARGO_PKG_VERSION"),
        "latest": latest.version,
        "newer": latest.newer,
        "page": latest.page,
    })))
}
