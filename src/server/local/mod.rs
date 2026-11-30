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
use crate::client::flow;
use crate::client::links::{self, Link};
use crate::client::progress::Progress;
use crate::client::reconcile::Choice;
use crate::client::{down, overview, resume, sync};
use crate::locks::LockOrRecover;
use crate::net::error::ClientError;
use axum::extract::Extension;
use axum::http::StatusCode;
use axum::routing::{get, post};
use axum::Router;
use serde::Deserialize;
use serde_json::{json, Value};
use std::collections::BTreeMap;
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::{Arc, Mutex};
use std::time::Duration;

mod batch;
mod bringing_in;
mod linking;
mod local_files;
mod play;
mod reconciling;
mod view;
use batch::{post_batch_plan, post_batch_run};
use bringing_in::{get_compare, post_adopt, post_resume};
use linking::{
    browse, get_activity, get_job, post_connect, post_follow, post_follow_line, post_follow_start,
    post_mode, post_relink, post_restore_line, post_scope, post_signout, post_unfollow, FollowBody,
};
use local_files::get_file;
use play::{get_play, get_play_check, get_present};
use reconciling::{
    post_apply, post_discard_stash, post_push, post_reapply, post_stash, post_take_theirs,
};
use view::{check_now, get_folder, get_overview, get_project};

/// How often the overview is refreshed on its own: a fetch, cheap enough to be left running (file
/// hashes are cached by size and time, so a quiet folder costs one request). Reading only: it asks the node where its
/// lines are and never changes a file.
pub const CHECK_EVERY: Duration = Duration::from_secs(5 * 60);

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
    /// Hashes of folder files worked out for playing them (see `play`).
    memo: Arc<crate::client::localcopy::Memo>,
    /// Who listens to `/api/local/events` (the tray): told when a job starts or ends, and when
    /// another process starts or stops syncing a folder, so it reads activity then and not on a timer.
    events: super::events::Bus,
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
            memo: Arc::default(),
            events: super::events::Bus::default(),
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
        let me = self.clone();
        std::thread::spawn(move || {
            let mut last = None;
            loop {
                std::thread::sleep(BUSY_EVERY);
                last = me.tell_if_busy_changed(last);
            }
        });
    }

    /// Compares which folders another process is syncing with `last` and announces `busy` when
    /// that changed. With nobody listening nothing is read; a listener reads activity when it
    /// connects, so the first reading after that is only remembered. Returns the reading.
    fn tell_if_busy_changed(&self, last: Option<Vec<String>>) -> Option<Vec<String>> {
        if !self.events.has_listeners() {
            return None;
        }
        let now = busy_folders(self.cfg());
        if last.as_ref().is_some_and(|l| *l != now) {
            self.events.announce(super::events::Kind::Busy);
        }
        Some(now)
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
        let began = std::time::Instant::now();
        let v = overview::build(&self.cfg, crate::client::now_secs());
        log_debug!(
            "look",
            "looked at every folder in {:.1}s",
            began.elapsed().as_secs_f32()
        );
        *self.latest.lock_or_recover() = Some(v.clone());
        *self.looked_at_config.lock_or_recover() = stamp;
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
        *self.looked_at_config.lock_or_recover() == self.config_stamp()
    }

    /// Runs `work` on its own thread as a job the page can follow, and returns the job's id.
    fn spawn_job(
        &self,
        what: &'static str,
        project: String,
        folder: String,
        work: impl FnOnce(&LocalState, Arc<Progress>) -> JobStatus + Send + 'static,
    ) -> u64 {
        let progress = Arc::new(Progress::default());
        let id = self.next_job.fetch_add(1, Ordering::Relaxed);
        {
            let mut jobs = self.jobs.lock_or_recover();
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
        let named = format!("job {id} ({what}, {})", jobs_project(&me, id));
        log_info!("job", "{named} started");
        self.events.announce(super::events::Kind::Job);
        std::thread::spawn(move || {
            let began = std::time::Instant::now();
            let status = work(&me, progress);
            let took = began.elapsed().as_secs_f32();
            match &status {
                JobStatus::Failed { error, .. } => {
                    log_warn!("job", "{named} failed after {took:.1}s: {error}");
                }
                _ => log_info!("job", "{named} finished in {took:.1}s"),
            }
            if let Some(job) = me.jobs.lock_or_recover().get_mut(&id) {
                job.status = status;
            }
            me.events.announce(super::events::Kind::Job);
        });
        id
    }

    /// Starts bringing a project in and returns the job's id.
    fn start_follow(&self, b: FollowBody, choices: BTreeMap<String, Choice>) -> u64 {
        let (project, folder) = (b.project.clone(), b.dir.clone());
        self.spawn_job(
            "bringing a project in",
            project,
            folder.clone(),
            move |me, progress| {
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
            },
        )
    }

    /// Brings a never-synced folder in, reported through the same job endpoint.
    fn start_adopt(&self, project: String, dir: String, choices: BTreeMap<String, Choice>) -> u64 {
        self.spawn_job(
            "adopting a folder",
            project,
            dir.clone(),
            move |me, progress| {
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
            },
        )
    }

    /// Carries on with a transfer that was cut off, reported through the same job endpoint.
    fn start_resume(&self, link: Link, record: resume::Record) -> u64 {
        let (project, dir) = (link.project, link.dir);
        self.spawn_job(
            "resuming a transfer",
            project,
            dir.clone(),
            move |me, progress| {
                let link_key = links::link_id(&dir);
                let cfg = me.cfg();
                let p = Some(progress);
                let result = with_link(cfg, &dir, |l| match record.op {
                    resume::Op::Pull => down::pull_with(l, cfg, down::Voice::Quiet, p).map(drop),
                    resume::Op::Adopt { choices } => flow::adopt(l, cfg, &choices, p),
                    resume::Op::Apply { choices, label } => {
                        flow::apply_with(l, cfg, &choices, &label, flow::Mode::Apply, p).map(drop)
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
                    Ok(()) => JobStatus::Done { dir },
                    Err(e) => JobStatus::Failed {
                        error: e.to_string(),
                        resume_dir: resumable_dir(cfg, &dir),
                    },
                }
            },
        )
    }

    /// Every job that is still running, with where it is up to, for a page that did not start it.
    fn running_jobs_json(&self) -> Vec<Value> {
        let jobs = self.jobs.lock_or_recover();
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
        let jobs = self.jobs.lock_or_recover();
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

    /// Saves which projects of `server` are listed here. The scope is only a label in the
    /// overview, so the last look is updated in place rather than looking at every folder again
    /// (which, with many folders, takes long enough that the page seems to ignore the click).
    pub(super) fn set_scope(
        &self,
        server: &str,
        scope: crate::client::scope::Scope,
    ) -> Result<(), ClientError> {
        let current = self.look_is_current();
        crate::client::scope::save(&self.cfg, server, scope)?;
        let mut latest = self.latest.lock_or_recover();
        let Some(v) = latest.as_mut().filter(|_| current) else {
            return Ok(());
        };
        for r in v["remotes"].as_array_mut().into_iter().flatten() {
            if r["server"] == server {
                r["scope"] = json!(scope);
            }
        }
        *self.looked_at_config.lock_or_recover() = self.config_stamp();
        Ok(())
    }

    fn latest(&self) -> Option<Value> {
        self.latest.lock_or_recover().clone()
    }
}

fn api_err(e: ClientError) -> ApiError {
    let status = match &e {
        ClientError::Busy(b) => return busy_answer(b),
        ClientError::Refused(_) => StatusCode::CONFLICT,
        ClientError::Invalid(_) => StatusCode::BAD_REQUEST,
        ClientError::SignIn(_) => StatusCode::FORBIDDEN,
        ClientError::Local(_) => StatusCode::INTERNAL_SERVER_ERROR,
        ClientError::Unreachable(_) | ClientError::Server { .. } => StatusCode::BAD_GATEWAY,
    };
    ApiError::new(status, e.to_string())
}

/// 409 `{ error, busy: true, what, by, started }`: another sync of the folder holds it. Nothing
/// failed, so the page shows a sync in progress rather than an error, and the request log leaves it
/// to the one line the lock already wrote.
fn busy_answer(b: &crate::net::error::Busy) -> ApiError {
    ApiError::new(StatusCode::CONFLICT, b.message.clone())
        .expected()
        .with_fields(json!({
            "busy": true,
            "what": b.what,
            "by": b.by,
            "started": b.started,
        }))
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
        // The same folder however it is written: `\\?\C:\...` or another case on Windows.
        .find(|l| l.dir == dir || crate::platform::same_path(Path::new(&l.dir), Path::new(dir)))
        .ok_or_else(|| ClientError::Invalid(format!("{dir} is not a linked folder")))
}

#[derive(Deserialize)]
struct DirQuery {
    dir: String,
}

/// How often the server checks whether another process started or stopped syncing a folder,
/// while someone listens to `/api/local/events`. Local file reads only.
const BUSY_EVERY: Duration = Duration::from_secs(2);

/// The folders some process holds the sync lock on now (the same reading as `busy` in activity).
fn busy_folders(cfg: &Path) -> Vec<String> {
    use crate::client::{links::link_id, lock};
    links::load(cfg)
        .map(|l| {
            l.links
                .into_iter()
                .map(|l| l.dir)
                .filter(|d| lock::is_busy(cfg, &link_id(d)))
                .collect()
        })
        .unwrap_or_default()
}

/// `GET /api/local/events`: tells the tray when to read activity, instead of it asking every few
/// seconds. Says only `hello`, `job` and `busy`: no folder names, nothing to log.
async fn get_events(
    Extension(st): Extension<LocalState>,
) -> axum::response::Sse<
    impl tokio_stream::Stream<Item = Result<axum::response::sse::Event, std::convert::Infallible>>,
> {
    super::events::sse(&st.events)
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
        .route("/api/local/batch/plan", post(post_batch_plan))
        .route("/api/local/batch/run", post(post_batch_run))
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
        .route("/api/local/play", get(get_play))
        .route("/api/local/play/check", get(get_play_check))
        .route("/api/local/present", get(get_present))
        .route("/api/local/connect", post(post_connect))
        .route("/api/local/scope", post(post_scope))
        .route("/api/local/signout", post(post_signout))
        .route("/api/local/mode", post(post_mode))
        .route("/api/local/follow", post(post_follow))
        .route("/api/local/follow/start", post(post_follow_start))
        .route("/api/local/job", get(get_job))
        .route("/api/local/resume", post(post_resume))
        .route("/api/local/activity", get(get_activity))
        .route("/api/local/events", get(get_events))
        .route("/api/local/unfollow", post(post_unfollow))
        .route("/api/local/relink", post(post_relink))
        .route("/api/local/follow-line", post(post_follow_line))
        .route("/api/local/restore-line", post(post_restore_line))
        .route("/api/local/browse", get(browse))
        .layer(Extension(state))
}

#[cfg(test)]
mod tests {
    use super::linking::nearest_existing_dir;
    use std::path::Path;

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

    use crate::client::links::{self, Link};

    use std::time::Duration;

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
            st.spawn_job("a test", "p".into(), "/x".into(), |_, _| done());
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

    use std::time::Duration;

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

/// The project a job was started for, to name it in the log.
fn jobs_project(st: &LocalState, id: u64) -> String {
    st.jobs
        .lock_or_recover()
        .get(&id)
        .map(|j| j.project.clone())
        .unwrap_or_default()
}

#[cfg(test)]
mod fetch_cadence_tests {
    use super::*;

    /// The background look is a read-only fetch, so it runs every few minutes and the project
    /// list is never an hour out of date. It must stay far apart from the page-visit window, or a
    /// busy page would turn it into a loop of looks.
    #[test]
    fn the_background_fetch_is_frequent_but_not_a_loop() {
        assert!(
            CHECK_EVERY <= Duration::from_secs(10 * 60),
            "{CHECK_EVERY:?}"
        );
        assert!(CHECK_EVERY >= PAGE_LOOK_REUSE * 2, "{CHECK_EVERY:?}");
    }
}

#[cfg(test)]
mod events_tests {
    use super::*;
    use tokio_stream::StreamExt;

    fn link(dir: &str) -> Link {
        Link {
            dir: dir.into(),
            server: "http://127.0.0.1:1".into(),
            project: "p".into(),
            line: "main".into(),
            last_synced: None,
            last_synced_at: None,
        }
    }

    /// The tray waits on `/api/local/events` instead of asking every few seconds, so a job must
    /// say when it starts and when it ends.
    #[tokio::test]
    async fn a_job_is_announced_when_it_starts_and_when_it_ends() {
        let cfg = tempfile::tempdir().unwrap();
        let st = LocalState::new(cfg.path().to_path_buf());
        let mut heard = Box::pin(st.events.listen());
        let _hello = heard.next().await.expect("hello");
        let (go, wait) = std::sync::mpsc::channel::<()>();
        st.spawn_job("test", "p".into(), "/m/one".into(), move |_, _| {
            let _ = wait.recv();
            JobStatus::Done {
                dir: "/m/one".into(),
            }
        });
        let started = tokio::time::timeout(Duration::from_secs(5), heard.next()).await;
        assert!(matches!(started, Ok(Some(_))), "start announced");
        go.send(()).unwrap();
        let ended = tokio::time::timeout(Duration::from_secs(5), heard.next()).await;
        assert!(matches!(ended, Ok(Some(_))), "end announced");
    }

    /// A sync run by `stemma watch` or the command line is not a job of this server; the server
    /// notices its lock and says `busy`, so the tray sees it without polling.
    #[test]
    fn another_process_syncing_a_folder_is_announced_once_it_starts_and_once_it_stops() {
        let cfg = tempfile::tempdir().unwrap();
        let dir = cfg.path().join("one").to_string_lossy().into_owned();
        links::save(
            cfg.path(),
            &links::Links {
                links: vec![link(&dir)],
            },
        )
        .unwrap();
        let st = LocalState::new(cfg.path().to_path_buf());
        assert_eq!(
            st.tell_if_busy_changed(None),
            None,
            "nobody listens: nothing read"
        );

        let rt = tokio::runtime::Builder::new_current_thread()
            .enable_time()
            .build()
            .unwrap();
        let mut heard = Box::pin(st.events.listen());
        let _hello = rt.block_on(heard.next()).expect("hello");
        let first = st.tell_if_busy_changed(None);
        assert_eq!(first, Some(vec![]), "the first reading is only remembered");

        let id = crate::client::links::link_id(&dir);
        let held = crate::client::lock::lock_link(cfg.path(), &id, "a sync").unwrap();
        let busy = st.tell_if_busy_changed(first);
        assert_eq!(busy, Some(vec![dir.clone()]));
        let same = st.tell_if_busy_changed(busy);
        drop(held);
        let idle = st.tell_if_busy_changed(same);
        assert_eq!(idle, Some(vec![]));

        // Exactly two announcements: busy, then idle again; the unchanged reading said nothing.
        let mut count = 0;
        rt.block_on(async {
            while let Ok(Some(_)) =
                tokio::time::timeout(Duration::from_millis(100), heard.next()).await
            {
                count += 1;
            }
        });
        assert_eq!(count, 2);
    }
}
