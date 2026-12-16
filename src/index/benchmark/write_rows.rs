//! Fixture writer for the row-based indexes of FindWiz 0.2 and SearchWiz 0.3.
//! Compiled only with `--cfg searchwiz_row_index` in those source trees.

use super::super::{EntryWriter, Index, path_bytes};
use super::Item;
use rusqlite::params;
use std::path::PathBuf;

/// Short queries scan the name index in name order.
pub(super) const SHORT_QUERIES_BY_NAME: bool = true;

pub(super) fn write(index: &mut Index, roots: &[PathBuf], items: &[Item]) {
    let tx = index.db.transaction().unwrap();
    for (root_id, root) in roots.iter().enumerate() {
        tx.execute(
            "INSERT INTO roots(id, path, entry_count) VALUES(?1, ?2, ?3)",
            params![
                root_id as i64 + 1,
                path_bytes(root),
                items.iter().filter(|item| item.root == root_id).count() as i64
            ],
        )
        .unwrap();
    }
    {
        let mut writer = EntryWriter::new(&tx).unwrap();
        for item in items {
            writer
                .insert(
                    item.root as i64 + 1,
                    &item.parent.join(&item.name),
                    &item.key,
                    item.kind,
                )
                .unwrap();
        }
    }
    tx.commit().unwrap();
}
