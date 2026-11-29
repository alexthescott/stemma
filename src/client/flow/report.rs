//! The names and JSON the web UI and the command line show.

use super::super::reconcile::{self, Change, Conflict, PlanItem};
use serde_json::Value;

// ---------------------------------------------------------------------------------------------
// JSON views (the CLI's `--json` and the local web API share these)

fn op_name(o: reconcile::Op) -> &'static str {
    match o {
        reconcile::Op::Add => "add",
        reconcile::Op::Replace => "replace",
        reconcile::Op::Delete => "delete",
    }
}

fn change_name(k: reconcile::ChangeKind) -> &'static str {
    match k {
        reconcile::ChangeKind::Added => "added",
        reconcile::ChangeKind::Modified => "modified",
        reconcile::ChangeKind::Deleted => "deleted",
    }
}

fn conflict_name(k: reconcile::ConflictKind) -> &'static str {
    match k {
        reconcile::ConflictKind::BothModified => "both_modified",
        reconcile::ConflictKind::BothAdded => "both_added",
        reconcile::ConflictKind::TheirsDeleted => "theirs_deleted",
        reconcile::ConflictKind::MineDeleted => "mine_deleted",
    }
}

pub(super) fn changes_json(c: &[Change]) -> Value {
    c.iter()
        .map(|c| serde_json::json!({ "path": c.path, "kind": change_name(c.kind) }))
        .collect()
}

/// The plan's files. With `here` (what the folder already holds, see [`reconcile::from_folder`])
/// a file copied from another name says `from`, and a delete whose bytes live on says `moved`.
pub(super) fn items_json(items: &[PlanItem], here: Option<&reconcile::FromFolder>) -> Value {
    items
        .iter()
        .map(|i| {
            let mut v = serde_json::json!({
                "path": i.path,
                "op": op_name(i.op),
                "size": i.source.as_ref().map(|s| s.size),
            });
            if let Some(f) = here {
                if let Some(from) = f.copied.get(&i.path) {
                    v["from"] = from.as_str().into();
                }
                if f.moved_away.contains(&i.path) {
                    v["moved"] = true.into();
                }
            }
            v
        })
        .collect()
}

/// Conflicts as the person sees them. When a stash is being put back the engine's sides are the
/// other way round (the folder holds the node's version), so `swapped` turns them over.
pub(super) fn conflicts_json(c: &[Conflict], swapped: bool) -> Value {
    use reconcile::ConflictKind as K;
    c.iter()
        .map(|c| {
            let kind = match (c.kind, swapped) {
                (K::TheirsDeleted, true) => K::MineDeleted,
                (K::MineDeleted, true) => K::TheirsDeleted,
                (k, _) => k,
            };
            serde_json::json!({ "path": c.path, "kind": conflict_name(kind) })
        })
        .collect()
}
