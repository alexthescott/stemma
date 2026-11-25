//! `stemma reconcile`.

use super::super::links::Link;
use super::super::reconcile::Choice;
use super::inspecting::inspect;
use super::reconciling::{apply, discard_stash, reapply, stash_update, take_theirs, Mode};
use serde_json::Value;
use std::collections::BTreeMap;
use std::path::Path;

/// Parses `path=mine|theirs|both`.
pub fn parse_choice(s: &str) -> Result<(String, Choice), String> {
    let (path, what) = s
        .rsplit_once('=')
        .ok_or_else(|| format!("{s:?}: use path=mine, path=theirs or path=both"))?;
    let choice = match what {
        "mine" => Choice::Mine,
        "theirs" => Choice::Theirs,
        "both" => Choice::Both,
        other => return Err(format!("{other:?} is not mine, theirs or both")),
    };
    Ok((path.to_owned(), choice))
}

/// What `stemma reconcile` should do with the folder.
pub enum Action {
    /// Only look: what changed here, what the node has, and the plan.
    Inspect,
    /// Bring the node's newer version in (a preview unless `yes`).
    Apply,
    /// Set this folder's changes aside and bring it to the node's newest version.
    Stash,
    /// Put a stash back (a preview unless `yes`).
    Reapply,
    DiscardStash,
    /// Make the folder match the node, pushing local changes first unless told not to.
    TakeTheirs {
        push_first: bool,
    },
}

pub struct CliRequest {
    pub target: String,
    pub action: Action,
    pub yes: bool,
    /// Name for the node's file kept beside mine ("both").
    pub label: String,
    /// `path=mine|theirs|both`, one per conflict.
    pub choices: Vec<String>,
}

fn parse_choices(raw: &[String]) -> Result<BTreeMap<String, Choice>, String> {
    raw.iter().map(|c| parse_choice(c)).collect()
}

/// Runs the requested action on the one link `target` names and returns what to print.
fn run_action(
    req: &CliRequest,
    link: &mut Link,
    cfg: &Path,
) -> Result<Value, Box<dyn std::error::Error>> {
    let choices = parse_choices(&req.choices)?;
    Ok(match req.action {
        Action::Inspect => inspect(link, cfg)?.to_json(),
        Action::Apply => apply(link, cfg, &choices, &req.label, Mode::from_yes(req.yes))?.to_json(),
        Action::Reapply => reapply(link, cfg, &choices, Mode::from_yes(req.yes))?.to_json(),
        Action::Stash => {
            let rec = stash_update(link, cfg)?;
            serde_json::json!({ "stashed": rec.files.len() + rec.removed.len(), "dir": rec.dir })
        }
        Action::DiscardStash => {
            discard_stash(link, cfg);
            serde_json::json!({ "discarded": true })
        }
        Action::TakeTheirs { push_first } => {
            if !req.yes {
                return Err(
                    "taking theirs replaces this folder's contents; add --yes to do it".into(),
                );
            }
            let r = take_theirs(link, cfg, push_first)?;
            serde_json::json!({ "snapshot": r.snapshot, "kept": r.trash.map(|p| p.display().to_string()) })
        }
    })
}

/// `stemma reconcile`: prints the result as JSON.
pub fn cli(req: CliRequest, cfg: &Path) -> Result<(), Box<dyn std::error::Error>> {
    use super::super::links;
    let mut all = links::load(cfg)?;
    let hits = all.select(&req.target);
    let [i] = hits[..] else {
        return Err(format!(
            "{:?} matches {} linked folders; give a folder path (see: stemma links)",
            req.target,
            hits.len()
        )
        .into());
    };
    let out = run_action(&req, &mut all.links[i], cfg)?;
    links::store_one(cfg, &all.links[i])?;
    println!("{}", serde_json::to_string_pretty(&out)?);
    Ok(())
}
