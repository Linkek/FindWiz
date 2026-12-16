use std::fs::{self, Metadata, OpenOptions};
use std::io::{self, Read, Write};
use std::path::{Path, PathBuf};
use std::sync::Arc;
use std::sync::atomic::AtomicBool;
use std::time::{Duration, SystemTime};

use rusqlite::config::DbConfig;
use rusqlite::{Connection, OpenFlags};
use serde::{Deserialize, Serialize};

use super::{
    ServiceError, Settings, StoredSettings, db_path_for, load_stored_settings, lock_writer,
    write_atomic, write_settings_file,
};
use crate::index::Index;
use crate::index::boundary::Mounts;
use crate::native_paths::Encoded;

const SIDECARS: &[&str] = &["-wal", "-shm", "-journal"];
const RETAINED_COPY: &str = "retained-index.json";
const STORE_ID: &str = "store-id";

/// Reclaim space in the current index while keeping the profile and location.
pub fn compact_configured_index(dir: &Path) -> Result<(), ServiceError> {
    let _writer = lock_writer(dir)?;
    let path = existing_database_path(dir, &load_stored_settings(dir)?)?;
    Index::open_existing(&path)?.compact_in_place(Arc::new(AtomicBool::new(false)))?;
    Ok(())
}

/// Writers may initialize the default store but must never recreate a missing
/// custom store. An unavailable mount can otherwise look like an empty folder.
pub(super) fn existing_database_path(dir: &Path, stored: &StoredSettings) -> io::Result<PathBuf> {
    let path = resolve_database_path(dir, &stored.settings, Store::Existing).map_err(|error| {
        if stored.settings.index_directory.is_some() && error.kind() == io::ErrorKind::NotFound {
            return io::Error::new(
                error.kind(),
                format!("{error}. Reconnect the drive containing the original SearchWiz index."),
            );
        }
        error
    })?;
    validate_store(&path, stored)?;
    Ok(path)
}

pub(super) fn validate_storage_destination(dir: &Path, settings: &Settings) -> io::Result<()> {
    let destination = resolve_database_path(dir, settings, Store::Probe)?;
    let current = load_stored_settings(dir)?;
    if existing_database_path(dir, &current).is_ok_and(|source| source == destination) {
        return Ok(());
    }
    validate_destination(&destination, settings.index_directory.is_some())
}

/// The caller holds the profile's writer lock through publication and cleanup.
pub(super) fn relocate(dir: &Path, current: &StoredSettings, next: &Settings) -> io::Result<()> {
    let source = existing_database_path(dir, current)?;
    let destination = resolve_database_path(dir, next, Store::Create)?;
    if source == destination {
        return write_settings_file(dir, next, current.index_store_id.clone());
    }

    validate_destination(&destination, next.index_directory.is_some())?;
    let source_stamp = SourceStamp::read(&source)?;
    if source_stamp.is_none()
        && (current.settings.index_directory.is_some() || has_sidecars(&source)?)
    {
        return Err(unavailable(&source));
    }

    let source_revision_unchanged;
    let mut undo = if source_stamp.is_some() {
        validate_sidecars(&source)?;
        let mut reader = Index::open_source(&source).map_err(io::Error::other)?;
        let revision = reader.revision().map_err(io::Error::other)?;
        reader
            .compact_into(&destination, Arc::new(AtomicBool::new(false)))
            .map_err(io::Error::other)?;
        source_revision_unchanged = reader.revision().is_ok_and(|after| after == revision);
        Rollback::new(&destination)?
    } else {
        source_revision_unchanged = false;
        // Reserve the pathname before opening SQLite, including when another
        // independent profile is concurrently selecting this same folder.
        drop(
            OpenOptions::new()
                .write(true)
                .create_new(true)
                .open(&destination)?,
        );
        let undo = Rollback::new(&destination)?;
        drop(Index::open(&destination).map_err(io::Error::other)?);
        undo
    };

    let mut store_marker = new_store_id(&destination, next)?;
    OpenOptions::new()
        .read(true)
        .write(true)
        .open(&destination)?
        .sync_all()?;
    sync_directory(destination.parent().expect("database parent"))?;
    if file_identity(&destination)? != Some(undo.identity)
        || store_marker.as_ref().is_some_and(|(id, guard)| {
            !read_store_id(&guard.path).is_ok_and(|current| current == *id)
        })
    {
        return Err(unavailable(&destination));
    }
    let id = store_marker.as_ref().map(|(id, _)| id.clone());
    write_settings_file(dir, next, id)?;
    // The configuration now points at the verified destination. Any cleanup
    // failure after this point must preserve it and must not report a rollback.
    undo.published = true;
    if let Some((_, marker)) = &mut store_marker {
        marker.published = true;
    }

    if let Some(stamp) = source_stamp {
        let safely_removed = source_revision_unchanged
            && sync_directory(dir).is_ok()
            && validate_store(&source, current).is_ok()
            && retire_source(&source, &stamp).unwrap_or(false);
        if safely_removed {
            if let Some(expected) = &current.index_store_id {
                let marker = marker_path(&source);
                if read_store_id(&marker).is_ok_and(|actual| actual == *expected) {
                    let _ = fs::remove_file(marker);
                }
            }
        } else if let Ok(Some(current)) = file_stamp(&source)
            && current.identity == stamp.database.identity
        {
            let note = RetainedIndex {
                path: Encoded::from_path(&source),
                file: current,
            };
            if let Ok(data) = serde_json::to_vec(&note) {
                let _ = write_atomic(&dir.join(RETAINED_COPY), &data);
            }
        }
    }
    Ok(())
}

pub(super) fn retained_copy(dir: &Path) -> io::Result<Option<PathBuf>> {
    let data = match fs::read(dir.join(RETAINED_COPY)) {
        Ok(data) => data,
        Err(error) if error.kind() == io::ErrorKind::NotFound => return Ok(None),
        Err(error) => return Err(error),
    };
    // Older notes recorded only a path and cannot establish the file's identity.
    let Ok(note) = serde_json::from_slice::<RetainedIndex>(&data) else {
        return Ok(None);
    };
    let path = note.path.into_path();
    let current = load_stored_settings(dir)?;
    let active = db_path_for(dir, &current.settings);
    let active_is_retained = active == path
        || resolve_database_path(dir, &current.settings, Store::Probe).is_ok_and(|resolved| {
            resolved == path || file_identity(&resolved).ok().flatten() == Some(note.file.identity)
        });
    if active_is_retained || file_stamp(&path).ok().flatten().as_ref() != Some(&note.file) {
        Ok(None)
    } else {
        Ok(Some(path))
    }
}

#[derive(Deserialize, Serialize)]
struct RetainedIndex {
    path: Encoded,
    file: FileStamp,
}

fn marker_path(database: &Path) -> PathBuf {
    database.with_file_name(STORE_ID)
}

fn validate_store(database: &Path, stored: &StoredSettings) -> io::Result<()> {
    if stored.settings.index_directory.is_none() {
        return Ok(());
    }
    let matches = stored.index_store_id.as_ref().is_some_and(|expected| {
        valid_store_id(expected)
            && read_store_id(&marker_path(database)).is_ok_and(|actual| actual == *expected)
    });
    if !matches {
        return Err(io::Error::new(
            io::ErrorKind::InvalidData,
            format!(
                "The configured index storage does not match this SearchWiz profile: {}. Reconnect the drive containing the original SearchWiz index.",
                database.display()
            ),
        ));
    }
    Ok(())
}

fn valid_store_id(token: &str) -> bool {
    token.len() == 32
        && token
            .bytes()
            .all(|byte| matches!(byte, b'0'..=b'9' | b'a'..=b'f'))
}

fn read_store_id(path: &Path) -> io::Result<String> {
    let metadata = fs::symlink_metadata(path)?;
    if !metadata.is_file() || is_link(&metadata) {
        return Err(io::Error::new(
            io::ErrorKind::InvalidData,
            "Invalid SearchWiz store marker",
        ));
    }
    let mut contents = String::new();
    fs::File::open(path)?
        .take(35)
        .read_to_string(&mut contents)?;
    let token = contents.trim_end_matches(['\r', '\n']);
    if !valid_store_id(token) || contents.len() > 34 {
        return Err(io::Error::new(
            io::ErrorKind::InvalidData,
            "Invalid SearchWiz store marker",
        ));
    }
    Ok(token.to_owned())
}

fn new_store_id(database: &Path, settings: &Settings) -> io::Result<Option<(String, Rollback)>> {
    if settings.index_directory.is_none() {
        return Ok(None);
    }
    let temporary_db = Connection::open_in_memory().map_err(io::Error::other)?;
    let token: String = temporary_db
        .query_row("SELECT lower(hex(randomblob(16)))", [], |row| row.get(0))
        .map_err(io::Error::other)?;
    let path = marker_path(database);
    let mut marker = tempfile::NamedTempFile::new_in(path.parent().expect("store parent"))?;
    marker.write_all(token.as_bytes())?;
    marker.as_file().sync_all()?;
    marker
        .persist_noclobber(&path)
        .map_err(|error| error.error)?;
    Ok(Some((token, Rollback::new(&path)?)))
}

#[derive(Clone, Copy, PartialEq, Eq)]
enum Store {
    Existing,
    Probe,
    Create,
}

fn resolve_database_path(dir: &Path, settings: &Settings, mode: Store) -> io::Result<PathBuf> {
    let path = db_path_for(dir, settings);
    let parent = path.parent().expect("database parent");
    let Some(base) = &settings.index_directory else {
        return match fs::canonicalize(parent) {
            Ok(parent) => Ok(parent.join(path.file_name().unwrap())),
            Err(error) if error.kind() == io::ErrorKind::NotFound => Ok(path),
            Err(error) => Err(storage_error(parent, error)),
        };
    };
    if !base.is_absolute() {
        return Err(io::Error::new(
            io::ErrorKind::InvalidInput,
            "The index storage folder must be an absolute path.",
        ));
    }
    let mounts = Mounts::read();
    reject_network(&mounts, base)?;
    let base = fs::canonicalize(base).map_err(|error| storage_error(base, error))?;
    reject_network(&mounts, &base)?;
    if !base.is_dir() {
        return Err(unavailable(&base));
    }
    let managed = base.join(parent.file_name().expect("managed folder name"));
    if mode == Store::Create {
        #[cfg(unix)]
        let builder = {
            use std::os::unix::fs::DirBuilderExt;
            let mut builder = fs::DirBuilder::new();
            builder.mode(0o700);
            builder
        };
        #[cfg(not(unix))]
        let builder = fs::DirBuilder::new();
        match builder.create(&managed) {
            Ok(()) => sync_directory(&base)?,
            Err(error) if error.kind() == io::ErrorKind::AlreadyExists => {}
            Err(error) => return Err(storage_error(&managed, error)),
        }
    }
    let metadata = match fs::symlink_metadata(&managed) {
        Ok(metadata) => metadata,
        Err(error) if mode == Store::Probe && error.kind() == io::ErrorKind::NotFound => {
            return Ok(managed.join(path.file_name().unwrap()));
        }
        Err(error) => return Err(storage_error(&managed, error)),
    };
    if !metadata.is_dir() || is_link(&metadata) {
        return Err(io::Error::new(
            io::ErrorKind::InvalidInput,
            format!(
                "The managed index folder must be a real directory: {}",
                managed.display()
            ),
        ));
    }
    let database = managed.join(path.file_name().unwrap());
    if mode == Store::Existing && !exists(&database)? {
        return Err(unavailable(&database));
    }
    Ok(database)
}

fn reject_network(mounts: &Mounts, path: &Path) -> io::Result<()> {
    if mounts.is_network(path) {
        return Err(io::Error::new(
            io::ErrorKind::InvalidInput,
            format!(
                "The index storage folder must be on a local disk: {}",
                path.display()
            ),
        ));
    }
    Ok(())
}

fn unavailable(path: &Path) -> io::Error {
    io::Error::new(
        io::ErrorKind::NotFound,
        format!("Index storage is unavailable: {}", path.display()),
    )
}

fn storage_error(path: &Path, error: io::Error) -> io::Error {
    io::Error::new(
        error.kind(),
        format!("Could not access index storage {}: {error}", path.display()),
    )
}

fn validate_destination(path: &Path, managed: bool) -> io::Result<()> {
    let occupied = exists(path)? || has_sidecars(path)?;
    let parent = path.parent().expect("database parent");
    let contains_other_files =
        managed && exists(parent)? && fs::read_dir(parent)?.next().transpose()?.is_some();
    if occupied || contains_other_files {
        return Err(io::Error::new(
            io::ErrorKind::AlreadyExists,
            format!("Index storage is already occupied: {}", path.display()),
        ));
    }
    Ok(())
}

fn exists(path: &Path) -> io::Result<bool> {
    match fs::symlink_metadata(path) {
        Ok(_) => Ok(true),
        Err(error) if error.kind() == io::ErrorKind::NotFound => Ok(false),
        Err(error) => Err(storage_error(path, error)),
    }
}

fn has_sidecars(path: &Path) -> io::Result<bool> {
    for suffix in SIDECARS {
        if exists(&sidecar(path, suffix))? {
            return Ok(true);
        }
    }
    Ok(false)
}

fn sidecar(path: &Path, suffix: &str) -> PathBuf {
    let mut name = path.as_os_str().to_owned();
    name.push(suffix);
    name.into()
}

fn validate_sidecars(path: &Path) -> io::Result<()> {
    for suffix in SIDECARS {
        let sidecar = sidecar(path, suffix);
        match fs::symlink_metadata(&sidecar) {
            Ok(metadata) if metadata.is_file() && !is_link(&metadata) => {}
            Ok(_) => {
                return Err(storage_error(
                    &sidecar,
                    io::Error::new(
                        io::ErrorKind::InvalidInput,
                        "Expected a regular SQLite sidecar file",
                    ),
                ));
            }
            Err(error) if error.kind() == io::ErrorKind::NotFound => {}
            Err(error) => return Err(storage_error(&sidecar, error)),
        }
    }
    Ok(())
}

fn is_link(metadata: &Metadata) -> bool {
    #[cfg(windows)]
    {
        use std::os::windows::fs::MetadataExt;
        const REPARSE_POINT: u32 = 0x400;
        metadata.file_attributes() & REPARSE_POINT != 0
    }
    #[cfg(not(windows))]
    metadata.is_symlink()
}

type Identity = (u64, u64);

#[derive(Deserialize, PartialEq, Eq, Serialize)]
struct FileStamp {
    identity: Identity,
    len: u64,
    modified: SystemTime,
}

struct SourceStamp {
    database: FileStamp,
    wal: Option<FileStamp>,
}

impl SourceStamp {
    fn read(path: &Path) -> io::Result<Option<Self>> {
        let Some(database) = file_stamp(path)? else {
            return Ok(None);
        };
        Ok(Some(Self {
            database,
            wal: file_stamp(&sidecar(path, "-wal"))?,
        }))
    }

    fn matches(&self, path: &Path) -> io::Result<bool> {
        let Some(current) = Self::read(path)? else {
            return Ok(false);
        };
        // A read-only SQLite connection may create an empty WAL as it opens
        // the database. It cannot add any committed pages to that file.
        let same_wal = self.wal == current.wal
            || (self.wal.is_none() && current.wal.is_some_and(|file| file.len == 0));
        Ok(self.database == current.database && same_wal)
    }
}

fn file_stamp(path: &Path) -> io::Result<Option<FileStamp>> {
    let Some(identity) = file_identity(path)? else {
        return Ok(None);
    };
    let metadata = fs::metadata(path)?;
    Ok(Some(FileStamp {
        identity,
        len: metadata.len(),
        modified: metadata.modified()?,
    }))
}

fn file_identity(path: &Path) -> io::Result<Option<Identity>> {
    match fs::symlink_metadata(path) {
        Ok(metadata) if metadata.is_file() && !is_link(&metadata) => {
            regular_file_identity(path, &metadata).map(Some)
        }
        Ok(_) => Err(io::Error::new(
            io::ErrorKind::InvalidInput,
            format!("Expected a regular index file at {}", path.display()),
        )),
        Err(error) if error.kind() == io::ErrorKind::NotFound => Ok(None),
        Err(error) => Err(storage_error(path, error)),
    }
}

#[cfg(unix)]
fn regular_file_identity(_path: &Path, metadata: &Metadata) -> io::Result<Identity> {
    use std::os::unix::fs::MetadataExt;
    Ok((metadata.dev(), metadata.ino()))
}

#[cfg(windows)]
fn regular_file_identity(path: &Path, _metadata: &Metadata) -> io::Result<Identity> {
    use std::os::windows::fs::OpenOptionsExt;
    use std::os::windows::io::AsRawHandle;
    use windows_sys::Win32::Storage::FileSystem::{
        BY_HANDLE_FILE_INFORMATION, FILE_FLAG_OPEN_REPARSE_POINT, FILE_READ_ATTRIBUTES,
        FILE_SHARE_DELETE, FILE_SHARE_READ, FILE_SHARE_WRITE, GetFileInformationByHandle,
    };

    let file = OpenOptions::new()
        .access_mode(FILE_READ_ATTRIBUTES)
        .share_mode(FILE_SHARE_READ | FILE_SHARE_WRITE | FILE_SHARE_DELETE)
        .custom_flags(FILE_FLAG_OPEN_REPARSE_POINT)
        .open(path)?;
    let mut details = BY_HANDLE_FILE_INFORMATION::default();
    // SAFETY: the file owns a valid handle and details is a writable record.
    if unsafe { GetFileInformationByHandle(file.as_raw_handle(), &mut details) } == 0 {
        return Err(io::Error::last_os_error());
    }
    Ok((
        u64::from(details.dwVolumeSerialNumber),
        (u64::from(details.nFileIndexHigh) << 32) | u64::from(details.nFileIndexLow),
    ))
}

fn remove_if_unchanged(path: &Path, identity: &Identity) -> io::Result<bool> {
    // A live WAL or reader may still need the old snapshot. Leave the entire
    // source in place rather than deleting any of its SQLite sidecars.
    if has_sidecars(path)? || identity.1 == 0 || file_identity(path)?.as_ref() != Some(identity) {
        return Ok(false);
    }
    fs::remove_file(path)?;
    Ok(true)
}

fn retire_source(path: &Path, stamp: &SourceStamp) -> io::Result<bool> {
    if !stamp.matches(path)? || exists(&sidecar(path, "-journal"))? {
        return Ok(false);
    }
    validate_sidecars(path)?;
    let old = Connection::open_with_flags(
        path,
        OpenFlags::SQLITE_OPEN_READ_WRITE
            | OpenFlags::SQLITE_OPEN_NOFOLLOW
            | OpenFlags::SQLITE_OPEN_NO_MUTEX,
    )
    .map_err(io::Error::other)?;
    old.busy_timeout(Duration::ZERO).map_err(io::Error::other)?;
    old.set_db_config(DbConfig::SQLITE_DBCONFIG_NO_CKPT_ON_CLOSE, true)
        .map_err(io::Error::other)?;
    // Load the existing WAL in normal locking mode first so SQLite maps and
    // can remove its shared-memory file during the mode transition.
    old.query_row("SELECT 1 FROM sqlite_schema LIMIT 1", [], |_| Ok(()))
        .map_err(io::Error::other)?;
    // Recheck the snapshot under SQLite's exclusive lock. Closing after a
    // failed check must leave the WAL alone.
    old.execute_batch("PRAGMA locking_mode=EXCLUSIVE; BEGIN EXCLUSIVE")
        .map_err(io::Error::other)?;
    if !stamp.matches(path)? {
        return Ok(false);
    }
    old.execute_batch("COMMIT").map_err(io::Error::other)?;
    // This transition checkpoints committed pages and removes SQLite's
    // sidecars. A busy reader or full source disk leaves the source in place.
    let mode = old
        .query_row("PRAGMA journal_mode=DELETE", [], |row| {
            row.get::<_, String>(0)
        })
        .map_err(io::Error::other)?;
    if mode != "delete" {
        return Ok(false);
    }
    drop(old);
    remove_if_unchanged(path, &stamp.database.identity)
}

fn sync_directory(path: &Path) -> io::Result<()> {
    #[cfg(unix)]
    fs::File::open(path)?.sync_all()?;
    #[cfg(not(unix))]
    {
        // std I/O does not expose a portable Windows directory flush. Files
        // themselves are flushed and settings publication is atomic.
        let _ = path;
    }
    Ok(())
}

struct Rollback {
    path: PathBuf,
    identity: Identity,
    published: bool,
}

impl Rollback {
    fn new(path: &Path) -> io::Result<Self> {
        let identity = file_identity(path)?.ok_or_else(|| unavailable(path))?;
        Ok(Self {
            path: path.to_owned(),
            identity,
            published: false,
        })
    }
}

impl Drop for Rollback {
    fn drop(&mut self) {
        if !self.published {
            let _ = remove_if_unchanged(&self.path, &self.identity);
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::service::{
        configured_db_path, load_settings, refresh_once, save_settings, settings_path,
    };

    fn indexed_fixture() -> (tempfile::TempDir, PathBuf, Settings) {
        let fixture = tempfile::tempdir().unwrap();
        let state = fixture.path().join("state");
        let root = fixture.path().join("sources");
        fs::create_dir(&root).unwrap();
        fs::write(root.join("retained-proof.txt"), b"fixture").unwrap();
        let settings = Settings {
            roots: vec![root],
            ..Settings::default()
        };
        save_settings(&state, &settings).unwrap();
        let mut index = Index::open(&db_path_for(&state, &settings)).unwrap();
        index
            .rebuild(&settings.roots, &AtomicBool::new(false))
            .unwrap();
        (fixture, state, settings)
    }

    fn write_wal(path: &Path, sql: &str) {
        let writer = Connection::open(path).unwrap();
        writer
            .set_db_config(DbConfig::SQLITE_DBCONFIG_NO_CKPT_ON_CLOSE, true)
            .unwrap();
        writer.pragma_update(None, "wal_autocheckpoint", 0).unwrap();
        writer.execute_batch(sql).unwrap();
        drop(writer);
        assert!(fs::metadata(sidecar(path, "-wal")).unwrap().len() > 0);
    }

    const CREATE_WAL_ROW: &str = "CREATE TABLE move_fixture (message TEXT);
                                INSERT INTO move_fixture VALUES ('committed before move');";

    #[test]
    fn relocation_copies_wal_only_rows_and_reclaims_the_idle_source() {
        let (fixture, state, settings) = indexed_fixture();
        let source = configured_db_path(&state).unwrap();
        let before = fs::read(&source).unwrap();
        write_wal(&source, CREATE_WAL_ROW);
        assert_eq!(fs::read(&source).unwrap(), before);
        let next = Settings {
            index_directory: Some(fixture.path().to_owned()),
            ..settings
        };
        save_settings(&state, &next).unwrap();
        assert!(!source.exists());
        assert!(!has_sidecars(&source).unwrap());
        assert!(retained_copy(&state).unwrap().is_none());
        let destination = configured_db_path(&state).unwrap();
        let reader =
            Connection::open_with_flags(&destination, OpenFlags::SQLITE_OPEN_READ_ONLY).unwrap();
        let message: String = reader
            .query_row("SELECT message FROM move_fixture", [], |row| row.get(0))
            .unwrap();
        assert_eq!(message, "committed before move");
    }

    #[test]
    fn cleanup_preserves_a_wal_that_changed_since_the_snapshot() {
        let (_fixture, state, _) = indexed_fixture();
        let source = configured_db_path(&state).unwrap();
        write_wal(&source, CREATE_WAL_ROW);
        let stamp = SourceStamp::read(&source).unwrap().unwrap();
        let database = fs::read(&source).unwrap();
        write_wal(&source, "INSERT INTO move_fixture VALUES ('new commit');");
        let wal = sidecar(&source, "-wal");
        let current_wal = fs::read(&wal).unwrap();
        assert_eq!(fs::read(&source).unwrap(), database);
        assert!(!retire_source(&source, &stamp).unwrap());
        assert_eq!(fs::read(&wal).unwrap(), current_wal);
    }

    #[test]
    fn move_retires_idle_wal_and_copies_searchable_snapshot() {
        let (fixture, state, settings) = indexed_fixture();
        let source = db_path_for(&state, &settings);
        {
            let reader = Index::open_read_only(&source).unwrap();
            assert_eq!(reader.search("retained-proof", 10).unwrap().len(), 1);
        }
        let next = Settings {
            index_directory: Some(fixture.path().to_owned()),
            ..settings
        };
        validate_storage_destination(&state, &next).unwrap();
        assert!(!db_path_for(&state, &next).exists());
        save_settings(&state, &next).unwrap();
        assert!(!source.exists());
        assert!(!has_sidecars(&source).unwrap());
        assert!(retained_copy(&state).unwrap().is_none());
        let reader = Index::open_read_only(&configured_db_path(&state).unwrap()).unwrap();
        assert_eq!(reader.search("retained-proof", 10).unwrap().len(), 1);
    }

    #[test]
    fn a_failed_settings_publication_retains_source_and_rolls_back_destination() {
        let (fixture, state, settings) = indexed_fixture();
        let source = db_path_for(&state, &settings);
        let next = Settings {
            index_directory: Some(fixture.path().to_owned()),
            ..settings.clone()
        };
        fs::remove_file(settings_path(&state)).unwrap();
        fs::create_dir(settings_path(&state)).unwrap();
        let current = StoredSettings {
            settings,
            index_store_id: None,
        };
        assert!(relocate(&state, &current, &next).is_err());
        assert!(source.is_file());
        assert!(!db_path_for(&state, &next).exists());
        assert!(!marker_path(&db_path_for(&state, &next)).exists());
        assert_eq!(
            Index::open_read_only(&source)
                .unwrap()
                .search("retained-proof", 10)
                .unwrap()
                .len(),
            1
        );
    }

    #[test]
    fn a_reader_with_an_active_snapshot_keeps_the_old_copy() {
        let (fixture, state, settings) = indexed_fixture();
        let source = configured_db_path(&state).unwrap();
        write_wal(&source, CREATE_WAL_ROW);
        let reader =
            Connection::open_with_flags(&source, OpenFlags::SQLITE_OPEN_READ_ONLY).unwrap();
        reader.execute_batch("BEGIN").unwrap();
        let roots: i64 = reader
            .query_row("SELECT count(*) FROM roots", [], |row| row.get(0))
            .unwrap();
        assert_eq!(roots, 1);
        let next = Settings {
            index_directory: Some(fixture.path().to_owned()),
            ..settings
        };
        save_settings(&state, &next).unwrap();
        assert_eq!(retained_copy(&state).unwrap(), Some(source.clone()));
        assert!(source.exists());
        let destination = configured_db_path(&state).unwrap();
        assert_ne!(destination, source);
        assert_eq!(
            Index::open_read_only(&destination)
                .unwrap()
                .search("retained-proof", 10)
                .unwrap()
                .len(),
            1
        );
    }

    #[test]
    fn custom_storage_is_claimed_before_indexing_and_never_recreated_when_missing() {
        let fixture = tempfile::tempdir().unwrap();
        let state = fixture.path().join("state");
        let contenders_state = fixture.path().join("other-state");
        let next = Settings {
            index_directory: Some(fixture.path().to_owned()),
            ..Settings::default()
        };
        assert_eq!(
            configured_db_path(&state).unwrap(),
            db_path_for(&state, &Settings::default())
        );
        save_settings(&state, &next).unwrap();
        assert_eq!(
            save_settings(&contenders_state, &next).unwrap_err().kind(),
            io::ErrorKind::AlreadyExists,
        );
        let database = configured_db_path(&state).unwrap();
        assert_eq!(
            Index::open_read_only(&database)
                .unwrap()
                .stats()
                .unwrap()
                .entries,
            0
        );
        fs::remove_file(database).unwrap();
        assert_eq!(
            configured_db_path(&state).unwrap_err().kind(),
            io::ErrorKind::NotFound
        );
        assert_eq!(load_settings(&state).unwrap(), next);
    }

    #[test]
    fn a_valid_store_on_a_different_medium_does_not_match_the_profile() {
        let fixture = tempfile::tempdir().unwrap();
        let state = fixture.path().join("first-profile");
        let second_state = fixture.path().join("second-profile");
        let mounted = fixture.path().join("mounted");
        let first = fixture.path().join("first-volume");
        let second = fixture.path().join("second-volume");
        fs::create_dir(&mounted).unwrap();
        fs::create_dir(&second).unwrap();
        let original = Settings {
            index_directory: Some(mounted.clone()),
            ..Settings::default()
        };
        let foreign_settings = Settings {
            index_directory: Some(second.clone()),
            ..Settings::default()
        };
        save_settings(&state, &original).unwrap();
        save_settings(&second_state, &foreign_settings).unwrap();
        let first_id = load_stored_settings(&state)
            .unwrap()
            .index_store_id
            .unwrap();
        let second_id = load_stored_settings(&second_state)
            .unwrap()
            .index_store_id
            .unwrap();
        assert_ne!(first_id, second_id);

        fs::rename(&mounted, &first).unwrap();
        fs::rename(&second, &mounted).unwrap();
        let foreign = db_path_for(&state, &original);
        let foreign_bytes = fs::read(&foreign).unwrap();
        let profile_bytes = fs::read(settings_path(&state)).unwrap();
        let edited = Settings {
            roots: vec![fixture.path().to_owned()],
            ..original.clone()
        };
        assert_eq!(
            configured_db_path(&state).unwrap_err().kind(),
            io::ErrorKind::InvalidData
        );
        assert!(refresh_once(&state, &[], &AtomicBool::new(false)).is_err());
        assert!(save_settings(&state, &edited).is_err());
        assert!(save_settings(&state, &Settings::default()).is_err());
        assert_eq!(fs::read(&foreign).unwrap(), foreign_bytes);
        assert!(!has_sidecars(&foreign).unwrap());
        assert_eq!(fs::read(settings_path(&state)).unwrap(), profile_bytes);

        fs::rename(&mounted, &second).unwrap();
        fs::rename(&first, &mounted).unwrap();
        save_settings(&state, &edited).unwrap();
        assert_eq!(
            load_stored_settings(&state).unwrap().index_store_id,
            Some(first_id.clone())
        );
        assert_eq!(read_store_id(&marker_path(&foreign)).unwrap(), first_id);
        let defaults = Settings {
            index_directory: None,
            ..edited.clone()
        };
        save_settings(&state, &defaults).unwrap();
        assert!(
            load_stored_settings(&state)
                .unwrap()
                .index_store_id
                .is_none()
        );
        assert!(!marker_path(&foreign).exists());
        save_settings(&state, &edited).unwrap();
        assert_ne!(
            load_stored_settings(&state).unwrap().index_store_id,
            Some(first_id)
        );
    }

    #[test]
    fn a_missing_identity_is_never_adopted() {
        let fixture = tempfile::tempdir().unwrap();
        let state = fixture.path().join("profile");
        let settings = Settings {
            index_directory: Some(fixture.path().to_owned()),
            ..Settings::default()
        };
        save_settings(&state, &settings).unwrap();
        let path = db_path_for(&state, &settings);
        let marker = marker_path(&path);
        let id = fs::read(&marker).unwrap();
        fs::remove_file(&marker).unwrap();
        assert!(configured_db_path(&state).is_err());
        assert!(save_settings(&state, &settings).is_err());
        assert!(!marker.exists());

        fs::write(&marker, id).unwrap();
        write_settings_file(&state, &settings, None).unwrap();
        assert!(configured_db_path(&state).is_err());
        assert!(save_settings(&state, &settings).is_err());
        assert!(
            load_stored_settings(&state)
                .unwrap()
                .index_store_id
                .is_none()
        );
    }

    #[test]
    fn retained_note_only_reports_a_distinct_unchanged_file() {
        let (fixture, state, _) = indexed_fixture();
        let active = configured_db_path(&state).unwrap();
        let note = |path: &Path| {
            let record = RetainedIndex {
                path: Encoded::from_path(path),
                file: file_stamp(path).unwrap().unwrap(),
            };
            fs::write(
                state.join(RETAINED_COPY),
                serde_json::to_vec(&record).unwrap(),
            )
            .unwrap();
        };
        note(&active);
        assert!(retained_copy(&state).unwrap().is_none());
        let old = fixture.path().join("old.sqlite");
        fs::write(&old, b"retired").unwrap();
        note(&old);
        assert_eq!(retained_copy(&state).unwrap(), Some(old.clone()));
        fs::rename(&old, fixture.path().join("retired.sqlite")).unwrap();
        assert!(retained_copy(&state).unwrap().is_none());
        fs::write(&old, b"retired").unwrap();
        assert!(retained_copy(&state).unwrap().is_none());
    }
}
