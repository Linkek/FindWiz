//! Local filename index. The first scan publishes batches; subsequent rebuilds
//! keep the last complete snapshot available. File contents are never opened.
//!
//! Entries are stored as a tree of names (see `tree`), searched in memory
//! (see `engine`) and persisted in SQLite for transactions and crash safety.

pub(crate) mod boundary;
mod engine;
mod live;
mod native_path;
pub mod query;
mod storage;
mod sync;
mod tree;
mod wal;
#[cfg(windows)]
mod windows_dirs;
use boundary::Mounts;
pub use engine::MemoryPin;
pub use live::IndexProgress;
pub use query::{Query, QueryError};

use std::cell::RefCell;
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
use rusqlite::{Connection, OpenFlags, OptionalExtension, TransactionBehavior, params};
use serde::{Deserialize, Serialize};
use unicode_normalization::UnicodeNormalization;
#[cfg(windows)]
use windows_dirs::read_entries;

use engine::{Edit, Tree};
use native_path::read_path;
use sync::Sync;

const APPLICATION_ID: i32 = 0x4649_4e44;
const SCHEMA_VERSION: i32 = 4;
const MAX_ISSUES: usize = 32;
const MAX_DEPTH: usize = 128;

#[derive(Debug)]
pub enum IndexError {
    Database(rusqlite::Error),
    DatabasePath {
        path: PathBuf,
        source: io::Error,
    },
    UnsupportedDatabase,
    /// The index uses an older format that the background service converts.
    NeedsUpgrade,
    Root {
        path: PathBuf,
        source: io::Error,
    },
    UnknownRoot(PathBuf),
    IncompleteIndex,
    Superseded,
    Cancelled,
    TimedOut,
    Query(String),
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
                write!(out, "This database is not a supported SearchWiz index")
            }
            Self::NeedsUpgrade => write!(
                out,
                "The index is being converted to the compact format. Search resumes when it finishes."
            ),
            Self::Root { path, source } => {
                write!(out, "Unable to index {}: {source}", path.display())
            }
            Self::UnknownRoot(path) => write!(out, "No indexed folder at {}", path.display()),
            Self::IncompleteIndex => write!(out, "The initial indexing pass is incomplete"),
            Self::Superseded => write!(out, "A newer indexing pass replaced this scan"),
            Self::Cancelled => write!(out, "Cancelled"),
            Self::TimedOut => write!(out, "The search exceeded its time limit"),
            Self::Query(message) => out.write_str(message),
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

impl From<QueryError> for IndexError {
    fn from(error: QueryError) -> Self {
        Self::Query(error.0)
    }
}

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
#[repr(u8)]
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
    tree: RefCell<Tree>,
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
        if database_version(&db)?.0 == APPLICATION_ID {
            wal::reclaim(&db, &wal);
        }
        Ok(())
    }

    /// Open a local database. Use separate connections for concurrent readers.
    /// An index in an older format is converted in place.
    pub fn open(path: &Path) -> Result<Self, IndexError> {
        Self::open_writable(path, OpenFlags::SQLITE_OPEN_CREATE, true)
    }

    /// Open an existing database for writing without creating one.
    pub(crate) fn open_existing(path: &Path) -> Result<Self, IndexError> {
        Self::open_writable(path, OpenFlags::empty(), false)
    }

    fn open_writable(
        path: &Path,
        extra: OpenFlags,
        reclaim_upgrade: bool,
    ) -> Result<Self, IndexError> {
        let flags = OpenFlags::SQLITE_OPEN_READ_WRITE
            | OpenFlags::SQLITE_OPEN_NO_MUTEX
            | OpenFlags::SQLITE_OPEN_NOFOLLOW
            | extra;
        let database = database_path(path)?;
        let mut db = Connection::open_with_flags(&database, flags)?;
        db.busy_timeout(wal::WRITER_TIMEOUT)?;
        db.pragma_update(None, "foreign_keys", true)?;
        db.pragma_update(None, "trusted_schema", false)?;
        let version = database_version(&db)?;
        let writable_wal = (database != Path::new(":memory:")).then(|| wal::path(&database));
        db.pragma_update(None, "journal_size_limit", wal::RETAINED_BYTES)?;
        if version.0 == APPLICATION_ID
            && let Some(path) = &writable_wal
        {
            wal::reclaim(&db, path);
        }
        let mut upgraded = false;
        if matches!(version, (0, 0)) || legacy_database(version) {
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
                tx.execute_batch(engine::SCHEMA)?;
                engine::start_clock(&tx)?;
                tx.pragma_update(None, "application_id", APPLICATION_ID)?;
                tx.pragma_update(None, "user_version", SCHEMA_VERSION)?;
                tx.commit()?;
            } else if legacy_database((application_id, version)) {
                storage::upgrade_legacy(tx, &database, version)?;
                upgraded = true;
            } else {
                tx.commit()?;
            }
        }
        if database_version(&db)? != (APPLICATION_ID, SCHEMA_VERSION) {
            return Err(IndexError::UnsupportedDatabase);
        }
        let mode: String = db.pragma_query_value(None, "journal_mode", |row| row.get(0))?;
        if mode != "wal" && mode != "memory" {
            db.pragma_update(None, "journal_mode", "WAL")?;
        }
        db.execute_batch(live::SCAN_STATE_SCHEMA)?;
        if upgraded && let Some(path) = &writable_wal {
            if reclaim_upgrade {
                storage::reclaim_after_upgrade(&db, &database);
            } else {
                wal::reclaim(&db, path);
            }
        }
        Ok(Self {
            db,
            tree: RefCell::new(Tree::for_database(&database)),
            excluded: Vec::new(),
            writable_wal,
        })
    }

    /// Open an existing index without initializing or writing its schema.
    /// An older format opens too: its stats and roots are readable, and
    /// search reports [`IndexError::NeedsUpgrade`] until a writer converts it.
    pub fn open_read_only(path: &Path) -> Result<Self, IndexError> {
        let flags = OpenFlags::SQLITE_OPEN_READ_ONLY
            | OpenFlags::SQLITE_OPEN_NO_MUTEX
            | OpenFlags::SQLITE_OPEN_NOFOLLOW;
        let database = database_path(path)?;
        let db = Connection::open_with_flags(&database, flags)?;
        db.busy_timeout(Duration::from_millis(15))?;
        db.pragma_update(None, "trusted_schema", false)?;
        match database_version(&db)? {
            (APPLICATION_ID, SCHEMA_VERSION) => {}
            version if legacy_database(version) => {}
            _ => return Err(IndexError::UnsupportedDatabase),
        }
        Ok(Self {
            db,
            tree: RefCell::new(Tree::for_database(&database)),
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

    /// Keep this database's in-memory tree loaded after the handle closes, so
    /// the next handle in this process opens without reloading it.
    pub fn pin_memory(&self) -> Option<MemoryPin> {
        self.tree.borrow().pin()
    }

    /// Whether this index still uses an older format that a writer converts
    /// on its first open.
    pub fn needs_upgrade(&self) -> Result<bool, IndexError> {
        Ok(legacy_database(database_version(&self.db)?))
    }

    /// Load committed changes into the in-memory view.
    fn refresh(&self) -> Result<std::cell::RefMut<'_, Tree>, IndexError> {
        let mut tree = self.tree.borrow_mut();
        let read = self.db.unchecked_transaction()?;
        if legacy_database(database_version(&read)?) {
            return Err(IndexError::NeedsUpgrade);
        }
        tree.refresh(&read)?;
        read.commit()?;
        Ok(tree)
    }

    /// Check exact membership of a stored native path in the current snapshot.
    pub fn contains_path(&self, path: &Path) -> Result<bool, IndexError> {
        Ok(self.refresh()?.contains_path(path))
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
        let tree = self.tree.get_mut();
        tree.refresh(&tx)?;
        let mut edit = Edit::new(tree);
        let report =
            rebuild_snapshot(&tx, &mut edit, &roots, &configured, cancel, &mut |sample| {
                if sample.entry.is_some() && sample.report.entries.is_multiple_of(1024) {
                    progress(sample.report.entries);
                }
                Ok(())
            })?;
        live::complete_scan(&tx)?;
        check_cancel(cancel)?;
        edit.flush(&tx)?;
        tx.commit()?;
        edit.install(&self.db)?;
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
        let tree = self.tree.get_mut();
        tree.refresh(&tx)?;
        let mut edit = Edit::new(tree);
        sync::reconcile_root(
            &tx,
            &mut edit,
            (id, &root),
            &configured,
            cancel,
            &mut report,
            &mut directories,
            &mut |_| Ok(()),
        )?;
        check_cancel(cancel)?;
        edit.flush(&tx)?;
        tx.commit()?;
        edit.install(&self.db)?;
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
        let tree = self.tree.get_mut();
        tree.refresh(&tx)?;
        let mut edit = Edit::new(tree);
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
            let Some((root_id, root)) = roots.iter().find(|(_, root)| path.starts_with(root))
            else {
                // A notifier can use a different spelling of a root or
                // report a change to an ancestor. Let the caller reconcile
                // instead of silently losing an in-scope change.
                return Ok(FileChanges::RebuildRequired);
            };
            let Some(root_node) = edit.root_node(*root_id) else {
                return Ok(FileChanges::RebuildRequired);
            };
            let relative = path.strip_prefix(root).unwrap_or(Path::new(""));
            let old = edit.lookup(root_node, relative);
            if mounts.crosses_mount(root, &path) {
                if old.is_some() {
                    return Ok(FileChanges::RebuildRequired);
                }
                continue;
            }
            if path == *root
                || old
                    .as_ref()
                    .is_some_and(|(_, kind)| *kind == EntryKind::Directory as u8)
            {
                return Ok(FileChanges::RebuildRequired);
            }
            let Some(name) = path.file_name() else {
                return Ok(FileChanges::RebuildRequired);
            };
            let parent = path.parent().unwrap();
            let opened = open_scoped_parent(root, parent);
            let kind = match opened.and_then(|parent| {
                parent
                    .map(|parent| parent.symlink_metadata(name))
                    .transpose()
            }) {
                Ok(Some(metadata)) => Some(metadata_kind(&metadata)),
                Ok(None) if old.is_none() => continue,
                Ok(None) => return Ok(FileChanges::RebuildRequired),
                Err(error)
                    if error.kind() == io::ErrorKind::NotFound && root_id_if_accessible(root) =>
                {
                    None
                }
                Err(_) => return Ok(FileChanges::RebuildRequired),
            };
            if kind == Some(EntryKind::Directory) {
                return Ok(FileChanges::RebuildRequired);
            }
            if kind.map(|kind| kind as u8) == old.map(|(_, kind)| kind) {
                continue;
            }
            let parent_relative = parent.strip_prefix(root).unwrap_or(Path::new(""));
            let Some((parent_id, parent_kind)) = edit.lookup(root_node, parent_relative) else {
                return Ok(FileChanges::RebuildRequired);
            };
            if parent_kind != EntryKind::Directory as u8 {
                return Ok(FileChanges::RebuildRequired);
            }
            let name = tree::name_bytes(name);
            #[cfg(windows)]
            if old.is_none() && kind.is_some() && edit.has_case_alias(parent_id, &name) {
                return Ok(FileChanges::RebuildRequired);
            }
            if let Some((old_id, _)) = old {
                edit.remove(old_id);
                tx.execute(
                    "UPDATE roots SET entry_count=entry_count-1 WHERE id=?1",
                    [root_id],
                )?;
            }
            if let Some(kind) = kind {
                edit.insert(parent_id, &name, kind);
                tx.execute(
                    "UPDATE roots SET entry_count=entry_count+1 WHERE id=?1",
                    [root_id],
                )?;
            }
            changed += 1;
        }
        check_cancel(cancel)?;
        edit.flush(&tx)?;
        tx.commit()?;
        edit.install(&self.db)?;
        self.reclaim_wal();
        Ok(FileChanges::Applied { changed })
    }

    pub fn search(&self, query: &str, limit: usize) -> Result<Vec<SearchHit>, IndexError> {
        self.search_cancellable(query, limit, &AtomicBool::new(false))
    }

    /// Bound the work of a search. Intended for search clients that must
    /// return promptly even when a query has no matches.
    pub fn search_with_deadline(
        &mut self,
        query: &str,
        limit: usize,
        deadline: Instant,
    ) -> Result<Vec<SearchHit>, IndexError> {
        if Instant::now() >= deadline {
            return Err(IndexError::TimedOut);
        }
        let parsed = Query::parse(query)?;
        let result = self.run(&parsed, limit, &AtomicBool::new(false), Some(deadline));
        if Instant::now() >= deadline {
            return Err(IndexError::TimedOut);
        }
        result
    }

    /// Search names with the query syntax in docs/search-syntax.md. Exact
    /// names come first, then names beginning with the first word, then the
    /// remaining matches in folder order.
    pub fn search_cancellable(
        &self,
        query: &str,
        limit: usize,
        cancel: &AtomicBool,
    ) -> Result<Vec<SearchHit>, IndexError> {
        check_cancel(cancel)?;
        if query.trim().is_empty() || limit == 0 {
            return Ok(Vec::new());
        }
        let parsed = Query::parse(query)?;
        self.run(&parsed, limit, cancel, None)
    }

    fn run(
        &self,
        query: &Query,
        limit: usize,
        cancel: &AtomicBool,
        deadline: Option<Instant>,
    ) -> Result<Vec<SearchHit>, IndexError> {
        let mut tree = self.refresh()?;
        tree.search(query, limit, cancel, deadline)
    }
}

/// Formats before the compact tree: full paths (1, 2) and parent paths (3).
fn legacy_database(version: (i32, i32)) -> bool {
    matches!(version, (APPLICATION_ID, 1..=3))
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

fn stored_roots(db: &Connection) -> rusqlite::Result<Vec<(i64, PathBuf)>> {
    db.prepare("SELECT id, path FROM roots ORDER BY id")?
        .query_map([], |row| Ok((row.get(0)?, read_path(row, 1)?)))?
        .collect()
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
    entry: Option<EntryKind>,
    report: &'a RebuildReport,
    directories: u64,
}

struct ReadEntry {
    name: OsString,
    kind: io::Result<EntryKind>,
}

fn rebuild_snapshot(
    db: &Connection,
    edit: &mut Edit<'_>,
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
        edit.clear(db)?;
    } else {
        for (id, path) in &previous {
            if !roots.contains(path) {
                check_cancel(cancel)?;
                if let Some(node) = edit.root_node(*id) {
                    edit.remove(node);
                }
                db.execute("DELETE FROM roots WHERE id=?1", [id])?;
            }
        }
    }
    for root in roots {
        check_cancel(cancel)?;
        if reuse && let Some((id, _)) = retained.iter().find(|(_, path)| path == root) {
            sync::reconcile_root(
                db,
                edit,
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
        let node = edit.insert_root(id);
        let before = report.entries;
        let mut sync = Sync::new(root, node, true);
        scan_root(
            root,
            configured,
            cancel,
            &mut report,
            &mut directories,
            &mut |sample| {
                if let Some(kind) = sample.entry {
                    sync.entry(edit, sample.path, kind);
                    edit.maybe_spill(db)?;
                }
                visit(sample)
            },
        )?;
        sync.finish(edit);
        db.execute(
            "UPDATE roots SET entry_count=?1 WHERE id=?2",
            params![(report.entries - before) as i64, id],
        )?;
    }
    Ok(report)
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
        self.report.entries += 1;
        (self.visit)(ScanSample {
            path,
            entry: Some(kind),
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

#[cfg(test)]
mod benchmark;

#[cfg(test)]
mod tests;
