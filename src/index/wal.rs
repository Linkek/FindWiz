use super::{
    ConfiguredRoots, EntryWriter, IndexError, RebuildReport, ScanSample, check_cancel,
    existing_entry, scan_root,
};
use rusqlite::{Connection, params};
use std::collections::BTreeMap;
use std::path::{Path, PathBuf};
use std::sync::atomic::AtomicBool;
use std::time::Duration;

pub(super) const RETAINED_BYTES: i64 = 8 * 1024 * 1024;
pub(super) const WRITER_TIMEOUT: Duration = Duration::from_secs(3);

pub(super) fn path(database: &Path) -> PathBuf {
    let mut name = database.as_os_str().to_owned();
    name.push("-wal");
    PathBuf::from(name)
}

pub(super) fn oversized(wal: &Path) -> bool {
    std::fs::metadata(wal).is_ok_and(|info| info.len() > RETAINED_BYTES as u64)
}

/// An idle search connection can keep a previously large WAL on disk. Ask
/// SQLite to recycle it only when the file is large. An active search may
/// pin an older snapshot, in which case a later writer will try again.
pub(super) fn reclaim(db: &Connection, wal: &Path) {
    if oversized(wal) && db.busy_timeout(Duration::ZERO).is_ok() {
        let _ = db.query_row("PRAGMA wal_checkpoint(TRUNCATE)", [], |row| {
            row.get::<_, i64>(0)
        });
        let _ = db.busy_timeout(WRITER_TIMEOUT);
    }
}

// Keep one bit per existing rowid. Allocating blocks on demand also handles
// roots whose rowids are far apart. SQLite never needs a temporary sort or
// a duplicate list of full paths to discover deletions during a refresh.
#[derive(Default)]
struct OldRows(BTreeMap<i64, Box<[u64; 64]>>);

impl OldRows {
    fn for_root(db: &Connection, root: i64, cancel: &AtomicBool) -> Result<Self, IndexError> {
        let mut result = Self::default();
        let mut statement = db.prepare_cached("SELECT id FROM entries WHERE root_id=?1")?;
        let mut rows = statement.query([root])?;
        while let Some(row) = rows.next()? {
            check_cancel(cancel)?;
            let id: i64 = row.get(0)?;
            let block = result
                .0
                .entry(id >> 12)
                .or_insert_with(|| Box::new([0; 64]));
            block[((id >> 6) & 63) as usize] |= 1 << (id & 63);
        }
        Ok(result)
    }

    fn retain(&mut self, id: i64) {
        if let Some(block) = self.0.get_mut(&(id >> 12)) {
            block[((id >> 6) & 63) as usize] &= !(1 << (id & 63));
        }
    }

    fn delete_missing(self, db: &Connection, cancel: &AtomicBool) -> Result<(), IndexError> {
        let mut unindex = db.prepare_cached(
            "INSERT INTO name_search(name_search, rowid, search_key)
             SELECT 'delete', id, search_key FROM entries WHERE id=?1",
        )?;
        let mut delete = db.prepare_cached("DELETE FROM entries WHERE id=?1")?;
        for (page, words) in self.0 {
            for (offset, mut word) in words.iter().copied().enumerate() {
                check_cancel(cancel)?;
                while word != 0 {
                    let id =
                        (page << 12) | ((offset as i64) << 6) | i64::from(word.trailing_zeros());
                    unindex.execute([id])?;
                    delete.execute([id])?;
                    word &= word - 1;
                }
            }
        }
        Ok(())
    }
}

pub(super) fn reconcile_root(
    db: &Connection,
    (id, root): (i64, &Path),
    configured: &ConfiguredRoots,
    cancel: &AtomicBool,
    report: &mut RebuildReport,
    directories: &mut u64,
    visit: &mut dyn FnMut(ScanSample<'_>) -> Result<(), IndexError>,
) -> Result<(), IndexError> {
    let before = report.entries;
    let mut stale = OldRows::for_root(db, id, cancel)?;
    let mut insert = EntryWriter::new(db)?;
    scan_root(
        root,
        configured,
        cancel,
        report,
        directories,
        &mut |sample| {
            if let Some((key, kind)) = sample.entry {
                if let Some(old) = existing_entry(db, sample.path)? {
                    stale.retain(old.id);
                    if old.key != key {
                        db.prepare_cached("INSERT INTO name_search(name_search, rowid, search_key) VALUES('delete', ?1, ?2)")?
                        .execute(params![old.id, old.key])?;
                        db.prepare_cached("UPDATE entries SET search_key=?1 WHERE id=?2")?
                            .execute(params![key, old.id])?;
                        db.prepare_cached(
                            "INSERT INTO name_search(rowid, search_key) VALUES(?1, ?2)",
                        )?
                        .execute(params![old.id, key])?;
                    }
                    if old.root_id != id || old.kind != kind {
                        db.prepare_cached("UPDATE entries SET root_id=?1, kind=?2 WHERE id=?3")?
                            .execute(params![id, kind as i64, old.id])?;
                    }
                } else {
                    insert.insert(id, sample.path, key, kind)?;
                }
            }
            visit(sample)
        },
    )?;
    stale.delete_missing(db, cancel)?;
    db.execute(
        "UPDATE roots SET entry_count=?1 WHERE id=?2 AND entry_count!=?1",
        params![(report.entries - before) as i64, id],
    )?;
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::index::Index;
    use std::fs;

    #[test]
    fn unchanged_refresh_writes_no_wal_and_one_rename_only_changes_its_rows() {
        let fixture = tempfile::tempdir().unwrap();
        let root = fixture.path().join("files");
        fs::create_dir(&root).unwrap();
        for i in 0..200 {
            fs::write(root.join(format!("unchanged-{i:03}.txt")), b"").unwrap();
        }
        let path = fixture.path().join("index.sqlite");
        let cancel = AtomicBool::new(false);
        let mut writer = Index::open(&path).unwrap();
        let reader = Index::open_read_only(&path).unwrap();
        writer
            .rebuild(std::slice::from_ref(&root), &cancel)
            .unwrap();
        writer
            .db
            .execute_batch("PRAGMA wal_checkpoint(TRUNCATE)")
            .unwrap();
        let revision = reader.revision().unwrap();
        let wal = writer.writable_wal.clone().unwrap();
        writer
            .rebuild(std::slice::from_ref(&root), &cancel)
            .unwrap();
        writer.refresh_root(&root, &cancel).unwrap();
        assert_eq!(fs::metadata(wal).unwrap().len(), 0);
        assert_eq!(reader.revision().unwrap(), revision);
        fs::rename(root.join("unchanged-001.txt"), root.join("renamed.txt")).unwrap();
        writer.refresh_root(&root, &cancel).unwrap();
        assert_eq!(reader.search("unchanged-", 250).unwrap().len(), 199);
        assert_eq!(reader.search("renamed", 250).unwrap().len(), 1);
        assert_eq!(reader.stats().unwrap().entries, 200);
    }

    #[test]
    fn adding_or_removing_a_nested_source_preserves_paths_and_root_ownership() {
        let fixture = tempfile::tempdir().unwrap();
        let root = fixture.path().canonicalize().unwrap().join("files");
        let nested = root.join("nested");
        fs::create_dir_all(&nested).unwrap();
        fs::write(nested.join("kept.txt"), b"").unwrap();
        fs::write(root.join("other.txt"), b"").unwrap();
        let mut index = Index::open(&fixture.path().join("index.sqlite")).unwrap();
        let cancel = AtomicBool::new(false);
        for roots in [
            vec![root.clone()],
            vec![root.clone(), nested.clone()],
            vec![root.clone()],
        ] {
            index.rebuild(&roots, &cancel).unwrap();
            assert_eq!(index.roots().unwrap(), roots);
            assert_eq!(index.stats().unwrap().entries, 3);
            assert_eq!(index.search("kept", 8).unwrap().len(), 1);
            assert_eq!(
                index.refresh_root(&root, &cancel).unwrap().entries,
                if roots.len() == 1 { 3 } else { 2 }
            );
        }
    }

    #[test]
    fn a_pinned_reader_keeps_its_snapshot_then_an_idle_connection_allows_wal_reclamation() {
        let fixture = tempfile::tempdir().unwrap();
        let path = fixture.path().join("index.sqlite");
        let writer = Index::open(&path).unwrap();
        let wal = writer.writable_wal.clone().unwrap();
        writer
            .db
            .execute_batch("CREATE TABLE payload(bytes BLOB)")
            .unwrap();
        let reader = Index::open_read_only(&path).unwrap();
        let snapshot = reader.db.unchecked_transaction().unwrap();
        let count = |db: &Connection| {
            db.query_row("SELECT count(*) FROM payload", [], |row| {
                row.get::<_, i64>(0)
            })
            .unwrap()
        };
        assert_eq!(count(&snapshot), 0);
        writer
            .db
            .execute(
                "INSERT INTO payload VALUES(zeroblob(?1))",
                [RETAINED_BYTES * 2],
            )
            .unwrap();
        writer.reclaim_wal();
        assert_eq!(count(&snapshot), 0);
        assert!(fs::metadata(&wal).unwrap().len() > RETAINED_BYTES as u64);
        snapshot.commit().unwrap();
        assert_eq!(count(&reader.db), 1);
        Index::reclaim_idle_wal(&path).unwrap();
        assert_eq!(fs::metadata(wal).unwrap().len(), 0);
        assert_eq!(count(&reader.db), 1);
    }
}
