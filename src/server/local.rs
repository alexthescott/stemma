//! The local sync API: `/api/local/*`.
//!
//! The browser only ever talks to the Stemma on this computer. These routes are that computer's
//! side of syncing: they read and change the linked folders and talk to the node on the person's
//! behalf using the device token in the client config directory. The browser never holds a node
//! token or a path it could not already see.
//!
//! The same routes are mounted in two places: in client mode (`stemma serve` with no store),
//! behind a local access token, and inside a node's own server, for its admin at a browser only.
//! They reach the host's disk and sign-ins, which no other account on a node may touch.
//!
//! Everything that waits on the network or the disk runs off the async threads.

use super::error::ApiError;
use crate::client::error::ClientError;
use crate::client::flow;
use crate::client::links::{self, Link};
use crate::client::progress::Progress;
use crate::client::reconcile::Choice;
use crate::client::scope::{self, Scope};
use crate::client::{device, down, overview, resume, sync};
use crate::platform::home_dir;
use axum::body::Body;
use axum::extract::{Extension, Query};
use axum::http::{header, StatusCode};
use axum::response::Response;
use axum::routing::{get, post};
use axum::{Json, Router};
use serde::Deserialize;
use serde_json::{json, Value};
use std::collections::BTreeMap;
use std::io::Read;
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::{Arc, Mutex};
use std::time::Duration;

/// How often the overview is refreshed on its own. Reading only: it asks the node where its
/// lines are and never changes a file.
pub const CHECK_EVERY: Duration = Duration::from_secs(60 * 60);

/// How old a look may be when the sync page asks for it and still be shown as it is. Opening the
/// page or coming back to it after this long looks at the folders again, so a file added a minute
/// ago shows up without pressing anything. Reading only, like every look.
pub const PAGE_LOOK_REUSE: Duration = Duration::from_secs(60);

/// Whether a look taken at `checked_at` (unix seconds) can still be shown at `now`, reusing it
/// for at most `window`.
fn look_is_reusable(checked_at: Option<u64>, now: u64, window: Duration) -> bool {
    checked_at.is_some_and(|t| now.saturating_sub(t) < window.as_secs())
}

#[derive(Clone)]
pub struct LocalState {
    cfg: Arc<PathBuf>,
    latest: Arc<Mutex<Option<Value>>>,
    jobs: Arc<Mutex<BTreeMap<u64, Job>>>,
    next_job: Arc<AtomicU64>,
    /// A look is running in the background, so another is not started on top of it.
    looking: Arc<std::sync::atomic::AtomicBool>,
    /// When the files the last look was based on were last changed (see `config_stamp`).
    looked_at_config: Arc<Mutex<Option<std::time::SystemTime>>>,
}

/// A bring-in that runs in the background so the page can show how far it has got.
struct Job {
    project: String,
    /// The folder the job brings in or follows, as the page named it.
    folder: String,
    status: JobStatus,
    progress: Arc<Progress>,
}

enum JobStatus {
    Running,
    Done {
        dir: String,
    },
    Failed {
        error: String,
        /// The folder, when what was cut off can be carried on.
        resume_dir: Option<String>,
    },
}

/// Finished jobs kept for the page to read; older ones are dropped.
const KEEP_FINISHED_JOBS: usize = 20;

impl LocalState {
    pub fn new(cfg: PathBuf) -> Self {
        Self {
            cfg: Arc::new(cfg),
            latest: Arc::new(Mutex::new(None)),
            jobs: Arc::new(Mutex::new(BTreeMap::new())),
            next_job: Arc::new(AtomicU64::new(1)),
            looking: Arc::new(std::sync::atomic::AtomicBool::new(false)),
            looked_at_config: Arc::new(Mutex::new(None)),
        }
    }

    /// Looks at every folder now, and again every `CHECK_EVERY`, without anyone visiting the page.
    /// Read-only: a look asks the node where its lines are and never changes a file.
    pub fn start_looking(&self) {
        let me = self.clone();
        std::thread::spawn(move || loop {
            me.look_in_background();
            std::thread::sleep(CHECK_EVERY);
        });
    }

    /// Starts looking at every folder on another thread, unless a look is already running. For
    /// callers that want the answer on their next visit and must not wait for it now.
    fn look_in_background(&self) {
        use std::sync::atomic::Ordering::SeqCst;
        if self
            .looking
            .compare_exchange(false, true, SeqCst, SeqCst)
            .is_err()
        {
            return;
        }
        let me = self.clone();
        std::thread::spawn(move || {
            me.refresh();
            me.looking.store(false, SeqCst);
        });
    }

    pub fn cfg(&self) -> &Path {
        &self.cfg
    }

    /// Looks at every folder again and remembers the result.
    pub fn refresh(&self) -> Value {
        // Read before looking: a change made during the look then shows up as out of date.
        let stamp = self.config_stamp();
        let v = overview::build(&self.cfg, crate::client::now_secs());
        *self.latest.lock().unwrap_or_else(|e| e.into_inner()) = Some(v.clone());
        *self
            .looked_at_config
            .lock()
            .unwrap_or_else(|e| e.into_inner()) = stamp;
        v
    }

    /// When the files that say what is followed, and where, were last changed. Linking a folder or
    /// signing in from the command line changes them, so the last look can't be trusted after that.
    fn config_stamp(&self) -> Option<std::time::SystemTime> {
        [
            "links.toml",
            "credentials.toml",
            "scope.toml",
            "device.toml",
        ]
        .iter()
        .filter_map(|n| {
            std::fs::metadata(self.cfg.join(n))
                .and_then(|m| m.modified())
                .ok()
        })
        .max()
    }

    /// Is the last look still based on the current links and sign-ins?
    fn look_is_current(&self) -> bool {
        *self
            .looked_at_config
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            == self.config_stamp()
    }

    /// Runs `work` on its own thread as a job the page can follow, and returns the job's id.
    fn spawn_job(
        &self,
        project: String,
        folder: String,
        work: impl FnOnce(&LocalState, Arc<Progress>) -> JobStatus + Send + 'static,
    ) -> u64 {
        let progress = Arc::new(Progress::default());
        let id = self.next_job.fetch_add(1, Ordering::Relaxed);
        {
            let mut jobs = self.jobs.lock().unwrap_or_else(|e| e.into_inner());
            let finished: Vec<u64> = jobs
                .iter()
                .filter(|(_, j)| !matches!(j.status, JobStatus::Running))
                .map(|(id, _)| *id)
                .collect();
            for old in finished
                .iter()
                .take(finished.len().saturating_sub(KEEP_FINISHED_JOBS))
            {
                jobs.remove(old);
            }
            jobs.insert(
                id,
                Job {
                    project,
                    folder,
                    status: JobStatus::Running,
                    progress: Arc::clone(&progress),
                },
            );
        }
        let me = self.clone();
        std::thread::spawn(move || {
            let status = work(&me, progress);
            if let Some(job) = me
                .jobs
                .lock()
                .unwrap_or_else(|e| e.into_inner())
                .get_mut(&id)
            {
                job.status = status;
            }
        });
        id
    }

    /// Starts bringing a project in and returns the job's id.
    fn start_follow(&self, b: FollowBody, choices: BTreeMap<String, Choice>) -> u64 {
        let (project, folder) = (b.project.clone(), b.dir.clone());
        self.spawn_job(project, folder.clone(), move |me, progress| {
            let result = flow::follow(
                me.cfg(),
                &b.server,
                &b.project,
                Path::new(&b.dir),
                &b.line,
                &choices,
                Some(progress),
            );
            me.refresh();
            match result {
                Ok(link) => JobStatus::Done { dir: link.dir },
                Err(e) => JobStatus::Failed {
                    error: e.to_string(),
                    resume_dir: resumable_dir(me.cfg(), &folder),
                },
            }
        })
    }

    /// Brings a never-synced folder in, reported through the same job endpoint.
    fn start_adopt(&self, project: String, dir: String, choices: BTreeMap<String, Choice>) -> u64 {
        self.spawn_job(project, dir.clone(), move |me, progress| {
            let result = with_link(me.cfg(), &dir, |link| {
                flow::adopt(link, me.cfg(), &choices, Some(progress))?;
                Ok(link.dir.clone())
            });
            match result {
                Ok(dir) => {
                    me.refresh();
                    JobStatus::Done { dir }
                }
                Err(e) => JobStatus::Failed {
                    error: e.to_string(),
                    resume_dir: None,
                },
            }
        })
    }

    /// Carries on with a transfer that was cut off, reported through the same job endpoint.
    fn start_resume(&self, link: Link, record: resume::Record) -> u64 {
        let (project, dir) = (link.project, link.dir);
        self.spawn_job(project, dir.clone(), move |me, progress| {
            let link_key = links::link_id(&dir);
            let cfg = me.cfg();
            let p = Some(progress);
            let result = with_link(cfg, &dir, |l| match record.op {
                resume::Op::Pull => down::pull_with(l, cfg, true, p).map(drop),
                resume::Op::Adopt { choices } => flow::adopt(l, cfg, &choices, p),
                resume::Op::Apply { choices, label } => {
                    flow::apply_with(l, cfg, &choices, &label, true, p).map(drop)
                }
                resume::Op::Push { force } => sync::sync_once(
                    l,
                    cfg,
                    &sync::Options {
                        quiet: true,
                        force,
                        progress: p,
                    },
                )
                .map(drop),
            });
            // A transfer can end before it reaches the part that keeps the note: nothing left to
            // bring in, or a refusal. Either way there is nothing to resume any more.
            if result
                .as_ref()
                .err()
                .is_none_or(ClientError::needs_attention)
            {
                resume::clear(cfg, &link_key);
            }
            me.refresh();
            match result {
                Ok(()) => JobStatus::Done { dir: dir.clone() },
                Err(e) => JobStatus::Failed {
                    error: e.to_string(),
                    resume_dir: resumable_dir(cfg, &dir),
                },
            }
        })
    }

    /// Every job that is still running, with where it is up to, for a page that did not start it.
    fn running_jobs_json(&self) -> Vec<Value> {
        let jobs = self.jobs.lock().unwrap_or_else(|e| e.into_inner());
        jobs.iter()
            .filter(|(_, j)| matches!(j.status, JobStatus::Running))
            .map(|(id, j)| {
                json!({
                    "job": id,
                    "project": j.project,
                    "folder": j.folder,
                    "progress": j.progress.view(),
                })
            })
            .collect()
    }

    fn job_json(&self, id: u64) -> Option<Value> {
        let jobs = self.jobs.lock().unwrap_or_else(|e| e.into_inner());
        let job = jobs.get(&id)?;
        let (status, dir, error) = match &job.status {
            JobStatus::Running => ("running", None, None),
            JobStatus::Done { dir } => ("done", Some(dir.clone()), None),
            JobStatus::Failed { error, .. } => ("failed", None, Some(error.clone())),
        };
        Some(json!({
            "project": job.project,
            "status": status,
            "dir": dir,
            "error": error,
            "resume_dir": match &job.status {
                JobStatus::Failed { resume_dir, .. } => resume_dir.clone(),
                _ => None,
            },
            "progress": job.progress.view(),
        }))
    }

    fn latest(&self) -> Option<Value> {
        self.latest
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .clone()
    }
}

fn api_err(e: ClientError) -> ApiError {
    let status = match &e {
        ClientError::Refused(_) => StatusCode::CONFLICT,
        ClientError::Invalid(_) => StatusCode::BAD_REQUEST,
        ClientError::SignIn(_) => StatusCode::FORBIDDEN,
        ClientError::Local(_) => StatusCode::INTERNAL_SERVER_ERROR,
        ClientError::Unreachable(_) | ClientError::Server { .. } => StatusCode::BAD_GATEWAY,
    };
    ApiError::new(status, e.to_string())
}

async fn blocking<T: Send + 'static>(
    f: impl FnOnce() -> Result<T, ClientError> + Send + 'static,
) -> Result<T, ApiError> {
    tokio::task::spawn_blocking(f)
        .await
        .map_err(ApiError::internal)?
        .map_err(api_err)
}

/// Runs `f` on the linked folder at `dir` and saves whatever it changed about the link.
fn with_link<T>(
    cfg: &Path,
    dir: &str,
    f: impl FnOnce(&mut Link) -> Result<T, ClientError>,
) -> Result<T, ClientError> {
    let mut link = find_link(cfg, dir)?;
    let result = f(&mut link);
    links::store_one(cfg, &link)?;
    result
}

/// The folder's real path, if a transfer into it was cut off and can be carried on.
fn resumable_dir(cfg: &Path, dir: &str) -> Option<String> {
    let real = crate::platform::canonicalize(Path::new(dir)).ok()?;
    let real = real.to_str()?;
    resume::load(cfg, &links::link_id(real)).map(|_| real.to_owned())
}

/// Adds what was cut off to each folder of an overview. Read fresh every time, because the
/// overview itself is reused for up to an hour.
fn with_interrupted(cfg: &Path, mut v: Value) -> Value {
    for f in v["folders"].as_array_mut().into_iter().flatten() {
        let found = f["dir"]
            .as_str()
            .and_then(|d| resume::load(cfg, &links::link_id(d)));
        f["interrupted"] = found.map_or(Value::Null, |r| r.to_json());
    }
    v
}

fn find_link(cfg: &Path, dir: &str) -> Result<Link, ClientError> {
    links::load(cfg)?
        .links
        .into_iter()
        .find(|l| l.dir == dir)
        .ok_or_else(|| ClientError::Invalid(format!("{dir} is not a linked folder")))
}

#[derive(Deserialize)]
struct DirQuery {
    dir: String,
}

#[derive(Deserialize)]
struct ChoicesBody {
    dir: String,
    #[serde(default)]
    choices: BTreeMap<String, String>,
    #[serde(default)]
    label: Option<String>,
    #[serde(default)]
    yes: bool,
}

fn parse_choices(raw: &BTreeMap<String, String>) -> Result<BTreeMap<String, Choice>, ApiError> {
    raw.iter()
        .map(|(path, what)| {
            flow::parse_choice(&format!("{path}={what}")).map_err(ApiError::bad_request)
        })
        .collect()
}

// ---- overview -------------------------------------------------------------------------------

/// Looks at every folder again, off the async threads.
async fn refreshed(st: LocalState) -> Result<Json<Value>, ApiError> {
    let v = tokio::task::spawn_blocking(move || st.refresh())
        .await
        .map_err(ApiError::internal)?;
    Ok(Json(v))
}

#[derive(Deserialize)]
struct OverviewQuery {
    /// Any value: answer from the last look only, never start a new one. For pages that just want
    /// to decorate themselves (a project list showing which folders follow what).
    peek: Option<String>,
}

async fn get_overview(
    Extension(st): Extension<LocalState>,
    Query(q): Query<OverviewQuery>,
) -> Result<Json<Value>, ApiError> {
    if q.peek.is_some() {
        let nothing_yet = json!({ "checked_at": null, "mode": null, "remotes": [], "folders": [], "not_following": [] });
        let last = st.latest();
        if last.is_none() || !st.look_is_current() {
            st.look_in_background(); // nothing yet, or out of date: have something for the next visit
        }
        return Ok(Json(with_interrupted(
            st.cfg(),
            last.unwrap_or(nothing_yet),
        )));
    }
    // The last look is reused for a minute (or until the config changes), so a visit never shows
    // a stale state for long, yet a burst of visits does not look at every folder each time.
    let now = crate::client::now_secs();
    let fresh = |v: &Value| look_is_reusable(v["checked_at"].as_u64(), now, PAGE_LOOK_REUSE);
    match st.latest().filter(|v| fresh(v) && st.look_is_current()) {
        Some(v) => Ok(Json(with_interrupted(st.cfg(), v))),
        None => refreshed_view(st).await,
    }
}

async fn check_now(Extension(st): Extension<LocalState>) -> Result<Json<Value>, ApiError> {
    refreshed_view(st).await
}

async fn refreshed_view(st: LocalState) -> Result<Json<Value>, ApiError> {
    let cfg = st.cfg().to_path_buf();
    let Json(v) = refreshed(st).await?;
    Ok(Json(with_interrupted(&cfg, v)))
}

#[derive(Deserialize)]
struct ProjectQuery {
    name: String,
}

/// The folders on this computer that follow the project `name`, each with where it stands against
/// the node: for a project's own page, which shows the node's version and the local one together.
async fn get_project(
    Extension(st): Extension<LocalState>,
    Query(q): Query<ProjectQuery>,
) -> Result<Json<Value>, ApiError> {
    let v = blocking(move || {
        let all = links::load(st.cfg())?;
        let folders: Vec<Value> = all
            .links
            .iter()
            .filter(|l| l.project == q.name)
            .map(|l| {
                let mut v = flow::inspect(l, st.cfg()).map_or_else(
                    |e| json!({ "state": "error", "detail": e.to_string() }),
                    |i| i.to_json(),
                );
                v["dir"] = json!(l.dir);
                v["server"] = json!(l.server);
                v["line"] = json!(l.line);
                v
            })
            .collect();
        Ok(json!({ "folders": folders }))
    })
    .await?;
    Ok(Json(v))
}

// ---- one folder -----------------------------------------------------------------------------

async fn get_folder(
    Extension(st): Extension<LocalState>,
    Query(q): Query<DirQuery>,
) -> Result<Json<Value>, ApiError> {
    let v = blocking(move || {
        let link = find_link(st.cfg(), &q.dir)?;
        let mut v = flow::inspect(&link, st.cfg())?.to_json();
        // The page needs to know where the folder's project lives, to compare with the node.
        v["server"] = json!(link.server);
        v["project"] = json!(link.project);
        v["line"] = json!(link.line);
        v["interrupted"] =
            resume::load(st.cfg(), &links::link_id(&link.dir)).map_or(Value::Null, |r| r.to_json());
        Ok(v)
    })
    .await?;
    Ok(Json(v))
}

/// Carries on with a transfer that was cut off. `GET /api/local/job` reports how far it has got.
async fn post_resume(
    Extension(st): Extension<LocalState>,
    Json(b): Json<DirBody>,
) -> Result<Json<Value>, ApiError> {
    let id = blocking(move || {
        let link = find_link(st.cfg(), &b.dir)?;
        let record = resume::load(st.cfg(), &links::link_id(&link.dir)).ok_or_else(|| {
            ClientError::Refused("this folder has no interrupted transfer to resume".into())
        })?;
        Ok(st.start_resume(link, record))
    })
    .await?;
    Ok(Json(json!({ "job": id })))
}

#[derive(Deserialize)]
struct CompareQuery {
    server: String,
    project: String,
    dir: String,
    #[serde(default = "main_line")]
    line: String,
}

#[derive(Deserialize)]
struct AdoptBody {
    dir: String,
    #[serde(default)]
    choices: BTreeMap<String, String>,
}

/// Brings the node's line into a linked folder that has never been synced, in the background.
/// The choices settle the files that differ. Refused once the folder has been synced, since it
/// then follows the ordinary pull and push. `GET /api/local/job` reports how far it has got.
async fn post_adopt(
    Extension(st): Extension<LocalState>,
    Json(b): Json<AdoptBody>,
) -> Result<Json<Value>, ApiError> {
    let choices = parse_choices(&b.choices)?;
    let project = blocking({
        let st = st.clone();
        let dir = b.dir.clone();
        move || {
            let link = find_link(st.cfg(), &dir)?;
            if link.last_synced.is_some() {
                return Err(ClientError::Refused(
                    "this folder has been synced before; pull and merge from its page instead"
                        .into(),
                ));
            }
            Ok(link.project)
        }
    })
    .await?;
    let id = st.start_adopt(project, b.dir, choices);
    Ok(Json(json!({ "job": id })))
}

/// Every file of a folder that is not followed yet, against a node line. Read-only.
async fn get_compare(
    Extension(st): Extension<LocalState>,
    Query(q): Query<CompareQuery>,
) -> Result<Json<Value>, ApiError> {
    let v = blocking(move || {
        let c = flow::compare_new(st.cfg(), &q.server, &q.project, Path::new(&q.dir), &q.line)?;
        Ok(comparison_json(&c))
    })
    .await?;
    Ok(Json(v))
}

/// Each path once, with how the folder and the node have it: `same`, `node_only`, `local_only`
/// or `differs` (a conflict that needs a choice).
fn comparison_json(c: &flow::NewComparison) -> Value {
    let theirs: BTreeMap<&str, &str> = c
        .theirs
        .iter()
        .map(|e| (e.path.as_str(), e.hash.as_str()))
        .collect();
    let mut paths: std::collections::BTreeSet<&str> = theirs.keys().copied().collect();
    paths.extend(c.local.keys().map(String::as_str));
    let files: Vec<Value> = paths
        .into_iter()
        .map(|p| {
            let (mine, node) = (c.local.get(p), theirs.get(p).copied());
            let status = match (mine.map(String::as_str), node) {
                (Some(a), Some(b)) if a == b => "same",
                (Some(_), Some(_)) => "differs",
                (None, Some(_)) => "node_only",
                _ => "local_only",
            };
            json!({ "path": p, "status": status })
        })
        .collect();
    json!({ "head": c.head, "files": files })
}

/// Brings changes into a folder: a preview unless `yes`. `op` is `flow::apply` or `flow::reapply`.
type Reconcile = fn(
    &mut Link,
    &Path,
    &BTreeMap<String, Choice>,
    &str,
    bool,
) -> Result<flow::ApplyReport, ClientError>;

async fn reconcile(st: LocalState, b: ChoicesBody, op: Reconcile) -> Result<Json<Value>, ApiError> {
    let choices = parse_choices(&b.choices)?;
    let label = b.label.unwrap_or_else(|| "theirs".to_owned());
    let v = blocking(move || {
        let r = with_link(st.cfg(), &b.dir, |l| {
            op(l, st.cfg(), &choices, &label, b.yes)
        })?;
        if b.yes {
            st.refresh();
        }
        Ok(r.to_json())
    })
    .await?;
    Ok(Json(v))
}

async fn post_apply(
    Extension(st): Extension<LocalState>,
    Json(b): Json<ChoicesBody>,
) -> Result<Json<Value>, ApiError> {
    reconcile(st, b, flow::apply).await
}

async fn post_reapply(
    Extension(st): Extension<LocalState>,
    Json(b): Json<ChoicesBody>,
) -> Result<Json<Value>, ApiError> {
    reconcile(st, b, |l, cfg, choices, _label, yes| {
        flow::reapply(l, cfg, choices, yes)
    })
    .await
}

#[derive(Deserialize)]
struct DirBody {
    dir: String,
}

async fn post_stash(
    Extension(st): Extension<LocalState>,
    Json(b): Json<DirBody>,
) -> Result<Json<Value>, ApiError> {
    let v = blocking(move || {
        let rec = with_link(st.cfg(), &b.dir, |l| flow::stash_update(l, st.cfg()))?;
        st.refresh();
        Ok(json!({ "stashed": rec.files.len() + rec.removed.len() }))
    })
    .await?;
    Ok(Json(v))
}

async fn post_discard_stash(
    Extension(st): Extension<LocalState>,
    Json(b): Json<DirBody>,
) -> Result<Json<Value>, ApiError> {
    let v = blocking(move || {
        let link = find_link(st.cfg(), &b.dir)?;
        flow::discard_stash(&link, st.cfg());
        st.refresh();
        Ok(json!({ "discarded": true }))
    })
    .await?;
    Ok(Json(v))
}

#[derive(Deserialize)]
struct TakeTheirsBody {
    dir: String,
    /// Push this folder's changes to the node first (the default).
    #[serde(default = "yes")]
    push_first: bool,
}

fn yes() -> bool {
    true
}

async fn post_take_theirs(
    Extension(st): Extension<LocalState>,
    Json(b): Json<TakeTheirsBody>,
) -> Result<Json<Value>, ApiError> {
    let v = blocking(move || {
        let r = with_link(st.cfg(), &b.dir, |l| {
            flow::take_theirs(l, st.cfg(), b.push_first)
        })?;
        st.refresh();
        Ok(json!({
            "snapshot": r.snapshot,
            "kept": r.trash.map(|p| p.display().to_string()),
        }))
    })
    .await?;
    Ok(Json(v))
}

#[derive(Deserialize)]
struct PushBody {
    dir: String,
    /// Go ahead even if this would remove most of the files (the person has been asked).
    #[serde(default)]
    force: bool,
}

async fn post_push(
    Extension(st): Extension<LocalState>,
    Json(b): Json<PushBody>,
) -> Result<Json<Value>, ApiError> {
    let v = blocking(move || {
        let r = with_link(st.cfg(), &b.dir, |l| {
            sync::sync_once(
                l,
                st.cfg(),
                &sync::Options {
                    quiet: true,
                    force: b.force,
                    progress: None,
                },
            )
        })?;
        st.refresh();
        Ok(json!({
            "snapshot": r.snapshot,
            "line": r.line,
            "branched": r.branched,
            "up_to_date": r.up_to_date,
            "added": r.added,
            "modified": r.modified,
            "removed": r.removed,
            "uploaded_bytes": r.uploaded_bytes,
            "warnings": r.warnings,
        }))
    })
    .await?;
    Ok(Json(v))
}

// ---- one file, either side ------------------------------------------------------------------

#[derive(Deserialize)]
struct FileQuery {
    dir: String,
    path: String,
    /// `mine` (the folder's copy) or `theirs` (the node's newest).
    side: String,
}

fn content_type(path: &str) -> &'static str {
    match path
        .rsplit('.')
        .next()
        .map(str::to_ascii_lowercase)
        .as_deref()
    {
        Some("wav") => "audio/wav",
        Some("mp3") => "audio/mpeg",
        Some("flac") => "audio/flac",
        Some("m4a" | "aac") => "audio/mp4",
        Some("ogg" | "opus") => "audio/ogg",
        Some("aif" | "aiff") => "audio/aiff",
        Some("png") => "image/png",
        Some("jpg" | "jpeg") => "image/jpeg",
        Some("webp") => "image/webp",
        Some("gif") => "image/gif",
        Some("txt" | "md") => "text/plain; charset=utf-8",
        _ => "application/octet-stream",
    }
}

/// Streams a blocking reader to the browser without holding the file in memory.
fn stream_reader(mut reader: Box<dyn Read + Send>) -> Body {
    let (tx, rx) = tokio::sync::mpsc::channel::<Result<Vec<u8>, std::io::Error>>(4);
    std::thread::spawn(move || {
        let mut buf = vec![0u8; 256 * 1024];
        loop {
            match reader.read(&mut buf) {
                Ok(0) => break,
                Ok(n) => {
                    if tx.blocking_send(Ok(buf[..n].to_vec())).is_err() {
                        break;
                    }
                }
                Err(e) => {
                    let _ = tx.blocking_send(Err(e));
                    break;
                }
            }
        }
    });
    Body::from_stream(tokio_stream::wrappers::ReceiverStream::new(rx))
}

async fn get_file(
    Extension(st): Extension<LocalState>,
    Query(q): Query<FileQuery>,
) -> Result<Response, ApiError> {
    let path = q.path.clone();
    let reader = blocking(move || {
        let link = find_link(st.cfg(), &q.dir)?;
        match q.side.as_str() {
            "mine" => {
                // The path is joined onto the linked folder by the same check that guards writes.
                let full =
                    crate::ingest::safe_join(Path::new(&link.dir), &q.path).map_err(|p| {
                        ClientError::Invalid(format!("{p} is not a path inside the folder"))
                    })?;
                let f = std::fs::File::open(&full)
                    .map_err(|e| ClientError::local(format!("cannot open {}", q.path), e))?;
                Ok(Box::new(f) as Box<dyn Read + Send>)
            }
            "theirs" => flow::open_theirs(&link, st.cfg(), &q.path),
            other => Err(ClientError::Invalid(format!(
                "side must be mine or theirs, not {other:?}"
            ))),
        }
    })
    .await?;
    Response::builder()
        .header(header::CONTENT_TYPE, content_type(&path))
        .header(header::X_CONTENT_TYPE_OPTIONS, "nosniff")
        .header(header::CONTENT_DISPOSITION, "attachment")
        .body(stream_reader(reader))
        .map_err(ApiError::internal)
}

// ---- setting up -----------------------------------------------------------------------------

#[derive(Deserialize)]
struct ConnectBody {
    url: String,
    user: String,
    password: String,
    #[serde(default)]
    insecure: bool,
}

async fn post_connect(
    Extension(st): Extension<LocalState>,
    Json(b): Json<ConnectBody>,
) -> Result<Json<Value>, ApiError> {
    let s = tokio::task::spawn_blocking(move || {
        crate::client::login_with(
            &b.url,
            &b.user,
            &b.password,
            None,
            None,
            b.insecure,
            st.cfg(),
        )
        .inspect(|_| {
            st.refresh();
        })
        .map_err(|e| e.to_string())
    })
    .await
    .map_err(ApiError::internal)?
    .map_err(ApiError::bad_request)?;
    Ok(Json(
        json!({ "server": s.server, "user": s.user, "role": s.role }),
    ))
}

#[derive(Deserialize)]
struct ScopeBody {
    server: String,
    scope: Scope,
}

async fn post_scope(
    Extension(st): Extension<LocalState>,
    Json(b): Json<ScopeBody>,
) -> Result<Json<Value>, ApiError> {
    blocking(move || {
        scope::save(st.cfg(), &b.server, b.scope)?;
        st.refresh();
        Ok(())
    })
    .await?;
    Ok(Json(json!({ "ok": true })))
}

#[derive(Deserialize)]
struct ModeBody {
    mode: device::Mode,
}

async fn post_mode(
    Extension(st): Extension<LocalState>,
    Json(b): Json<ModeBody>,
) -> Result<Json<Value>, ApiError> {
    blocking(move || {
        device::save(st.cfg(), b.mode)?;
        st.refresh();
        Ok(())
    })
    .await?;
    Ok(Json(json!({ "ok": true })))
}

#[derive(Deserialize)]
struct FollowBody {
    server: String,
    project: String,
    dir: String,
    #[serde(default = "main_line")]
    line: String,
    /// Choices for files that differ, when the folder already has files (path to mine/theirs/both).
    #[serde(default)]
    choices: BTreeMap<String, String>,
}

fn main_line() -> String {
    "main".to_owned()
}

async fn post_follow(
    Extension(st): Extension<LocalState>,
    Json(b): Json<FollowBody>,
) -> Result<Json<Value>, ApiError> {
    let choices = parse_choices(&b.choices)?;
    let link = blocking(move || {
        let l = flow::follow(
            st.cfg(),
            &b.server,
            &b.project,
            Path::new(&b.dir),
            &b.line,
            &choices,
            None,
        )?;
        st.refresh();
        Ok(l)
    })
    .await?;
    Ok(Json(json!({ "dir": link.dir, "project": link.project })))
}

/// Starts bringing a project in and returns at once; `GET /api/local/job` reports how far it has got.
async fn post_follow_start(
    Extension(st): Extension<LocalState>,
    Json(b): Json<FollowBody>,
) -> Result<Json<Value>, ApiError> {
    let choices = parse_choices(&b.choices)?;
    let id = st.start_follow(b, choices);
    Ok(Json(json!({ "job": id })))
}

#[derive(Deserialize)]
struct JobQuery {
    id: u64,
}

/// What is syncing right now. `jobs` are the transfers this server is running (with progress);
/// `busy` are the linked folders a sync holds in any process (the tray, `watch`, the CLI). Live,
/// never cached, so a page can poll it.
async fn get_activity(Extension(st): Extension<LocalState>) -> Result<Json<Value>, ApiError> {
    let jobs = st.running_jobs_json();
    let v = blocking(move || {
        let all = links::load(st.cfg())?;
        let busy: Vec<Value> = all
            .links
            .iter()
            .filter(|l| sync::is_busy(st.cfg(), &crate::client::links::link_id(&l.dir)))
            .map(|l| json!({ "folder": l.dir, "project": l.project }))
            .collect();
        Ok(json!({ "jobs": jobs, "busy": busy }))
    })
    .await?;
    Ok(Json(v))
}

async fn get_job(
    Extension(st): Extension<LocalState>,
    Query(q): Query<JobQuery>,
) -> Result<Json<Value>, ApiError> {
    st.job_json(q.id)
        .map(Json)
        .ok_or_else(|| ApiError::not_found("no such job"))
}

async fn post_unfollow(
    Extension(st): Extension<LocalState>,
    Json(b): Json<DirBody>,
) -> Result<Json<Value>, ApiError> {
    blocking(move || {
        let gone = find_link(st.cfg(), &b.dir)?;
        links::update(st.cfg(), |all| {
            all.links.retain(|l| l.dir != b.dir);
            Ok(())
        })?;
        flow::forget(st.cfg(), &gone);
        st.refresh();
        Ok(())
    })
    .await?;
    Ok(Json(json!({ "ok": true })))
}

#[derive(Deserialize)]
struct FollowLineBody {
    dir: String,
    line: String,
}

/// A folder's line was merged up or deleted: follow another line instead. Changes no file; the
/// folder then shows what differs from that line, with the usual plan.
async fn post_follow_line(
    Extension(st): Extension<LocalState>,
    Json(b): Json<FollowLineBody>,
) -> Result<Json<Value>, ApiError> {
    let link = blocking(move || {
        let l = flow::follow_line(st.cfg(), &b.dir, &b.line)?;
        st.refresh();
        Ok(l)
    })
    .await?;
    Ok(Json(json!({ "dir": link.dir, "line": link.line })))
}

/// Brings the folder's deleted line back on the node (it is kept for 14 days).
async fn post_restore_line(
    Extension(st): Extension<LocalState>,
    Json(b): Json<DirBody>,
) -> Result<Json<Value>, ApiError> {
    blocking(move || {
        flow::restore_deleted_line(st.cfg(), &b.dir)?;
        st.refresh();
        Ok(())
    })
    .await?;
    Ok(Json(json!({ "ok": true })))
}

#[derive(Deserialize)]
struct RelinkBody {
    dir: String,
    new_dir: String,
}

/// A followed folder was moved: point the link at where it is now.
async fn post_relink(
    Extension(st): Extension<LocalState>,
    Json(b): Json<RelinkBody>,
) -> Result<Json<Value>, ApiError> {
    let link = blocking(move || {
        let l = flow::relink(st.cfg(), &b.dir, Path::new(&b.new_dir))?;
        st.refresh();
        Ok(l)
    })
    .await?;
    Ok(Json(json!({ "dir": link.dir })))
}

// ---- choosing a folder ----------------------------------------------------------------------

#[derive(Deserialize)]
struct BrowseQuery {
    path: Option<String>,
}

/// The folder itself if it exists, else the closest parent that does. A folder for a project that
/// is not brought in yet does not exist, but choosing one should start from where it would go.
fn nearest_existing_dir(path: &Path) -> PathBuf {
    path.ancestors()
        .find(|p| p.is_dir())
        .map_or_else(home_dir, Path::to_path_buf)
}

/// Folders only, so the person can pick where a project goes. A browser cannot show real paths.
async fn browse(Query(q): Query<BrowseQuery>) -> Result<Json<Value>, ApiError> {
    let v = tokio::task::spawn_blocking(move || -> Result<Value, String> {
        let dir = q
            .path
            .map_or_else(home_dir, |p| nearest_existing_dir(Path::new(&p)));
        let dir = crate::platform::canonicalize(&dir)
            .map_err(|e| format!("cannot open {}: {e}", dir.display()))?;
        let mut names: Vec<String> = std::fs::read_dir(&dir)
            .map_err(|e| format!("cannot read {}: {e}", dir.display()))?
            .flatten()
            .filter(|e| e.file_type().is_ok_and(|t| t.is_dir()))
            .filter_map(|e| e.file_name().into_string().ok())
            .filter(|n| !n.starts_with('.'))
            .collect();
        names.sort_by_key(|n| n.to_lowercase());
        names.truncate(500);
        Ok(json!({
            "path": dir.display().to_string(),
            "parent": dir.parent().map(|p| p.display().to_string()),
            "home": home_dir().display().to_string(),
            "dirs": names,
        }))
    })
    .await
    .map_err(ApiError::internal)?
    .map_err(ApiError::bad_request)?;
    Ok(Json(v))
}

/// All the routes. Generic over the surrounding router's state: nothing here uses it, the local
/// state travels as an extension.
pub fn routes<S>(state: LocalState) -> Router<S>
where
    S: Clone + Send + Sync + 'static,
{
    Router::new()
        .route("/api/local/overview", get(get_overview))
        .route("/api/local/check", post(check_now))
        .route("/api/local/folder", get(get_folder))
        .route("/api/local/compare", get(get_compare))
        .route("/api/local/adopt", post(post_adopt))
        .route("/api/local/project", get(get_project))
        .route("/api/local/apply", post(post_apply))
        .route("/api/local/push", post(post_push))
        .route("/api/local/stash", post(post_stash))
        .route("/api/local/reapply", post(post_reapply))
        .route("/api/local/discard-stash", post(post_discard_stash))
        .route("/api/local/take-theirs", post(post_take_theirs))
        .route("/api/local/file", get(get_file))
        .route("/api/local/connect", post(post_connect))
        .route("/api/local/scope", post(post_scope))
        .route("/api/local/mode", post(post_mode))
        .route("/api/local/follow", post(post_follow))
        .route("/api/local/follow/start", post(post_follow_start))
        .route("/api/local/job", get(get_job))
        .route("/api/local/resume", post(post_resume))
        .route("/api/local/activity", get(get_activity))
        .route("/api/local/unfollow", post(post_unfollow))
        .route("/api/local/relink", post(post_relink))
        .route("/api/local/follow-line", post(post_follow_line))
        .route("/api/local/restore-line", post(post_restore_line))
        .route("/api/local/browse", get(browse))
        .layer(Extension(state))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_folder_that_does_not_exist_yet_opens_at_its_closest_existing_parent() {
        let d = tempfile::tempdir().unwrap();
        std::fs::create_dir_all(d.path().join("Music")).unwrap();
        let missing = d.path().join("Music").join("MP3_Library").join("deeper");
        assert_eq!(nearest_existing_dir(&missing), d.path().join("Music"));
        // One that exists is used as it is.
        assert_eq!(nearest_existing_dir(d.path()), d.path());
    }

    #[test]
    fn a_path_with_nothing_existing_falls_back_to_home() {
        assert!(nearest_existing_dir(Path::new("")).is_dir());
    }
}

#[cfg(test)]
mod job_tests {
    use super::*;

    fn done() -> JobStatus {
        JobStatus::Done { dir: "/x".into() }
    }

    fn wait_until_finished(st: &LocalState) {
        for _ in 0..500 {
            if st.running_jobs_json().is_empty() {
                return;
            }
            std::thread::sleep(Duration::from_millis(5));
        }
        panic!("a job never finished");
    }

    #[test]
    fn finished_jobs_of_every_kind_are_dropped_after_a_while() {
        let cfg = tempfile::tempdir().unwrap();
        let st = LocalState::new(cfg.path().to_path_buf());
        for _ in 0..KEEP_FINISHED_JOBS * 3 {
            st.spawn_job("p".into(), "/x".into(), |_, _| done());
            wait_until_finished(&st);
        }
        let kept = st.jobs.lock().unwrap().len();
        assert!(kept <= KEEP_FINISHED_JOBS + 1, "{kept} jobs kept");
    }

    #[test]
    fn a_link_changed_during_a_transfer_is_not_put_back() {
        let cfg = tempfile::tempdir().unwrap();
        let link = |dir: &str| Link {
            dir: dir.into(),
            server: "http://n".into(),
            project: "p".into(),
            line: "main".into(),
            last_synced: None,
            last_synced_at: None,
        };
        links::update(cfg.path(), |all| all.add(link("/m/one"))).unwrap();
        with_link(cfg.path(), "/m/one", |l| {
            links::update(cfg.path(), |all| all.add(link("/m/two")))?;
            l.last_synced = Some("v2".into());
            Ok(())
        })
        .unwrap();
        let now = links::load(cfg.path()).unwrap();
        assert_eq!(now.links.len(), 2, "the transfer overwrote the new link");
        assert_eq!(now.links[0].last_synced.as_deref(), Some("v2"));
    }
}

#[cfg(test)]
mod look_tests {
    use super::*;

    #[test]
    fn a_look_goes_out_of_date_when_links_or_sign_ins_change() {
        let cfg = tempfile::tempdir().unwrap();
        let st = LocalState::new(cfg.path().to_path_buf());
        st.refresh();
        assert!(st.look_is_current());
        // Linking a folder from the command line writes links.toml.
        std::fs::write(cfg.path().join("links.toml"), "").unwrap();
        assert!(
            !st.look_is_current(),
            "a new links file means the last look is stale"
        );
        st.refresh();
        assert!(st.look_is_current());
        // Signing in or out changes credentials.toml.
        std::thread::sleep(std::time::Duration::from_millis(20));
        std::fs::write(cfg.path().join("credentials.toml"), "").unwrap();
        assert!(!st.look_is_current());
    }
}

#[cfg(test)]
mod page_look_reuse_tests {
    use super::*;

    /// A look from two minutes ago is no longer shown to a page visit. Before this change the
    /// window was an hour, so a file added after a look stayed "in sync" for up to an hour.
    #[test]
    fn a_two_minute_old_look_is_not_reused_by_a_page_visit() {
        let now = 10_000;
        assert!(!look_is_reusable(Some(now - 120), now, PAGE_LOOK_REUSE));
        assert!(look_is_reusable(Some(now - 30), now, PAGE_LOOK_REUSE));
        assert!(!look_is_reusable(None, now, PAGE_LOOK_REUSE));
    }
}

#[cfg(test)]
mod hourly_look_tests {
    use super::*;

    /// Without any visit to the page, a look still happens at startup: the first answer is ready
    /// before anyone asks, so an open page never shows a look older than the last hour.
    #[test]
    fn a_look_happens_at_startup_without_a_visit() {
        let d = tempfile::tempdir().unwrap();
        let st = LocalState::new(d.path().to_path_buf());
        st.start_looking();
        for _ in 0..100 {
            if st.latest().is_some() {
                return;
            }
            std::thread::sleep(Duration::from_millis(100));
        }
        panic!("no look happened without a visit");
    }
}
