use std::path::{Path, PathBuf};
use std::sync::Arc;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::mpsc::{self, Receiver, Sender};
use std::thread;

use eframe::egui;
use findwiz::index::{Index, IndexStats, RebuildReport, SearchHit};
use findwiz::service::{self, Settings};

const RESULT_LIMIT: usize = 250;

pub(super) enum Event {
    Started(Result<(PathBuf, Settings, Vec<PathBuf>), String>),
    Overview(Result<Overview, String>),
    Search(u64, Result<SearchResult, String>),
    SettingsSaved(Settings),
    Rebuilt(Result<RebuildReport, String>),
    Login(Result<bool, String>),
    Picked(Option<PathBuf>),
    Opened(Result<(), String>),
    #[cfg(windows)]
    WindowsSearch(PathBuf, Result<bool, String>),
}

pub(super) struct Overview {
    pub(super) stats: IndexStats,
    pub(super) roots: Vec<PathBuf>,
}

pub(super) struct SearchResult {
    pub(super) hits: Vec<SearchHit>,
    pub(super) limited: bool,
}

enum Request {
    Overview,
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
            self.context.request_repaint();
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
                        Ok((directory, settings, service::suggested_roots()))
                    })
                    .map_err(|error| error.to_string()),
            )
        });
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
                    Request::Overview => {
                        delivery.send(Event::Overview(overview(&mut index, &directory)));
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
        self.overview();
    }

    pub(super) fn overview(&self) {
        if let Some(requests) = &self.requests {
            let _ = requests.send(Request::Overview);
        }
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

    pub(super) fn rebuild(
        &self,
        directory: PathBuf,
        settings: Settings,
        save: bool,
        cancelled: Arc<AtomicBool>,
    ) {
        let delivery = self.delivery.clone();
        thread::spawn(move || {
            if save {
                if let Err(error) = service::save_settings(&directory, &settings) {
                    delivery.send(Event::Rebuilt(Err(format!(
                        "Could not save your folders. {error}"
                    ))));
                    return;
                }
                delivery.send(Event::SettingsSaved(Settings {
                    roots: settings.roots.clone(),
                }));
            }
            let result = service::refresh_once(&directory, &settings.roots, &cancelled);
            delivery.send(Event::Rebuilt(result.map_err(|error| error.to_string())));
        });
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

fn overview(index: &mut Option<Index>, directory: &Path) -> Result<Overview, String> {
    let Some(index) = get_index(index, directory)? else {
        return Ok(Overview {
            stats: IndexStats {
                roots: 0,
                entries: 0,
            },
            roots: Vec::new(),
        });
    };
    Ok(Overview {
        stats: index.stats().map_err(|error| error.to_string())?,
        roots: index.roots().map_err(|error| error.to_string())?,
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
        let stats = overview(&mut index, &directory).unwrap();
        assert_eq!(stats.stats, IndexStats::default());
        assert!(stats.roots.is_empty());
        let results = search(&mut index, &directory, "name", &AtomicBool::new(false)).unwrap();
        assert!(results.hits.is_empty());
        assert!(!directory.exists());
    }
}
