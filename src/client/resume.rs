//! What a transfer that was cut off leaves behind, so it can carry on instead of starting over.
//!
//! The bytes stay where they already are: fetched files as temporary files in the folder (see
//! `down`), sent files in the node's upload session. This module keeps the note that says so,
//! per folder, in the config directory:
//!
//! * `transfers/<id>.interrupted.json`: which operation stopped, why, and how far it had got. The
//!   web UI shows it with a resume button, and it survives a restart.
//! * `transfers/<id>.upload.json`: the upload session the next push of this folder can continue.
//!
//! Only failures worth retrying are noted (a timeout, a dropped connection, an outage). Something
//! that needs a person first, such as a refusal or a lost sign-in, clears the note.

use super::creds;
use super::error::{ClientError, ClientResult};
use super::progress::Progress;
use super::reconcile::Choice;
use serde::{Deserialize, Serialize};
use serde_json::{json, Value};
use std::collections::BTreeMap;
use std::fs;
use std::path::Path;

const DIR: &str = "transfers";

/// What to run again.
#[derive(Serialize, Deserialize, Clone, Debug, PartialEq, Eq)]
#[serde(tag = "op", rename_all = "snake_case")]
pub enum Op {
    Pull,
    Adopt {
        choices: BTreeMap<String, Choice>,
    },
    Apply {
        choices: BTreeMap<String, Choice>,
        label: String,
    },
    Push {
        force: bool,
    },
}

impl Op {
    fn direction(&self) -> &'static str {
        match self {
            Op::Push { .. } => "up",
            _ => "down",
        }
    }
}

/// A transfer that stopped before it finished.
#[derive(Serialize, Deserialize, Clone, Debug, PartialEq, Eq)]
pub struct Record {
    #[serde(flatten)]
    pub op: Op,
    pub error: String,
    pub at: u64,
    pub files_done: u64,
    pub files_total: u64,
    pub bytes_done: u64,
    pub bytes_total: u64,
}

impl Record {
    /// What the page is told. The choices stay here: they only matter when it runs again.
    pub fn to_json(&self) -> Value {
        json!({
            "direction": self.op.direction(),
            "error": self.error,
            "at": self.at,
            "files_done": self.files_done,
            "files_total": self.files_total,
            "bytes_done": self.bytes_done,
            "bytes_total": self.bytes_total,
        })
    }
}

/// The node's upload session for a push that stopped.
#[derive(Serialize, Deserialize, Clone, Debug, PartialEq, Eq)]
pub struct UploadState {
    pub server: String,
    pub project: String,
    pub line: String,
    pub session: String,
    /// Every file the session was told about. One that has since gone from the folder would still
    /// be in the session, so its presence decides whether the session can be used again.
    pub paths: Vec<String>,
}

pub fn record_name(id: &str) -> String {
    format!("{DIR}/{id}.interrupted.json")
}

pub fn upload_name(id: &str) -> String {
    format!("{DIR}/{id}.upload.json")
}

fn write(cfg: &Path, name: &str, value: &impl Serialize) {
    let Ok(text) = serde_json::to_string(value) else {
        return;
    };
    let file = name.rsplit('/').next().unwrap_or(name);
    // Only a note about the transfer: failing to write it must not replace the transfer's own error.
    let _ = creds::write_private(&cfg.join(DIR), file, &text);
}

fn read<T: for<'de> Deserialize<'de>>(cfg: &Path, name: &str) -> Option<T> {
    serde_json::from_slice(&fs::read(cfg.join(name)).ok()?).ok()
}

pub fn load(cfg: &Path, id: &str) -> Option<Record> {
    read(cfg, &record_name(id))
}

pub fn clear(cfg: &Path, id: &str) {
    let _ = fs::remove_file(cfg.join(record_name(id)));
}

pub fn load_upload(cfg: &Path, id: &str) -> Option<UploadState> {
    read(cfg, &upload_name(id))
}

pub fn save_upload(cfg: &Path, id: &str, state: &UploadState) {
    write(cfg, &upload_name(id), state);
}

pub fn clear_upload(cfg: &Path, id: &str) {
    let _ = fs::remove_file(cfg.join(upload_name(id)));
}

/// Runs one transfer and keeps the folder's note up to date with how it ended.
pub fn track<T>(
    cfg: &Path,
    id: &str,
    op: Op,
    progress: &Progress,
    work: impl FnOnce() -> ClientResult<T>,
) -> ClientResult<T> {
    let result = work();
    match &result {
        Err(e) if !e.needs_attention() => note(cfg, id, op, progress, e),
        _ => clear(cfg, id),
    }
    result
}

fn note(cfg: &Path, id: &str, op: Op, progress: &Progress, e: &ClientError) {
    let v = progress.view();
    let record = Record {
        op,
        error: e.to_string(),
        at: super::now_secs(),
        files_done: v.files_done,
        files_total: v.files_total,
        bytes_done: v.bytes_done,
        bytes_total: v.bytes_total,
    };
    write(cfg, &record_name(id), &record);
}

#[cfg(test)]
mod tests {
    use super::*;

    fn progress() -> Progress {
        let p = Progress::default();
        p.set_total(10, 1000);
        p.add_bytes(400);
        p
    }

    #[test]
    fn a_timeout_is_noted_with_how_far_it_got_and_survives_rereading() {
        let d = tempfile::tempdir().unwrap();
        let out: ClientResult<()> = track(d.path(), "a", Op::Pull, &progress(), || {
            Err(ClientError::Unreachable("timed out".into()))
        });
        assert!(out.is_err());
        let r = load(d.path(), "a").unwrap();
        assert_eq!(
            (r.op.clone(), r.bytes_done, r.files_total),
            (Op::Pull, 400, 10)
        );
        assert_eq!(r.error, "timed out");
        assert_eq!(r.to_json()["direction"], "down");
    }

    #[test]
    fn the_choices_made_for_a_transfer_are_kept_for_running_it_again() {
        let d = tempfile::tempdir().unwrap();
        let op = Op::Apply {
            choices: BTreeMap::from([("a.wav".to_owned(), Choice::Both)]),
            label: "ann".into(),
        };
        let _: ClientResult<()> = track(d.path(), "a", op.clone(), &progress(), || {
            Err(ClientError::Local("the connection dropped".into()))
        });
        assert_eq!(load(d.path(), "a").unwrap().op, op);
    }

    #[test]
    fn success_or_a_refusal_clears_the_note() {
        let d = tempfile::tempdir().unwrap();
        let fail = |id| -> ClientResult<()> {
            track(d.path(), id, Op::Pull, &progress(), || {
                Err(ClientError::Unreachable("x".into()))
            })
        };
        let _ = fail("ok");
        let _ = track(d.path(), "ok", Op::Pull, &progress(), || Ok(()));
        assert!(load(d.path(), "ok").is_none());

        let _ = fail("no");
        let _: ClientResult<()> = track(d.path(), "no", Op::Pull, &progress(), || {
            Err(ClientError::Refused("changed here".into()))
        });
        assert!(load(d.path(), "no").is_none());
    }

    #[test]
    fn a_push_counts_as_going_up() {
        assert_eq!(Op::Push { force: false }.direction(), "up");
    }

    #[test]
    fn an_upload_session_is_remembered_until_cleared() {
        let d = tempfile::tempdir().unwrap();
        let s = UploadState {
            server: "https://n".into(),
            project: "p".into(),
            line: "main".into(),
            session: "abc".into(),
            paths: vec!["a.wav".into()],
        };
        save_upload(d.path(), "a", &s);
        assert_eq!(load_upload(d.path(), "a").unwrap(), s);
        clear_upload(d.path(), "a");
        assert!(load_upload(d.path(), "a").is_none());
    }
}
