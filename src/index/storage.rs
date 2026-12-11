use std::io;
use std::path::Path;
use std::sync::Arc;
use std::sync::atomic::{AtomicBool, Ordering};
use std::time::Duration;

use rusqlite::backup::{Backup, StepResult};
use rusqlite::functions::FunctionFlags;
use rusqlite::{Connection, OpenFlags, Transaction};

use super::{
    APPLICATION_ID, Index, IndexError, SCHEMA_VERSION, check_cancel, database_path,
    database_version,
};

pub(super) const PATH_LOOKUP_SCHEMA: &str = "
    CREATE INDEX entries_by_path_key ON entries(findwiz_path_key(path));
    CREATE TRIGGER unique_path_at_insert BEFORE INSERT ON entries
    WHEN EXISTS(
        SELECT 1 FROM entries
        WHERE findwiz_path_key(path)=findwiz_path_key(NEW.path) AND path=NEW.path
    )
    BEGIN SELECT RAISE(ABORT, 'Duplicate indexed path'); END;
    CREATE TRIGGER unique_path_at_update BEFORE UPDATE OF path ON entries
    WHEN EXISTS(
        SELECT 1 FROM entries
        WHERE findwiz_path_key(path)=findwiz_path_key(NEW.path) AND path=NEW.path AND id<>OLD.id
    )
    BEGIN SELECT RAISE(ABORT, 'Duplicate indexed path'); END;
";

pub(super) fn register_path_key(db: &Connection) -> rusqlite::Result<()> {
    db.create_scalar_function(
        "findwiz_path_key",
        1,
        FunctionFlags::SQLITE_UTF8
            | FunctionFlags::SQLITE_DETERMINISTIC
            | FunctionFlags::SQLITE_INNOCUOUS,
        |context| {
            let path = context
                .get_raw(0)
                .as_blob()
                .map_err(|error| rusqlite::Error::UserFunctionError(Box::new(error)))?;
            Ok(path_key(path))
        },
    )
}

// FNV-1a over the stored native path bytes. The encoding and function are
// part of the schema. Every lookup still checks the exact path blob.
fn path_key(path: &[u8]) -> i64 {
    let mut hash = 0xcbf2_9ce4_8422_2325u64;
    for &byte in path {
        hash ^= u64::from(byte);
        hash = hash.wrapping_mul(0x0000_0100_0000_01b3);
    }
    hash as i64
}

pub(super) fn upgrade_v1(tx: Transaction<'_>, database: &Path) -> Result<(), IndexError> {
    let upgrade = || -> rusqlite::Result<()> {
        tx.execute_batch("DROP INDEX entries_by_path;")?;
        tx.execute_batch(PATH_LOOKUP_SCHEMA)?;
        tx.pragma_update(None, "user_version", SCHEMA_VERSION)?;
        tx.commit()
    };
    upgrade().map_err(|error| {
        if error.sqlite_error_code() != Some(rusqlite::ErrorCode::DiskFull) {
            return error.into();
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

impl Index {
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
            .prefix(".findwiz-compact-")
            .tempdir_in(parent)
            .map_err(path_error)?;
        let output = tempfile::NamedTempFile::new_in(&staging)
            .map_err(path_error)?
            .into_temp_path();
        if database_version(&self.db)? == (APPLICATION_ID, 1) {
            let original = staging.path().join("original.sqlite");
            copy_legacy_pages(&self.db, &original, &cancel)?;
            let mut upgraded = Self::open(&original)?;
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
    check_cancel(&cancel)?;
    let interrupted = Arc::clone(&cancel);
    db.progress_handler(16_384, Some(move || interrupted.load(Ordering::Relaxed)))?;
    let result = db.execute("VACUUM INTO CAST(?1 AS TEXT)", [destination]);
    let reset = db.progress_handler(0, None::<fn() -> bool>);
    check_cancel(&cancel)?;
    result?;
    reset?;
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::index::{EntryKind, EntryWriter, SCHEMA, path_bytes, search_key};
    use rusqlite::params;

    fn write_v1(path: &Path, root: &Path, files: usize) {
        let mut db = Connection::open(path).unwrap();
        db.execute_batch(SCHEMA).unwrap();
        db.execute("CREATE UNIQUE INDEX entries_by_path ON entries(path)", [])
            .unwrap();
        db.pragma_update(None, "application_id", APPLICATION_ID)
            .unwrap();
        db.pragma_update(None, "user_version", 1).unwrap();
        let tx = db.transaction().unwrap();
        tx.execute(
            "INSERT INTO roots(path, entry_count) VALUES(?1, ?2)",
            params![path_bytes(root), files as i64],
        )
        .unwrap();
        let id = tx.last_insert_rowid();
        {
            let mut writer = EntryWriter::new(&tx).unwrap();
            for i in 0..files {
                let name = format!("Café – projected amounts {i:04}.csv");
                let path = root.join(format!(
                    "Workspace/January/Multi-year sales reports/Customer files/{i:04}/{name}"
                ));
                writer
                    .insert(id, &path, &search_key(&name), EntryKind::File)
                    .unwrap();
            }
        }
        tx.commit().unwrap();
    }

    #[test]
    fn v1_readers_and_upgraded_writers_use_the_same_paths_and_search_results() {
        let dir = tempfile::tempdir().unwrap();
        let db_path = dir.path().join("old.sqlite");
        let root = dir.path().join("root");
        write_v1(&db_path, &root, 16);
        let reader = Index::open_read_only(&db_path).unwrap();
        let hits = reader.search("café", 50).unwrap();
        assert_eq!(hits.len(), 16);
        assert!(reader.contains_path(&hits[0].path).unwrap());
        assert_eq!(database_version(&reader.db).unwrap(), (APPLICATION_ID, 1));

        let writer = Index::open(&db_path).unwrap();
        assert_eq!(database_version(&writer.db).unwrap(), (APPLICATION_ID, 2));
        assert_eq!(reader.search("café", 50).unwrap(), hits);
        assert!(reader.contains_path(&hits[0].path).unwrap());
        let plan: String = writer
            .db
            .query_row(
                "EXPLAIN QUERY PLAN SELECT id FROM entries
                 WHERE findwiz_path_key(path)=findwiz_path_key(?1) AND path=?1",
                [path_bytes(&hits[0].path)],
                |row| row.get(3),
            )
            .unwrap();
        assert!(plan.contains("entries_by_path_key"), "{plan}");
    }

    #[test]
    fn duplicate_paths_still_fail_when_path_keys_collide() {
        let index = Index::open(Path::new(":memory:")).unwrap();
        index
            .db
            .create_scalar_function(
                "findwiz_path_key",
                1,
                FunctionFlags::SQLITE_UTF8
                    | FunctionFlags::SQLITE_DETERMINISTIC
                    | FunctionFlags::SQLITE_INNOCUOUS,
                |_| Ok(0),
            )
            .unwrap();
        index
            .db
            .execute("INSERT INTO roots(path) VALUES(?1)", [b"root".as_slice()])
            .unwrap();
        for path in [b"one".as_slice(), b"two".as_slice()] {
            index
                .db
                .execute(
                    "INSERT INTO entries(root_id, path, search_key, kind) VALUES(1, ?1, 'name', 0)",
                    [path],
                )
                .unwrap();
        }
        assert!(
            index
                .db
                .execute(
                    "INSERT INTO entries(root_id, path, search_key, kind) VALUES(1, ?1, 'name', 0)",
                    [b"two".as_slice()],
                )
                .is_err()
        );
        assert!(
            index
                .db
                .execute(
                    "UPDATE entries SET path=?1 WHERE path=?2",
                    params![b"one".as_slice(), b"two".as_slice()],
                )
                .is_err()
        );
    }

    #[test]
    fn legacy_copy_can_cancel_after_writing_a_page_batch() {
        let dir = tempfile::tempdir().unwrap();
        let source = dir.path().join("old.sqlite");
        let staging = dir.path().join("staging.sqlite");
        write_v1(&source, &dir.path().join("root"), 512);
        let source = Index::open_read_only(&source).unwrap();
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
    fn compact_copy_reclaims_space_and_keeps_v1_source_unchanged() {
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
        write_v1(&source, &root, 512);
        let mut writer = Connection::open(&source).unwrap();
        writer.pragma_update(None, "journal_mode", "WAL").unwrap();
        writer.pragma_update(None, "wal_autocheckpoint", 0).unwrap();
        let before = std::fs::read(&source).unwrap();
        let wal_entry = root.join("committed-σ-in-WAL.txt");
        let tx = writer.transaction().unwrap();
        EntryWriter::new(&tx)
            .unwrap()
            .insert(1, &wal_entry, "committed-σ-in-wal.txt", EntryKind::File)
            .unwrap();
        tx.execute("UPDATE roots SET entry_count=entry_count+1", [])
            .unwrap();
        tx.commit().unwrap();
        assert_eq!(std::fs::read(&source).unwrap(), before);
        let mut reader = Index::open_read_only(&source).unwrap();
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
        assert_eq!(database_version(&compact.db).unwrap(), (APPLICATION_ID, 2));
        assert_eq!(compact.stats().unwrap(), reader.stats().unwrap());
        assert!(compact.contains_path(&wal_entry).unwrap());
        assert_eq!(compact.search("committed-σ", 1).unwrap()[0].path, wal_entry);
        assert_eq!(
            compact.search("projected amounts 0023", 50).unwrap(),
            reader.search("projected amounts 0023", 50).unwrap()
        );
    }
}
