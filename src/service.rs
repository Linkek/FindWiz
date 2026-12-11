//! Per-user settings, coordinated index writers and background refresh.

mod startup;

use std::collections::BTreeSet;
use std::env;
use std::error::Error;
use std::fs::{self, File, OpenOptions};
use std::io::{self, Write};
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::mpsc::{self, RecvTimeoutError};
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant};

use fs2::FileExt;
use notify::event::ModifyKind;
use notify::{Config, EventKind, RecursiveMode, Watcher};
use serde::{Deserialize, Serialize};

use crate::index::{FileChanges, Index, RebuildReport};

pub use startup::{login_state, set_login_startup};

pub type ServiceError = Box<dyn Error + Send + Sync>;

const RECONCILE_INTERVAL: Duration = Duration::from_secs(24 * 60 * 60);
const UNWATCHED_INTERVAL: Duration = Duration::from_secs(15 * 60);
const RECENT_REBUILD: Duration = Duration::from_secs(5 * 60);
const WATCH_DELAY: Duration = Duration::from_millis(300);
const SETTINGS_INTERVAL: Duration = Duration::from_secs(2);
const RETRY_DELAY: Duration = Duration::from_secs(30);
const MAX_PENDING_PATHS: usize = 4_096;

#[derive(Clone, Debug, Default, PartialEq, Eq, Deserialize, Serialize)]
#[serde(default)]
pub struct Settings {
    #[serde(with = "native_paths")]
    pub roots: Vec<PathBuf>,
}

pub fn state_dir() -> io::Result<PathBuf> {
    if let Some(dir) = env::var_os("FINDWIZ_STATE_DIR") {
        let dir = PathBuf::from(dir);
        if !dir.is_absolute() {
            return Err(io::Error::other(
                "FINDWIZ_STATE_DIR must be an absolute path.",
            ));
        }
        return Ok(dir);
    }
    default_state_dir()
}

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

pub fn db_path(dir: &Path) -> PathBuf {
    dir.join("index.sqlite3")
}

pub fn load_settings(dir: &Path) -> io::Result<Settings> {
    match fs::read(settings_path(dir)) {
        Ok(data) => serde_json::from_slice(&data).map_err(io::Error::other),
        Err(error) if error.kind() == io::ErrorKind::NotFound => Ok(Settings::default()),
        Err(error) => Err(error),
    }
}

pub fn save_settings(dir: &Path, settings: &Settings) -> io::Result<()> {
    if settings.roots.iter().any(|root| !root.is_absolute()) {
        return Err(io::Error::other("Index roots must be absolute paths."));
    }
    prepare_state_dir(dir)?;
    let data = serde_json::to_vec_pretty(settings).map_err(io::Error::other)?;
    write_atomic(&settings_path(dir), &data)
}

pub fn prepare_state_dir(dir: &Path) -> io::Result<()> {
    if !dir.is_absolute() {
        return Err(io::Error::other(
            "The FindWiz state directory must be absolute.",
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
    let _lock = lock_writer(dir)?;
    let mut index = Index::open(&db_path(dir))?;
    index.exclude_directory(dir)?;
    let report = index.rebuild(roots, cancel)?;
    let marker = Settings {
        roots: roots.to_vec(),
    };
    if let Err(error) = serde_json::to_vec(&marker)
        .map_err(io::Error::other)
        .and_then(|bytes| write_atomic(&dir.join("last-rebuild.json"), &bytes))
    {
        eprintln!("FindWiz could not record the last rebuild time: {error}");
    }
    Ok(report)
}

fn recently_rebuilt(dir: &Path, settings: &Settings) -> bool {
    let marker = dir.join("last-rebuild.json");
    let recent = fs::metadata(&marker)
        .and_then(|metadata| metadata.modified())
        .ok()
        .and_then(|modified| modified.elapsed().ok())
        .is_some_and(|age| age < RECENT_REBUILD);
    recent
        && db_path(dir).is_file()
        && fs::read(marker)
            .ok()
            .and_then(|data| serde_json::from_slice::<Settings>(&data).ok())
            .is_some_and(|rebuilt| &rebuilt == settings)
}

fn lock_writer(dir: &Path) -> io::Result<File> {
    prepare_state_dir(dir)?;
    lock(dir, "index-writer.lock")?.ok_or_else(|| {
        io::Error::new(
            io::ErrorKind::WouldBlock,
            "Another FindWiz refresh is in progress.",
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
    let mut changed = false;
    for path in event.paths {
        let key = watch_key(&path);
        if states.iter().any(|state| key.starts_with(state)) {
            continue;
        }
        changed = true;
        let mut matched = false;
        for (root, root_key) in roots {
            if key.starts_with(root_key) || root_key.starts_with(&key) {
                pending.roots.insert(root.clone());
                matched = true;
            }
        }
        pending.paths.insert(path);
        if !matched || pending.paths.len() > MAX_PENDING_PATHS {
            pending.reconcile();
            break;
        }
    }
    changed
}

fn start_watcher(
    roots: &[PathBuf],
    state: &Path,
    pending: &Arc<Mutex<Pending>>,
    changed: &mpsc::SyncSender<()>,
) -> (Option<notify::RecommendedWatcher>, Vec<PathBuf>) {
    if roots.is_empty() {
        return (None, Vec::new());
    }
    let mut states = vec![watch_key(state)];
    if let Ok(physical) = fs::canonicalize(state) {
        states.push(watch_key(&physical));
    }
    let watched: Vec<_> = roots
        .iter()
        .map(|root| (root.clone(), watch_key(root)))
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
            eprintln!("FindWiz is using periodic refresh because watching failed: {error}");
            return (None, roots.to_vec());
        }
    };
    let unwatched = watch_roots(&mut watcher, roots);
    (Some(watcher), unwatched)
}

fn watch_roots(watcher: &mut notify::RecommendedWatcher, roots: &[PathBuf]) -> Vec<PathBuf> {
    roots
        .iter()
        .filter_map(|root| {
            watcher
                .watch(root, RecursiveMode::Recursive)
                .err()
                .map(|error| {
                    eprintln!("FindWiz could not watch {}: {error}", root.display());
                    root.clone()
                })
        })
        .collect()
}

pub fn run_background(dir: &Path, cancel: &AtomicBool) -> Result<(), ServiceError> {
    run_background_inner(dir, cancel, false)
}

pub fn run_login_background(dir: &Path, cancel: &AtomicBool) -> Result<(), ServiceError> {
    run_background_inner(dir, cancel, true)
}

fn apply_changes(dir: &Path, changes: Pending, cancel: &AtomicBool) -> Result<(), ServiceError> {
    let _lock = lock_writer(dir)?;
    let mut index = Index::open(&db_path(dir))?;
    index.exclude_directory(dir)?;
    let paths: Vec<_> = changes.paths.into_iter().collect();
    if let FileChanges::RebuildRequired = index.apply_file_changes(&paths, cancel)? {
        for root in changes.roots {
            index.refresh_root(&root, cancel)?;
        }
    }
    Ok(())
}

fn refresh_unwatched(
    dir: &Path,
    roots: &[PathBuf],
    cancel: &AtomicBool,
) -> Result<(), ServiceError> {
    let _lock = lock_writer(dir)?;
    let mut index = Index::open(&db_path(dir))?;
    index.exclude_directory(dir)?;
    for root in roots {
        if let Err(error) = index.refresh_root(root, cancel) {
            if cancel.load(Ordering::Relaxed) {
                break;
            }
            eprintln!(
                "Could not refresh unwatched root {}: {error}",
                root.display()
            );
        }
    }
    Ok(())
}

fn run_background_inner(dir: &Path, cancel: &AtomicBool, login: bool) -> Result<(), ServiceError> {
    prepare_state_dir(dir)?;
    let Some(_instance) = lock(dir, "background.lock")? else {
        return Ok(());
    };
    let (sender, events) = mpsc::sync_channel(1);
    let pending = Arc::new(Mutex::new(Pending::default()));
    let mut configured = None;
    let mut watcher = None;
    let mut unwatched = Vec::new();
    let mut next_read = Instant::now();
    let mut next_periodic = Instant::now();
    let mut next_unwatched = Instant::now() + UNWATCHED_INTERVAL;
    let mut next_update = None;
    let mut settings_error = None;

    while !cancel.load(Ordering::Relaxed) {
        let now = Instant::now();
        let mut roots_changed = false;
        if now >= next_read {
            next_read = now + SETTINGS_INTERVAL;
            if login && !login_state()? {
                break;
            }
            match load_settings(dir) {
                Ok(settings) => {
                    settings_error = None;
                    if configured.as_ref() != Some(&settings) {
                        roots_changed = true;
                        drop(watcher.take());
                        (watcher, unwatched) =
                            start_watcher(&settings.roots, dir, &pending, &sender);
                        next_unwatched = now + UNWATCHED_INTERVAL;
                        next_periodic = if configured.is_none() && recently_rebuilt(dir, &settings)
                        {
                            now + RECONCILE_INTERVAL
                        } else {
                            now
                        };
                        configured = Some(settings);
                    }
                }
                Err(error) => {
                    let error = error.to_string();
                    if settings_error.as_ref() != Some(&error) {
                        eprintln!("Could not read FindWiz settings: {error}");
                        settings_error = Some(error);
                    }
                }
            }
        }
        if settings_error.is_none()
            && let Some(settings) = &configured
            && (now >= next_periodic || next_update.is_some_and(|update| now >= update))
        {
            next_update = None;
            let changes =
                std::mem::take(&mut *pending.lock().unwrap_or_else(|error| error.into_inner()));
            if settings.roots.is_empty() && !db_path(dir).exists() {
                drop(watcher.take());
                next_periodic = now + RECONCILE_INTERVAL;
            } else {
                let reconcile = now >= next_periodic || changes.all;
                let result = if reconcile {
                    // Retry roots that were unavailable or replaced before
                    // reconciling. Watches are active before the scan begins.
                    if !roots_changed {
                        drop(watcher.take());
                        (watcher, unwatched) =
                            start_watcher(&settings.roots, dir, &pending, &sender);
                    }
                    next_unwatched = now + UNWATCHED_INTERVAL;
                    refresh_once(dir, &settings.roots, cancel).map(|_| ())
                } else if changes.paths.is_empty() {
                    Ok(())
                } else {
                    apply_changes(dir, changes, cancel)
                };
                match result {
                    Ok(()) if reconcile => next_periodic = Instant::now() + RECONCILE_INTERVAL,
                    Ok(()) => (),
                    Err(_) if cancel.load(Ordering::Relaxed) => break,
                    Err(error) => {
                        eprintln!("FindWiz background refresh will retry: {error}");
                        next_periodic = next_periodic.min(Instant::now() + RETRY_DELAY);
                        if next_periodic <= now {
                            next_periodic = Instant::now() + RETRY_DELAY;
                        }
                    }
                }
            }
        }
        if settings_error.is_none()
            && let Some(settings) = &configured
            && !unwatched.is_empty()
            && now >= next_unwatched
        {
            let previous = std::mem::take(&mut unwatched);
            if let Some(watcher) = &mut watcher {
                unwatched = watch_roots(watcher, &previous);
            } else {
                (watcher, unwatched) = start_watcher(&settings.roots, dir, &pending, &sender);
            }
            let result = refresh_unwatched(dir, &previous, cancel);
            next_unwatched = Instant::now() + UNWATCHED_INTERVAL;
            if let Err(error) = result {
                eprintln!("FindWiz could not refresh unwatched roots: {error}");
                next_periodic = next_periodic.min(Instant::now() + RETRY_DELAY);
            }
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

mod native_paths {
    use std::path::PathBuf;

    use serde::{Deserialize, Deserializer, Serialize, Serializer};

    #[derive(Deserialize, Serialize)]
    #[serde(untagged)]
    enum Encoded {
        Text(String),
        #[cfg(unix)]
        Unix {
            unix: Vec<u8>,
        },
        #[cfg(windows)]
        Windows {
            windows: Vec<u16>,
        },
    }

    impl Encoded {
        fn from_path(path: &std::path::Path) -> Self {
            if let Some(text) = path.to_str() {
                return Self::Text(text.to_owned());
            }
            #[cfg(unix)]
            {
                use std::os::unix::ffi::OsStrExt;
                Self::Unix {
                    unix: path.as_os_str().as_bytes().to_vec(),
                }
            }
            #[cfg(windows)]
            {
                use std::os::windows::ffi::OsStrExt;
                Self::Windows {
                    windows: path.as_os_str().encode_wide().collect(),
                }
            }
        }

        fn into_path(self) -> PathBuf {
            match self {
                Self::Text(text) => text.into(),
                #[cfg(unix)]
                Self::Unix { unix } => {
                    use std::os::unix::ffi::OsStringExt;
                    std::ffi::OsString::from_vec(unix).into()
                }
                #[cfg(windows)]
                Self::Windows { windows } => {
                    use std::os::windows::ffi::OsStringExt;
                    std::ffi::OsString::from_wide(&windows).into()
                }
            }
        }
    }

    pub fn serialize<S: Serializer>(paths: &[PathBuf], serializer: S) -> Result<S::Ok, S::Error> {
        paths
            .iter()
            .map(|path| Encoded::from_path(path))
            .collect::<Vec<_>>()
            .serialize(serializer)
    }

    pub fn deserialize<'de, D: Deserializer<'de>>(
        deserializer: D,
    ) -> Result<Vec<PathBuf>, D::Error> {
        Vec::<Encoded>::deserialize(deserializer)
            .map(|paths| paths.into_iter().map(Encoded::into_path).collect())
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn settings_round_trip_and_replace() {
        let dir = tempfile::tempdir().unwrap();
        assert_eq!(load_settings(dir.path()).unwrap(), Settings::default());
        let settings = Settings {
            roots: vec![dir.path().join("Work & photos")],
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
        let settings = Settings { roots: vec![path] };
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
    }

    #[cfg(windows)]
    #[test]
    fn watcher_keys_match_verbatim_and_normal_windows_state_paths() {
        let a = watch_key(Path::new(r"\\?\C:\Users\Me\FindWiz"));
        let b = watch_key(Path::new(r"C:\users\me\FindWiz\index.sqlite3-wal"));
        assert!(b.starts_with(a));
        let a = watch_key(Path::new(r"\\?\UNC\server\share\FindWiz"));
        let b = watch_key(Path::new(r"\\server\Share\findwiz\settings.json"));
        assert!(b.starts_with(a));
    }
}
