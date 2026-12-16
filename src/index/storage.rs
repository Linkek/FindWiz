use std::io;
use std::path::Path;
use std::sync::Arc;
use std::sync::atomic::{AtomicBool, Ordering};
use std::time::Duration;

use std::collections::HashMap;
use std::path::PathBuf;

use rusqlite::backup::{Backup, StepResult};
use rusqlite::{Connection, OpenFlags, Transaction, params};

use super::engine::{Edit, Tree};
use super::{
    APPLICATION_ID, EntryKind, Index, IndexError, SCHEMA_VERSION, check_cancel, database_path,
    database_version, native_path, read_path, stored_roots, tree, wal,
};

/// Convert an older index into the compact tree in one transaction. Versions
/// 1 and 2 stored every full path; version 3 stored parent paths and names.
/// All three kept a trigram index. Search results are unchanged and no rescan
/// is needed. A failed upgrade leaves the previous format in place.
pub(super) fn upgrade_legacy(
    tx: Transaction<'_>,
    database: &Path,
    version: i32,
) -> Result<(), IndexError> {
    let upgrade = |tx: &Transaction<'_>| -> Result<(), IndexError> {
        tx.execute_batch(
            "CREATE TABLE segments (
                id INTEGER PRIMARY KEY,
                version INTEGER NOT NULL,
                data BLOB NOT NULL
            );
            CREATE TABLE segment_clock (
                id INTEGER PRIMARY KEY CHECK(id=1),
                value INTEGER NOT NULL,
                instance INTEGER NOT NULL
            );",
        )?;
        super::engine::start_clock(tx)?;
        let mut tree = Tree::default();
        let mut edit = Edit::new(&mut tree);
        let mut folders: HashMap<PathBuf, (u32, i64)> = HashMap::new();
        let mut counts: HashMap<i64, i64> = HashMap::new();
        for (root, path) in stored_roots(tx)? {
            folders.insert(path, (edit.insert_root(root), root));
            counts.insert(root, 0);
        }
        // Rows are read in ID order, which is scan order, so siblings stay
        // together and compress well. The rare entry whose folder comes later
        // waits until that folder exists. Entries whose folder never appears
        // are left for the next reconcile to add.
        let query = if version == 3 {
            "SELECT e.path, e.kind, p.path FROM entries e
             CROSS JOIN path_parents p ON p.id=e.parent_id ORDER BY e.id"
        } else {
            "SELECT path, kind FROM entries ORDER BY id"
        };
        let mut waiting: HashMap<PathBuf, Vec<(PathBuf, EntryKind)>> = HashMap::new();
        let mut statement = tx.prepare(query)?;
        let mut rows = statement.query([])?;
        while let Some(row) = rows.next()? {
            let path = if version == 3 {
                native_path::read_joined(row, 0, 2)?
            } else {
                read_path(row, 0)?
            };
            let kind = match row.get::<_, i64>(1)? {
                0 => EntryKind::File,
                1 => EntryKind::Directory,
                2 => EntryKind::Symlink,
                _ => EntryKind::Other,
            };
            let mut pending = vec![(path, kind)];
            while let Some((path, kind)) = pending.pop() {
                let (Some(parent), Some(name)) = (path.parent(), path.file_name()) else {
                    continue;
                };
                let Some(&(parent_id, root)) = folders.get(parent) else {
                    waiting
                        .entry(parent.to_path_buf())
                        .or_default()
                        .push((path, kind));
                    continue;
                };
                let id = edit.insert(parent_id, &tree::name_bytes(name), kind);
                *counts.entry(root).or_default() += 1;
                if kind == EntryKind::Directory {
                    if let Some(children) = waiting.remove(&path) {
                        pending.extend(children);
                    }
                    folders.insert(path, (id, root));
                }
                edit.maybe_spill(tx)?;
            }
        }
        drop(rows);
        drop(statement);
        edit.flush(tx)?;
        for (root, count) in counts {
            tx.execute(
                "UPDATE roots SET entry_count=?1 WHERE id=?2",
                params![count, root],
            )?;
        }
        tx.execute_batch(
            "DROP TABLE name_search;
             DROP TRIGGER IF EXISTS clean_path_parent;
             DROP TABLE entries;
             DROP TABLE IF EXISTS path_parents;",
        )?;
        tx.pragma_update(None, "user_version", SCHEMA_VERSION)?;
        Ok(())
    };
    upgrade(&tx).and_then(|()| Ok(tx.commit()?)).map_err(|error| {
        let disk_full = matches!(&error, IndexError::Database(error)
            if error.sqlite_error_code() == Some(rusqlite::ErrorCode::DiskFull));
        if !disk_full {
            return error;
        }
        IndexError::DatabasePath {
            path: database.to_owned(),
            source: io::Error::new(
                io::ErrorKind::StorageFull,
                "The index upgrade needs more free space. Free space or choose an index folder on another drive.",
            ),
        }
    })
}

pub(super) fn reclaim_after_upgrade(db: &Connection, database: &Path) {
    // The upgrade has already committed. A reader pinning the WAL or an
    // unavailable temp volume can defer compaction while search stays usable.
    if wal::checkpoint(db)
        && can_vacuum(db, database) == Some(true)
        && db.execute_batch("VACUUM").is_ok()
    {
        wal::checkpoint(db);
    }
}

fn can_vacuum(db: &Connection, database: &Path) -> Option<bool> {
    let metric = |name| {
        db.pragma_query_value(None, name, |row| row.get::<_, i64>(0))
            .ok()
            .and_then(|value| u64::try_from(value).ok())
    };
    let free_pages = metric("freelist_count")?;
    if free_pages == 0 {
        return Some(false);
    }
    // Reserve room for SQLite's temporary database and the transaction's
    // published pages even when both are on the same volume.
    let headroom = metric("page_count")?
        .saturating_mul(metric("page_size")?)
        .saturating_mul(2);
    let index_dir = database.parent()?;
    #[cfg(unix)]
    let temp_dir = std::env::var_os("SQLITE_TMPDIR")
        .filter(|value| !value.is_empty())
        .map_or_else(std::env::temp_dir, std::path::PathBuf::from);
    #[cfg(not(unix))]
    let temp_dir = std::env::temp_dir();
    Some(
        fs2::available_space(index_dir).ok()? >= headroom
            && fs2::available_space(temp_dir).ok()? >= headroom,
    )
}

impl Index {
    /// Open an index of any supported version, older formats included, to
    /// copy it with `compact_into`.
    pub fn open_source(path: &Path) -> Result<Self, IndexError> {
        Self::open_read_only(path)
    }

    /// Reclaim unused pages without changing the configured database path.
    pub(crate) fn compact_in_place(&mut self, cancel: Arc<AtomicBool>) -> Result<(), IndexError> {
        run_vacuum(&mut self.db, cancel, |db| db.execute_batch("VACUUM"))?;
        wal::checkpoint(&self.db);
        Ok(())
    }

    /// Write a compact copy of the current snapshot to a new file.
    ///
    /// Older indexes are upgraded in temporary storage beside the destination.
    /// The source database can be opened read-only and stays unchanged.
    pub fn compact_into(&mut self, path: &Path, cancel: Arc<AtomicBool>) -> Result<(), IndexError> {
        check_cancel(&cancel)?;
        if path == Path::new(":memory:") {
            return Err(IndexError::DatabasePath {
                path: path.to_owned(),
                source: io::Error::new(io::ErrorKind::InvalidInput, "Expected a destination file"),
            });
        }
        let destination = database_path(path)?;
        let path_error = |source| IndexError::DatabasePath {
            path: destination.clone(),
            source,
        };
        match std::fs::symlink_metadata(&destination) {
            Ok(_) => {
                return Err(path_error(io::Error::new(
                    io::ErrorKind::AlreadyExists,
                    "The compacted index destination already exists",
                )));
            }
            Err(error) if error.kind() == io::ErrorKind::NotFound => {}
            Err(error) => return Err(path_error(error)),
        }
        let parent = destination
            .parent()
            .ok_or_else(|| path_error(io::Error::other("Expected a destination folder")))?;
        let staging = tempfile::Builder::new()
            .prefix(".searchwiz-compact-")
            .tempdir_in(parent)
            .map_err(path_error)?;
        let output = tempfile::NamedTempFile::new_in(&staging)
            .map_err(path_error)?
            .into_temp_path();
        if database_version(&self.db)? != (APPLICATION_ID, SCHEMA_VERSION) {
            let original = staging.path().join("original.sqlite");
            copy_legacy_pages(&self.db, &original, &cancel)?;
            let mut upgraded = Self::open_existing(&original)?;
            vacuum_copy(&mut upgraded.db, &output, Arc::clone(&cancel))?;
        } else {
            vacuum_copy(&mut self.db, &output, Arc::clone(&cancel))?;
        }
        let check = Self::open_read_only(&output)?;
        if database_version(&check.db)? != (APPLICATION_ID, SCHEMA_VERSION) {
            return Err(IndexError::UnsupportedDatabase);
        }
        check.stats()?;
        drop(check);
        check_cancel(&cancel)?;
        output
            .persist_noclobber(&destination)
            .map_err(|error| path_error(error.error))?;
        Ok(())
    }
}

fn copy_legacy_pages(db: &Connection, path: &Path, cancel: &AtomicBool) -> Result<(), IndexError> {
    check_cancel(cancel)?;
    let flags = OpenFlags::SQLITE_OPEN_READ_WRITE
        | OpenFlags::SQLITE_OPEN_CREATE
        | OpenFlags::SQLITE_OPEN_NO_MUTEX
        | OpenFlags::SQLITE_OPEN_NOFOLLOW;
    let mut staged = Connection::open_with_flags(path, flags)?;
    // Keep a consistent source snapshot between page batches. For a database
    // in WAL mode, this includes committed pages still in the WAL.
    let snapshot = db.unchecked_transaction()?;
    snapshot.query_row("SELECT 1 FROM sqlite_schema LIMIT 1", [], |_| Ok(()))?;
    let backup = Backup::new(&snapshot, &mut staged)?;
    finish_backup(&backup, cancel)
}

fn finish_backup(backup: &Backup<'_, '_>, cancel: &AtomicBool) -> Result<(), IndexError> {
    let mut busy_attempts = 0;
    loop {
        check_cancel(cancel)?;
        let step = backup.step(4_096)?;
        if step == StepResult::Done {
            return check_cancel(cancel);
        }
        if step == StepResult::More {
            busy_attempts = 0;
            continue;
        }
        busy_attempts += 1;
        if busy_attempts == 20 {
            let code = if step == StepResult::Locked {
                rusqlite::ffi::SQLITE_LOCKED
            } else {
                rusqlite::ffi::SQLITE_BUSY
            };
            return Err(rusqlite::Error::SqliteFailure(
                rusqlite::ffi::Error::new(code),
                Some("The source index is busy. Try moving the index again.".into()),
            )
            .into());
        }
        std::thread::sleep(Duration::from_millis(25));
    }
}

fn vacuum_copy(
    db: &mut Connection,
    path: &Path,
    cancel: Arc<AtomicBool>,
) -> Result<(), IndexError> {
    #[cfg(unix)]
    let destination = {
        use std::os::unix::ffi::OsStrExt;
        path.as_os_str().as_bytes()
    };
    #[cfg(not(unix))]
    let destination = path.to_str().ok_or_else(|| IndexError::DatabasePath {
        path: path.to_owned(),
        source: io::Error::new(
            io::ErrorKind::InvalidInput,
            "Expected a Unicode database path",
        ),
    })?;
    run_vacuum(db, cancel, |db| {
        db.execute("VACUUM INTO CAST(?1 AS TEXT)", [destination])?;
        Ok(())
    })
}

fn run_vacuum(
    db: &mut Connection,
    cancel: Arc<AtomicBool>,
    vacuum: impl FnOnce(&Connection) -> rusqlite::Result<()>,
) -> Result<(), IndexError> {
    check_cancel(&cancel)?;
    let interrupted = Arc::clone(&cancel);
    db.progress_handler(16_384, Some(move || interrupted.load(Ordering::Relaxed)))?;
    let result = vacuum(db);
    let reset = db.progress_handler(0, None::<fn() -> bool>);
    check_cancel(&cancel)?;
    result?;
    reset?;
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::index::{path_bytes, search_key};
    use std::sync::atomic::Ordering;

    const LEGACY_SCHEMA: &str = "
        CREATE TABLE roots (
            id INTEGER PRIMARY KEY,
            path BLOB NOT NULL UNIQUE,
            entry_count INTEGER NOT NULL DEFAULT 0
        );
        CREATE TABLE entries (
            id INTEGER PRIMARY KEY,
            root_id INTEGER NOT NULL REFERENCES roots(id) ON DELETE CASCADE,
            path BLOB NOT NULL,
            search_key TEXT NOT NULL,
            kind INTEGER NOT NULL
        );
        CREATE INDEX entries_by_root ON entries(root_id);
        CREATE INDEX entries_by_name ON entries(search_key);
        CREATE UNIQUE INDEX entries_by_path ON entries(path);
        CREATE VIRTUAL TABLE name_search USING fts5(
            search_key, content='entries', content_rowid='id', tokenize='trigram case_sensitive 1'
        );
    ";

    /// Version 3 (SearchWiz 0.3) stored parent paths once and names per entry.
    const V3_SCHEMA: &str = "
        CREATE TABLE roots (
            id INTEGER PRIMARY KEY,
            path BLOB NOT NULL UNIQUE,
            entry_count INTEGER NOT NULL DEFAULT 0
        );
        CREATE TABLE path_parents (
            id INTEGER PRIMARY KEY,
            path BLOB NOT NULL UNIQUE
        );
        CREATE TABLE entries (
            id INTEGER PRIMARY KEY,
            root_id INTEGER NOT NULL REFERENCES roots(id) ON DELETE CASCADE,
            parent_id INTEGER NOT NULL REFERENCES path_parents(id),
            path BLOB NOT NULL,
            search_key TEXT NOT NULL,
            kind INTEGER NOT NULL,
            UNIQUE(parent_id, path)
        );
        CREATE INDEX entries_by_root ON entries(root_id);
        CREATE INDEX entries_by_name ON entries(search_key);
        CREATE VIRTUAL TABLE name_search USING fts5(
            search_key, content='entries', content_rowid='id', tokenize='trigram case_sensitive 1',
            detail=none, columnsize=0
        );
        CREATE TRIGGER clean_path_parent AFTER DELETE ON entries
        WHEN NOT EXISTS(SELECT 1 FROM entries WHERE parent_id=OLD.parent_id)
        BEGIN DELETE FROM path_parents WHERE id=OLD.parent_id; END;
    ";

    fn is_v3(db: &Connection) -> bool {
        database_version(db).unwrap().1 == 3
    }

    fn insert_legacy(db: &Connection, path: &Path, kind: EntryKind) {
        let name = path.file_name().unwrap().to_string_lossy();
        if is_v3(db) {
            let full = path_bytes(path);
            let (parent, leaf) = native_path::split(&full).unwrap();
            db.execute(
                "INSERT OR IGNORE INTO path_parents(path) VALUES(?1)",
                [parent],
            )
            .unwrap();
            db.execute(
                "INSERT INTO entries(root_id, parent_id, path, search_key, kind)
                 SELECT 1, id, ?2, ?3, ?4 FROM path_parents WHERE path=?1",
                params![parent, leaf, search_key(&name), kind as i64],
            )
            .unwrap();
        } else {
            db.execute(
                "INSERT INTO entries(root_id, path, search_key, kind) VALUES(1, ?1, ?2, ?3)",
                params![path_bytes(path), search_key(&name), kind as i64],
            )
            .unwrap();
        }
        db.execute(
            "INSERT INTO name_search(rowid, search_key) VALUES(last_insert_rowid(), ?1)",
            [search_key(&name)],
        )
        .unwrap();
    }

    /// A version 1 or 2 index with `files` CSV files in nested folders.
    fn write_legacy(path: &Path, root: &Path, files: usize, version: i32) {
        let mut db = Connection::open(path).unwrap();
        db.execute_batch(if version == 3 {
            V3_SCHEMA
        } else {
            LEGACY_SCHEMA
        })
        .unwrap();
        db.pragma_update(None, "application_id", APPLICATION_ID)
            .unwrap();
        db.pragma_update(None, "user_version", version).unwrap();
        let tx = db.transaction().unwrap();
        tx.execute(
            "INSERT INTO roots(id, path, entry_count) VALUES(1, ?1, 0)",
            [path_bytes(root)],
        )
        .unwrap();
        let mut folder = root.to_path_buf();
        let mut count = 0;
        for part in [
            "Workspace",
            "January",
            "Multi-year sales reports",
            "Customer files",
        ] {
            folder.push(part);
            insert_legacy(&tx, &folder, EntryKind::Directory);
            count += 1;
        }
        for i in 0..files {
            let sub = folder.join(format!("{i:04}"));
            insert_legacy(&tx, &sub, EntryKind::Directory);
            let name = format!("Café – projected amounts {i:04}.csv");
            insert_legacy(&tx, &sub.join(name), EntryKind::File);
            count += 2;
        }
        tx.execute("UPDATE roots SET entry_count=?1", [count])
            .unwrap();
        tx.commit().unwrap();
    }

    #[test]
    fn legacy_indexes_convert_in_place_with_the_same_results() {
        for version in [1, 2, 3] {
            let dir = tempfile::tempdir().unwrap();
            let db_path = dir.path().join("old.sqlite");
            let root = dir.path().join("root");
            write_legacy(&db_path, &root, 64, version);
            let before = std::fs::metadata(&db_path).unwrap().len();
            let early = Index::open_read_only(&db_path).unwrap();
            assert!(early.needs_upgrade().unwrap());
            assert_eq!(early.stats().unwrap().entries, 4 + 2 * 64);
            assert!(matches!(
                early.search("café", 10),
                Err(IndexError::NeedsUpgrade)
            ));
            let writer = Index::open(&db_path).unwrap();
            // A reader opened before the conversion searches the new format.
            assert!(!early.needs_upgrade().unwrap());
            assert_eq!(early.search("café", 100).unwrap().len(), 64);
            assert_eq!(
                database_version(&writer.db).unwrap(),
                (APPLICATION_ID, SCHEMA_VERSION)
            );
            let reader = Index::open_read_only(&db_path).unwrap();
            assert_eq!(reader.stats().unwrap().entries, 4 + 2 * 64);
            let hits = reader.search("café", 100).unwrap();
            assert_eq!(hits.len(), 64);
            assert!(hits[0].path.starts_with(&root));
            assert!(
                hits[0]
                    .path
                    .ends_with("0000/Café – projected amounts 0000.csv")
            );
            assert!(reader.contains_path(&hits[0].path).unwrap());
            assert_eq!(
                reader.search("Multi-year", 10).unwrap()[0].kind,
                EntryKind::Directory
            );
            drop((writer, reader));
            assert!(std::fs::metadata(&db_path).unwrap().len() < before);
        }
    }

    #[test]
    fn upgraded_index_compacts_in_place_and_keeps_results() {
        let dir = tempfile::tempdir().unwrap();
        let db_path = dir.path().join("index.sqlite");
        let root = dir.path().join("root");
        write_legacy(&db_path, &root, 256, 3);
        let mut writer = Index::open_existing(&db_path).unwrap();
        let reader = Index::open_read_only(&db_path).unwrap();
        let hits = reader.search("projected", 300).unwrap();
        assert_eq!(hits.len(), 256);
        writer
            .compact_in_place(Arc::new(AtomicBool::new(false)))
            .unwrap();
        assert_eq!(reader.search("projected", 300).unwrap(), hits);
        assert!(matches!(
            writer.compact_in_place(Arc::new(AtomicBool::new(true))),
            Err(IndexError::Cancelled)
        ));
    }

    #[test]
    fn legacy_copy_can_cancel_after_writing_a_page_batch() {
        let dir = tempfile::tempdir().unwrap();
        let source = dir.path().join("old.sqlite");
        let staging = dir.path().join("staging.sqlite");
        write_legacy(&source, &dir.path().join("root"), 512, 2);
        let source = Index::open_source(&source).unwrap();
        let mut staged = Connection::open(staging).unwrap();
        let backup = Backup::new(&source.db, &mut staged).unwrap();
        assert_eq!(backup.step(1).unwrap(), StepResult::More);
        assert!(backup.progress().remaining < backup.progress().pagecount);
        assert!(matches!(
            finish_backup(&backup, &AtomicBool::new(true)),
            Err(IndexError::Cancelled)
        ));
        drop(backup);
        assert_eq!(database_version(&staged).unwrap(), (0, 0));
    }

    #[test]
    fn compact_copy_converts_a_legacy_source_and_keeps_it_unchanged() {
        let dir = tempfile::tempdir().unwrap();
        let source = dir.path().join("old.sqlite");
        #[cfg(target_os = "linux")]
        let output = {
            use std::os::unix::ffi::OsStringExt;
            let folder = dir
                .path()
                .join(std::ffi::OsString::from_vec(b"raw-name-\xff".to_vec()));
            std::fs::create_dir(&folder).unwrap();
            folder.join("compact.sqlite")
        };
        #[cfg(not(target_os = "linux"))]
        let output = {
            let folder = dir.path().join("Café — index");
            std::fs::create_dir(&folder).unwrap();
            folder.join("compact.sqlite")
        };
        let cancelled = dir.path().join("cancelled.sqlite");
        let root = dir.path().join("root");
        write_legacy(&source, &root, 512, 2);
        let mut writer = Connection::open(&source).unwrap();
        writer.pragma_update(None, "journal_mode", "WAL").unwrap();
        writer.pragma_update(None, "wal_autocheckpoint", 0).unwrap();
        let before = std::fs::read(&source).unwrap();
        let wal_entry = root.join("committed-σ-in-WAL.txt");
        let tx = writer.transaction().unwrap();
        insert_legacy(&tx, &wal_entry, EntryKind::File);
        tx.execute("UPDATE roots SET entry_count=entry_count+1", [])
            .unwrap();
        tx.commit().unwrap();
        assert_eq!(std::fs::read(&source).unwrap(), before);
        let mut reader = Index::open_source(&source).unwrap();
        let cancel = Arc::new(AtomicBool::new(true));
        assert!(matches!(
            reader.compact_into(&cancelled, Arc::clone(&cancel)),
            Err(IndexError::Cancelled)
        ));
        assert!(!cancelled.exists());

        cancel.store(false, Ordering::Relaxed);
        reader.compact_into(&output, Arc::clone(&cancel)).unwrap();
        assert!(reader.compact_into(&output, cancel).is_err());
        assert_eq!(std::fs::read(&source).unwrap(), before);
        assert!(std::fs::metadata(&output).unwrap().len() < before.len() as u64);
        let compact = Index::open_read_only(&output).unwrap();
        assert_eq!(
            database_version(&compact.db).unwrap(),
            (APPLICATION_ID, SCHEMA_VERSION)
        );
        assert_eq!(compact.stats().unwrap(), reader.stats().unwrap());
        assert!(compact.contains_path(&wal_entry).unwrap());
        assert_eq!(compact.search("committed-σ", 1).unwrap()[0].path, wal_entry);
        assert_eq!(
            compact.search("projected amounts 0023", 50).unwrap().len(),
            1
        );
    }
}
