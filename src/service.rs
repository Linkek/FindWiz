//! Per-user settings, coordinated index writers and background refresh.

mod startup;
mod status;
mod storage;

use std::collections::BTreeSet;
use std::env;
use std::error::Error;
use std::fs::{self, File, OpenOptions};
use std::io::{self, Write};
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicBool, AtomicU64, Ordering};
use std::sync::mpsc::{self, RecvTimeoutError};
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant, SystemTime};

use fs2::FileExt;
use notify::event::ModifyKind;
use notify::{Config, EventKind, RecursiveMode, Watcher};
use serde::{Deserialize, Serialize};

use crate::index::boundary::Mounts;
use crate::index::{
    FileChanges, Index, IndexError, IndexProgress, MemoryPin, RebuildReport, normalize_root,
    readable_root,
};
use crate::native_paths;

pub use startup::{login_state, set_login_startup};
pub use status::{BackgroundStatus, background_status};
pub use storage::compact_configured_index;

pub type ServiceError = Box<dyn Error + Send + Sync>;

const RECONCILE_INTERVAL: Duration = Duration::from_secs(24 * 60 * 60);
const UNWATCHED_INTERVAL: Duration = Duration::from_secs(60);
const WATCH_DELAY: Duration = Duration::from_millis(300);
const SETTINGS_INTERVAL: Duration = Duration::from_secs(2);
const WAL_RETRY_INTERVAL: Duration = Duration::from_secs(60);
const RETRY_DELAY: Duration = Duration::from_secs(30);
const WRITER_RETRY_DELAY: Duration = Duration::from_secs(1);
const MAX_PENDING_PATHS: usize = 4_096;
const REFRESH_REQUEST: &str = "refresh.request";

#[derive(Debug)]
pub enum BackgroundEvent {
    Checking(Option<PathBuf>),
    Progress(IndexProgress),
    Unavailable(Vec<(PathBuf, String)>),
    Updated(Option<RebuildReport>),
    Failed(String),
}

#[derive(Clone, Debug, Default, PartialEq, Eq, Deserialize, Serialize)]
#[serde(default)]
pub struct Settings {
    #[serde(with = "native_paths")]
    pub roots: Vec<PathBuf>,
    #[serde(
        default,
        with = "native_paths::optional",
        skip_serializing_if = "Option::is_none"
    )]
    pub index_directory: Option<PathBuf>,
}

#[derive(Default, Deserialize, Serialize)]
struct StoredSettings {
    #[serde(flatten)]
    settings: Settings,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    index_store_id: Option<String>,
}

fn state_dir_override() -> Option<(&'static str, std::ffi::OsString)> {
    ["SEARCHWIZ_STATE_DIR", "FINDWIZ_STATE_DIR"]
        .into_iter()
        .find_map(|name| env::var_os(name).map(|path| (name, path)))
}

pub fn has_state_dir_override() -> bool {
    state_dir_override().is_some()
}

pub fn state_dir() -> io::Result<PathBuf> {
    if let Some((name, dir)) = state_dir_override() {
        let dir = PathBuf::from(dir);
        if !dir.is_absolute() {
            return Err(io::Error::other(format!(
                "{name} must be an absolute path."
            )));
        }
        return Ok(dir);
    }
    default_state_dir()
}

// Keep the original FindWiz location so upgrades reopen the same settings,
// locks and index, including existing external storage.
#[cfg(windows)]
fn default_state_dir() -> io::Result<PathBuf> {
    absolute_env("LOCALAPPDATA")
        .map(|dir| dir.join("FindWiz"))
        .ok_or_else(|| io::Error::other("Windows did not report a local AppData directory."))
}

#[cfg(target_os = "macos")]
fn default_state_dir() -> io::Result<PathBuf> {
    Ok(home_dir()?.join("Library/Application Support/FindWiz"))
}

#[cfg(all(unix, not(target_os = "macos")))]
fn default_state_dir() -> io::Result<PathBuf> {
    let dir = match absolute_env("XDG_STATE_HOME") {
        Some(dir) => dir,
        None => home_dir()?.join(".local/state"),
    };
    Ok(dir.join("findwiz"))
}

#[cfg(not(all(unix, target_os = "macos")))]
fn absolute_env(key: &str) -> Option<PathBuf> {
    env::var_os(key)
        .map(PathBuf::from)
        .filter(|path| path.is_absolute())
}

fn home_dir() -> io::Result<PathBuf> {
    env::home_dir()
        .filter(|path| path.is_absolute() && path.parent().is_some())
        .ok_or_else(|| io::Error::other("Could not locate the current user's home directory."))
}

pub fn suggested_roots() -> Vec<PathBuf> {
    let Ok(home) = home_dir() else {
        return Vec::new();
    };
    [
        "Documents",
        "Desktop",
        "Downloads",
        "Pictures",
        "Music",
        "Videos",
    ]
    .into_iter()
    .map(|name| home.join(name))
    .chain([home.clone()])
    .filter(|path| path.is_dir())
    .collect()
}

pub fn resolve_roots(roots: &[PathBuf]) -> io::Result<Vec<PathBuf>> {
    let mut resolved = Vec::with_capacity(roots.len());
    for root in roots {
        let path = std::path::absolute(root)?;
        if !path.is_dir() {
            return Err(io::Error::new(
                io::ErrorKind::NotFound,
                format!(
                    "Index root is unavailable or is not a directory: {}",
                    path.display()
                ),
            ));
        }
        if !resolved.contains(&path) {
            resolved.push(path);
        }
    }
    Ok(resolved)
}

pub fn settings_path(dir: &Path) -> PathBuf {
    dir.join("settings.json")
}

pub fn db_path_for(dir: &Path, settings: &Settings) -> PathBuf {
    match &settings.index_directory {
        Some(base) => base.join(".findwiz-index").join("index.sqlite3"),
        None => dir.join("index.sqlite3"),
    }
}

/// Previous database retained when its handles could not be released after a move.
pub fn retained_copy(dir: &Path) -> io::Result<Option<PathBuf>> {
    storage::retained_copy(dir)
}

pub fn validate_storage_destination(dir: &Path, settings: &Settings) -> io::Result<()> {
    storage::validate_storage_destination(dir, settings)
}

pub fn checked_db_path_for(dir: &Path, settings: &Settings) -> io::Result<PathBuf> {
    checked_db_location_for(dir, settings).map(|(path, _)| path)
}

pub fn checked_db_location_for(
    dir: &Path,
    settings: &Settings,
) -> io::Result<(PathBuf, Option<String>)> {
    let stored = load_stored_settings(dir)?;
    if stored.settings.index_directory != settings.index_directory {
        return Err(settings_changed());
    }
    let path = storage::existing_database_path(dir, &stored)?;
    Ok((path, stored.index_store_id))
}

pub fn configured_db_path(dir: &Path) -> io::Result<PathBuf> {
    storage::existing_database_path(dir, &load_stored_settings(dir)?)
}

thread_local! {
    // Opening an index loads its tree into memory. A background thread pins
    // that memory between change batches; each batch still opens and closes
    // its own connection, so moving or compacting the file is never blocked.
    static PINNED: std::cell::RefCell<Option<MemoryPin>> = const { std::cell::RefCell::new(None) };
}

/// Release the pinned index memory of this thread, for example after the
/// settings change.
fn release_writer() {
    PINNED.with_borrow_mut(|pinned| *pinned = None);
}

fn with_configured_index<T>(
    dir: &Path,
    expected: Option<&Settings>,
    pin: bool,
    work: impl FnOnce(&mut Index) -> Result<T, ServiceError>,
) -> Result<T, ServiceError> {
    let stored = load_stored_settings(dir)?;
    if expected.is_some_and(|expected| *expected != stored.settings) {
        return Err(settings_changed().into());
    }
    let path = storage::existing_database_path(dir, &stored)?;
    let managed = path.parent().expect("index path has a parent");
    let mut index = Index::open(&path)?;
    index.exclude_directory(dir)?;
    if stored.settings.index_directory.is_some() {
        index.exclude_directory(managed)?;
    }
    if pin {
        PINNED.with_borrow_mut(|pinned| *pinned = index.pin_memory());
    }
    work(&mut index)
}

/// Open the configured index for searching. An index in an older format is
/// converted first when no other process is writing it; otherwise the
/// running writer converts it and search reports that it is converting.
pub fn open_search_index(dir: &Path) -> Result<Option<Index>, ServiceError> {
    let path = configured_db_path(dir)?;
    if !path.try_exists()? {
        return Ok(None);
    }
    let index = Index::open_read_only(&path)?;
    if index.needs_upgrade()?
        && let Ok(_writer) = lock_writer(dir)
    {
        drop(Index::open(&path)?);
        return Ok(Some(Index::open_read_only(&path)?));
    }
    Ok(Some(index))
}

pub fn load_settings(dir: &Path) -> io::Result<Settings> {
    load_stored_settings(dir).map(|stored| stored.settings)
}

fn load_stored_settings(dir: &Path) -> io::Result<StoredSettings> {
    match fs::read(settings_path(dir)) {
        Ok(data) => {
            let mut stored: StoredSettings =
                serde_json::from_slice(&data).map_err(io::Error::other)?;
            if stored
                .settings
                .index_directory
                .as_deref()
                .is_some_and(|p| !p.is_absolute())
            {
                return Err(io::Error::other(
                    "The configured index folder must be an absolute path",
                ));
            }
            if stored.settings.index_directory.is_none() {
                stored.index_store_id = None;
            }
            Ok(stored)
        }
        Err(error) if error.kind() == io::ErrorKind::NotFound => Ok(StoredSettings::default()),
        Err(error) => Err(error),
    }
}

pub fn save_settings(dir: &Path, settings: &Settings) -> io::Result<()> {
    save_checked(dir, None, settings)
}

pub fn save_settings_if_current(
    dir: &Path,
    expected: &Settings,
    settings: &Settings,
) -> io::Result<()> {
    save_checked(dir, Some(expected), settings)
}

fn save_checked(dir: &Path, expected: Option<&Settings>, settings: &Settings) -> io::Result<()> {
    if settings
        .index_directory
        .as_deref()
        .is_some_and(|p| !p.is_absolute())
    {
        return Err(io::Error::other(
            "The selected index folder must be an absolute path",
        ));
    }
    if settings.roots.iter().any(|root| !root.is_absolute()) {
        return Err(io::Error::other("Index roots must be absolute paths."));
    }
    prepare_state_dir(dir)?;
    let _settings_lock = lock(dir, "settings.lock")?.ok_or_else(|| {
        io::Error::new(
            io::ErrorKind::WouldBlock,
            "Another process is changing SearchWiz settings",
        )
    })?;
    let current = load_stored_settings(dir)?;
    if expected.is_some_and(|expected| *expected != current.settings) {
        return Err(settings_changed());
    }
    if current.settings.index_directory != settings.index_directory {
        let _writer = lock_writer(dir)?;
        return storage::relocate(dir, &current, settings);
    }
    if settings.index_directory.is_some() {
        storage::existing_database_path(dir, &current)?;
    }
    write_settings_file(dir, settings, current.index_store_id)
}

fn settings_changed() -> io::Error {
    io::Error::new(
        io::ErrorKind::WouldBlock,
        "SearchWiz settings changed. Reopen Settings and try again.",
    )
}

fn write_settings_file(
    dir: &Path,
    settings: &Settings,
    index_store_id: Option<String>,
) -> io::Result<()> {
    let data = serde_json::to_vec_pretty(&StoredSettings {
        settings: settings.clone(),
        index_store_id,
    })
    .map_err(io::Error::other)?;
    write_atomic(&settings_path(dir), &data)
}

pub fn prepare_state_dir(dir: &Path) -> io::Result<()> {
    if !dir.is_absolute() {
        return Err(io::Error::other(
            "The SearchWiz state directory must be absolute.",
        ));
    }
    let mut builder = fs::DirBuilder::new();
    builder.recursive(true);
    #[cfg(unix)]
    {
        use std::os::unix::fs::DirBuilderExt;
        builder.mode(0o700);
    }
    builder.create(dir)
}

fn write_atomic(path: &Path, content: &[u8]) -> io::Result<()> {
    let parent = path
        .parent()
        .ok_or_else(|| io::Error::other("No parent directory."))?;
    let mut temp = tempfile::NamedTempFile::new_in(parent)?;
    temp.write_all(content)?;
    temp.as_file().sync_all()?;
    temp.persist(path).map_err(|error| error.error)?;
    Ok(())
}

fn lock(dir: &Path, name: &str) -> io::Result<Option<File>> {
    let file = OpenOptions::new()
        .read(true)
        .write(true)
        .create(true)
        .truncate(false)
        .open(dir.join(name))?;
    match FileExt::try_lock_exclusive(&file) {
        Ok(()) => Ok(Some(file)),
        Err(error) if error.raw_os_error() == fs2::lock_contended_error().raw_os_error() => {
            Ok(None)
        }
        Err(error) => Err(error),
    }
}

pub fn background_running(dir: &Path) -> io::Result<bool> {
    if !dir.join("background.lock").exists() {
        return Ok(false);
    }
    Ok(lock(dir, "background.lock")?.is_none())
}

pub fn refresh_once(
    dir: &Path,
    roots: &[PathBuf],
    cancel: &AtomicBool,
) -> Result<RebuildReport, ServiceError> {
    refresh_once_with_progress(dir, roots, cancel, |_| {})
}

pub fn refresh_once_with_progress(
    dir: &Path,
    roots: &[PathBuf],
    cancel: &AtomicBool,
    progress: impl FnMut(IndexProgress),
) -> Result<RebuildReport, ServiceError> {
    let _lock = lock_writer(dir)?;
    with_configured_index(dir, None, false, |index| {
        Ok(index.rebuild_live(roots, cancel, progress)?)
    })
}

/// Nudge the current watcher, including one running in another process.
pub fn request_refresh(dir: &Path) -> io::Result<()> {
    static SEQUENCE: AtomicU64 = AtomicU64::new(0);
    prepare_state_dir(dir)?;
    let request = format!(
        "{:?}:{}:{}",
        SystemTime::now(),
        std::process::id(),
        SEQUENCE.fetch_add(1, Ordering::Relaxed),
    );
    write_atomic(&dir.join(REFRESH_REQUEST), request.as_bytes())
}

fn lock_writer(dir: &Path) -> io::Result<File> {
    prepare_state_dir(dir)?;
    lock(dir, "index-writer.lock")?.ok_or_else(|| {
        io::Error::new(
            io::ErrorKind::WouldBlock,
            "Another SearchWiz refresh is in progress.",
        )
    })
}

#[derive(Default)]
struct Pending {
    all: bool,
    roots: BTreeSet<PathBuf>,
    paths: BTreeSet<PathBuf>,
}

impl Pending {
    fn reconcile(&mut self) {
        self.all = true;
        self.paths.clear();
        self.roots.clear();
    }
}

fn watch_key(path: &Path) -> PathBuf {
    #[cfg(windows)]
    {
        // Windows notification paths and canonical paths need not use the
        // same verbatim syntax or drive/directory casing.
        let text = path.to_string_lossy().to_lowercase();
        if let Some(unc) = text.strip_prefix(r"\\?\unc\") {
            return PathBuf::from(format!(r"\\{unc}"));
        }
        PathBuf::from(text.strip_prefix(r"\\?\").unwrap_or(&text))
    }
    #[cfg(not(windows))]
    path.to_owned()
}

fn record_event(
    event: notify::Result<notify::Event>,
    states: &[PathBuf],
    roots: &[(PathBuf, PathBuf)],
    pending: &mut Pending,
) -> bool {
    if pending.all {
        return false;
    }
    let event = match event {
        Ok(event) if !event.need_rescan() && !event.paths.is_empty() => event,
        _ => {
            pending.reconcile();
            return true;
        }
    };
    if matches!(
        event.kind,
        EventKind::Access(_) | EventKind::Modify(ModifyKind::Data(_) | ModifyKind::Metadata(_))
    ) {
        // Search records filenames and entry kinds. Reading or modifying the
        // content of an existing entry does not change either.
        return false;
    }
    // ReadDirectoryChangesW reports content and timestamp updates as this
    // generic event. Windows reports name changes with separate event kinds.
    #[cfg(windows)]
    if matches!(event.kind, EventKind::Modify(ModifyKind::Any)) {
        return false;
    }
    let mut changed = false;
    for path in event.paths {
        let key = watch_key(&path);
        if states.iter().any(|state| key.starts_with(state)) {
            continue;
        }
        if roots.iter().any(|(_, root_key)| {
            &key == root_key
                || (root_key.starts_with(&key)
                    && matches!(
                        event.kind,
                        EventKind::Create(_)
                            | EventKind::Remove(_)
                            | EventKind::Modify(ModifyKind::Name(_))
                    ))
        }) {
            pending.reconcile();
            return true;
        }
        let Some((root, _)) = roots
            .iter()
            .filter(|(_, root_key)| key.starts_with(root_key))
            .max_by_key(|(_, root_key)| root_key.as_os_str().len())
        else {
            continue;
        };
        pending.roots.insert(root.clone());
        changed = true;
        pending.paths.insert(path);
        if pending.paths.len() > MAX_PENDING_PATHS {
            pending.reconcile();
            break;
        }
    }
    changed
}

fn start_watcher(
    settings: &Settings,
    state: &Path,
    pending: &Arc<Mutex<Pending>>,
    changed: &mpsc::SyncSender<()>,
) -> (Option<notify::RecommendedWatcher>, Vec<PathBuf>) {
    let roots = &settings.roots;
    if roots.is_empty() {
        return (None, Vec::new());
    }
    let mut states = vec![watch_key(state)];
    if let Ok(physical) = fs::canonicalize(state) {
        states.push(watch_key(&physical));
    }
    if settings.index_directory.is_some() {
        let managed = db_path_for(state, settings);
        let folder = managed.parent().expect("index path has a parent");
        states.push(watch_key(folder));
        if let Ok(physical) = fs::canonicalize(folder) {
            states.push(watch_key(&physical));
        }
    }
    let watched: Vec<_> = roots
        .iter()
        .map(|root| {
            let physical = normalize_root(root).unwrap_or_else(|_| root.clone());
            (root.clone(), watch_key(&physical))
        })
        .collect();
    let root_parents: BTreeSet<_> = roots
        .iter()
        .map(|root| normalize_root(root).unwrap_or_else(|_| root.clone()))
        .filter_map(|root| root.parent().map(Path::to_owned))
        .filter(|parent| {
            let key = watch_key(parent);
            watched.iter().all(|(_, root)| !key.starts_with(root))
        })
        .collect();
    let pending = Arc::clone(pending);
    let changed = changed.clone();
    let mut watcher = match notify::RecommendedWatcher::new(
        move |event| {
            let mut pending = pending.lock().unwrap_or_else(|error| error.into_inner());
            if record_event(event, &states, &watched, &mut pending) {
                let _ = changed.try_send(());
            }
        },
        Config::default().with_follow_symlinks(false),
    ) {
        Ok(watcher) => watcher,
        Err(error) => {
            eprintln!("SearchWiz is using periodic refresh because watching failed: {error}");
            return (None, roots.to_vec());
        }
    };
    let unwatched = watch_roots(&mut watcher, roots);
    // Keep an eye on the selected folder name itself. Recursive watches can
    // detach when a folder is moved or removed and cannot see its replacement.
    for parent in root_parents {
        let _ = watcher.watch(&parent, RecursiveMode::NonRecursive);
    }
    (Some(watcher), unwatched)
}

fn watch_roots(watcher: &mut notify::RecommendedWatcher, roots: &[PathBuf]) -> Vec<PathBuf> {
    let mounts = Mounts::read();
    roots
        .iter()
        .filter_map(|root| {
            let physical = normalize_root(root).unwrap_or_else(|_| root.clone());
            // Recursive inotify registration traverses the subtree itself.
            // Reconcile roots with nested mounts via the scoped index crawl.
            if !mounts.supports_recursive_watch(&physical) {
                return Some(root.clone());
            }
            watcher
                .watch(&physical, RecursiveMode::Recursive)
                .err()
                .map(|error| {
                    eprintln!("SearchWiz could not watch {}: {error}", root.display());
                    root.clone()
                })
        })
        .collect()
}

pub fn run_background(dir: &Path, cancel: &AtomicBool) -> Result<(), ServiceError> {
    run_background_with_events(dir, cancel, |_| {})
}

pub fn run_background_with_events(
    dir: &Path,
    cancel: &AtomicBool,
    on_event: impl FnMut(BackgroundEvent),
) -> Result<(), ServiceError> {
    run_background_inner(dir, cancel, false, on_event)
}

pub fn run_login_background(dir: &Path, cancel: &AtomicBool) -> Result<(), ServiceError> {
    run_background_inner(dir, cancel, true, |_| {})
}

fn apply_changes(dir: &Path, changes: Pending, cancel: &AtomicBool) -> Result<bool, ServiceError> {
    let _lock = lock_writer(dir)?;
    with_configured_index(dir, None, true, |index| {
        let paths: Vec<_> = changes.paths.into_iter().collect();
        match index.apply_file_changes(&paths, cancel)? {
            FileChanges::Applied { changed } => Ok(changed != 0),
            FileChanges::RebuildRequired => {
                for root in changes.roots {
                    index.refresh_root(&root, cancel)?;
                }
                Ok(true)
            }
        }
    })
}

fn refresh_available(
    dir: &Path,
    settings: &Settings,
    cancel: &AtomicBool,
    on_event: &mut dyn FnMut(BackgroundEvent),
) -> Result<(RebuildReport, BTreeSet<PathBuf>), ServiceError> {
    let _lock = lock_writer(dir)?;
    let mut available = Vec::new();
    let mut unavailable = Vec::new();
    let mounts = Mounts::read();
    for root in &settings.roots {
        if cancel.load(Ordering::Relaxed) {
            return Err(IndexError::Cancelled.into());
        }
        if mounts.is_network(root) {
            on_event(BackgroundEvent::Checking(Some(root.clone())));
        }
        match readable_root(root) {
            Ok(path) => available.push((root, path)),
            Err(IndexError::Root { source, .. }) => {
                unavailable.push((root.clone(), source.to_string()));
            }
            Err(error) => return Err(error.into()),
        }
    }
    let mut report = with_configured_index(dir, Some(settings), true, |index| {
        loop {
            on_event(BackgroundEvent::Unavailable(unavailable.clone()));
            let paths: Vec<_> = available.iter().map(|(_, path)| path.clone()).collect();
            let result = index.rebuild_live(&paths, cancel, |progress| {
                on_event(BackgroundEvent::Progress(progress));
            });
            match result {
                Ok(report) => break Ok(report),
                Err(IndexError::Root { path, source }) => {
                    let Some(position) = available.iter().position(|(_, root)| root == &path)
                    else {
                        return Err(IndexError::Root { path, source }.into());
                    };
                    let (root, _) = available.remove(position);
                    unavailable.push((root.clone(), source.to_string()));
                }
                Err(error) => return Err(error.into()),
            }
        }
    })?;
    for (root, error) in &unavailable {
        report.issue(root, error);
    }
    Ok((
        report,
        unavailable.into_iter().map(|(root, _)| root).collect(),
    ))
}

fn refresh_unwatched(
    dir: &Path,
    roots: &BTreeSet<PathBuf>,
    cancel: &AtomicBool,
    emit: &mut dyn FnMut(BackgroundEvent),
) -> Result<(), ServiceError> {
    let _lock = lock_writer(dir)?;
    with_configured_index(dir, None, true, |index| {
        for root in roots {
            emit(BackgroundEvent::Checking(Some(root.clone())));
            index.refresh_root(root, cancel)?;
        }
        Ok(())
    })
}

fn network_roots(roots: &[PathBuf]) -> Vec<PathBuf> {
    let mounts = Mounts::read();
    roots
        .iter()
        .filter(|root| mounts.is_network(root))
        .cloned()
        .collect()
}

fn run_background_inner(
    dir: &Path,
    cancel: &AtomicBool,
    login: bool,
    mut on_event: impl FnMut(BackgroundEvent),
) -> Result<(), ServiceError> {
    prepare_state_dir(dir)?;
    let Some(_instance) = lock(dir, "background.lock")? else {
        return Ok(());
    };
    let mut status = status::StatusSink::new(dir);
    let mut emit = |event| {
        status.record(&event);
        on_event(event);
    };
    let (sender, events) = mpsc::sync_channel(1);
    let pending = Arc::new(Mutex::new(Pending::default()));
    let mut configured = None;
    let mut watcher = None;
    let mut unwatched = Vec::new();
    let mut unavailable = BTreeSet::new();
    let mut network = Vec::new();
    let mut next_read = Instant::now();
    let mut next_wal_check = Instant::now() + WAL_RETRY_INTERVAL;
    let mut next_periodic = Instant::now();
    let mut next_unwatched = Instant::now() + UNWATCHED_INTERVAL;
    let mut next_update = None;
    let mut settings_error = None;
    let mut refresh_request = None;

    while !cancel.load(Ordering::Relaxed) {
        let now = Instant::now();
        if now >= next_wal_check {
            if let Ok(_writer) = lock_writer(dir)
                && let Ok(path) = configured_db_path(dir)
            {
                let _ = Index::reclaim_idle_wal(&path);
            }
            next_wal_check = Instant::now() + WAL_RETRY_INTERVAL;
        }
        let mut roots_changed = false;
        if now >= next_read {
            next_read = now + SETTINGS_INTERVAL;
            if login && !login_state()? {
                break;
            }
            match load_settings(dir) {
                Ok(settings) => {
                    if settings_error.take().is_some() {
                        next_periodic = now;
                    }
                    if configured.as_ref() != Some(&settings) {
                        release_writer();
                        roots_changed = true;
                        network = network_roots(&settings.roots);
                        if let Some(root) = network.first() {
                            emit(BackgroundEvent::Checking(Some(root.clone())));
                        }
                        drop(watcher.take());
                        (watcher, unwatched) = start_watcher(&settings, dir, &pending, &sender);
                        next_unwatched = now + UNWATCHED_INTERVAL;
                        next_periodic = now;
                        configured = Some(settings);
                    }
                }
                Err(error) => {
                    let error = error.to_string();
                    if settings_error.as_ref() != Some(&error) {
                        eprintln!("Could not read SearchWiz settings: {error}");
                        emit(BackgroundEvent::Failed(error.clone()));
                        settings_error = Some(error);
                    }
                }
            }
            let requested = fs::read(dir.join(REFRESH_REQUEST)).ok();
            if requested != refresh_request {
                next_periodic = now;
                refresh_request = requested;
            }
        }
        if settings_error.is_none()
            && let Some(settings) = &configured
            && (now >= next_periodic || next_update.is_some_and(|update| now >= update))
        {
            next_update = None;
            let changes =
                std::mem::take(&mut *pending.lock().unwrap_or_else(|error| error.into_inner()));
            if settings.roots.is_empty() && !db_path_for(dir, settings).exists() {
                drop(watcher.take());
                next_periodic = now + RECONCILE_INTERVAL;
            } else {
                let reconcile = now >= next_periodic || changes.all;
                let result = if reconcile {
                    // Retry roots that were unavailable or replaced before
                    // reconciling. Watches are active before the scan begins.
                    if !roots_changed {
                        if let Some(root) = network.first() {
                            emit(BackgroundEvent::Checking(Some(root.clone())));
                        }
                        drop(watcher.take());
                        (watcher, unwatched) = start_watcher(settings, dir, &pending, &sender);
                    }
                    refresh_available(dir, settings, cancel, &mut emit).map(Some)
                } else if changes.paths.is_empty() {
                    Ok(None)
                } else {
                    apply_changes(dir, changes, cancel).map(|changed| {
                        if changed {
                            emit(BackgroundEvent::Updated(None));
                        }
                        None
                    })
                };
                match result {
                    Ok(Some((report, offline))) => {
                        unavailable = offline;
                        network = network_roots(&settings.roots);
                        let finished = Instant::now();
                        next_periodic = finished + RECONCILE_INTERVAL;
                        next_unwatched = finished + UNWATCHED_INTERVAL;
                        emit(BackgroundEvent::Updated(Some(report)));
                    }
                    Ok(None) => (),
                    Err(_) if cancel.load(Ordering::Relaxed) => break,
                    Err(error) => {
                        let writer_busy = error
                            .downcast_ref::<io::Error>()
                            .is_some_and(|error| error.kind() == io::ErrorKind::WouldBlock);
                        let lost_root = !reconcile
                            && error.downcast_ref::<IndexError>().is_some_and(|error| {
                                matches!(
                                    error,
                                    IndexError::Root { .. } | IndexError::UnknownRoot(_)
                                )
                            });
                        let retry = if writer_busy || lost_root {
                            WRITER_RETRY_DELAY
                        } else {
                            eprintln!("SearchWiz background refresh will retry: {error}");
                            emit(BackgroundEvent::Failed(error.to_string()));
                            RETRY_DELAY
                        };
                        let retry_at = Instant::now() + retry;
                        if next_periodic <= now || retry_at < next_periodic {
                            next_periodic = retry_at;
                        }
                    }
                }
            }
        }
        if settings_error.is_none()
            && let Some(settings) = &configured
            && (!unwatched.is_empty() || !unavailable.is_empty() || !network.is_empty())
            && now >= next_unwatched
        {
            let started = Instant::now();
            let previous = std::mem::take(&mut unwatched);
            let mut probe = |root: &PathBuf| {
                emit(BackgroundEvent::Checking(Some(root.clone())));
                readable_root(root).is_ok()
            };
            let changed_availability = unavailable.iter().any(&mut probe)
                || previous
                    .iter()
                    .chain(&network)
                    .any(|root| !unavailable.contains(root) && !probe(root));
            if changed_availability {
                next_periodic = Instant::now();
                continue;
            }
            if let Some(watcher) = &mut watcher {
                unwatched = watch_roots(watcher, &previous);
            } else {
                (watcher, unwatched) = start_watcher(settings, dir, &pending, &sender);
            }
            let active: BTreeSet<_> = previous
                .into_iter()
                .chain(network.iter().cloned())
                .filter(|root| !unavailable.contains(root))
                .collect();
            if !active.is_empty() {
                match refresh_unwatched(dir, &active, cancel, &mut emit) {
                    Ok(()) => emit(BackgroundEvent::Updated(None)),
                    Err(_) if cancel.load(Ordering::Relaxed) => break,
                    Err(error) => {
                        eprintln!("SearchWiz will retry unwatched roots: {error}");
                        next_periodic = next_periodic.min(Instant::now() + RETRY_DELAY);
                    }
                }
            }
            emit(BackgroundEvent::Checking(None));
            let finished = Instant::now();
            next_unwatched = finished + unwatched_delay(finished.duration_since(started));
        }
        let timeout = Duration::from_millis(250);
        let timeout = if settings_error.is_none()
            && let Some(update) = next_update
        {
            timeout.min(update.saturating_duration_since(Instant::now()))
        } else {
            timeout
        };
        match events.recv_timeout(timeout) {
            Ok(()) => {
                next_update.get_or_insert_with(|| Instant::now() + WATCH_DELAY);
            }
            Err(RecvTimeoutError::Timeout) => (),
            Err(RecvTimeoutError::Disconnected) => break,
        }
    }
    Ok(())
}

fn unwatched_delay(elapsed: Duration) -> Duration {
    UNWATCHED_INTERVAL.max(elapsed.saturating_mul(2))
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::thread;

    #[test]
    fn settings_round_trip_and_replace() {
        let dir = tempfile::tempdir().unwrap();
        assert_eq!(load_settings(dir.path()).unwrap(), Settings::default());
        let settings = Settings {
            roots: vec![dir.path().join("Work & photos")],
            ..Default::default()
        };
        save_settings(dir.path(), &settings).unwrap();
        assert_eq!(load_settings(dir.path()).unwrap(), settings);
        save_settings(dir.path(), &Settings::default()).unwrap();
        assert_eq!(load_settings(dir.path()).unwrap(), Settings::default());
    }

    #[cfg(unix)]
    #[test]
    fn settings_preserve_non_utf8_unix_paths() {
        use std::os::unix::ffi::OsStringExt;
        let dir = tempfile::tempdir().unwrap();
        let path = dir
            .path()
            .join(std::ffi::OsString::from_vec(vec![b'x', 0xff]));
        let settings = Settings {
            roots: vec![path],
            ..Default::default()
        };
        save_settings(dir.path(), &settings).unwrap();
        assert_eq!(load_settings(dir.path()).unwrap(), settings);
    }

    #[test]
    fn lock_is_held_until_handle_closes() {
        let dir = tempfile::tempdir().unwrap();
        assert!(!background_running(dir.path()).unwrap());
        let running = lock(dir.path(), "background.lock").unwrap().unwrap();
        assert!(background_running(dir.path()).unwrap());
        drop(running);
        assert!(!background_running(dir.path()).unwrap());
    }

    #[test]
    fn changes_to_the_index_do_not_restart_a_refresh() {
        let state = watch_key(Path::new("state"));
        let event = |path| Ok(notify::Event::new(EventKind::Any).add_path(PathBuf::from(path)));
        let mut pending = Pending::default();
        let roots = [(PathBuf::from("files"), PathBuf::from("files"))];
        assert!(!record_event(
            event("state/index.sqlite3"),
            std::slice::from_ref(&state),
            &roots,
            &mut pending
        ));
        assert!(record_event(
            event("files/new.txt"),
            &[state],
            &roots,
            &mut pending
        ));
        assert_eq!(pending.roots, BTreeSet::from([PathBuf::from("files")]));
        assert!(!pending.all);
        assert!(!record_event(
            event("unrelated-sibling"),
            &[],
            &roots,
            &mut pending
        ));
        let removal = notify::Event::new(EventKind::Remove(notify::event::RemoveKind::Folder))
            .add_path(PathBuf::from("files"));
        assert!(record_event(Ok(removal), &[], &roots, &mut pending));
        assert!(pending.all);
    }

    #[test]
    fn watcher_tracks_files_and_directories_and_recovers_a_missing_configured_root() {
        let dir = tempfile::tempdir().unwrap();
        let state = dir.path().join("state");
        let local = dir.path().join("local");
        let offline = dir.path().join("disconnected");
        fs::create_dir(&local).unwrap();
        fs::write(local.join("local-first.txt"), b"proof").unwrap();
        let removed_during_scan = local.join("deleted-during-initial.txt");
        fs::write(&removed_during_scan, b"proof").unwrap();

        let cancel = AtomicBool::new(false);
        thread::scope(|scope| {
            let (send, receive) = mpsc::channel();
            let worker = {
                let (state, cancel, removed_during_scan) = (&state, &cancel, &removed_during_scan);
                scope.spawn(move || {
                    let mut removed = false;
                    run_background_with_events(state, cancel, |event| {
                        if !removed
                            && matches!(&event, BackgroundEvent::Progress(progress)
                                if progress.visible && progress.current_path.is_some())
                        {
                            let index =
                                Index::open_read_only(&configured_db_path(state).unwrap()).unwrap();
                            if !index
                                .search("deleted-during-initial", 1)
                                .unwrap()
                                .is_empty()
                            {
                                fs::remove_file(removed_during_scan).unwrap();
                                removed = true;
                            }
                        }
                        let _ = send.send(event);
                    })
                    .unwrap();
                })
            };
            struct StopOnDrop<'a>(&'a AtomicBool);
            impl Drop for StopOnDrop<'_> {
                fn drop(&mut self) {
                    self.0.store(true, Ordering::Relaxed);
                }
            }
            let stop = StopOnDrop(&cancel);
            let event = |predicate: &dyn Fn(BackgroundEvent) -> bool| {
                let until = Instant::now() + Duration::from_secs(8);
                loop {
                    let event = receive
                        .recv_timeout(until.saturating_duration_since(Instant::now()))
                        .expect("watcher did not report the expected update");
                    if predicate(event) {
                        break;
                    }
                }
            };
            let complete = |event| matches!(event, BackgroundEvent::Updated(Some(_)));
            let settings = Settings {
                roots: vec![local.clone(), offline.clone()],
                ..Default::default()
            };
            save_settings(&state, &settings).unwrap();
            event(&|event| {
                matches!(event, BackgroundEvent::Unavailable(roots)
                    if roots.iter().any(|(path, _)| path == &offline))
            });
            event(&complete);
            let observed = background_status(&state).unwrap().unwrap();
            assert!(observed.progress.is_none());
            assert_eq!(observed.report.unwrap().roots, 1);
            assert_eq!(observed.unavailable[0].0, offline);
            assert!(observed.updated_at.is_some());
            assert!(observed.report_updated_at.is_some());
            let reader = Index::open_read_only(&configured_db_path(&state).unwrap()).unwrap();
            assert!(!removed_during_scan.exists());
            assert_eq!(reader.search("local-first", 10).unwrap().len(), 1);
            assert_eq!(reader.stats().unwrap().roots, 1);
            if !reader
                .search("deleted-during-initial", 10)
                .unwrap()
                .is_empty()
            {
                event(&|_| {
                    reader
                        .search("deleted-during-initial", 10)
                        .unwrap()
                        .is_empty()
                });
            }

            let old = local.join("local-first.txt");
            let moved = local.join("new-file-name.txt");
            fs::rename(&old, &moved).unwrap();
            event(&|_| {
                reader.search("local-first", 10).unwrap().is_empty()
                    && reader.search("new-file-name", 10).unwrap().len() == 1
            });
            fs::remove_file(&moved).unwrap();
            event(&|_| reader.search("new-file-name", 10).unwrap().is_empty());

            let folder = local.join("old-directory");
            let renamed = local.join("new-directory");
            fs::create_dir(&folder).unwrap();
            fs::write(folder.join("deep-item.txt"), b"proof").unwrap();
            event(&|_| reader.search("deep-item", 10).unwrap().len() == 1);
            fs::rename(&folder, &renamed).unwrap();
            event(&|_| {
                let hits = reader.search("deep-item", 10).unwrap();
                hits.len() == 1 && hits[0].path.ends_with("new-directory/deep-item.txt")
            });
            fs::remove_dir_all(&renamed).unwrap();
            event(&|_| reader.search("deep-item", 10).unwrap().is_empty());

            fs::create_dir(&offline).unwrap();
            fs::write(offline.join("reconnected.txt"), b"proof").unwrap();
            event(
                &|event| matches!(event, BackgroundEvent::Unavailable(roots) if roots.is_empty()),
            );
            event(&|_| reader.search("reconnected", 10).unwrap().len() == 1);
            fs::remove_dir_all(&offline).unwrap();
            event(&|event| {
                complete(event)
                    && reader.search("reconnected", 10).unwrap().is_empty()
                    && reader.stats().unwrap().roots == 1
            });
            assert_eq!(load_settings(&state).unwrap(), settings);

            request_refresh(&state).unwrap();
            event(&complete);
            drop(stop);
            worker.join().unwrap();
        });
        assert!(background_status(&state).unwrap().is_none());
    }

    #[cfg(windows)]
    #[test]
    fn watcher_keys_match_verbatim_and_normal_windows_state_paths() {
        let a = watch_key(Path::new(r"\\?\C:\Users\Me\SearchWiz"));
        let b = watch_key(Path::new(r"C:\users\me\SearchWiz\index.sqlite3-wal"));
        assert!(b.starts_with(a));
        let a = watch_key(Path::new(r"\\?\UNC\server\share\SearchWiz"));
        let b = watch_key(Path::new(r"\\server\Share\searchwiz\settings.json"));
        assert!(b.starts_with(a));
    }
}
