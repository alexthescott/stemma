//! First-run setup, served by the sync-only server (`client_mode`) on a computer with no store:
//! pick where the music will live, name an admin, and this computer becomes a node.
//!
//! Creating the store is what `stemma init --remember` does, behind two routes. When it is done
//! the server stops, and the command line starts the real server in the same process on the same
//! address (`cli::serve_client_mode`), so the page only has to wait for it and sign in.
//!
//! The rules in CLAUDE.md hold here: a store is only created in a place the person chose, never
//! on a drive that cannot be trusted with one (exFAT, FAT), and the computer's own disk needs an
//! explicit second yes. The routes refuse when a data directory is already configured.

use super::error::ApiError;
use crate::platform::volumes::{self, Volume};
use crate::repo::{DataDir, Repo, DATA_DIR_ENV};
use axum::extract::State;
use axum::http::StatusCode;
use axum::response::{IntoResponse, Response};
use axum::routing::{get, post};
use axum::{Json, Router};
use serde::Deserialize;
use serde_json::json;
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::Arc;
use tokio::sync::Notify;

/// What the first-run routes share with the server that mounts them.
#[derive(Clone)]
pub struct Setup(Arc<Shared>);

struct Shared {
    /// The user config file that learns where the new store is.
    user_config: PathBuf,
    done: Notify,
    created: AtomicBool,
}

impl Setup {
    pub fn new(user_config: PathBuf) -> Self {
        Setup(Arc::new(Shared {
            user_config,
            done: Notify::new(),
            created: AtomicBool::new(false),
        }))
    }

    /// Resolves once a store has been created and this server should hand over to the real one.
    pub async fn store_created(&self) {
        self.0.done.notified().await;
    }

    /// Whether setup made a store (checked after the server has stopped).
    pub fn created(&self) -> bool {
        self.0.created.load(Ordering::SeqCst)
    }
}

pub fn routes(setup: Setup) -> Router {
    Router::new()
        .route("/api/local/setup/places", get(places))
        .route("/api/local/setup/host", post(host))
        .with_state(setup)
}

/// What a person needs to choose a place by.
fn place_json(v: &Volume) -> serde_json::Value {
    json!({
        "name": v.name,
        "path": v.path.display().to_string(),
        "total_bytes": v.total,
        "free_bytes": v.free,
        "fs": v.fs,
        "internal": v.internal,
        "problem": v.fs.as_deref().and_then(volumes::unsuitable),
    })
}

async fn places() -> Result<Json<serde_json::Value>, ApiError> {
    let found = tokio::task::spawn_blocking(volumes::candidates)
        .await
        .map_err(ApiError::internal)?;
    Ok(Json(
        json!({ "places": found.iter().map(place_json).collect::<Vec<_>>() }),
    ))
}

#[derive(Deserialize)]
struct HostRequest {
    /// The drive or folder chosen; the store goes in a folder called `stemma` inside it.
    folder: PathBuf,
    admin_name: String,
    password: String,
    /// The person has read the warning about the computer's own disk and still wants it.
    #[serde(default)]
    internal_ok: bool,
}

/// What is known about the place a store would go.
struct Place {
    fs: Option<String>,
    internal: bool,
}

fn probe(folder: &Path) -> Place {
    Place {
        fs: volumes::filesystem_of(folder),
        internal: volumes::is_internal(folder),
    }
}

#[derive(Debug, PartialEq, Eq)]
enum Refusal {
    /// Something in the request has to change.
    Invalid(String),
    /// This computer already has a store.
    AlreadySetUp(String),
    /// The chosen place is the computer's own disk and the person has not said yes to that.
    NeedsInternalOk(String),
}

/// Creates the store and records where it is. `probe` says what the chosen place is.
fn create_store(
    request: &HostRequest,
    user_config: &Path,
    probe: &dyn Fn(&Path) -> Place,
) -> Result<PathBuf, Refusal> {
    let invalid = |m: &str| Refusal::Invalid(m.to_owned());
    if crate::repo::resolve_data_dir(None, std::env::var(DATA_DIR_ENV).ok(), Some(user_config))
        .is_ok()
    {
        return Err(Refusal::AlreadySetUp(
            "this computer already has a store".into(),
        ));
    }
    let folder = crate::platform::canonicalize(&request.folder)
        .map_err(|_| invalid("that folder cannot be opened"))?;
    if !folder.is_dir() {
        return Err(invalid("that is not a folder"));
    }
    let place = probe(&folder);
    if let Some(why) = place.fs.as_deref().and_then(volumes::unsuitable) {
        return Err(Refusal::Invalid(why.to_owned()));
    }
    if place.internal && !request.internal_ok {
        return Err(Refusal::NeedsInternalOk(
            "this is the computer's own disk. The music shares it with everything else, and goes with the computer if it breaks or is wiped. A separate drive is safer.".into(),
        ));
    }
    let name = request.admin_name.trim();
    if name.is_empty() {
        return Err(invalid("choose a name for the admin account"));
    }
    crate::server::auth::check_password_policy(&request.password).map_err(Refusal::Invalid)?;
    let hash = crate::server::auth::hash_password(&request.password).map_err(Refusal::Invalid)?;

    let data_dir = folder.join("stemma");
    match std::fs::read_dir(&data_dir) {
        Ok(mut entries) => {
            if entries.next().is_some() {
                return Err(invalid(
                    "that folder already has something called stemma in it",
                ));
            }
        }
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => {
            std::fs::create_dir(&data_dir)
                .map_err(|e| Refusal::Invalid(format!("cannot create the stemma folder: {e}")))?;
        }
        Err(e) => return Err(Refusal::Invalid(format!("cannot use that folder: {e}"))),
    }
    let failed =
        |e: &dyn std::fmt::Display| Refusal::Invalid(format!("cannot set up the store: {e}"));
    let dd = DataDir::init(&data_dir).map_err(|e| failed(&e))?;
    Repo::open(&dd)
        .and_then(|mut repo| repo.create_user(name, &hash))
        .map_err(|e| failed(&e))?;
    crate::repo::remember_data_dir(user_config, &data_dir)
        .map_err(|e| Refusal::Invalid(format!("the store was created but not remembered: {e}")))?;
    Ok(data_dir)
}

async fn host(State(setup): State<Setup>, Json(request): Json<HostRequest>) -> Response {
    let config = setup.0.user_config.clone();
    let outcome =
        tokio::task::spawn_blocking(move || create_store(&request, &config, &probe)).await;
    let result = match outcome {
        Ok(r) => r,
        Err(e) => return ApiError::internal(e).into_response(),
    };
    match result {
        Ok(data_dir) => {
            setup.0.created.store(true, Ordering::SeqCst);
            // Let this answer reach the page before the server stops.
            let done = setup.clone();
            tokio::spawn(async move {
                tokio::time::sleep(std::time::Duration::from_millis(300)).await;
                done.0.done.notify_one();
            });
            Json(json!({ "data_dir": data_dir.display().to_string() })).into_response()
        }
        Err(Refusal::Invalid(m)) => ApiError::bad_request(m).into_response(),
        Err(Refusal::AlreadySetUp(m)) => ApiError::new(StatusCode::CONFLICT, m).into_response(),
        Err(Refusal::NeedsInternalOk(m)) => (
            StatusCode::CONFLICT,
            Json(json!({ "error": m, "needs": "internal-ok" })),
        )
            .into_response(),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn request(folder: &Path) -> HostRequest {
        HostRequest {
            folder: folder.to_path_buf(),
            admin_name: "sam".into(),
            password: "a long enough passphrase".into(),
            internal_ok: false,
        }
    }

    fn on(fs: &str, internal: bool) -> impl Fn(&Path) -> Place {
        let fs = fs.to_owned();
        move |_| Place {
            fs: Some(fs.clone()),
            internal,
        }
    }

    #[test]
    fn a_drive_becomes_a_store_with_its_admin_and_is_remembered() {
        let dir = tempfile::tempdir().unwrap();
        let config = dir.path().join("cfg/config.toml");
        let drive = dir.path().join("drive");
        std::fs::create_dir(&drive).unwrap();
        let store = create_store(&request(&drive), &config, &on("apfs", false)).unwrap();
        assert_eq!(
            store,
            crate::platform::canonicalize(&drive)
                .unwrap()
                .join("stemma")
        );
        let dd = DataDir::open(&store).unwrap();
        let repo = Repo::open(&dd).unwrap();
        assert_eq!(repo.user_count().unwrap(), 1);
        assert_eq!(
            crate::repo::resolve_data_dir(None, None, Some(&config)).unwrap(),
            store
        );
    }

    #[test]
    fn a_second_setup_is_refused_and_changes_nothing() {
        let dir = tempfile::tempdir().unwrap();
        let config = dir.path().join("config.toml");
        let (a, b) = (dir.path().join("a"), dir.path().join("b"));
        std::fs::create_dir(&a).unwrap();
        std::fs::create_dir(&b).unwrap();
        create_store(&request(&a), &config, &on("apfs", false)).unwrap();
        let err = create_store(&request(&b), &config, &on("apfs", false)).unwrap_err();
        assert!(matches!(err, Refusal::AlreadySetUp(_)), "{err:?}");
        assert!(
            std::fs::read_dir(&b).unwrap().next().is_none(),
            "nothing was created"
        );
    }

    #[test]
    fn exfat_is_refused_before_anything_is_created() {
        let dir = tempfile::tempdir().unwrap();
        let drive = dir.path().join("usb");
        std::fs::create_dir(&drive).unwrap();
        let err = create_store(
            &request(&drive),
            &dir.path().join("c.toml"),
            &on("exfat", false),
        )
        .unwrap_err();
        assert!(
            matches!(&err, Refusal::Invalid(m) if m.contains("exFAT")),
            "{err:?}"
        );
        assert!(std::fs::read_dir(&drive).unwrap().next().is_none());
    }

    #[test]
    fn the_computers_own_disk_needs_a_second_yes() {
        let dir = tempfile::tempdir().unwrap();
        let config = dir.path().join("c.toml");
        let folder = dir.path().join("home");
        std::fs::create_dir(&folder).unwrap();
        let err = create_store(&request(&folder), &config, &on("apfs", true)).unwrap_err();
        assert!(matches!(err, Refusal::NeedsInternalOk(_)), "{err:?}");
        assert!(
            !folder.join("stemma").exists(),
            "nothing was created without the yes"
        );
        let mut yes = request(&folder);
        yes.internal_ok = true;
        assert!(create_store(&yes, &config, &on("apfs", true)).is_ok());
    }

    #[test]
    fn a_weak_password_a_blank_name_and_a_taken_folder_are_refused() {
        let dir = tempfile::tempdir().unwrap();
        let config = dir.path().join("c.toml");
        let folder = dir.path().join("f");
        std::fs::create_dir(&folder).unwrap();
        let mut weak = request(&folder);
        weak.password = "short".into();
        assert!(matches!(
            create_store(&weak, &config, &on("apfs", false)),
            Err(Refusal::Invalid(_))
        ));
        let mut nameless = request(&folder);
        nameless.admin_name = "  ".into();
        assert!(matches!(
            create_store(&nameless, &config, &on("apfs", false)),
            Err(Refusal::Invalid(_))
        ));
        std::fs::create_dir_all(folder.join("stemma")).unwrap();
        std::fs::write(folder.join("stemma/mine.txt"), "x").unwrap();
        let err = create_store(&request(&folder), &config, &on("apfs", false)).unwrap_err();
        assert!(
            matches!(&err, Refusal::Invalid(m) if m.contains("already has something")),
            "{err:?}"
        );
        assert!(
            folder.join("stemma/mine.txt").exists(),
            "what was there is untouched"
        );
        assert!(!config.exists());
    }
}
