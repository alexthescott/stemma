//! Who can reach this node, read and changed from the page (the same choice as
//! `stemma install --reach`).
//!
//! * `GET /api/reach`: what was chosen, what Tailscale says, and the addresses this node answers at.
//! * `POST /api/reach` `{ "mode": "local" | "tailnet" | "public", "public_url"?: "https://…" }`:
//!   puts the reach in place (`tailscale serve`, the store's public addresses), remembers it, applies
//!   it without a restart and tells paired nodes. A machine change: an admin on this computer who
//!   confirmed with a passkey.
//!
//! The server itself always stays on loopback; see `repo::hosting`.

use super::error::{blocking, ApiError, ApiResult};
use super::node_info;
use super::AppState;
use crate::net::host::parse_server_url;
use crate::net::http::probe_node;
use crate::net::reach::{reach_of, Reach};
use crate::net::tailscale;
use crate::repo::hosting::{self, Hosting, ReachMode, Role};
use axum::extract::State;
use axum::http::StatusCode;
use axum::Json;
use serde::Deserialize;
use serde_json::{json, Value};

/// The port this server listens on now.
fn serving_port(state: &AppState) -> u16 {
    crate::repo::DataDir::serving_addr(&state.0.data_root)
        .map(|a| a.port())
        .or(state.0.opts.passkey_localhost_port)
        .unwrap_or(hosting::DEFAULT_PORT)
}

fn saved(state: &AppState) -> Hosting {
    let mut h = state
        .0
        .opts
        .user_config
        .as_deref()
        .and_then(|c| hosting::load(c).ok())
        .unwrap_or_default();
    // This server has a store, whether or not the user config names it (`--data-dir`).
    h.has_store = true;
    h
}

/// The widest reach the node has now, from its public addresses and `tailscale serve`, for a node
/// set up by hand before the choice was remembered.
fn found_mode(public_urls: &[String], tailnet_served: bool) -> ReachMode {
    let reaches: Vec<Reach> = public_urls
        .iter()
        .filter_map(|u| parse_server_url(u).ok())
        .map(|u| reach_of(&u.host))
        .collect();
    if reaches.contains(&Reach::Internet) {
        ReachMode::Public
    } else if tailnet_served || reaches.contains(&Reach::Tailnet) {
        ReachMode::Tailnet
    } else {
        ReachMode::Local
    }
}

fn describe(state: &AppState) -> Value {
    let h = saved(state);
    let port = serving_port(state);
    let installed = tailscale::find().is_some();
    let ts = installed.then(tailscale::status).and_then(Result::ok);
    let serving = installed && tailscale::serving(port);
    let public_urls = state.public_urls();
    let mode = if h.role.is_some() {
        h.reach.mode
    } else {
        found_mode(&public_urls, serving)
    };
    json!({
        "role": h.role().as_str(),
        "mode": mode.as_str(),
        "chosen": h.role.is_some(),
        "port": port,
        "public_url": h.reach.public_url,
        "tailscale": {
            "installed": installed,
            "running": ts.as_ref().is_some_and(|s| s.running),
            "url": ts.as_ref().and_then(tailscale::Status::url),
            "serving": serving,
        },
        "public_urls": public_urls,
        "addresses": node_info::advertised(state),
    })
}

/// `GET /api/reach`
pub(super) async fn get(State(state): State<AppState>) -> ApiResult<Json<Value>> {
    let st = state.clone();
    Ok(Json(blocking(move || describe(&st)).await?))
}

#[derive(Deserialize)]
pub(super) struct ReachBody {
    mode: String,
    #[serde(default)]
    public_url: Option<String>,
    /// For a public address behind a proxy: the header it writes each visitor's address into
    /// (`cf-connecting-ip` for Cloudflare). Empty clears it; absent leaves it.
    #[serde(default)]
    client_ip_header: Option<String>,
}

/// `POST /api/reach`
pub(super) async fn set(
    State(state): State<AppState>,
    Json(body): Json<ReachBody>,
) -> ApiResult<Json<Value>> {
    let config = state.0.opts.user_config.clone().ok_or_else(|| {
        ApiError::new(
            StatusCode::SERVICE_UNAVAILABLE,
            "this node was started without a user config; use stemma install --reach",
        )
    })?;
    let mode = ReachMode::parse(&body.mode)
        .ok_or_else(|| ApiError::bad_request("mode must be local, tailnet or public"))?;
    let change = ReachChange {
        mode,
        public_url: requested_public_url(mode, body.public_url)?,
        client_ip_header: body.client_ip_header,
        port: serving_port(&state),
    };
    let data_root = state.0.data_root.clone();
    let url = blocking(move || switch_reach(&config, &data_root, change))
        .await?
        .map_err(ApiError::bad_request)?;
    state.reload_exposure().map_err(ApiError::bad_request)?;
    log_info!(
        "reach",
        "this node is now reached {}",
        url.as_deref().unwrap_or("from this computer only")
    );
    node_info::announce_to_peers(&state);
    let reaches = reaches_here(&state, url.as_deref()).await?;
    let st = state.clone();
    let mut out = blocking(move || describe(&st)).await?;
    out["reaches"] = json!(reaches);
    Ok(Json(out))
}

/// How this node should be reached from now on.
struct ReachChange {
    mode: ReachMode,
    /// The https address a tunnel or proxy serves the node at (public mode only).
    public_url: Option<String>,
    client_ip_header: Option<String>,
    port: u16,
}

/// The public address asked for, checked: required, and https, in public mode; ignored otherwise.
fn requested_public_url(mode: ReachMode, asked: Option<String>) -> ApiResult<Option<String>> {
    match (mode, asked.filter(|u| !u.trim().is_empty())) {
        (ReachMode::Public, None) => Err(ApiError::bad_request(
            "enter the https address your tunnel or proxy serves this node at",
        )),
        (ReachMode::Public, Some(u)) => {
            let url = parse_server_url(&u).map_err(|e| ApiError::bad_request(e.to_string()))?;
            if !url.https {
                return Err(ApiError::bad_request("the public address must be https://"));
            }
            Ok(Some(url.base))
        }
        _ => Ok(None),
    }
}

/// Puts `change` in place (starting `tailscale serve` for tailnet mode), undoes what the previous
/// choice set up and this one doesn't keep, and saves it. Returns the node's new address, if any.
fn switch_reach(
    config: &std::path::Path,
    data_root: &std::path::Path,
    change: ReachChange,
) -> Result<Option<String>, String> {
    let ReachChange {
        mode,
        public_url,
        client_ip_header,
        port,
    } = change;
    let mut h = hosting::load(config).map_err(|e| e.to_string())?;
    let before = h.reach.clone();
    let mut dd = crate::repo::DataDir::open(data_root).map_err(|e| e.to_string())?;
    let url = match mode {
        ReachMode::Local => None,
        ReachMode::Tailnet => Some(tailscale::serve(port)?),
        ReachMode::Public => public_url.clone(),
    };
    retire_old_reach(&mut dd, &before, mode, public_url.as_deref());
    if let Some(header) = client_ip_header {
        dd.set_client_ip_header(Some(header).filter(|h| !h.trim().is_empty()))
            .map_err(|e| e.to_string())?;
    }
    if let Some(u) = &url {
        dd.add_public_url(u).map_err(|e| e.to_string())?;
    }
    h.role = Some(Role::Host);
    h.reach = hosting::Reach {
        mode,
        port: Some(port),
        public_url: public_url.or(before.public_url),
    };
    hosting::save(config, h.role, &h.reach).map_err(|e| e.to_string())?;
    Ok(url)
}

/// Removes what the `before` choice put in place and the new one doesn't keep: a tailnet address
/// and `tailscale serve`, or a public address that changed.
fn retire_old_reach(
    dd: &mut crate::repo::DataDir,
    before: &hosting::Reach,
    mode: ReachMode,
    public_url: Option<&str>,
) {
    if before.mode == ReachMode::Tailnet && mode != ReachMode::Tailnet {
        if let Some(old) = tailscale::status().ok().and_then(|s| s.url()) {
            let _ = dd.remove_public_url(&old);
        }
        if let Err(e) = tailscale::unserve() {
            log_warn!("reach", "could not stop tailscale serve: {e}");
        }
    }
    if let Some(old) = before.public_url.as_deref() {
        if before.mode == ReachMode::Public && public_url != Some(old) {
            let _ = dd.remove_public_url(old);
        }
    }
}

/// Whether `url` leads back to this node (`None` without an address, or when nothing answers
/// there yet: a tunnel started later is fine).
async fn reaches_here(state: &AppState, url: Option<&str>) -> ApiResult<Option<bool>> {
    let Some(u) = url else { return Ok(None) };
    let u = parse_server_url(u).map_err(|e| ApiError::bad_request(e.to_string()))?;
    let me = state.node().public_hex();
    Ok(blocking(move || probe_node(&u))
        .await?
        .map(|k| k.as_deref() == Some(me.as_str())))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_node_set_up_by_hand_reports_its_widest_reach() {
        let v = |a: &[&str]| a.iter().map(|s| (*s).to_owned()).collect::<Vec<_>>();
        assert_eq!(found_mode(&[], false), ReachMode::Local);
        assert_eq!(found_mode(&[], true), ReachMode::Tailnet);
        assert_eq!(
            found_mode(&v(&["https://mini.tail1.ts.net"]), false),
            ReachMode::Tailnet
        );
        assert_eq!(
            found_mode(
                &v(&["https://mini.tail1.ts.net", "https://node.example.com"]),
                false
            ),
            ReachMode::Public
        );
    }
}
