use std::io;
use std::path::{Path, PathBuf};
use std::sync::Arc;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::mpsc::{self, Receiver, Sender};
use std::thread;
use std::time::SystemTime;

use cap_fs_ext::MetadataExt;
use eframe::egui;
use findwiz::index::{Index, IndexStats, SearchHit};
use findwiz::service::{self, BackgroundEvent, BackgroundStatus, Settings};

use super::drives::{self, DriveRoot};

const RESULT_LIMIT: usize = 250;

pub(super) enum Event {
    Started(Result<(PathBuf, Settings), String>),
    SuggestedFolders(Vec<PathBuf>),
    Drives(Vec<DriveRoot>),
    Overview(u64, Result<Box<Overview>, String>),
    SettingsChanged(u64, Settings),
    Search(u64, Result<SearchResult, String>),
    StorageChecked(Result<Settings, String>),
    IndexClosed,
    SettingsSaved(SystemTime, Result<Settings, String>),
    RefreshRequested(Result<(), String>),
    IndexActivity(BackgroundEvent),
    WatcherStopped(Result<(), String>),
    Login(Result<bool, String>),
    Picked(FolderPicker, Option<PathBuf>),
    Opened(Result<(), String>),
    #[cfg(windows)]
    WindowsSearch(PathBuf, Result<bool, String>),
}

#[derive(Clone, Copy)]
pub(super) enum FolderPicker {
    Source,
    IndexStorage,
}

pub(super) struct Overview {
    pub(super) stats: IndexStats,
    pub(super) revision: Option<(u64, i64)>,
    pub(super) disk_bytes: Option<u64>,
    pub(super) retained_copy: Option<PathBuf>,
    pub(super) background: Option<BackgroundStatus>,
}

pub(super) struct SearchResult {
    pub(super) hits: Vec<SearchHit>,
    pub(super) limited: bool,
}

enum Request {
    Overview {
        external_watcher: bool,
        expected: Settings,
    },
    Close,
    Search {
        generation: u64,
        query: String,
        cancelled: Arc<AtomicBool>,
    },
}

#[derive(Clone)]
struct Delivery {
    sender: Sender<Event>,
    context: egui::Context,
}

impl Delivery {
    fn send(&self, event: Event) {
        if self.sender.send(event).is_ok() {
            self.context.request_repaint_of(egui::ViewportId::ROOT);
        }
    }

    fn job(&self, work: impl FnOnce() -> Event + Send + 'static) {
        let delivery = self.clone();
        thread::spawn(move || delivery.send(work()));
    }
}

pub(super) struct Workers {
    delivery: Delivery,
    pub(super) events: Receiver<Event>,
    requests: Option<Sender<Request>>,
    reader_generation: u64,
}

impl Workers {
    pub(super) fn start(context: &egui::Context) -> Self {
        let (sender, events) = mpsc::channel();
        let delivery = Delivery {
            sender,
            context: context.clone(),
        };
        delivery.job(|| {
            Event::Started(
                service::state_dir()
                    .and_then(|directory| {
                        let settings = service::load_settings(&directory)?;
                        Ok((directory, settings))
                    })
                    .map_err(|error| error.to_string()),
            )
        });
        delivery.job(|| Event::SuggestedFolders(service::suggested_roots()));
        delivery.job(|| Event::Drives(drives::discover_roots()));
        delivery.job(|| Event::Login(service::login_state().map_err(|error| error.to_string())));
        Self {
            delivery,
            events,
            requests: None,
            reader_generation: 0,
        }
    }

    pub(super) fn open_index(&mut self, directory: &Path, index_directory: Option<PathBuf>) {
        let (send, receive) = mpsc::channel();
        self.requests = Some(send);
        self.reader_generation = self.reader_generation.wrapping_add(1);
        let reader_generation = self.reader_generation;
        let directory = directory.to_owned();
        let delivery = self.delivery.clone();
        thread::spawn(move || {
            let mut reader = Reader::default();
            while let Ok(request) = receive.recv() {
                match request {
                    Request::Overview {
                        external_watcher,
                        expected,
                    } => {
                        let event = match service::load_settings(&directory) {
                            Ok(settings) if settings != expected => {
                                Event::SettingsChanged(reader_generation, settings)
                            }
                            Ok(settings) => Event::Overview(
                                reader_generation,
                                overview(&mut reader, &directory, &settings, external_watcher)
                                    .map(Box::new),
                            ),
                            Err(error) => {
                                Event::Overview(reader_generation, Err(error.to_string()))
                            }
                        };
                        if matches!(
                            event,
                            Event::Overview(_, Err(_)) | Event::SettingsChanged(..)
                        ) {
                            reader.cached = None;
                        }
                        delivery.send(event);
                    }
                    Request::Close => {
                        drop(reader.cached.take());
                        delivery.send(Event::IndexClosed);
                        break;
                    }
                    Request::Search {
                        generation,
                        query,
                        cancelled,
                    } => {
                        if cancelled.load(Ordering::Relaxed) {
                            continue;
                        }
                        let found = (|| {
                            let settings = service::load_settings(&directory)
                                .map_err(|error| error.to_string())?;
                            if settings.index_directory != index_directory {
                                return Err("The index storage folder changed.".into());
                            }
                            search(&mut reader, &directory, &settings, &query, &cancelled)
                        })();
                        if !cancelled.load(Ordering::Relaxed) {
                            if found.is_err() {
                                reader.cached = None;
                            }
                            delivery.send(Event::Search(generation, found));
                        }
                    }
                }
            }
        });
    }

    pub(super) fn is_current_reader(&self, generation: u64) -> bool {
        self.reader_generation == generation
    }

    pub(super) fn close_index(&mut self) -> bool {
        self.reader_generation = self.reader_generation.wrapping_add(1);
        self.requests
            .take()
            .is_some_and(|requests| requests.send(Request::Close).is_ok())
    }

    pub(super) fn overview(&self, external_watcher: bool, expected: Settings) -> bool {
        self.requests.as_ref().is_some_and(|requests| {
            requests
                .send(Request::Overview {
                    external_watcher,
                    expected,
                })
                .is_ok()
        })
    }

    pub(super) fn search(
        &self,
        generation: u64,
        query: String,
        cancelled: Arc<AtomicBool>,
    ) -> bool {
        self.requests.as_ref().is_some_and(|requests| {
            requests
                .send(Request::Search {
                    generation,
                    query,
                    cancelled,
                })
                .is_ok()
        })
    }

    pub(super) fn validate_storage(&self, directory: PathBuf, settings: Settings) {
        self.delivery.job(move || {
            Event::StorageChecked(
                service::validate_storage_destination(&directory, &settings)
                    .map(|()| settings)
                    .map_err(|error| error.to_string()),
            )
        });
    }

    pub(super) fn save_settings(&self, directory: PathBuf, expected: Settings, settings: Settings) {
        self.delivery.job(move || {
            Event::SettingsSaved(
                SystemTime::now(),
                service::save_settings_if_current(&directory, &expected, &settings)
                    .map(|()| settings)
                    .map_err(|error| error.to_string()),
            )
        });
    }

    pub(super) fn request_refresh(&self, directory: PathBuf) {
        self.delivery.job(move || {
            Event::RefreshRequested(
                service::request_refresh(&directory).map_err(|error| error.to_string()),
            )
        });
    }

    pub(super) fn watch(&self, directory: PathBuf, cancelled: Arc<AtomicBool>) {
        let delivery = self.delivery.clone();
        thread::spawn(move || {
            let result = service::run_background_with_events(&directory, &cancelled, |event| {
                if !cancelled.load(Ordering::Relaxed) {
                    delivery.send(Event::IndexActivity(event));
                }
            });
            delivery.send(Event::WatcherStopped(
                result.map_err(|error| error.to_string()),
            ));
        });
    }

    pub(super) fn discover_drives(&self) {
        self.delivery
            .job(|| Event::Drives(drives::discover_roots()));
    }

    pub(super) fn pick_folder(&self, picker: FolderPicker, initial: Option<PathBuf>) {
        self.delivery.job(move || {
            let title = match picker {
                FolderPicker::Source => "Choose a folder to search",
                FolderPicker::IndexStorage => "Choose a local folder for the FindWiz index",
            };
            let mut dialog = rfd::FileDialog::new().set_title(title);
            let initial = initial
                .as_deref()
                .and_then(|path| path.ancestors().find(|folder| folder.is_dir()))
                .map(Path::to_path_buf);
            if let Some(path) = initial {
                dialog = dialog.set_directory(path);
            }
            Event::Picked(picker, dialog.pick_folder())
        });
    }

    pub(super) fn set_login(&self, enabled: bool) {
        self.delivery.job(move || {
            Event::Login(
                std::env::current_exe()
                    .and_then(|executable| service::set_login_startup(enabled, &executable))
                    .and_then(|_| service::login_state())
                    .map_err(|error| error.to_string()),
            )
        });
    }

    pub(super) fn open_item(&self, path: PathBuf, reveal: bool) {
        self.delivery
            .job(move || Event::Opened(super::shell::show(&path, reveal)));
    }

    #[cfg(windows)]
    pub(super) fn windows_search(&self, path: PathBuf, include: bool) {
        self.delivery.job(move || {
            use findwiz::windows_search;

            let status = if include {
                windows_search::include_folder(&path)
                    .and_then(|()| windows_search::folder_included(&path))
            } else {
                windows_search::folder_included(&path)
            };
            Event::WindowsSearch(path, status)
        });
    }
}

#[derive(Default)]
struct Reader {
    cached: Option<CachedIndex>,
    version: u64,
}

struct CachedIndex {
    index: Index,
    key: ReaderKey,
    version: u64,
}

#[derive(Eq, PartialEq)]
struct ReaderKey {
    path: PathBuf,
    storage_id: Option<String>,
    file_id: (u64, u64),
}

impl ReaderKey {
    fn read(directory: &Path, settings: &Settings) -> io::Result<Option<Self>> {
        let (path, storage_id) = service::checked_db_location_for(directory, settings)?;
        let parent = path.parent().expect("index path has a parent");
        let name = path.file_name().expect("index path has a file name");
        let metadata = cap_std::fs::Dir::open_ambient_dir(parent, cap_std::ambient_authority())
            .and_then(|directory| directory.symlink_metadata(name));
        let metadata = match metadata {
            Ok(metadata) if metadata.is_file() => metadata,
            Ok(_) => return Err(io::Error::other("Expected a regular index database file.")),
            Err(error) if error.kind() == io::ErrorKind::NotFound => return Ok(None),
            Err(error) => return Err(error),
        };
        Ok(Some(Self {
            path,
            storage_id,
            file_id: (metadata.dev(), metadata.ino()),
        }))
    }
}

impl Reader {
    fn open(
        &mut self,
        directory: &Path,
        settings: &Settings,
    ) -> Result<Option<&CachedIndex>, String> {
        let key = match ReaderKey::read(directory, settings) {
            Ok(Some(key)) => key,
            Ok(None) => {
                self.cached = None;
                return Ok(None);
            }
            Err(error) => {
                self.cached = None;
                return Err(error.to_string());
            }
        };
        if self.cached.as_ref().is_none_or(|cached| cached.key != key) {
            self.cached = None;
            let index = Index::open_read_only(&key.path).map_err(|error| error.to_string())?;
            if ReaderKey::read(directory, settings)
                .map_err(|error| error.to_string())?
                .as_ref()
                != Some(&key)
            {
                return Err(
                    "Index storage changed while opening. Reconnect the original index drive."
                        .into(),
                );
            }
            self.version = self.version.wrapping_add(1);
            self.cached = Some(CachedIndex {
                index,
                key,
                version: self.version,
            });
        }
        Ok(self.cached.as_ref())
    }
}

fn overview(
    reader: &mut Reader,
    directory: &Path,
    settings: &Settings,
    external_watcher: bool,
) -> Result<Overview, String> {
    let background = if external_watcher {
        service::background_status(directory).ok().flatten()
    } else {
        None
    };
    let retained_copy = service::retained_copy(directory)
        .ok()
        .flatten()
        .filter(|path| path.try_exists().unwrap_or(true));
    let Some(cached) = reader.open(directory, settings)? else {
        return Ok(Overview {
            stats: IndexStats::default(),
            revision: None,
            disk_bytes: None,
            retained_copy,
            background,
        });
    };
    Ok(Overview {
        // Read this before the snapshot stats so a racing commit is visible on the next poll.
        revision: Some((
            cached.version,
            cached.index.revision().map_err(|error| error.to_string())?,
        )),
        stats: cached.index.stats().map_err(|error| error.to_string())?,
        disk_bytes: database_size(&cached.key.path),
        retained_copy,
        background,
    })
}

fn database_size(database: &Path) -> Option<u64> {
    let size = database.metadata().ok()?.len();
    Some(["-wal", "-shm"].into_iter().fold(size, |size, suffix| {
        let mut path = database.as_os_str().to_os_string();
        path.push(suffix);
        let len = Path::new(&path)
            .metadata()
            .map_or(0, |metadata| metadata.len());
        size.saturating_add(len)
    }))
}

fn search(
    reader: &mut Reader,
    directory: &Path,
    settings: &Settings,
    query: &str,
    cancelled: &AtomicBool,
) -> Result<SearchResult, String> {
    let Some(cached) = reader.open(directory, settings)? else {
        return Ok(SearchResult {
            hits: Vec::new(),
            limited: false,
        });
    };
    let mut hits = cached
        .index
        .search_cancellable(query, RESULT_LIMIT + 1, cancelled)
        .map_err(|error| error.to_string())?;
    let limited = hits.len() > RESULT_LIMIT;
    hits.truncate(RESULT_LIMIT);
    Ok(SearchResult { hits, limited })
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_first_run_search_leaves_the_unconfigured_state_directory_absent() {
        let fixture = tempfile::tempdir().unwrap();
        let directory = fixture.path().join("unconfigured");
        let settings = Settings::default();
        let mut reader = Reader::default();
        let stats = overview(&mut reader, &directory, &settings, false).unwrap();
        assert_eq!(stats.stats, IndexStats::default());
        assert!(stats.revision.is_none());
        assert!(stats.disk_bytes.is_none());
        let results = search(
            &mut reader,
            &directory,
            &settings,
            "name",
            &AtomicBool::new(false),
        )
        .unwrap();
        assert!(results.hits.is_empty());
        assert!(!directory.exists());
    }

    #[test]
    fn a_read_only_worker_observes_commits_from_an_independent_index_writer() {
        let fixture = tempfile::tempdir().unwrap();
        let directory = fixture.path().join("state");
        let root = fixture.path().join("selected");
        std::fs::create_dir(&root).unwrap();
        let root = root.canonicalize().unwrap();
        service::prepare_state_dir(&directory).unwrap();
        let cancel = AtomicBool::new(false);
        let settings = Settings::default();
        let database = service::db_path_for(&directory, &settings);
        let mut writer = Index::open(&database).unwrap();
        writer
            .rebuild(std::slice::from_ref(&root), &cancel)
            .unwrap();
        let mut reader = Reader::default();
        let before = overview(&mut reader, &directory, &settings, false).unwrap();
        let path = root.join("new-match.txt");
        std::fs::write(&path, "fixture").unwrap();
        writer
            .apply_file_changes(std::slice::from_ref(&path), &cancel)
            .unwrap();
        let after = overview(&mut reader, &directory, &settings, false).unwrap();
        assert_ne!(before.revision, after.revision);
        assert!(after.disk_bytes.is_some_and(|bytes| bytes > 0));
        let found = search(&mut reader, &directory, &settings, "new-match", &cancel).unwrap();
        assert_eq!(found.hits.len(), 1);
        assert_eq!(found.hits[0].path, path);
    }

    #[test]
    fn a_replaced_storage_marker_releases_the_reader_until_the_original_store_returns() {
        let fixture = tempfile::tempdir().unwrap();
        let directory = fixture.path().join("profile");
        let storage = fixture.path().join("drive");
        let root = fixture.path().join("search-root");
        std::fs::create_dir(&storage).unwrap();
        std::fs::create_dir(&root).unwrap();
        let root = root.canonicalize().unwrap();
        let result_path = root.join("original-file.txt");
        std::fs::write(&result_path, "fixture").unwrap();
        let settings = Settings {
            roots: vec![root],
            index_directory: Some(storage),
        };
        service::save_settings(&directory, &settings).unwrap();
        let database = service::checked_db_path_for(&directory, &settings).unwrap();
        let cancel = AtomicBool::new(false);
        {
            let mut writer = Index::open(&database).unwrap();
            writer.rebuild(&settings.roots, &cancel).unwrap();
        }
        let mut reader = Reader::default();
        let before = overview(&mut reader, &directory, &settings, false)
            .unwrap()
            .revision
            .unwrap();
        let marker = database.with_file_name("store-id");
        let original = std::fs::read(&marker).unwrap();
        let mut replacement = original.clone();
        replacement[0] = if replacement[0] == b'0' { b'1' } else { b'0' };
        std::fs::write(&marker, replacement).unwrap();
        assert!(search(&mut reader, &directory, &settings, "original", &cancel).is_err());
        assert!(reader.cached.is_none());
        assert!(overview(&mut reader, &directory, &settings, false).is_err());

        std::fs::write(&marker, original).unwrap();
        let after = overview(&mut reader, &directory, &settings, false)
            .unwrap()
            .revision
            .unwrap();
        assert!(after.0 > before.0);
        let found = search(&mut reader, &directory, &settings, "original", &cancel).unwrap();
        assert_eq!(found.hits[0].path, result_path);
    }

    #[test]
    fn reconnecting_search_uses_the_new_database_and_retires_old_overviews() {
        let fixture = tempfile::tempdir().unwrap();
        let directory = fixture.path();
        let cancel = AtomicBool::new(false);
        let make_index = |name| {
            let root = directory.join(name);
            std::fs::create_dir(&root).unwrap();
            let root = root.canonicalize().unwrap();
            let path = root.join(format!("indexed-{name}.txt"));
            std::fs::write(&path, "fixture").unwrap();
            let state = directory.join(format!("{name}-state"));
            service::prepare_state_dir(&state).unwrap();
            let database = service::db_path_for(&state, &Settings::default());
            let mut writer = Index::open(&database).unwrap();
            writer.rebuild(&[root], &cancel).unwrap();
            (state, path)
        };
        let (old_state, _) = make_index("old");
        let (new_state, new_path) = make_index("new");
        let (sender, events) = mpsc::channel();
        let mut workers = Workers {
            delivery: Delivery {
                sender,
                context: egui::Context::default(),
            },
            events,
            requests: None,
            reader_generation: 0,
        };
        workers.open_index(&old_state, None);
        assert!(workers.overview(false, Settings::default()));
        workers.open_index(&new_state, None);
        assert!(workers.overview(false, Settings::default()));
        assert!(workers.search(1, "indexed".into(), Arc::new(cancel)));

        let mut retired = false;
        let mut current = false;
        let mut searched = false;
        for _ in 0..3 {
            match workers
                .events
                .recv_timeout(std::time::Duration::from_secs(5))
                .unwrap()
            {
                Event::Overview(reader, result) => {
                    assert_eq!(result.unwrap().stats.entries, 1);
                    if workers.is_current_reader(reader) {
                        current = true;
                    } else {
                        retired = true;
                    }
                }
                Event::Search(1, result) => {
                    let found = result.unwrap();
                    assert_eq!(found.hits.len(), 1);
                    assert_eq!(found.hits[0].path, new_path);
                    searched = true;
                }
                _ => panic!("unexpected worker event"),
            }
        }
        assert!(retired && current && searched);

        let changed = Settings {
            index_directory: Some(directory.join("relocated")),
            ..Settings::default()
        };
        std::fs::write(
            service::settings_path(&new_state),
            serde_json::to_vec(&changed).unwrap(),
        )
        .unwrap();
        assert!(workers.overview(false, Settings::default()));
        match workers
            .events
            .recv_timeout(std::time::Duration::from_secs(5))
            .unwrap()
        {
            Event::SettingsChanged(reader, settings) => {
                assert!(workers.is_current_reader(reader));
                assert_eq!(settings, changed);
            }
            _ => panic!("expected an external index storage change"),
        }
        assert!(workers.close_index());
        assert!(matches!(
            workers
                .events
                .recv_timeout(std::time::Duration::from_secs(5)),
            Ok(Event::IndexClosed)
        ));
        std::fs::remove_file(service::db_path_for(&new_state, &Settings::default())).unwrap();
    }
}
