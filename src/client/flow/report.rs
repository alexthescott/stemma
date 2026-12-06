use super::super::reconcile::{self, Change, Conflict, PlanItem};
use serde_json::Value;

pub(super) fn changes_json(c: &[Change]) -> Value {
    c.iter()
        .map(|c| serde_json::json!({ "path": c.path, "kind": c.kind }))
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
                "op": i.op,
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
            serde_json::json!({ "path": c.path, "kind": kind })
        })
        .collect()
}

#[cfg(test)]
mod tests {
    use super::reconcile::{ChangeKind, ConflictKind, Op};
    use serde_json::json;

    /// The page matches on these names.
    #[test]
    fn kinds_have_the_names_the_page_reads() {
        assert_eq!(
            json!([Op::Add, Op::Replace, Op::Delete]),
            json!(["add", "replace", "delete"])
        );
        assert_eq!(
            json!([ChangeKind::Added, ChangeKind::Modified, ChangeKind::Deleted]),
            json!(["added", "modified", "deleted"])
        );
        assert_eq!(
            json!([
                ConflictKind::BothModified,
                ConflictKind::BothAdded,
                ConflictKind::TheirsDeleted,
                ConflictKind::MineDeleted
            ]),
            json!([
                "both_modified",
                "both_added",
                "theirs_deleted",
                "mine_deleted"
            ])
        );
    }
}
