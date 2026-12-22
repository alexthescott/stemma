mod account_move;
pub(crate) mod accounts;
mod api;
mod assets;
pub mod auth;
mod avatar;
mod cache;
pub mod client_mode;
pub mod client_setup;
mod convert;
mod edit;
mod error;
pub(crate) mod events;
pub mod exposure;
mod filemeta;
mod files;
mod handshake;
pub mod local;
mod locality;
mod node_info;
pub mod node_proxy;
mod nodes;
pub(crate) mod peer;
mod prefs;
mod reach;
pub(crate) mod session;
mod storage;
mod tokens;
mod upload;
mod vouch;
pub mod waiting;
mod webauthn;

use crate::repo::{DataDir, Repo};
use std::net::SocketAddr;

pub(crate) mod request_log;
mod routes;
mod sharelinks;
mod signin;
mod state;
pub use routes::*;
pub(crate) use signin::*;
pub use state::*;
pub use upload::clean_stale_temp_files;

/// How long a client has to send a request's headers. Bodies (uploads) and responses (downloads)
/// are not limited by it; those have their own slots (`AppState::try_stream_slot`).
pub const HEADER_READ_TIMEOUT: std::time::Duration = std::time::Duration::from_secs(20);

const SHUTDOWN_GRACE: std::time::Duration = std::time::Duration::from_secs(10);

/// Binds and serves until Ctrl-C. The caller holds the data-dir lock.
/// Why [`serve`] returned.
#[derive(Debug, PartialEq, Eq)]
pub enum Ended {
    /// Asked to stop (Ctrl-C, logout, service stop).
    Stopped,
    /// The store's files went away (drive unplugged); the caller waits for them.
    StoreLost,
}

/// Resolves once the store has been missing at two looks in a row (a moment's hiccup is not a
/// lost drive).
async fn store_gone(root: std::path::PathBuf) {
    let mut tick = tokio::time::interval(waiting::watch_every());
    let mut misses = 0;
    loop {
        tick.tick().await;
        let present = DataDir::is_present(&root);
        misses = if present { 0 } else { misses + 1 };
        if misses >= 2 {
            return;
        }
    }
}

pub async fn serve(
    dd: &DataDir,
    bind: SocketAddr,
    mut opts: ServeOptions,
) -> Result<Ended, Box<dyn std::error::Error>> {
    // The localhost dev passkey origin uses whatever port we actually bind.
    opts.passkey_localhost_port.get_or_insert(bind.port());
    let state = AppState::new(dd, opts)?;
    let listener = tokio::net::TcpListener::bind(bind).await?;
    log_info!(
        "serve",
        "{} {} listening on {} (bound {})",
        crate::APP_NAME,
        env!("CARGO_PKG_VERSION"),
        crate::client::status::local_web_url(listener.local_addr()?),
        listener.local_addr()?
    );
    // Paired nodes learn where this one answers now, so either side can start a transfer.
    node_info::announce_to_peers(&state);
    sign_older_snapshots(&state);
    bind_with_peers(&state);
    let (tx, rx) = tokio::sync::oneshot::channel();
    let root = dd.root().to_owned();
    let previews = state.0.previews.clone();
    serve_on(listener, router(state), HEADER_READ_TIMEOUT, async move {
        let ended = tokio::select! {
            () = crate::platform::shutdown_signal() => {
                log_info!("serve", "shutting down");
                Ended::Stopped
            }
            () = store_gone(root.clone()) => {
                log_error!("serve", "the store at {} went away (drive unplugged?)", root.display());
                Ended::StoreLost
            }
        };
        let _ = tx.send(ended);
    })
    .await;
    previews.stop();
    Ok(rx.await.unwrap_or(Ended::Stopped))
}

/// Exchanges key bindings with every paired node that has an address, in the background. One
/// that is offline or older is tried again at the next start.
fn bind_with_peers(state: &AppState) {
    let st = state.clone();
    tokio::spawn(async move {
        let peers = match st.with_read(Repo::list_peers).await {
            Ok(p) => p,
            Err(e) => {
                log_warn!("peer", "cannot list peers to bind keys with: {e:?}");
                return;
            }
        };
        for p in peers {
            let Some(url) = p.url.clone() else {
                continue;
            };
            let (st2, to) = (st.clone(), p.pubkey.clone());
            let theirs = tokio::task::spawn_blocking(move || {
                crate::peer::bind::exchange(st2.node(), &url, &to)
            })
            .await;
            match theirs {
                Ok(Ok(Some(b))) => match st.with_repo(move |r| r.accept_binding(&b)).await {
                    Ok(crate::repo::node_keys::Bound::Now(_)) => {
                        log_info!("peer", "bound keys with {}", p.name);
                    }
                    Ok(_) => {}
                    Err(e) => log_warn!("peer", "{}'s key binding was refused: {e:?}", p.name),
                },
                Ok(Ok(None)) => {
                    log_debug!("peer", "{} is older than ML-DSA; not bound yet", p.name)
                }
                Ok(Err(e)) => log_debug!("peer", "could not bind keys with {}: {e}", p.name),
                Err(_) => {}
            }
        }
    });
}

/// Gives versions made before this node had an ML-DSA key that signature too, in the background.
fn sign_older_snapshots(state: &AppState) {
    let st = state.clone();
    tokio::spawn(async move {
        match st.with_repo(Repo::sign_older_snapshots_with_pq).await {
            Ok(0) => {}
            Ok(n) => log_info!(
                "serve",
                "signed {n} older versions with this node's ML-DSA key"
            ),
            Err(e) => log_warn!("serve", "could not sign older versions with ML-DSA: {e:?}"),
        }
    });
}

/// Serves `app` on `listener` until `shutdown` resolves, giving each connection `header_timeout`
/// to send its request headers, which `axum::serve` does not offer.
pub async fn serve_on(
    listener: tokio::net::TcpListener,
    app: axum::Router,
    header_timeout: std::time::Duration,
    shutdown: impl std::future::Future<Output = ()>,
) {
    use hyper_util::rt::{TokioExecutor, TokioIo, TokioTimer};
    use hyper_util::server::conn::auto::Builder;
    use tower::ServiceExt;

    let mut builder = Builder::new(TokioExecutor::new());
    builder
        .http1()
        .timer(TokioTimer::new())
        .header_read_timeout(header_timeout);
    builder.http2().timer(TokioTimer::new());
    let graceful = hyper_util::server::graceful::GracefulShutdown::new();
    let mut shutdown = std::pin::pin!(shutdown);
    loop {
        let (stream, peer) = tokio::select! {
            accepted = listener.accept() => match accepted {
                Ok(c) => c,
                Err(e) => {
                    // Out of file descriptors and the like: wait a moment rather than spin.
                    log_warn!("serve", "accept failed: {e}");
                    tokio::time::sleep(std::time::Duration::from_millis(100)).await;
                    continue;
                }
            },
            () = &mut shutdown => break,
        };
        let _ = stream.set_nodelay(true);
        let svc = app
            .clone()
            .map_request(move |mut req: axum::extract::Request<_>| {
                req.extensions_mut()
                    .insert(axum::extract::ConnectInfo(peer));
                req
            });
        let svc = hyper_util::service::TowerToHyperService::new(svc);
        let conn = builder
            .serve_connection_with_upgrades(TokioIo::new(stream), svc)
            .into_owned();
        let conn = graceful.watch(conn);
        tokio::spawn(async move {
            // A client that goes away or is too slow ends its own connection; nothing to report.
            let _ = conn.await;
        });
    }
    drop(listener);
    let _ = tokio::time::timeout(SHUTDOWN_GRACE, graceful.shutdown()).await;
}

#[cfg(test)]
mod access_tests;

#[cfg(test)]
mod account_tests;

#[cfg(test)]
mod avatar_tests;

#[cfg(test)]
mod convert_tests;

#[cfg(test)]
mod cover_tests;

#[cfg(test)]
mod edit_tests;

#[cfg(test)]
mod events_tests;
#[cfg(test)]
mod exposure_tests;

#[cfg(test)]
mod filemeta_tests;

#[cfg(test)]
mod folder_tests;

#[cfg(test)]
mod merge_tests;

#[cfg(test)]
mod node_tests;

#[cfg(test)]
mod peer_tests;

#[cfg(test)]
mod prefs_tests;

#[cfg(test)]
mod preview_cache_tests;

#[cfg(test)]
mod route_walk_tests;

#[cfg(test)]
mod security_tests;
#[cfg(test)]
mod sharelinks_tests;

#[cfg(test)]
mod sync_tests;

#[cfg(test)]
mod tests;

#[cfg(test)]
mod token_tests;
#[cfg(test)]
mod vouch_tests;

#[cfg(test)]
mod upload_tests;

#[cfg(test)]
mod webauthn_tests;
