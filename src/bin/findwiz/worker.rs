use std::path::{Path, PathBuf};
use std::sync::Arc;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::mpsc::{self, Receiver, Sender};
use std::thread;
use std::time::SystemTime;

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
    pub(super) revision: Option<i64>,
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
            let mut index = None;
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
                                service::checked_db_path_for(&directory, &settings)
                                    .map_err(|error| error.to_string())
                                    .and_then(|path| {
                                        overview(&mut index, &directory, &path, external_watcher)
                                    })
                                    .map(Box::new),
                            ),
                            Err(error) => {
                                Event::Overview(reader_generation, Err(error.to_string()))
                            }
                        };
                        delivery.send(event);
                    }
                    Request::Close => {
                        drop(index.take());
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
                            let database = service::checked_db_path_for(&directory, &settings)
                                .map_err(|error| error.to_string())?;
                            search(&mut index, &database, &query, &cancelled)
                        })();
                        if !cancelled.load(Ordering::Relaxed) {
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

fn get_index<'a>(
    index: &'a mut Option<Index>,
    database: &Path,
) -> Result<Option<&'a Index>, String> {
    if index.is_none() && database.try_exists().map_err(|error| error.to_string())? {
        *index = Some(Index::open_read_only(database).map_err(|error| error.to_string())?);
    }
    Ok(index.as_ref())
}

fn overview(
    index: &mut Option<Index>,
    directory: &Path,
    database: &Path,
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
    let Some(index) = get_index(index, database)? else {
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
        revision: Some(index.revision().map_err(|error| error.to_string())?),
        stats: index.stats().map_err(|error| error.to_string())?,
        disk_bytes: database_size(database),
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
    index: &mut Option<Index>,
    database: &Path,
    query: &str,
    cancelled: &AtomicBool,
) -> Result<SearchResult, String> {
    let Some(index) = get_index(index, database)? else {
        return Ok(SearchResult {
            hits: Vec::new(),
            limited: false,
        });
    };
    let mut hits = index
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
        let database = service::db_path_for(&directory, &Settings::default());
        let mut index = None;
        let stats = overview(&mut index, &directory, &database, false).unwrap();
        assert_eq!(stats.stats, IndexStats::default());
        assert!(stats.revision.is_none());
        assert!(stats.disk_bytes.is_none());
        let results = search(&mut index, &database, "name", &AtomicBool::new(false)).unwrap();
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
        let database = service::db_path_for(&directory, &Settings::default());
        let mut writer = Index::open(&database).unwrap();
        writer
            .rebuild(std::slice::from_ref(&root), &cancel)
            .unwrap();
        let mut reader = None;
        let before = overview(&mut reader, &directory, &database, false).unwrap();
        let path = root.join("new-match.txt");
        std::fs::write(&path, "fixture").unwrap();
        writer
            .apply_file_changes(std::slice::from_ref(&path), &cancel)
            .unwrap();
        let after = overview(&mut reader, &directory, &database, false).unwrap();
        assert_ne!(before.revision, after.revision);
        assert!(after.disk_bytes.is_some_and(|bytes| bytes > 0));
        let found = search(&mut reader, &database, "new-match", &cancel).unwrap();
        assert_eq!(found.hits.len(), 1);
        assert_eq!(found.hits[0].path, path);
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
