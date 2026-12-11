#![cfg_attr(all(windows, not(debug_assertions)), windows_subsystem = "windows")]

#[path = "findwiz/shell.rs"]
mod shell;
#[path = "findwiz/view.rs"]
mod view;
#[path = "findwiz/worker.rs"]
mod worker;

use std::ffi::OsString;
use std::path::PathBuf;
use std::sync::Arc;
use std::sync::atomic::{AtomicBool, Ordering};
use std::time::{Duration, Instant};

use eframe::egui;
use findwiz::index::RebuildReport;
use findwiz::service::{self, Settings};
use worker::{Event, Overview, SearchResult, Workers};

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
    let Launch::Desktop(initial_query) = launch else {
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
    };

    shell::set_app_identity();
    let options = eframe::NativeOptions {
        viewport: egui::ViewportBuilder::default()
            .with_app_id("io.github.linkek.findwiz")
            .with_title("FindWiz")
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
        Box::new(move |creation| Ok(Box::new(FindWiz::new(&creation.egui_ctx, initial_query)))),
    ) {
        Ok(()) => std::process::ExitCode::SUCCESS,
        Err(error) => {
            eprintln!("FindWiz could not start. {error}");
            std::process::ExitCode::FAILURE
        }
    }
}

struct Preferences {
    roots: Vec<PathBuf>,
    new_path: String,
    root_error: Option<&'static str>,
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
    overview: Option<Overview>,
    report: Option<RebuildReport>,
    rebuild: Option<Arc<AtomicBool>>,
    query: String,
    focus_query: bool,
    generation: u64,
    due: Option<Instant>,
    search: Option<Arc<AtomicBool>>,
    results: Option<SearchResult>,
    selected: usize,
    scroll_to_selected: bool,
    preferences: Option<Preferences>,
    picker_open: bool,
    file_action_pending: bool,
    login: Option<bool>,
    login_pending: bool,
    login_error: Option<String>,
    notice: Option<String>,
    error: Option<String>,
}

impl FindWiz {
    fn new(context: &egui::Context, query: String) -> Self {
        view::configure(context);
        Self {
            workers: Workers::start(context),
            directory: None,
            settings: Settings { roots: Vec::new() },
            suggested: Vec::new(),
            overview: None,
            report: None,
            rebuild: None,
            query,
            focus_query: true,
            generation: 0,
            due: None,
            search: None,
            results: None,
            selected: 0,
            scroll_to_selected: false,
            preferences: None,
            picker_open: false,
            file_action_pending: false,
            login: None,
            login_pending: true,
            login_error: None,
            notice: None,
            error: None,
        }
    }

    fn poll(&mut self, context: &egui::Context) {
        while let Ok(event) = self.workers.events.try_recv() {
            match event {
                Event::Started(Ok((directory, settings, suggested))) => {
                    self.workers.open_index(&directory);
                    self.directory = Some(directory);
                    self.settings = settings;
                    self.suggested = suggested;
                    self.schedule_search(Duration::ZERO);
                }
                Event::Started(Err(error)) => {
                    self.error = Some(format!("Could not load settings. {error}"))
                }
                Event::Overview(Ok(overview)) => self.overview = Some(overview),
                Event::Overview(Err(error)) => {
                    self.error = Some(format!("Could not read the index. {error}"))
                }
                Event::Search(generation, result) if generation == self.generation => {
                    self.search = None;
                    match result {
                        Ok(found) => self.results = Some(found),
                        Err(error) => {
                            self.error = Some(format!("Could not search the index. {error}"))
                        }
                    }
                }
                Event::Search(..) => {}
                Event::SettingsSaved(settings) => self.settings = settings,
                Event::Rebuilt(result) => {
                    let cancelled = self
                        .rebuild
                        .take()
                        .is_some_and(|flag| flag.load(Ordering::Relaxed));
                    match result {
                        Ok(report) => {
                            self.report = Some(report);
                            self.workers.overview();
                            self.schedule_search(Duration::ZERO);
                        }
                        Err(_) if cancelled => {
                            self.notice = Some(
                                "Indexing stopped. The previous index is still available.".into(),
                            );
                        }
                        Err(error) => {
                            self.error = Some(format!("Could not update the index. {error}"))
                        }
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
                Event::Picked(picked) => {
                    self.picker_open = false;
                    if let Some(path) = picked {
                        self.add_root(path);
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
        if let Some(due) = self.due {
            let wait = due.saturating_duration_since(Instant::now());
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
    }

    fn schedule_search(&mut self, delay: Duration) {
        if let Some(cancelled) = self.search.take() {
            cancelled.store(true, Ordering::Relaxed);
        }
        self.generation = self.generation.wrapping_add(1);
        self.selected = 0;
        self.scroll_to_selected = true;
        self.results = None;
        self.due = (self.directory.is_some() && !self.query.trim().is_empty())
            .then(|| Instant::now() + delay);
    }

    fn open_preferences(&mut self) {
        if self.preferences.is_none() {
            self.preferences = Some(Preferences {
                roots: self.settings.roots.clone(),
                new_path: String::new(),
                root_error: None,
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

    fn add_root(&mut self, path: PathBuf) {
        if let Some(preferences) = &mut self.preferences
            && !preferences.roots.contains(&path)
        {
            preferences.roots.push(path);
        }
    }

    fn pick_folder(&mut self) {
        if !self.picker_open {
            self.open_preferences();
            self.picker_open = true;
            self.workers.pick_folder();
        }
    }

    fn start_rebuild(&mut self, updated: Option<Vec<PathBuf>>) {
        if self.rebuild.is_some() {
            return;
        }
        let Some(directory) = self.directory.clone() else {
            return;
        };
        self.error = None;
        self.notice = None;
        self.report = None;
        let save = updated.is_some();
        let roots = updated.unwrap_or_else(|| self.settings.roots.clone());
        let cancelled = Arc::new(AtomicBool::new(false));
        self.workers
            .rebuild(directory, Settings { roots }, save, Arc::clone(&cancelled));
        self.rebuild = Some(cancelled);
    }

    fn open_item(&mut self, index: usize, reveal: bool) {
        if self.file_action_pending {
            return;
        }
        if let Some(hit) = self
            .results
            .as_ref()
            .and_then(|results| results.hits.get(index))
        {
            self.error = None;
            self.file_action_pending = true;
            self.workers.open_item(hit.path.clone(), reveal);
        }
    }

    fn index_out_of_date(&self) -> bool {
        self.overview.as_ref().is_some_and(|overview| {
            overview.roots.len() != self.settings.roots.len()
                || self
                    .settings
                    .roots
                    .iter()
                    .any(|root| !overview.roots.contains(root))
        })
    }
}

impl Drop for FindWiz {
    fn drop(&mut self) {
        for flag in [&self.rebuild, &self.search].into_iter().flatten() {
            flag.store(true, Ordering::Relaxed);
        }
    }
}

impl eframe::App for FindWiz {
    fn ui(&mut self, root_ui: &mut egui::Ui, _frame: &mut eframe::Frame) {
        let context = root_ui.ctx().clone();
        self.poll(&context);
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
}
