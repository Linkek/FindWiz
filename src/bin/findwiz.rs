#![cfg_attr(all(windows, not(debug_assertions)), windows_subsystem = "windows")]

#[path = "findwiz/drives.rs"]
mod drives;
#[cfg(windows)]
#[path = "findwiz/quick_search.rs"]
mod quick_search;
#[path = "findwiz/shell.rs"]
mod shell;
#[cfg(windows)]
#[path = "findwiz/tray.rs"]
mod tray;
#[path = "findwiz/view.rs"]
mod view;
#[path = "findwiz/worker.rs"]
mod worker;

use std::ffi::OsString;
use std::path::{Path, PathBuf};
use std::sync::Arc;
use std::sync::atomic::{AtomicBool, Ordering};
use std::time::{Duration, Instant, SystemTime};

use drives::DriveRoot;
use eframe::egui;
use findwiz::index::{IndexProgress, RebuildReport};
use findwiz::service::{self, BackgroundEvent, BackgroundStatus, Settings};
use worker::{Event, FolderPicker, Overview, SearchResult, Workers};

const INDEX_POLL_INTERVAL: Duration = Duration::from_millis(750);
const IDLE_INDEX_POLL_INTERVAL: Duration = Duration::from_secs(3);
const WATCHER_RETRY: Duration = Duration::from_secs(5);

#[derive(Debug, Eq, PartialEq)]
enum Launch {
    Desktop(String),
    Background,
}

fn launch_arguments(arguments: impl IntoIterator<Item = OsString>) -> Result<Launch, &'static str> {
    let mut args = arguments.into_iter();
    let launch = match args.next() {
        None => Launch::Desktop(String::new()),
        Some(flag) if flag == "--background" => Launch::Background,
        Some(flag) if flag == "--search" => {
            let query = args.next().ok_or("--search requires one query argument.")?;
            Launch::Desktop(
                query
                    .into_string()
                    .map_err(|_| "The query must be valid Unicode.")?,
            )
        }
        Some(_) => return Err("Usage: findwiz [--search QUERY | --background]"),
    };
    if args.next().is_some() {
        return Err("Usage: findwiz [--search QUERY | --background]");
    }
    Ok(launch)
}

fn main() -> std::process::ExitCode {
    let launch = match launch_arguments(std::env::args_os().skip(1)) {
        Ok(launch) => launch,
        Err(error) => {
            eprintln!("{error}");
            return std::process::ExitCode::FAILURE;
        }
    };
    let background = matches!(launch, Launch::Background);
    #[cfg(windows)]
    let (tray, tray_error) = match tray::launch(&launch) {
        Ok(Some(tray)) => (Some(tray), None),
        Ok(None) => return std::process::ExitCode::SUCCESS,
        Err(error) => (None, Some(error.to_string())),
    };
    #[cfg(windows)]
    let resident = tray.is_some();
    #[cfg(not(windows))]
    let resident = false;
    if background && !resident {
        let run = || -> Result<(), Box<dyn std::error::Error + Send + Sync>> {
            service::run_login_background(&service::state_dir()?, &AtomicBool::new(false))?;
            Ok(())
        };
        return match run() {
            Ok(()) => std::process::ExitCode::SUCCESS,
            Err(error) => {
                eprintln!("FindWiz could not run the background index. {error}");
                std::process::ExitCode::FAILURE
            }
        };
    }

    let initial_query = match launch {
        Launch::Desktop(query) => query,
        Launch::Background => String::new(),
    };

    shell::set_app_identity();
    let options = eframe::NativeOptions {
        viewport: egui::ViewportBuilder::default()
            .with_app_id("io.github.linkek.findwiz")
            .with_title("FindWiz")
            .with_visible(!background)
            .with_active(!background)
            .with_inner_size([900.0, 620.0])
            .with_min_inner_size([480.0, 440.0])
            .with_icon(
                eframe::icon_data::from_png_bytes(include_bytes!("../../assets/findwiz.png"))
                    .expect("valid bundled FindWiz icon"),
            ),
        renderer: eframe::Renderer::Glow,
        ..Default::default()
    };
    match eframe::run_native(
        "FindWiz",
        options,
        Box::new(move |creation| {
            Ok(Box::new(FindWiz::new(
                &creation.egui_ctx,
                initial_query,
                #[cfg(windows)]
                tray,
                #[cfg(windows)]
                tray_error,
            )))
        }),
    ) {
        Ok(()) => std::process::ExitCode::SUCCESS,
        Err(error) => {
            eprintln!("FindWiz could not start. {error}");
            std::process::ExitCode::FAILURE
        }
    }
}

#[derive(Default)]
struct SourceSelection {
    roots: Vec<PathBuf>,
    new_path: String,
    root_error: Option<String>,
}

impl SourceSelection {
    fn add(&mut self, root: PathBuf, drives: &[DriveRoot]) {
        if !self.roots.iter().any(|existing| {
            drives::same_root(existing, &root)
                || drives
                    .iter()
                    .any(|drive| matches_drive(existing, drive) && matches_drive(&root, drive))
        }) {
            self.roots.push(root);
        }
    }

    fn toggle_drive(&mut self, drive: &DriveRoot) {
        if self.roots.iter().any(|root| matches_drive(root, drive)) {
            self.roots.retain(|root| !matches_drive(root, drive));
        } else {
            self.roots.push(drive.path.clone());
        }
    }
}

fn matches_drive(root: &Path, drive: &DriveRoot) -> bool {
    drives::same_root(root, &drive.path)
        || drive
            .network_path
            .as_ref()
            .is_some_and(|alias| drives::same_root(root, alias))
}

struct Preferences {
    sources: SourceSelection,
    index_directory: Option<PathBuf>,
    #[cfg(windows)]
    windows_search: std::collections::HashMap<PathBuf, Result<bool, String>>,
    #[cfg(windows)]
    windows_pending: Option<PathBuf>,
}

struct FindWiz {
    workers: Workers,
    directory: Option<PathBuf>,
    settings: Settings,
    suggested: Vec<PathBuf>,
    drives: Option<Vec<DriveRoot>>,
    overview: Option<Overview>,
    overview_due: Instant,
    overview_pending: bool,
    report: Option<RebuildReport>,
    progress: Option<IndexProgress>,
    checking: Option<PathBuf>,
    unavailable_sources: Vec<(PathBuf, String)>,
    watcher: Option<Arc<AtomicBool>>,
    watch_due: Option<Instant>,
    watch_error: Option<String>,
    external_watcher: bool,
    awaiting_update: Option<SystemTime>,
    settings_pending: bool,
    storage_detached: bool,
    reader_closing: bool,
    pending_storage_save: Option<Settings>,
    refresh_pending: bool,
    query: String,
    focus_query: bool,
    generation: u64,
    due: Option<Instant>,
    search: Option<Arc<AtomicBool>>,
    refresh_search_pending: bool,
    results: Option<Arc<SearchResult>>,
    selected: usize,
    scroll_to_selected: bool,
    preferences: Option<Preferences>,
    onboarding: SourceSelection,
    onboarding_index_directory: Option<PathBuf>,
    picker_open: bool,
    file_action_pending: bool,
    login: Option<bool>,
    login_pending: bool,
    login_error: Option<String>,
    index_error: Option<String>,
    search_error: Option<String>,
    error: Option<String>,
    #[cfg(windows)]
    tray: Option<tray::Resident>,
    #[cfg(windows)]
    tray_error: Option<String>,
    #[cfg(windows)]
    quick_search: quick_search::QuickSearch,
}

impl FindWiz {
    fn new(
        context: &egui::Context,
        query: String,
        #[cfg(windows)] tray: Option<tray::Resident>,
        #[cfg(windows)] tray_error: Option<String>,
    ) -> Self {
        view::configure(context);
        #[cfg(windows)]
        if let Some(tray) = &tray {
            tray.attach(context);
        }
        Self {
            workers: Workers::start(context),
            directory: None,
            settings: Settings::default(),
            suggested: Vec::new(),
            drives: None,
            overview: None,
            overview_due: Instant::now(),
            overview_pending: false,
            report: None,
            progress: None,
            checking: None,
            unavailable_sources: Vec::new(),
            watcher: None,
            watch_due: None,
            watch_error: None,
            external_watcher: false,
            awaiting_update: None,
            settings_pending: false,
            storage_detached: false,
            reader_closing: false,
            pending_storage_save: None,
            refresh_pending: false,
            query,
            focus_query: true,
            generation: 0,
            due: None,
            search: None,
            refresh_search_pending: false,
            results: None,
            selected: 0,
            scroll_to_selected: false,
            preferences: None,
            onboarding: SourceSelection::default(),
            onboarding_index_directory: None,
            picker_open: false,
            file_action_pending: false,
            login: None,
            login_pending: true,
            login_error: None,
            index_error: None,
            search_error: None,
            error: None,
            #[cfg(windows)]
            tray,
            #[cfg(windows)]
            tray_error,
            #[cfg(windows)]
            quick_search: quick_search::QuickSearch::default(),
        }
    }

    fn poll(&mut self, context: &egui::Context) {
        while let Ok(event) = self.workers.events.try_recv() {
            match event {
                Event::Started(Ok((directory, settings))) => {
                    self.directory = Some(directory);
                    self.open_configured_index(&settings);
                    self.onboarding_index_directory
                        .clone_from(&settings.index_directory);
                    self.settings = settings;
                    if !self.settings.roots.is_empty() {
                        self.watch_due = Some(Instant::now());
                    }
                    self.schedule_search(Duration::ZERO);
                }
                Event::Started(Err(error)) => {
                    self.error = Some(format!("Could not load settings. {error}"))
                }
                Event::SuggestedFolders(suggested) => self.suggested = suggested,
                Event::Drives(drives) => self.drives = Some(drives),
                Event::Overview(reader, result) if self.workers.is_current_reader(reader) => {
                    self.overview_pending = false;
                    match result {
                        Ok(overview) => self.update_overview(*overview),
                        Err(error) => {
                            self.overview = None;
                            self.reset_search();
                            self.index_error = Some(format!("Could not read the index. {error}"));
                        }
                    }
                }
                Event::Overview(..) => {}
                Event::SettingsChanged(reader, settings)
                    if self.workers.is_current_reader(reader) =>
                {
                    self.overview_pending = false;
                    if !self.settings_pending {
                        self.apply_external_settings(settings);
                    }
                }
                Event::SettingsChanged(..) => {}
                Event::Search(generation, result) if generation == self.generation => {
                    self.search = None;
                    match result {
                        Ok(found) => {
                            self.search_error = None;
                            let previous = self.selected;
                            replace_results(&mut self.results, &mut self.selected, found);
                            self.scroll_to_selected |= previous != self.selected;
                        }
                        Err(error) => {
                            self.results = None;
                            self.search_error =
                                Some(format!("Could not search the index. {error}"));
                        }
                    }
                }
                Event::Search(..) => {}
                Event::StorageChecked(result) => match result {
                    Ok(settings) => self.detach_for_storage_save(settings),
                    Err(error) => {
                        self.settings_pending = false;
                        self.error = Some(format!("Could not use that index folder. {error}"));
                    }
                },
                Event::IndexClosed => self.reader_closing = false,
                Event::SettingsSaved(requested_at, result) => {
                    self.settings_pending = false;
                    let storage_detached = std::mem::take(&mut self.storage_detached);
                    match result {
                        Ok(settings) => {
                            let storage_changed =
                                self.settings.index_directory != settings.index_directory;
                            if storage_changed {
                                self.open_configured_index(&settings);
                            }
                            if self.settings.roots != settings.roots {
                                self.onboarding = SourceSelection::default();
                            }
                            self.onboarding_index_directory
                                .clone_from(&settings.index_directory);
                            self.settings = settings;
                            self.report = None;
                            self.progress = None;
                            self.checking = None;
                            self.unavailable_sources.clear();
                            self.awaiting_update = Some(requested_at);
                            if let Some(watcher) = &self.watcher {
                                watcher.store(true, Ordering::Relaxed);
                            }
                            self.watch_due = Some(Instant::now());
                            self.close_preferences();
                            self.schedule_search(Duration::ZERO);
                        }
                        Err(error) => {
                            if storage_detached {
                                let current = self.settings.clone();
                                self.open_configured_index(&current);
                                if !current.roots.is_empty() || self.awaiting_update.is_some() {
                                    self.watch_due = Some(Instant::now());
                                }
                                self.schedule_search(Duration::ZERO);
                            }
                            self.error =
                                Some(format!("Could not save your FindWiz settings. {error}"))
                        }
                    }
                }
                Event::RefreshRequested(result) => {
                    self.refresh_pending = false;
                    if let Err(error) = result {
                        self.awaiting_update = None;
                        self.error = Some(format!("Could not request an index update. {error}"));
                    }
                }
                Event::IndexActivity(event)
                    if self
                        .watcher
                        .as_ref()
                        .is_some_and(|watcher| !watcher.load(Ordering::Relaxed)) =>
                {
                    self.external_watcher = false;
                    self.handle_index_activity(event);
                }
                Event::IndexActivity(_) => {}
                Event::WatcherStopped(result) => {
                    let stopped = self
                        .watcher
                        .take()
                        .is_some_and(|watcher| watcher.load(Ordering::Relaxed));
                    if !stopped {
                        self.external_watcher = result.is_ok();
                        self.overview_due = Instant::now();
                    }
                    if let Err(error) = result {
                        self.watch_error =
                            Some(format!("Could not update the index. {error}. Retrying…"));
                    }
                    if !self.storage_detached
                        && self.watch_due.is_none()
                        && (!self.settings.roots.is_empty() || self.awaiting_update.is_some())
                    {
                        self.watch_due = Some(Instant::now() + WATCHER_RETRY);
                    }
                }
                Event::Login(result) => {
                    self.login_pending = false;
                    match result {
                        Ok(enabled) => {
                            self.login = Some(enabled);
                            self.login_error = None;
                        }
                        Err(error) => {
                            self.login_error =
                                Some(format!("Could not check or change login startup. {error}"))
                        }
                    }
                }
                Event::Picked(picker, picked) => {
                    self.picker_open = false;
                    if let Some(path) = picked {
                        match picker {
                            FolderPicker::Source => {
                                let sources = self
                                    .preferences
                                    .as_mut()
                                    .map_or(&mut self.onboarding, |preferences| {
                                        &mut preferences.sources
                                    });
                                sources.add(path, self.drives.as_deref().unwrap_or_default());
                            }
                            FolderPicker::IndexStorage => self.set_index_directory(Some(path)),
                        }
                    }
                }
                Event::Opened(result) => {
                    self.file_action_pending = false;
                    if let Err(error) = result {
                        self.error = Some(error);
                    }
                }
                #[cfg(windows)]
                Event::WindowsSearch(path, result) => {
                    if let Some(preferences) = &mut self.preferences {
                        preferences.windows_pending = None;
                        preferences.windows_search.insert(path, result);
                    }
                }
            }
        }

        if self.storage_detached {
            if self.watcher.is_none()
                && !self.reader_closing
                && let Some(settings) = self.pending_storage_save.take()
                && let Some(directory) = self.directory.clone()
            {
                self.workers
                    .save_settings(directory, self.settings.clone(), settings);
            }
            return;
        }

        let now = Instant::now();
        if self.watcher.is_none()
            && let Some(due) = self.watch_due
        {
            if due <= now {
                self.start_watcher();
            } else {
                context.request_repaint_after(due - now);
            }
        }
        if self.refresh_search_pending && self.search.is_none() && self.due.is_none() {
            self.refresh_search_pending = false;
            if !self.query.trim().is_empty() {
                self.due = Some(now);
            }
        }
        if let Some(due) = self.due {
            let wait = due.saturating_duration_since(now);
            if wait.is_zero() {
                self.due = None;
                let cancelled = Arc::new(AtomicBool::new(false));
                if self.workers.search(
                    self.generation,
                    self.query.trim().to_owned(),
                    Arc::clone(&cancelled),
                ) {
                    self.search = Some(cancelled);
                }
            } else {
                context.request_repaint_after(wait);
            }
        }
        if self.directory.is_some() && !self.overview_pending {
            if self.overview_due <= now {
                self.overview_pending = self
                    .workers
                    .overview(self.external_watcher, self.settings.clone());
                let interval = if self.settings.roots.is_empty() && self.awaiting_update.is_none() {
                    IDLE_INDEX_POLL_INTERVAL
                } else {
                    INDEX_POLL_INTERVAL
                };
                self.overview_due = now + interval;
            } else {
                context.request_repaint_after(self.overview_due - now);
            }
        }
    }

    fn open_configured_index(&mut self, settings: &Settings) {
        if let Some(directory) = &self.directory {
            self.workers
                .open_index(directory, settings.index_directory.clone());
            self.overview = None;
            self.overview_pending = false;
            self.overview_due = Instant::now();
            self.index_error = None;
        }
    }

    fn apply_external_settings(&mut self, settings: Settings) {
        let storage_changed = self.settings.index_directory != settings.index_directory;
        if storage_changed {
            self.open_configured_index(&settings);
        }
        if self.onboarding_index_directory == self.settings.index_directory {
            self.onboarding_index_directory
                .clone_from(&settings.index_directory);
        }
        if let Some(preferences) = &mut self.preferences {
            if preferences.index_directory == self.settings.index_directory {
                preferences
                    .index_directory
                    .clone_from(&settings.index_directory);
            }
            if preferences.sources.roots == self.settings.roots {
                preferences.sources.roots.clone_from(&settings.roots);
            }
        }
        self.settings = settings;
        self.report = None;
        self.progress = None;
        self.checking = None;
        self.unavailable_sources.clear();
        self.awaiting_update = None;
        if self.watcher.is_none() && self.watch_due.is_none() && !self.settings.roots.is_empty() {
            self.watch_due = Some(Instant::now());
        }
        if storage_changed {
            self.schedule_search(Duration::ZERO);
        }
    }

    fn update_overview(&mut self, mut overview: Overview) {
        self.index_error = None;
        let has_background_status = overview.background.is_some();
        if self.external_watcher
            && let Some(status) = overview.background.take()
        {
            self.apply_background_status(status);
        } else if self.external_watcher {
            self.progress = None;
            self.checking = None;
        }
        let revision_changed = self
            .overview
            .as_ref()
            .is_none_or(|previous| previous.revision != overview.revision);
        if revision_changed {
            self.refresh_search_pending = true;
        }
        let nothing_to_clear = self.settings.roots.is_empty() && overview.revision.is_none();
        let unreported_update = self.external_watcher
            && !has_background_status
            && self.awaiting_update.is_some_and(|request| {
                revision_changed || request.elapsed().is_ok_and(|wait| wait >= WATCHER_RETRY)
            });
        if nothing_to_clear || unreported_update {
            self.awaiting_update = None;
        }
        self.overview = Some(overview);
    }

    fn apply_background_status(&mut self, status: BackgroundStatus) {
        // A newly requested refresh should stay pending while we still see an older report.
        if self
            .awaiting_update
            .is_some_and(|request| status.updated_at.is_none_or(|updated| updated < request))
        {
            return;
        }
        self.progress = status.progress;
        self.checking = status.checking;
        self.unavailable_sources = status.unavailable;
        if self.awaiting_update.is_none_or(|request| {
            status
                .report_updated_at
                .is_some_and(|updated| updated >= request)
        }) && let Some(report) = status.report
        {
            self.awaiting_update = None;
            self.report = Some(report);
        }
        self.watch_error = status.failure.map(|error| {
            self.awaiting_update = None;
            format!("Could not update the index. {error}. Retrying…")
        });
    }

    fn handle_index_activity(&mut self, event: BackgroundEvent) {
        match event {
            BackgroundEvent::Checking(path) => self.checking = path,
            BackgroundEvent::Progress(progress) => {
                self.watch_error = None;
                self.checking = None;
                if progress.visible
                    && progress.entries > 0
                    && self
                        .overview
                        .as_ref()
                        .is_none_or(|overview| overview.stats.entries == 0)
                {
                    self.overview_due = Instant::now();
                }
                self.progress = Some(progress);
            }
            BackgroundEvent::Updated(report) => {
                self.watch_error = None;
                if let Some(report) = report {
                    self.checking = None;
                    self.progress = None;
                    self.awaiting_update = None;
                    self.report = Some(report);
                }
                self.overview_due = Instant::now();
            }
            BackgroundEvent::Unavailable(sources) => self.unavailable_sources = sources,
            BackgroundEvent::Failed(error) => {
                self.checking = None;
                self.progress = None;
                self.awaiting_update = None;
                self.watch_error = Some(format!("Could not update the index. {error}. Retrying…"));
            }
        }
    }

    fn schedule_search(&mut self, delay: Duration) {
        self.reset_search();
        self.due = (self.directory.is_some() && !self.query.trim().is_empty())
            .then(|| Instant::now() + delay);
    }

    fn reset_search(&mut self) {
        if let Some(cancelled) = self.search.take() {
            cancelled.store(true, Ordering::Relaxed);
        }
        self.generation = self.generation.wrapping_add(1);
        self.selected = 0;
        self.scroll_to_selected = true;
        self.results = None;
        self.search_error = None;
        self.refresh_search_pending = false;
        self.due = None;
    }

    fn open_preferences(&mut self) {
        if self.preferences.is_none() && !self.picker_open {
            self.preferences = Some(Preferences {
                sources: SourceSelection {
                    roots: self.settings.roots.clone(),
                    ..Default::default()
                },
                index_directory: self.settings.index_directory.clone(),
                #[cfg(windows)]
                windows_search: std::collections::HashMap::new(),
                #[cfg(windows)]
                windows_pending: None,
            });
        }
    }

    fn close_preferences(&mut self) {
        self.preferences = None;
        self.focus_query = true;
    }

    fn pick_folder(&mut self, picker: FolderPicker, initial: Option<PathBuf>) {
        if !self.picker_open {
            self.picker_open = true;
            self.workers.pick_folder(picker, initial);
        }
    }

    fn set_index_directory(&mut self, chosen: Option<PathBuf>) {
        let selection = self
            .preferences
            .as_mut()
            .map_or(&mut self.onboarding_index_directory, |preferences| {
                &mut preferences.index_directory
            });
        *selection = chosen;
    }

    fn start_watcher(&mut self) {
        if let Some(directory) = self.directory.clone() {
            let cancelled = Arc::new(AtomicBool::new(false));
            self.workers.watch(directory, Arc::clone(&cancelled));
            self.watcher = Some(cancelled);
            self.watch_due = None;
        }
    }

    fn save_settings(&mut self, settings: Settings) {
        if let Some(directory) = self.directory.clone() {
            self.error = None;
            self.settings_pending = true;
            if settings.index_directory != self.settings.index_directory {
                self.workers.validate_storage(directory, settings);
            } else {
                self.workers
                    .save_settings(directory, self.settings.clone(), settings);
            }
        }
    }

    fn detach_for_storage_save(&mut self, settings: Settings) {
        self.storage_detached = true;
        self.pending_storage_save = Some(settings);
        self.progress = None;
        self.checking = None;
        self.watch_due = None;
        if let Some(watcher) = &self.watcher {
            watcher.store(true, Ordering::Relaxed);
        }
        self.schedule_search(Duration::ZERO);
        self.reader_closing = self.workers.close_index();
    }

    fn request_rebuild(&mut self) {
        if let Some(directory) = self.directory.clone() {
            self.error = None;
            self.watch_error = None;
            self.awaiting_update = Some(SystemTime::now());
            self.refresh_pending = true;
            self.workers.request_refresh(directory);
        }
    }

    fn open_item(&mut self, index: usize, reveal: bool) {
        if let Some(hit) = self
            .results
            .as_ref()
            .and_then(|results| results.hits.get(index))
        {
            self.open_path(hit.path.clone(), reveal);
        }
    }

    fn open_path(&mut self, path: PathBuf, reveal: bool) {
        if !self.file_action_pending
            && self
                .results
                .as_ref()
                .is_some_and(|results| results.hits.iter().any(|hit| hit.path == path))
        {
            self.error = None;
            self.file_action_pending = true;
            self.workers.open_item(path, reveal);
        }
    }
}

fn replace_results(
    results: &mut Option<Arc<SearchResult>>,
    selected: &mut usize,
    next: SearchResult,
) {
    let selected_path = results
        .as_ref()
        .and_then(|current| current.hits.get(*selected))
        .map(|hit| &hit.path);
    *selected = selected_path
        .and_then(|path| next.hits.iter().position(|hit| &hit.path == path))
        .unwrap_or_else(|| (*selected).min(next.hits.len().saturating_sub(1)));
    *results = Some(Arc::new(next));
}

impl Drop for FindWiz {
    fn drop(&mut self) {
        for flag in [&self.watcher, &self.search].into_iter().flatten() {
            flag.store(true, Ordering::Relaxed);
        }
    }
}

impl eframe::App for FindWiz {
    fn logic(&mut self, context: &egui::Context, _frame: &mut eframe::Frame) {
        self.poll(context);
        #[cfg(windows)]
        self.resident_logic(context);
    }

    fn ui(&mut self, root_ui: &mut egui::Ui, _frame: &mut eframe::Frame) {
        let context = root_ui.ctx().clone();
        self.show(root_ui, &context);
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn arguments(values: &[&str]) -> Result<Launch, &'static str> {
        launch_arguments(values.iter().map(OsString::from))
    }

    #[test]
    fn desktop_search_preserves_a_single_query_argument() {
        for query in ["", "-folder", "--background", "two words", "café"] {
            assert_eq!(
                arguments(&["--search", query]),
                Ok(Launch::Desktop(query.into()))
            );
        }
    }

    #[test]
    fn validates_launch_modes() {
        assert_eq!(arguments(&[]), Ok(Launch::Desktop(String::new())));
        assert_eq!(arguments(&["--background"]), Ok(Launch::Background));
        assert!(arguments(&["--search"]).is_err());
        assert!(arguments(&["--search", "one", "two"]).is_err());
        assert!(arguments(&["--background", "extra"]).is_err());
        assert!(arguments(&["unknown"]).is_err());
    }

    #[test]
    fn source_cards_toggle_independently_and_match_known_network_aliases() {
        let fixture = tempfile::tempdir().unwrap();
        let local = DriveRoot {
            path: fixture.path().join("local"),
            label: "Local".into(),
            kind: drives::DriveKind::Local,
            network_path: None,
        };
        let server_path = fixture.path().join("server").join("share");
        let mapped = DriveRoot {
            path: fixture.path().join("mapped"),
            label: "Mapped".into(),
            kind: drives::DriveKind::Network,
            network_path: Some(server_path.clone()),
        };
        let drives = [local, mapped];
        let mut sources = SourceSelection::default();
        sources.toggle_drive(&drives[0]);
        sources.toggle_drive(&drives[1]);
        sources.add(server_path.clone(), &drives);
        assert_eq!(
            sources.roots,
            [drives[0].path.clone(), drives[1].path.clone()]
        );
        sources.toggle_drive(&drives[1]);
        sources.add(server_path.clone(), &drives);
        assert_eq!(sources.roots, [drives[0].path.clone(), server_path]);
        sources.toggle_drive(&drives[1]);
        assert_eq!(sources.roots, [drives[0].path.clone()]);
    }

    #[test]
    fn visible_index_updates_preserve_the_selected_result_by_path() {
        use findwiz::index::{EntryKind, SearchHit};

        fn result(names: &[&str]) -> SearchResult {
            SearchResult {
                hits: names
                    .iter()
                    .map(|name| SearchHit {
                        path: PathBuf::from(name),
                        kind: EntryKind::File,
                    })
                    .collect(),
                limited: false,
            }
        }

        let mut results = Some(Arc::new(result(&["beta", "gamma", "delta"])));
        let mut selected = 1;
        replace_results(
            &mut results,
            &mut selected,
            result(&["alpha", "beta", "gamma", "delta"]),
        );
        assert_eq!(selected, 2);
        replace_results(&mut results, &mut selected, result(&["alpha"]));
        assert_eq!(selected, 0);
    }
}
