//! Fixture writer for the compact tree.

use super::super::engine::Edit;
use super::super::{EntryKind, Index, tree};
use super::Item;
use super::path_bytes;
use rusqlite::{TransactionBehavior, params};
use std::collections::HashMap;
use std::path::{Path, PathBuf};

/// The tree ranks exact and prefix matches by name, then the rest in folder
/// order, for every query length.
pub(super) const SHORT_QUERIES_BY_NAME: bool = false;

pub(super) fn write(index: &mut Index, roots: &[PathBuf], items: &[Item]) {
    let tx = index
        .db
        .transaction_with_behavior(TransactionBehavior::Immediate)
        .unwrap();
    let tree = index.tree.get_mut();
    tree.refresh(&tx).unwrap();
    let mut edit = Edit::new(tree);
    let mut folders: HashMap<PathBuf, u32> = HashMap::new();
    for (root_id, root) in roots.iter().enumerate() {
        let id = root_id as i64 + 1;
        tx.execute(
            "INSERT INTO roots(id, path, entry_count) VALUES(?1, ?2, ?3)",
            params![
                id,
                path_bytes(root),
                items.iter().filter(|item| item.root == root_id).count() as i64
            ],
        )
        .unwrap();
        folders.insert(root.clone(), edit.insert_root(id));
    }
    for item in items {
        let parent = folders[Path::new(&item.parent)];
        let node = edit.insert(parent, &tree::name_bytes(item.name.as_ref()), item.kind);
        if item.kind == EntryKind::Directory {
            folders.insert(item.parent.join(&item.name), node);
        }
        edit.maybe_spill(&tx).unwrap();
    }
    edit.flush(&tx).unwrap();
    tx.commit().unwrap();
    edit.install(&index.db).unwrap();
}
