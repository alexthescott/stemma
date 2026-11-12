//! Web server: axum routes, auth, file streaming.

pub(crate) mod accounts;
mod api;
mod assets;
pub mod auth;
mod avatar;
mod cache;
pub mod client_mode;
mod edit;
mod error;
mod filemeta;
mod files;
pub mod local;
mod locality;
pub mod node_proxy;
mod nodes;
pub(crate) mod peer;
mod prefs;
pub(crate) mod session;
mod storage;
mod tokens;
mod upload;
mod webauthn;

use crate::repo::DataDir;
use std::net::SocketAddr;

pub(crate) mod request_log;
mod routes;
mod signin;
mod state;
pub use routes::*;
pub(crate) use signin::*;
pub use state::*;

/// Binds and serves until Ctrl-C. The caller holds the data-dir lock.
pub async fn serve(
    dd: &DataDir,
    bind: SocketAddr,
    mut opts: ServeOptions,
) -> Result<(), Box<dyn std::error::Error>> {
    // The localhost dev passkey origin uses whatever port we actually bind.
    opts.passkey_localhost_port.get_or_insert(bind.port());
    let state = AppState::new(dd, opts)?;
    let listener = tokio::net::TcpListener::bind(bind).await?;
    log_info!(
        "serve",
        "{} {} listening on http://{}",
        crate::APP_NAME,
        env!("CARGO_PKG_VERSION"),
        listener.local_addr()?
    );
    axum::serve(
        listener,
        router(state).into_make_service_with_connect_info::<SocketAddr>(),
    )
    .with_graceful_shutdown(async {
        crate::platform::shutdown_signal().await;
        log_info!("serve", "shutting down");
    })
    .await?;
    Ok(())
}

#[cfg(test)]
mod access_tests;

#[cfg(test)]
mod account_tests;

#[cfg(test)]
mod avatar_tests;

#[cfg(test)]
mod cover_tests;

#[cfg(test)]
mod edit_tests;

#[cfg(test)]
mod filemeta_tests;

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
mod security_tests;

#[cfg(test)]
mod sync_tests;

#[cfg(test)]
mod tests;

#[cfg(test)]
mod token_tests;

#[cfg(test)]
mod upload_tests;

#[cfg(test)]
mod webauthn_tests;
