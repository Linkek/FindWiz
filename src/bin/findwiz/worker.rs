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
    Overview(Result<Overview, String>),
    Search(u64, Result<SearchResult, String>),
    SettingsSaved(SystemTime, Result<Settings, String>),
    RefreshRequested(Result<(), String>),
    IndexActivity(BackgroundEvent),
    WatcherStopped(Result<(), String>),
    Login(Result<bool, String>),
    Picked(Option<PathBuf>),
    Opened(Result<(), String>),
    #[cfg(windows)]
    WindowsSearch(PathBuf, Result<bool, String>),
}

pub(super) struct Overview {
    pub(super) stats: IndexStats,
    pub(super) revision: Option<i64>,
    pub(super) background: Option<BackgroundStatus>,
}

pub(super) struct SearchResult {
    pub(super) hits: Vec<SearchHit>,
    pub(super) limited: bool,
}

enum Request {
    Overview {
        external_watcher: bool,
    },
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
        }
    }

    pub(super) fn open_index(&mut self, directory: &Path) {
        let (send, receive) = mpsc::channel();
        self.requests = Some(send);
        let directory = directory.to_owned();
        let delivery = self.delivery.clone();
        thread::spawn(move || {
            let mut index = None;
            while let Ok(request) = receive.recv() {
                match request {
                    Request::Overview { external_watcher } => {
                        delivery.send(Event::Overview(overview(
                            &mut index,
                            &directory,
                            external_watcher,
                        )));
                    }
                    Request::Search {
                        generation,
                        query,
                        cancelled,
                    } => {
                        if cancelled.load(Ordering::Relaxed) {
                            continue;
                        }
                        let found = search(&mut index, &directory, &query, &cancelled);
                        if !cancelled.load(Ordering::Relaxed) {
                            delivery.send(Event::Search(generation, found));
                        }
                    }
                }
            }
        });
    }

    pub(super) fn overview(&self, external_watcher: bool) -> bool {
        self.requests.as_ref().is_some_and(|requests| {
            requests
                .send(Request::Overview { external_watcher })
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

    pub(super) fn save_sources(&self, directory: PathBuf, settings: Settings) {
        self.delivery.job(move || {
            Event::SettingsSaved(
                SystemTime::now(),
                service::save_settings(&directory, &settings)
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

    pub(super) fn pick_folder(&self) {
        self.delivery.job(|| {
            Event::Picked(
                rfd::FileDialog::new()
                    .set_title("Choose a folder for FindWiz")
                    .pick_folder(),
            )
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
    directory: &Path,
) -> Result<Option<&'a Index>, String> {
    if index.is_none() {
        let path = service::db_path(directory);
        if path.try_exists().map_err(|error| error.to_string())? {
            *index = Some(Index::open_read_only(&path).map_err(|error| error.to_string())?);
        }
    }
    Ok(index.as_ref())
}

fn overview(
    index: &mut Option<Index>,
    directory: &Path,
    external_watcher: bool,
) -> Result<Overview, String> {
    let background = if external_watcher {
        service::background_status(directory).ok().flatten()
    } else {
        None
    };
    let Some(index) = get_index(index, directory)? else {
        return Ok(Overview {
            stats: IndexStats::default(),
            revision: None,
            background,
        });
    };
    Ok(Overview {
        // Read this before the snapshot stats so a racing commit is visible on the next poll.
        revision: Some(index.revision().map_err(|error| error.to_string())?),
        stats: index.stats().map_err(|error| error.to_string())?,
        background,
    })
}

fn search(
    index: &mut Option<Index>,
    directory: &Path,
    query: &str,
    cancelled: &AtomicBool,
) -> Result<SearchResult, String> {
    let Some(index) = get_index(index, directory)? else {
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
        let mut index = None;
        let stats = overview(&mut index, &directory, false).unwrap();
        assert_eq!(stats.stats, IndexStats::default());
        assert!(stats.revision.is_none());
        let results = search(&mut index, &directory, "name", &AtomicBool::new(false)).unwrap();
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
        let mut writer = Index::open(&service::db_path(&directory)).unwrap();
        writer
            .rebuild(std::slice::from_ref(&root), &cancel)
            .unwrap();
        let mut reader = None;
        let before = overview(&mut reader, &directory, false).unwrap();
        let path = root.join("new-match.txt");
        std::fs::write(&path, "fixture").unwrap();
        writer
            .apply_file_changes(std::slice::from_ref(&path), &cancel)
            .unwrap();
        let after = overview(&mut reader, &directory, false).unwrap();
        assert_ne!(before.revision, after.revision);
        let found = search(&mut reader, &directory, "new-match", &cancel).unwrap();
        assert_eq!(found.hits.len(), 1);
        assert_eq!(found.hits[0].path, path);
    }
}
