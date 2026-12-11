//! Local filename index. The first scan publishes batches; subsequent rebuilds
//! keep the last complete snapshot available. File contents are never opened.

pub(crate) mod boundary;
mod live;
mod storage;
mod wal;
#[cfg(windows)]
mod windows_dirs;
use boundary::Mounts;
pub use live::IndexProgress;

use std::collections::HashSet;
use std::error::Error;
use std::ffi::{OsStr, OsString};
use std::fmt;
use std::fs;
use std::io;
use std::path::{Component, Path, PathBuf};
use std::sync::atomic::{AtomicBool, Ordering};
use std::time::{Duration, Instant};

use cap_fs_ext::{DirExt, MetadataExt};
use cap_std::ambient_authority;
use cap_std::fs::{Dir, Metadata};
use caseless::Caseless;
use rusqlite::{
    Connection, OpenFlags, OptionalExtension, Row, Statement, TransactionBehavior, params,
};
use serde::{Deserialize, Serialize};
use unicode_normalization::UnicodeNormalization;
#[cfg(windows)]
use windows_dirs::read_entries;

const APPLICATION_ID: i32 = 0x4649_4e44;
const SCHEMA_VERSION: i32 = 2;
const SEARCH_BATCH: i64 = 8192;
const MAX_ISSUES: usize = 32;
const MAX_DEPTH: usize = 128;

const SCHEMA: &str = "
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
    CREATE VIRTUAL TABLE name_search USING fts5(
        search_key, content='entries', content_rowid='id', tokenize='trigram case_sensitive 1'
    );
";

#[derive(Debug)]
pub enum IndexError {
    Database(rusqlite::Error),
    DatabasePath { path: PathBuf, source: io::Error },
    UnsupportedDatabase,
    Root { path: PathBuf, source: io::Error },
    UnknownRoot(PathBuf),
    IncompleteIndex,
    Superseded,
    Cancelled,
    TimedOut,
}

impl fmt::Display for IndexError {
    fn fmt(&self, out: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::Database(error) => write!(out, "Search database: {error}"),
            Self::DatabasePath { path, source } => {
                write!(
                    out,
                    "Unable to open search database {}: {source}",
                    path.display()
                )
            }
            Self::UnsupportedDatabase => {
                write!(out, "This database is not a supported FindWiz index")
            }
            Self::Root { path, source } => {
                write!(out, "Unable to index {}: {source}", path.display())
            }
            Self::UnknownRoot(path) => write!(out, "No indexed folder at {}", path.display()),
            Self::IncompleteIndex => write!(out, "The initial indexing pass is incomplete"),
            Self::Superseded => write!(out, "A newer indexing pass replaced this scan"),
            Self::Cancelled => write!(out, "Cancelled"),
            Self::TimedOut => write!(out, "The search exceeded its time limit"),
        }
    }
}

impl Error for IndexError {
    fn source(&self) -> Option<&(dyn Error + 'static)> {
        match self {
            Self::Database(error) => Some(error),
            Self::DatabasePath { source, .. } => Some(source),
            Self::Root { source, .. } => Some(source),
            _ => None,
        }
    }
}

impl From<rusqlite::Error> for IndexError {
    fn from(error: rusqlite::Error) -> Self {
        Self::Database(error)
    }
}

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
#[repr(i64)]
pub enum EntryKind {
    File = 0,
    Directory = 1,
    Symlink = 2,
    Other = 3,
}

#[derive(Clone, Debug, Eq, PartialEq)]
pub struct SearchHit {
    pub path: PathBuf,
    pub kind: EntryKind,
}

#[derive(Clone, Copy, Debug, Default, Eq, PartialEq)]
pub struct IndexStats {
    pub roots: usize,
    pub entries: u64,
}

/// A successfully committed scan. Errors within roots are summarized here;
/// if a root itself cannot be read, the previous snapshot is retained.
#[derive(Clone, Debug, Default, Deserialize, Eq, PartialEq, Serialize)]
pub struct RebuildReport {
    pub roots: usize,
    pub entries: u64,
    pub skipped: u64,
    pub issues: Vec<String>,
}

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub enum FileChanges {
    Applied { changed: u64 },
    RebuildRequired,
}

impl RebuildReport {
    pub(crate) fn issue(&mut self, path: &Path, error: impl fmt::Display) {
        self.skipped += 1;
        if self.issues.len() < MAX_ISSUES {
            self.issues.push(format!("{} — {error}", path.display()));
        }
    }
}

pub struct Index {
    db: Connection,
    excluded: Vec<ExcludedDirectory>,
    writable_wal: Option<PathBuf>,
}

impl Index {
    fn reclaim_wal(&self) {
        if let Some(path) = &self.writable_wal {
            wal::reclaim(&self.db, path);
        }
    }

    /// Retry after a search pinned the WAL at the last commit. Opening an
    /// existing database for this purpose must never create or migrate it.
    pub(crate) fn reclaim_idle_wal(path: &Path) -> Result<(), IndexError> {
        let wal = wal::path(path);
        if !wal::oversized(&wal) {
            return Ok(());
        }
        let flags = OpenFlags::SQLITE_OPEN_READ_WRITE
            | OpenFlags::SQLITE_OPEN_NO_MUTEX
            | OpenFlags::SQLITE_OPEN_NOFOLLOW;
        let db = Connection::open_with_flags(database_path(path)?, flags)?;
        db.busy_timeout(Duration::ZERO)?;
        if matches!(database_version(&db)?, (APPLICATION_ID, 1 | SCHEMA_VERSION)) {
            wal::reclaim(&db, &wal);
        }
        Ok(())
    }

    /// Open a local database. Use separate connections for concurrent readers.
    pub fn open(path: &Path) -> Result<Self, IndexError> {
        let flags = OpenFlags::SQLITE_OPEN_READ_WRITE
            | OpenFlags::SQLITE_OPEN_CREATE
            | OpenFlags::SQLITE_OPEN_NO_MUTEX
            | OpenFlags::SQLITE_OPEN_NOFOLLOW;
        let database = database_path(path)?;
        let mut db = Connection::open_with_flags(&database, flags)?;
        db.busy_timeout(wal::WRITER_TIMEOUT)?;
        storage::register_path_key(&db)?;
        db.pragma_update(None, "foreign_keys", true)?;
        db.pragma_update(None, "trusted_schema", false)?;
        let version = database_version(&db)?;
        let writable_wal = (database != Path::new(":memory:")).then(|| wal::path(&database));
        db.pragma_update(None, "journal_size_limit", wal::RETAINED_BYTES)?;
        if matches!(version, (APPLICATION_ID, 1 | SCHEMA_VERSION))
            && let Some(path) = &writable_wal
        {
            wal::reclaim(&db, path);
        }
        if matches!(version, (0, 0) | (APPLICATION_ID, 1)) {
            if version == (APPLICATION_ID, 1) {
                // The new index sorts only fixed-width fingerprints and row IDs.
                // Keep that sort off the system disk when the index lives elsewhere.
                db.pragma_update(None, "temp_store", "MEMORY")?;
            }
            let tx = db.transaction_with_behavior(TransactionBehavior::Immediate)?;
            let (application_id, version) = database_version(&tx)?;
            if (application_id, version) == (0, 0) {
                let occupied: bool = tx.query_row(
                    "SELECT EXISTS(SELECT 1 FROM sqlite_schema WHERE name NOT GLOB 'sqlite_*')",
                    [],
                    |row| row.get(0),
                )?;
                if occupied {
                    return Err(IndexError::UnsupportedDatabase);
                }
                tx.execute_batch(SCHEMA)?;
                tx.execute_batch(storage::PATH_LOOKUP_SCHEMA)?;
                tx.pragma_update(None, "application_id", APPLICATION_ID)?;
                tx.pragma_update(None, "user_version", SCHEMA_VERSION)?;
            } else if (application_id, version) == (APPLICATION_ID, 1) {
                tx.execute_batch("DROP INDEX entries_by_path;")?;
                tx.execute_batch(storage::PATH_LOOKUP_SCHEMA)?;
                tx.pragma_update(None, "user_version", SCHEMA_VERSION)?;
            }
            tx.commit()?;
        }
        if database_version(&db)? != (APPLICATION_ID, SCHEMA_VERSION) {
            return Err(IndexError::UnsupportedDatabase);
        }
        let mode: String = db.pragma_query_value(None, "journal_mode", |row| row.get(0))?;
        if mode != "wal" && mode != "memory" {
            db.pragma_update(None, "journal_mode", "WAL")?;
        }
        db.execute_batch(live::SCAN_STATE_SCHEMA)?;
        if version == (APPLICATION_ID, 1)
            && let Some(path) = &writable_wal
        {
            wal::reclaim(&db, path);
        }
        Ok(Self {
            db,
            excluded: Vec::new(),
            writable_wal,
        })
    }

    /// Open an existing index without initializing or writing its schema.
    pub fn open_read_only(path: &Path) -> Result<Self, IndexError> {
        let flags = OpenFlags::SQLITE_OPEN_READ_ONLY
            | OpenFlags::SQLITE_OPEN_NO_MUTEX
            | OpenFlags::SQLITE_OPEN_NOFOLLOW;
        let db = Connection::open_with_flags(database_path(path)?, flags)?;
        db.busy_timeout(Duration::from_millis(15))?;
        storage::register_path_key(&db)?;
        db.pragma_update(None, "trusted_schema", false)?;
        if !matches!(database_version(&db)?, (APPLICATION_ID, 1 | SCHEMA_VERSION)) {
            return Err(IndexError::UnsupportedDatabase);
        }
        Ok(Self {
            db,
            excluded: Vec::new(),
            writable_wal: None,
        })
    }

    /// Omit this directory alongside previous exclusions from subsequent updates.
    pub fn exclude_directory(&mut self, path: &Path) -> Result<(), IndexError> {
        let path = absolute_path(path)?;
        let resolved = fs::canonicalize(&path).map_err(|source| IndexError::Root {
            path: path.clone(),
            source,
        })?;
        let id = root_id(&resolved)?;
        self.excluded.push(ExcludedDirectory {
            path,
            physical: resolved,
            id,
        });
        Ok(())
    }

    pub fn roots(&self) -> Result<Vec<PathBuf>, IndexError> {
        let mut statement = self
            .db
            .prepare_cached("SELECT path FROM roots ORDER BY id")?;
        let paths = statement.query_map([], |row| read_path(row, 0))?;
        Ok(paths.collect::<rusqlite::Result<_>>()?)
    }

    pub fn stats(&self) -> Result<IndexStats, IndexError> {
        Ok(self.db.query_row(
            "SELECT count(*), coalesce(sum(entry_count), 0) FROM roots",
            [],
            |row| {
                let roots = row.get::<_, i64>(0)?;
                let entries = row.get::<_, i64>(1)?;
                Ok(IndexStats {
                    roots: usize::try_from(roots)
                        .map_err(|_| rusqlite::Error::IntegralValueOutOfRange(0, roots))?,
                    entries: u64::try_from(entries)
                        .map_err(|_| rusqlite::Error::IntegralValueOutOfRange(1, entries))?,
                })
            },
        )?)
    }

    /// Compare successive values from the same reader to detect commits by other connections.
    pub fn revision(&self) -> Result<i64, IndexError> {
        Ok(self
            .db
            .pragma_query_value(None, "data_version", |row| row.get(0))?)
    }

    /// Check exact membership of a stored native path in the current snapshot.
    pub fn contains_path(&self, path: &Path) -> Result<bool, IndexError> {
        Ok(self
            .db
            .prepare_cached(
                "SELECT EXISTS(SELECT 1 FROM entries
                 WHERE findwiz_path_key(path)=findwiz_path_key(?1) AND path=?1)",
            )?
            .query_row([path_bytes(path)], |row| row.get(0))?)
    }

    /// Publish an initial index in batches, or replace a complete index atomically.
    pub fn rebuild(
        &mut self,
        roots: &[PathBuf],
        cancel: &AtomicBool,
    ) -> Result<RebuildReport, IndexError> {
        self.rebuild_live(roots, cancel, |_| {})
    }

    /// Replace all roots atomically and report the cumulative entry count periodically.
    pub fn rebuild_with_progress(
        &mut self,
        roots: &[PathBuf],
        cancel: &AtomicBool,
        mut progress: impl FnMut(u64),
    ) -> Result<RebuildReport, IndexError> {
        check_cancel(cancel)?;
        let (roots, mut configured) = normalized_roots(roots, cancel)?;
        configured.ignore(&self.excluded);
        let tx = self
            .db
            .transaction_with_behavior(TransactionBehavior::Immediate)?;
        let report = rebuild_snapshot(&tx, &roots, &configured, cancel, &mut |sample| {
            if sample.entry.is_some() && sample.report.entries.is_multiple_of(1024) {
                progress(sample.report.entries);
            }
            Ok(())
        })?;
        live::complete_scan(&tx)?;
        check_cancel(cancel)?;
        tx.commit()?;
        self.reclaim_wal();
        progress(report.entries);
        Ok(report)
    }

    /// Replace the entries from one configured root and keep all other roots.
    pub fn refresh_root(
        &mut self,
        root: &Path,
        cancel: &AtomicBool,
    ) -> Result<RebuildReport, IndexError> {
        check_cancel(cancel)?;
        let root = normalize_root(root)?;
        let tx = self
            .db
            .transaction_with_behavior(TransactionBehavior::Immediate)?;
        live::require_complete(&tx)?;
        let id = tx
            .query_row(
                "SELECT id FROM roots WHERE path=?1",
                [path_bytes(&root)],
                |row| row.get::<_, i64>(0),
            )
            .optional()?
            .ok_or_else(|| IndexError::UnknownRoot(root.clone()))?;
        let paths = stored_roots(&tx)?;
        let mut configured = ConfiguredRoots::new();
        for (_, path) in paths {
            if let Ok(id) = root_id(&path) {
                configured.directories.insert(id);
            }
            configured.paths.insert(path);
        }
        configured.ignore(&self.excluded);
        let mut report = RebuildReport {
            roots: 1,
            ..Default::default()
        };
        let mut directories = 0;
        wal::reconcile_root(
            &tx,
            (id, &root),
            &configured,
            cancel,
            &mut report,
            &mut directories,
            &mut |_| Ok(()),
        )?;
        check_cancel(cancel)?;
        tx.commit()?;
        self.reclaim_wal();
        Ok(report)
    }

    /// Apply a batch of file notifications against the current filesystem state.
    /// Include both endpoints of a rename. Directory events leave this transaction
    /// untouched and should trigger reconciliation of the affected root.
    pub fn apply_file_changes(
        &mut self,
        paths: &[PathBuf],
        cancel: &AtomicBool,
    ) -> Result<FileChanges, IndexError> {
        check_cancel(cancel)?;
        if paths.is_empty() {
            return Ok(FileChanges::Applied { changed: 0 });
        }
        let tx = self
            .db
            .transaction_with_behavior(TransactionBehavior::Immediate)?;
        live::require_complete(&tx)?;
        let mut roots = stored_roots(&tx)?;
        roots.sort_unstable_by_key(|(_, path)| std::cmp::Reverse(path.as_os_str().len()));
        let mounts = Mounts::read();
        let mut seen = HashSet::new();
        let mut changed = 0;
        {
            let mut writer = EntryWriter::new(&tx)?;
            for path in paths {
                check_cancel(cancel)?;
                let path = absolute_path(path)?;
                if self
                    .excluded
                    .iter()
                    .any(|excluded| excluded.contains(&path))
                    || !seen.insert(path.clone())
                {
                    continue;
                }
                let old = existing_entry(&tx, &path)?;
                let Some((root_id, root)) = roots.iter().find(|(_, root)| path.starts_with(root))
                else {
                    // A notifier can use a different spelling of a root or
                    // report a change to an ancestor. Let the caller reconcile
                    // instead of silently losing an in-scope change.
                    return Ok(FileChanges::RebuildRequired);
                };
                if mounts.crosses_mount(root, &path) {
                    if old.is_some() {
                        return Ok(FileChanges::RebuildRequired);
                    }
                    continue;
                }
                if path == *root
                    || old
                        .as_ref()
                        .is_some_and(|entry| entry.kind == EntryKind::Directory)
                {
                    return Ok(FileChanges::RebuildRequired);
                }
                let Some(name) = path.file_name() else {
                    return Ok(FileChanges::RebuildRequired);
                };
                let parent = path.parent().unwrap();
                let parent = open_scoped_parent(root, parent);
                let kind = match parent.and_then(|parent| {
                    parent
                        .map(|parent| parent.symlink_metadata(name))
                        .transpose()
                }) {
                    Ok(Some(metadata)) => Some(metadata_kind(&metadata)),
                    Ok(None) if old.is_none() => continue,
                    Ok(None) => return Ok(FileChanges::RebuildRequired),
                    Err(error)
                        if error.kind() == io::ErrorKind::NotFound
                            && root_id_if_accessible(root) =>
                    {
                        None
                    }
                    Err(_) => return Ok(FileChanges::RebuildRequired),
                };
                if kind == Some(EntryKind::Directory) {
                    return Ok(FileChanges::RebuildRequired);
                }
                if kind == old.as_ref().map(|entry| entry.kind) {
                    continue;
                }
                let key = search_key(&name.to_string_lossy());
                #[cfg(windows)]
                if old.is_none() && kind.is_some() && has_case_alias(&tx, &path, &key)? {
                    return Ok(FileChanges::RebuildRequired);
                }
                if let Some(old) = old {
                    tx.execute(
                        "INSERT INTO name_search(name_search, rowid, search_key) VALUES('delete', ?1, ?2)",
                        params![old.id, old.key],
                    )?;
                    tx.execute("DELETE FROM entries WHERE id=?1", [old.id])?;
                    tx.execute(
                        "UPDATE roots SET entry_count=entry_count-1 WHERE id=?1",
                        [old.root_id],
                    )?;
                }
                if let Some(kind) = kind {
                    writer.insert(*root_id, &path, &key, kind)?;
                    tx.execute(
                        "UPDATE roots SET entry_count=entry_count+1 WHERE id=?1",
                        [root_id],
                    )?;
                }
                changed += 1;
            }
        }
        check_cancel(cancel)?;
        tx.commit()?;
        self.reclaim_wal();
        Ok(FileChanges::Applied { changed })
    }

    pub fn search(&self, query: &str, limit: usize) -> Result<Vec<SearchHit>, IndexError> {
        self.search_cancellable(query, limit, &AtomicBool::new(false))
    }

    /// Bound SQLite work as well as result decoding. Intended for search clients
    /// that must return promptly even when a query has no matches.
    pub fn search_with_deadline(
        &mut self,
        query: &str,
        limit: usize,
        deadline: Instant,
    ) -> Result<Vec<SearchHit>, IndexError> {
        if Instant::now() >= deadline {
            return Err(IndexError::TimedOut);
        }
        self.db
            .progress_handler(2000, Some(move || Instant::now() >= deadline))?;
        let result = self.search(query, limit);
        self.db.progress_handler(0, None::<fn() -> bool>)?;
        if Instant::now() >= deadline {
            return Err(IndexError::TimedOut);
        }
        result
    }

    /// Literal Unicode caseless substring search. Exact names come first, then
    /// names beginning with the query, then the remaining matches.
    pub fn search_cancellable(
        &self,
        query: &str,
        limit: usize,
        cancel: &AtomicBool,
    ) -> Result<Vec<SearchHit>, IndexError> {
        check_cancel(cancel)?;
        if query.is_empty() || limit == 0 || query.contains('\0') {
            return Ok(Vec::new());
        }
        let needle = search_key(query);
        let upper = prefix_end(&needle);
        let mut hits = Vec::with_capacity(limit.min(128));

        // All phases read the same snapshot, including when a rebuild commits
        // between two statements on a separate connection.
        let read = self.db.unchecked_transaction()?;
        let mut prefix = read.prepare_cached(
            "SELECT path, kind FROM entries WHERE search_key>=?1 AND search_key<?2
             ORDER BY search_key, id LIMIT ?3",
        )?;
        if let Some(upper) = upper.as_deref() {
            let mut rows = prefix.query(params![needle, upper, db_limit(limit)])?;
            while let Some(row) = rows.next()? {
                check_cancel(cancel)?;
                hits.push(read_hit(row, 0)?);
            }
        } else {
            let mut highest = read.prepare_cached(
                "SELECT path, kind FROM entries WHERE search_key>=?1 ORDER BY search_key, id LIMIT ?2",
            )?;
            let mut rows = highest.query(params![needle, db_limit(limit)])?;
            while let Some(row) = rows.next()? {
                check_cancel(cancel)?;
                hits.push(read_hit(row, 0)?);
            }
        }

        if hits.len() < limit {
            if needle.chars().take(3).count() == 3 {
                let literal = format!("\"{}\"", needle.replace('"', "\"\""));
                let mut substring = read.prepare_cached(
                    "SELECT e.path, e.kind FROM name_search AS f CROSS JOIN entries AS e ON e.id=f.rowid
                     WHERE f.search_key MATCH ?1 AND instr(e.search_key, ?2)>1 LIMIT ?3",
                )?;
                let mut rows =
                    substring.query(params![literal, needle, db_limit(limit - hits.len())])?;
                while let Some(row) = rows.next()? {
                    check_cancel(cancel)?;
                    hits.push(read_hit(row, 0)?);
                }
            } else {
                search_short(&read, &needle, limit, cancel, &mut hits)?;
            }
        }

        check_cancel(cancel)?;
        drop(prefix);
        read.commit()?;
        Ok(hits)
    }
}

fn search_short(
    db: &Connection,
    needle: &str,
    limit: usize,
    cancel: &AtomicBool,
    hits: &mut Vec<SearchHit>,
) -> Result<(), IndexError> {
    let order_key = |row: &Row<'_>| Ok((row.get::<_, String>(0)?, row.get::<_, i64>(1)?));
    let last = db
        .prepare_cached(
            "SELECT search_key, id FROM entries ORDER BY search_key DESC, id DESC LIMIT 1",
        )?
        .query_row([], order_key)
        .optional()?;
    let Some(last) = last else { return Ok(()) };
    let mut boundary = db.prepare_cached(
        "SELECT search_key, id FROM entries WHERE (search_key, id)>(?1, ?2)
         ORDER BY search_key, id LIMIT 1 OFFSET ?3",
    )?;
    // Both the window bound and the substring test use the covering name
    // index. Only actual hits need a lookup of the native path in entries.
    let mut batch = db.prepare_cached(
        "WITH hits AS MATERIALIZED (
            SELECT id FROM entries WHERE (search_key, id)>(?1, ?2)
              AND (search_key, id)<=(?3, ?4) AND instr(search_key, ?5)>1
            ORDER BY search_key, id LIMIT ?6
         )
         SELECT e.path, e.kind FROM hits CROSS JOIN entries e ON e.id=hits.id",
    )?;
    let mut after = (String::new(), 0);
    while hits.len() < limit {
        check_cancel(cancel)?;
        let next = boundary
            .query_row(params![after.0, after.1, SEARCH_BATCH - 1], order_key)
            .optional()?;
        let through = next.as_ref().unwrap_or(&last);
        let mut rows = batch.query(params![
            after.0,
            after.1,
            through.0,
            through.1,
            needle,
            db_limit(limit - hits.len())
        ])?;
        while let Some(row) = rows.next()? {
            check_cancel(cancel)?;
            hits.push(read_hit(row, 0)?);
        }
        if *through == last {
            break;
        }
        after = next.unwrap();
    }
    Ok(())
}

fn db_limit(limit: usize) -> i64 {
    i64::try_from(limit).unwrap_or(i64::MAX)
}

fn database_version(db: &Connection) -> rusqlite::Result<(i32, i32)> {
    db.query_row(
        "SELECT application_id, user_version FROM pragma_application_id(), pragma_user_version()",
        [],
        |row| Ok((row.get(0)?, row.get(1)?)),
    )
}

fn database_path(path: &Path) -> Result<PathBuf, IndexError> {
    if path == Path::new(":memory:") {
        return Ok(path.to_path_buf());
    }
    let error = |source| IndexError::DatabasePath {
        path: path.to_path_buf(),
        source,
    };
    let name = path
        .file_name()
        .ok_or_else(|| error(io::Error::other("Expected a database file path")))?;
    let parent = path
        .parent()
        .filter(|parent| !parent.as_os_str().is_empty())
        .unwrap_or(Path::new("."));
    // macOS exposes /var through /private/var. Resolve the trusted state
    // directory, leaving the database leaf for the no-follow open below.
    let resolved = fs::canonicalize(parent).map_err(error)?.join(name);
    match fs::symlink_metadata(&resolved) {
        Ok(metadata) if !regular_database_file(&metadata) => Err(error(io::Error::other(
            "Expected a regular database file, without links",
        ))),
        Ok(_) => Ok(resolved),
        Err(source) if source.kind() == io::ErrorKind::NotFound => Ok(resolved),
        Err(source) => Err(error(source)),
    }
}

fn regular_database_file(metadata: &fs::Metadata) -> bool {
    #[cfg(windows)]
    {
        use std::os::windows::fs::MetadataExt;
        const FILE_ATTRIBUTE_REPARSE_POINT: u32 = 0x400;
        if metadata.file_attributes() & FILE_ATTRIBUTE_REPARSE_POINT != 0 {
            return false;
        }
    }
    metadata.is_file()
}

fn read_hit(row: &Row<'_>, column: usize) -> rusqlite::Result<SearchHit> {
    let path = read_path(row, column)?;
    let kind = read_kind(row, column + 1)?;
    Ok(SearchHit { path, kind })
}

fn read_kind(row: &Row<'_>, column: usize) -> rusqlite::Result<EntryKind> {
    let raw = row.get::<_, i64>(column)?;
    match raw {
        0 => Ok(EntryKind::File),
        1 => Ok(EntryKind::Directory),
        2 => Ok(EntryKind::Symlink),
        3 => Ok(EntryKind::Other),
        _ => Err(rusqlite::Error::IntegralValueOutOfRange(column, raw)),
    }
}

struct ExistingEntry {
    id: i64,
    root_id: i64,
    key: String,
    kind: EntryKind,
}

fn existing_entry(db: &Connection, path: &Path) -> rusqlite::Result<Option<ExistingEntry>> {
    db.prepare_cached(
        "SELECT id, root_id, search_key, kind FROM entries
         WHERE findwiz_path_key(path)=findwiz_path_key(?1) AND path=?1",
    )?
    .query_row([path_bytes(path)], |row| {
        Ok(ExistingEntry {
            id: row.get(0)?,
            root_id: row.get(1)?,
            key: row.get(2)?,
            kind: read_kind(row, 3)?,
        })
    })
    .optional()
}

fn stored_roots(db: &Connection) -> rusqlite::Result<Vec<(i64, PathBuf)>> {
    db.prepare("SELECT id, path FROM roots ORDER BY id")?
        .query_map([], |row| Ok((row.get(0)?, read_path(row, 1)?)))?
        .collect()
}

// By default Windows resolves a case-only rename's old spelling too. An
// existing alias requires enumerating its root to determine the exact names,
// including on directories where Windows enables case-sensitive lookup.
#[cfg(windows)]
fn has_case_alias(db: &Connection, path: &Path, key: &str) -> rusqlite::Result<bool> {
    let folded = search_key(&path.to_string_lossy());
    let mut statement = db.prepare_cached("SELECT path FROM entries WHERE search_key=?1")?;
    let mut rows = statement.query([key])?;
    while let Some(row) = rows.next()? {
        let candidate = read_path(row, 0)?;
        if search_key(&candidate.to_string_lossy()) == folded {
            return Ok(true);
        }
    }
    Ok(false)
}

fn root_id_if_accessible(root: &Path) -> bool {
    open_root(root).is_ok()
}

fn check_cancel(cancel: &AtomicBool) -> Result<(), IndexError> {
    if cancel.load(Ordering::Relaxed) {
        return Err(IndexError::Cancelled);
    }
    Ok(())
}

fn search_key(text: &str) -> String {
    if text.is_ascii() {
        text.to_ascii_lowercase()
    } else {
        text.nfd().default_case_fold().nfc().collect()
    }
}

fn prefix_end(needle: &str) -> Option<String> {
    for (offset, ch) in needle.char_indices().rev() {
        let upper = match ch as u32 + 1 {
            0xd800 => char::from_u32(0xe000),
            other => char::from_u32(other),
        };
        if let Some(upper) = upper {
            let mut end = needle[..offset].to_owned();
            end.push(upper);
            return Some(end);
        }
    }
    None
}

pub(crate) fn normalize_root(path: &Path) -> Result<PathBuf, IndexError> {
    let path = absolute_path(path)?;
    #[cfg(target_os = "macos")]
    if let (Some(parent), Some(name)) = (path.parent(), path.file_name()) {
        // A user-selected folder may be below a standard OS alias such as
        // /var. Keep the final component for the capability no-follow open.
        let parent = fs::canonicalize(parent).map_err(|source| IndexError::Root {
            path: path.clone(),
            source,
        })?;
        return Ok(parent.join(name));
    }
    Ok(path)
}

pub(crate) fn readable_root(path: &Path) -> Result<PathBuf, IndexError> {
    let path = normalize_root(path)?;
    let error = |source| IndexError::Root {
        path: path.clone(),
        source,
    };
    let dir = open_root(&path).map_err(error)?;
    let _entries = read_entries(&dir).map_err(error)?;
    Ok(path)
}

fn absolute_path(path: &Path) -> Result<PathBuf, IndexError> {
    let error = |source| IndexError::Root {
        path: path.to_path_buf(),
        source,
    };
    if path.as_os_str().is_empty() {
        return Err(error(io::Error::new(
            io::ErrorKind::InvalidInput,
            "Folder path is empty",
        )));
    }
    let path = std::path::absolute(path).map_err(error)?;
    if path
        .components()
        .any(|component| component == Component::ParentDir)
    {
        return Err(error(io::Error::new(
            io::ErrorKind::InvalidInput,
            "Choose a folder path without parent components",
        )));
    }
    Ok(path.components().collect())
}

struct ConfiguredRoots {
    paths: HashSet<PathBuf>,
    directories: HashSet<(u64, u64)>,
    excluded: Vec<ExcludedDirectory>,
    mounts: Mounts,
}

#[derive(Clone)]
struct ExcludedDirectory {
    path: PathBuf,
    physical: PathBuf,
    id: (u64, u64),
}

impl ExcludedDirectory {
    fn contains(&self, path: &Path) -> bool {
        path.starts_with(&self.path) || path.starts_with(&self.physical)
    }

    fn has_id(&self, id: (u64, u64)) -> bool {
        id.1 != 0 && id == self.id
    }
}

impl ConfiguredRoots {
    fn new() -> Self {
        Self {
            paths: HashSet::new(),
            directories: HashSet::new(),
            excluded: Vec::new(),
            mounts: Mounts::read(),
        }
    }

    fn ignore(&mut self, excluded: &[ExcludedDirectory]) {
        self.excluded = excluded.to_vec();
    }
}

fn normalized_roots(
    roots: &[PathBuf],
    cancel: &AtomicBool,
) -> Result<(Vec<PathBuf>, ConfiguredRoots), IndexError> {
    let mut configured = ConfiguredRoots::new();
    let mut normalized = Vec::new();
    for root in roots {
        check_cancel(cancel)?;
        let root = normalize_root(root)?;
        if configured.paths.insert(root.clone()) {
            let id = root_id(&root)?;
            if id.1 == 0 || configured.directories.insert(id) {
                normalized.push(root);
            }
        }
    }
    Ok((normalized, configured))
}

fn root_id(path: &Path) -> Result<(u64, u64), IndexError> {
    let result = open_root(path).and_then(|dir| dir.dir_metadata());
    result
        .map(|metadata| directory_id(&metadata))
        .map_err(|source| IndexError::Root {
            path: path.to_path_buf(),
            source,
        })
}

fn open_root(path: &Path) -> io::Result<Dir> {
    let mut components = path.components().peekable();
    let mut anchor = PathBuf::new();
    while let Some(Component::Prefix(_) | Component::RootDir) = components.peek() {
        anchor.push(components.next().unwrap().as_os_str());
    }
    let mut dir = Dir::open_ambient_dir(anchor, ambient_authority())?;
    for component in components {
        dir = dir.open_dir_nofollow(component.as_os_str())?;
        if is_reparse_point(&dir.dir_metadata()?) {
            return Err(io::Error::other("Directory is a reparse point"));
        }
    }
    Ok(dir)
}

#[cfg(unix)]
fn open_scoped_parent(root: &Path, parent: &Path) -> io::Result<Option<Dir>> {
    let relative = parent
        .strip_prefix(root)
        .map_err(|error| io::Error::new(io::ErrorKind::InvalidInput, error))?;
    let mut dir = open_root(root)?;
    let device = dir.dir_metadata()?.dev();
    for component in relative.components() {
        dir = dir.open_dir_nofollow(component.as_os_str())?;
        if dir.dir_metadata()?.dev() != device {
            return Ok(None);
        }
    }
    Ok(Some(dir))
}

#[cfg(not(unix))]
fn open_scoped_parent(_root: &Path, parent: &Path) -> io::Result<Option<Dir>> {
    open_root(parent).map(Some)
}

struct Scan<'a> {
    configured: &'a ConfiguredRoots,
    cancel: &'a AtomicBool,
    report: &'a mut RebuildReport,
    directories: &'a mut u64,
    visit: &'a mut dyn FnMut(ScanSample<'_>) -> Result<(), IndexError>,
}

struct ScanSample<'a> {
    path: &'a Path,
    entry: Option<(&'a str, EntryKind)>,
    report: &'a RebuildReport,
    directories: u64,
}

struct ReadEntry {
    name: OsString,
    kind: io::Result<EntryKind>,
}

fn reset_entries(db: &Connection) -> Result<(), IndexError> {
    db.execute_batch(
        "INSERT INTO name_search(name_search) VALUES('delete-all'); DELETE FROM roots;",
    )?;
    Ok(())
}

fn rebuild_snapshot(
    db: &Connection,
    roots: &[PathBuf],
    configured: &ConfiguredRoots,
    cancel: &AtomicBool,
    visit: &mut dyn FnMut(ScanSample<'_>) -> Result<(), IndexError>,
) -> Result<RebuildReport, IndexError> {
    let mut report = RebuildReport {
        roots: roots.len(),
        ..Default::default()
    };
    let mut directories = 0;
    let previous = stored_roots(db)?;
    let retained: Vec<_> = previous
        .iter()
        .filter(|(_, path)| roots.contains(path))
        .collect();
    // roots() returns settings order by rowid. The normal add/remove case
    // preserves existing IDs. Reordering sources requires a fresh snapshot.
    let reuse =
        !retained.is_empty() && retained.iter().zip(roots).all(|((_, old), new)| old == new);
    if !reuse {
        reset_entries(db)?;
    } else {
        for (id, path) in &previous {
            if !roots.contains(path) {
                check_cancel(cancel)?;
                db.execute(
                    "INSERT INTO name_search(name_search, rowid, search_key)
                     SELECT 'delete', id, search_key FROM entries WHERE root_id=?1",
                    [id],
                )?;
                db.execute("DELETE FROM roots WHERE id=?1", [id])?;
            }
        }
    }
    for root in roots {
        check_cancel(cancel)?;
        if reuse && let Some((id, _)) = retained.iter().find(|(_, path)| path == root) {
            wal::reconcile_root(
                db,
                (*id, root),
                configured,
                cancel,
                &mut report,
                &mut directories,
                visit,
            )?;
            continue;
        }
        db.execute("INSERT INTO roots(path) VALUES(?1)", [path_bytes(root)])?;
        let id = db.last_insert_rowid();
        let before = report.entries;
        let mut writer = EntryWriter::new(db)?;
        scan_root(
            root,
            configured,
            cancel,
            &mut report,
            &mut directories,
            &mut |sample| {
                if let Some((key, kind)) = sample.entry {
                    writer.insert(id, sample.path, key, kind)?;
                }
                visit(sample)
            },
        )?;
        db.execute(
            "UPDATE roots SET entry_count=?1 WHERE id=?2",
            params![(report.entries - before) as i64, id],
        )?;
    }
    Ok(report)
}

struct EntryWriter<'db> {
    entries: Statement<'db>,
    postings: Statement<'db>,
}

impl<'db> EntryWriter<'db> {
    fn new(db: &'db Connection) -> rusqlite::Result<Self> {
        Ok(Self {
            entries: db.prepare(
                "INSERT INTO entries(root_id, path, search_key, kind) VALUES(?1, ?2, ?3, ?4)",
            )?,
            postings: db.prepare("INSERT INTO name_search(rowid, search_key) VALUES(?1, ?2)")?,
        })
    }

    fn insert(
        &mut self,
        root: i64,
        path: &Path,
        key: &str,
        kind: EntryKind,
    ) -> rusqlite::Result<()> {
        let id = self
            .entries
            .insert(params![root, path_bytes(path), key, kind as i64])?;
        self.postings.execute(params![id, key])?;
        Ok(())
    }
}

fn scan_root(
    path: &Path,
    configured: &ConfiguredRoots,
    cancel: &AtomicBool,
    report: &mut RebuildReport,
    directories: &mut u64,
    visit: &mut dyn FnMut(ScanSample<'_>) -> Result<(), IndexError>,
) -> Result<(), IndexError> {
    let error = |source| IndexError::Root {
        path: path.to_path_buf(),
        source,
    };
    let root = open_root(path).map_err(error)?;
    let metadata = root.dir_metadata().map_err(error)?;
    let id = directory_id(&metadata);
    if configured
        .excluded
        .iter()
        .any(|excluded| excluded.contains(path) || excluded.has_id(id))
    {
        return Ok(());
    }
    let entries = read_entries(&root).map_err(error)?;
    let mut scan = Scan {
        configured,
        cancel,
        report,
        directories,
        visit,
    };
    scan.walk(&root, entries, &mut path.to_path_buf(), &mut vec![id])
}

impl Scan<'_> {
    fn walk(
        &mut self,
        dir: &Dir,
        entries: impl Iterator<Item = io::Result<ReadEntry>>,
        path: &mut PathBuf,
        ancestors: &mut Vec<(u64, u64)>,
    ) -> Result<(), IndexError> {
        *self.directories += 1;
        (self.visit)(ScanSample {
            path,
            entry: None,
            report: self.report,
            directories: *self.directories,
        })?;
        for entry in entries {
            check_cancel(self.cancel)?;
            let entry = match entry {
                Ok(entry) => entry,
                Err(error) => {
                    self.report.issue(path, error);
                    continue;
                }
            };
            path.push(&entry.name);
            let result = self.visit(dir, entry.kind, &entry.name, path, ancestors);
            path.pop();
            result?;
        }
        Ok(())
    }

    fn visit(
        &mut self,
        dir: &Dir,
        kind: io::Result<EntryKind>,
        name: &OsStr,
        path: &mut PathBuf,
        ancestors: &mut Vec<(u64, u64)>,
    ) -> Result<(), IndexError> {
        if self.configured.mounts.is_mount(path)
            || self
                .configured
                .excluded
                .iter()
                .any(|excluded| excluded.contains(path))
        {
            return Ok(());
        }
        let kind = match kind {
            Ok(kind) => kind,
            Err(error) => {
                self.report.issue(path, error);
                return Ok(());
            }
        };
        let child = if kind == EntryKind::Directory {
            match open_child(dir, name, ancestors) {
                Ok((child, id)) => {
                    #[cfg(unix)]
                    if id.0 != ancestors[0].0 {
                        return Ok(());
                    }
                    if self
                        .configured
                        .excluded
                        .iter()
                        .any(|excluded| excluded.has_id(id))
                    {
                        return Ok(());
                    }
                    if self.configured.paths.contains(path)
                        || self.configured.directories.contains(&id)
                    {
                        None
                    } else {
                        Some((child, id))
                    }
                }
                Err(error) => {
                    self.report.issue(path, error);
                    None
                }
            }
        } else {
            None
        };
        let key = search_key(&name.to_string_lossy());
        self.report.entries += 1;
        (self.visit)(ScanSample {
            path,
            entry: Some((&key, kind)),
            report: self.report,
            directories: *self.directories,
        })?;

        let Some((child, id)) = child else {
            return Ok(());
        };
        match read_entries(&child) {
            Ok(entries) => {
                ancestors.push(id);
                let result = self.walk(&child, entries, path, ancestors);
                ancestors.pop();
                result
            }
            Err(error) => {
                self.report.issue(path, error);
                Ok(())
            }
        }
    }
}

fn open_child(dir: &Dir, name: &OsStr, ancestors: &[(u64, u64)]) -> io::Result<(Dir, (u64, u64))> {
    if ancestors.len() == MAX_DEPTH {
        return Err(io::Error::other("Directory nesting limit reached"));
    }
    let child = dir.open_dir_nofollow(name)?;
    let metadata = child.dir_metadata()?;
    let id = directory_id(&metadata);
    if is_reparse_point(&metadata) || (id.1 != 0 && ancestors.contains(&id)) {
        return Err(io::Error::other(
            "Directory is a reparse point or an ancestor alias",
        ));
    }
    Ok((child, id))
}

fn directory_id(metadata: &Metadata) -> (u64, u64) {
    (metadata.dev(), metadata.ino())
}

#[cfg(not(windows))]
fn read_entries(dir: &Dir) -> io::Result<impl Iterator<Item = io::Result<ReadEntry>>> {
    Ok(dir.entries()?.map(|entry| {
        entry.map(|entry| ReadEntry {
            name: entry.file_name(),
            kind: entry.file_type().map(|kind| {
                if kind.is_symlink() {
                    EntryKind::Symlink
                } else if kind.is_dir() {
                    EntryKind::Directory
                } else if kind.is_file() {
                    EntryKind::File
                } else {
                    EntryKind::Other
                }
            }),
        })
    }))
}

fn metadata_kind(metadata: &Metadata) -> EntryKind {
    if metadata.is_symlink() || (metadata.is_dir() && is_reparse_point(metadata)) {
        EntryKind::Symlink
    } else if metadata.is_dir() {
        EntryKind::Directory
    } else if metadata.is_file() {
        EntryKind::File
    } else {
        EntryKind::Other
    }
}

#[cfg(windows)]
const FILE_ATTRIBUTE_REPARSE_POINT: u32 = 0x400;

#[cfg(windows)]
fn is_reparse_point(metadata: &Metadata) -> bool {
    use cap_std::fs::MetadataExt as _;
    metadata.file_attributes() & FILE_ATTRIBUTE_REPARSE_POINT != 0
}

#[cfg(not(windows))]
fn is_reparse_point(_: &Metadata) -> bool {
    false
}

#[cfg(unix)]
fn path_bytes(path: &Path) -> &[u8] {
    use std::os::unix::ffi::OsStrExt;
    path.as_os_str().as_bytes()
}

#[cfg(windows)]
fn path_bytes(path: &Path) -> Vec<u8> {
    use std::os::windows::ffi::OsStrExt;
    path.as_os_str()
        .encode_wide()
        .flat_map(u16::to_le_bytes)
        .collect()
}

#[cfg(unix)]
fn read_path(row: &Row<'_>, column: usize) -> rusqlite::Result<PathBuf> {
    use std::os::unix::ffi::OsStringExt;
    Ok(OsString::from_vec(row.get(column)?).into())
}

#[cfg(test)]
mod tests;

#[cfg(windows)]
fn read_path(row: &Row<'_>, column: usize) -> rusqlite::Result<PathBuf> {
    use std::os::windows::ffi::OsStringExt;
    let data = row.get_ref(column)?.as_blob().map_err(|error| {
        rusqlite::Error::FromSqlConversionFailure(
            column,
            rusqlite::types::Type::Blob,
            Box::new(error),
        )
    })?;
    let (pairs, remainder) = data.as_chunks::<2>();
    if !remainder.is_empty() {
        return Err(rusqlite::Error::FromSqlConversionFailure(
            column,
            rusqlite::types::Type::Blob,
            Box::new(io::Error::new(
                io::ErrorKind::InvalidData,
                "Invalid stored path",
            )),
        ));
    }
    let wide: Vec<_> = pairs.iter().copied().map(u16::from_le_bytes).collect();
    Ok(OsString::from_wide(&wide).into())
}
