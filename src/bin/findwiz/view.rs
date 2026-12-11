use std::path::{Path, PathBuf};
use std::time::Duration;

use eframe::egui::{
    self, Align, Color32, Frame, Id, Key, Layout, Margin, Modifiers, Pos2, Rect, Response,
    RichText, Sense, Shape, Stroke, Ui, Vec2, WidgetInfo, WidgetType, pos2, vec2,
};
use findwiz::index::{EntryKind, SearchHit};
use findwiz::service::{self, Settings};

use super::drives::{self, DriveKind, DriveRoot};
use super::worker::FolderPicker;
use super::{FindWiz, SourceSelection, matches_drive};

use wiz_ui::{ACCENT, BG, LINE, MUTED, PANEL, SURFACE};
const AMBER: Color32 = Color32::from_rgb(246, 180, 95);
const SELECTED: Color32 = Color32::from_rgb(31, 57, 57);
const SEARCH_ID: &str = "findwiz_query";

pub(super) use wiz_ui::configure;

enum ResultAction {
    Open(usize),
    Reveal(usize),
}

enum SettingsAction {
    Close,
    Sources(SourceAction),
    Storage(StorageAction),
    Save(Settings),
    SetLogin(bool),
}

enum SourceAction {
    PickFolder,
    RefreshDrives,
}

enum StorageAction {
    Browse,
    Default,
}

struct SourceOptions<'a> {
    drives: Option<&'a [DriveRoot]>,
    suggested: &'a [PathBuf],
    unavailable: &'a [(PathBuf, String)],
    picker_open: bool,
    show_drive_paths: bool,
}

impl FindWiz {
    pub(super) fn show(&mut self, root_ui: &mut Ui, context: &egui::Context) {
        let keyboard_action = if self.preferences.is_none() && self.has_index_scope() {
            self.keyboard(context)
                .map(|action| (self.generation, action))
        } else {
            None
        };
        egui::Panel::bottom("findwiz_status")
            .frame(
                Frame::new()
                    .fill(PANEL)
                    .stroke(Stroke::new(1.0_f32, LINE))
                    .inner_margin(Margin::symmetric(20, 10)),
            )
            .show_inside(root_ui, |ui| self.status(ui));
        egui::CentralPanel::default()
            .frame(
                Frame::new()
                    .fill(BG)
                    .inner_margin(Margin::symmetric(20, 15)),
            )
            .show_inside(root_ui, |ui| {
                self.header(ui);
                if let Some(error) = self
                    .error
                    .as_ref()
                    .or(self.search_error.as_ref())
                    .or(self.index_error.as_ref())
                {
                    ui.colored_label(AMBER, error);
                }
                if self.has_index_scope() {
                    self.search_field(ui);
                    if let Some((generation, action)) = keyboard_action
                        && generation == self.generation
                        && self.preferences.is_none()
                    {
                        self.perform(action);
                    }
                    self.search_body(ui);
                } else if self.directory.is_some() {
                    self.first_run(ui);
                }
            });
        if self.preferences.is_some() {
            self.show_preferences(context);
        }
    }

    pub(super) fn has_index_scope(&self) -> bool {
        !self.settings.roots.is_empty()
            || (self.awaiting_update.is_none()
                && self.report.as_ref().is_none_or(|report| report.roots != 0)
                && self
                    .overview
                    .as_ref()
                    .is_some_and(|overview| overview.stats.roots > 0))
    }

    fn keyboard(&mut self, context: &egui::Context) -> Option<ResultAction> {
        let query_id = Id::new(SEARCH_ID);
        if context.input_mut(|input| input.consume_key(Modifiers::COMMAND, Key::F)) {
            context.memory_mut(|memory| memory.request_focus(query_id));
        }
        if context.input_mut(|input| input.consume_key(Modifiers::NONE, Key::Escape)) {
            if !self.query.is_empty() {
                self.query.clear();
                self.error = None;
                self.schedule_search(Duration::ZERO);
            }
            self.focus_query = true;
        }
        if context.egui_wants_keyboard_input()
            && !context.memory(|memory| memory.has_focus(query_id))
        {
            return None;
        }
        let len = self
            .results
            .as_ref()
            .map_or(0, |results| results.hits.len());
        if len == 0 {
            return None;
        }
        let previous = self.selected;
        let (down, up, reveal, open) = context.input_mut(|input| {
            (
                input.consume_key(Modifiers::NONE, Key::ArrowDown),
                input.consume_key(Modifiers::NONE, Key::ArrowUp),
                input.consume_key(Modifiers::COMMAND, Key::Enter),
                input.consume_key(Modifiers::NONE, Key::Enter),
            )
        });
        if down {
            self.selected = (self.selected + 1).min(len - 1);
        } else if up {
            self.selected = self.selected.saturating_sub(1);
        }
        self.scroll_to_selected |= previous != self.selected;
        if reveal {
            Some(ResultAction::Reveal(self.selected))
        } else if open {
            Some(ResultAction::Open(self.selected))
        } else {
            None
        }
    }

    fn header(&mut self, ui: &mut Ui) {
        ui.horizontal(|ui| {
            let (rect, _) = ui.allocate_exact_size(Vec2::splat(35.0), Sense::hover());
            ui.painter().rect_filled(rect, 9.0, SELECTED);
            glyph(
                ui,
                Rect::from_center_size(rect.center(), Vec2::splat(20.0)),
                Glyph::Search,
                ACCENT,
            );
            ui.label(RichText::new("FindWiz").size(23.0).strong());
            ui.with_layout(Layout::right_to_left(Align::Center), |ui| {
                if ui
                    .add_enabled(!self.picker_open, egui::Button::new("Settings"))
                    .on_hover_text("Manage search sources and startup")
                    .clicked()
                {
                    self.open_preferences();
                }
                if !self.settings.roots.is_empty()
                    && ui
                        .add_enabled(
                            !self.settings_pending
                                && !self.refresh_pending
                                && self.awaiting_update.is_none()
                                && self.checking.is_none()
                                && self.progress.is_none(),
                            egui::Button::new("Rebuild index"),
                        )
                        .clicked()
                {
                    self.request_rebuild();
                }
            });
        });
        ui.add_space(6.0);
    }

    fn search_field(&mut self, ui: &mut Ui) {
        let border = if ui.memory(|memory| memory.has_focus(Id::new(SEARCH_ID))) {
            ACCENT.gamma_multiply(0.7)
        } else {
            LINE
        };
        Frame::new()
            .fill(SURFACE)
            .stroke(Stroke::new(1.0_f32, border))
            .corner_radius(10)
            .inner_margin(Margin::symmetric(12, 8))
            .show(ui, |ui| {
                ui.horizontal(|ui| {
                    let (rect, _) = ui.allocate_exact_size(Vec2::splat(20.0), Sense::hover());
                    glyph(ui, rect, Glyph::Search, MUTED);
                    let edit = wiz_ui::text_edit(ui, &mut self.query)
                        .id(Id::new(SEARCH_ID))
                        .frame(Frame::NONE)
                        .hint_text("Search for a file or folder")
                        .desired_width((ui.available_width() - 42.0).max(0.0));
                    let response = ui.add(edit);
                    response.widget_info(|| {
                        WidgetInfo::labeled(
                            WidgetType::TextEdit,
                            true,
                            "Search for a file or folder",
                        )
                    });
                    if self.focus_query && self.preferences.is_none() {
                        response.request_focus();
                        self.focus_query = false;
                    }
                    let clear = ui
                        .add_enabled(!self.query.is_empty(), egui::Button::new("×").frame(false))
                        .on_hover_text("Clear search")
                        .clicked();
                    if clear {
                        self.query.clear();
                        response.request_focus();
                    }
                    if response.changed() || clear {
                        self.error = None;
                        self.schedule_search(Duration::from_millis(65));
                        ui.ctx().request_repaint();
                    }
                });
            });
    }

    fn first_run(&mut self, ui: &mut Ui) {
        egui::ScrollArea::vertical()
            .id_salt("first_run")
            .show(ui, |ui| {
                ui.label(RichText::new("Choose where to search").size(23.0).strong());
                ui.label(
                    RichText::new(
                        "Select the drives and folders FindWiz should search. The index stays on this device.",
                    )
                    .color(MUTED),
                );
                ui.add_space(6.0);
                let source_action = ui
                    .add_enabled_ui(!self.settings_pending, |ui| {
                        source_controls(
                            ui,
                            &mut self.onboarding,
                            SourceOptions {
                                drives: self.drives.as_deref(),
                                suggested: &self.suggested,
                                unavailable: &[],
                                picker_open: self.picker_open,
                                show_drive_paths: false,
                            },
                            |_, _| {},
                        )
                    })
                    .inner;
                if let Some(action) = source_action {
                    self.apply_source_action(action);
                }
                ui.separator();
                if let Some(action) =
                    self.index_storage_controls(ui, self.onboarding_index_directory.as_deref())
                {
                    self.apply_storage_action(action, self.onboarding_index_directory.clone());
                }
                ui.separator();
                if let Some(enabled) = self.login_controls(ui) {
                    self.set_login(enabled);
                }
                if ui
                    .add_enabled(
                        !self.onboarding.roots.is_empty()
                            && !self.settings_pending
                            && !self.picker_open,
                        primary("Start indexing"),
                    )
                    .clicked()
                {
                    self.save_settings(Settings {
                        roots: self.onboarding.roots.clone(),
                        index_directory: self.onboarding_index_directory.clone(),
                    });
                }
            });
    }

    fn search_body(&mut self, ui: &mut Ui) {
        if self.query.trim().is_empty() {
            ui.add_space(14.0);
            ui.label(RichText::new("Type a name to search your indexed folders.").color(MUTED));
            return;
        }
        if self.results.is_none() && (self.search.is_some() || self.due.is_some()) {
            ui.horizontal(|ui| {
                ui.spinner();
                ui.label(RichText::new("Searching…").color(MUTED));
            });
            return;
        }
        let Some(results) = &self.results else {
            return;
        };
        if results.hits.is_empty() {
            ui.add_space(14.0);
            if self.progress.is_some() || self.awaiting_update.is_some() {
                ui.label(RichText::new("No matches in the indexed entries yet.").color(MUTED));
            } else {
                ui.label(RichText::new("No matches").size(18.0).strong());
                ui.label(
                    RichText::new("Try a shorter name or check your search sources.").color(MUTED),
                );
            }
            return;
        }
        let count = results.hits.len();
        let summary = if results.limited {
            format!("First {count} matches")
        } else if count == 1 {
            "1 match".into()
        } else {
            format!("{count} matches")
        };
        let mut action = None;
        ui.horizontal(|ui| {
            ui.label(RichText::new(summary).color(MUTED).small());
            ui.with_layout(Layout::right_to_left(Align::Center), |ui| {
                if ui
                    .add_enabled(!self.file_action_pending, egui::Button::new("Open"))
                    .clicked()
                {
                    action = Some(ResultAction::Open(self.selected));
                }
                if ui
                    .add_enabled(!self.file_action_pending, egui::Button::new("Reveal"))
                    .clicked()
                {
                    action = Some(ResultAction::Reveal(self.selected));
                }
            });
        });
        egui::ScrollArea::vertical()
            .id_salt("findwiz_results")
            .auto_shrink([false; 2])
            .show(ui, |ui| {
                ui.spacing_mut().item_spacing.y = 3.0;
                for (index, hit) in results.hits.iter().enumerate() {
                    let row = result_row(ui, hit, self.selected == index, index);
                    if self.scroll_to_selected && self.selected == index {
                        row.scroll_to_me(Some(Align::Center));
                    }
                    if row.clicked() || row.secondary_clicked() {
                        self.selected = index;
                    }
                    if row.double_clicked() {
                        action = Some(ResultAction::Open(index));
                    }
                    row.context_menu(|ui| {
                        if ui.button("Open").clicked() {
                            action = Some(ResultAction::Open(index));
                            ui.close();
                        }
                        if ui.button("Reveal in file manager").clicked() {
                            action = Some(ResultAction::Reveal(index));
                            ui.close();
                        }
                        if ui.button("Copy path").clicked() {
                            ui.ctx().copy_text(hit.path.to_string_lossy().into_owned());
                            ui.close();
                        }
                    });
                }
                self.scroll_to_selected = false;
            });
        if let Some(action) = action {
            self.perform(action);
        }
    }

    fn perform(&mut self, action: ResultAction) {
        match action {
            ResultAction::Open(index) => self.open_item(index, false),
            ResultAction::Reveal(index) => self.open_item(index, true),
        }
    }

    fn status(&mut self, ui: &mut Ui) {
        ui.horizontal_wrapped(|ui| {
            if self.settings_pending {
                ui.spinner();
                ui.label(self.settings_status());
            } else if self.checking.is_some() {
                ui.spinner();
                ui.label("Checking source…");
            } else if let Some(progress) = &self.progress {
                ui.label(format!(
                    "Indexing · {} entries · {} folders · {} skipped",
                    count(progress.entries),
                    count(progress.directories),
                    count(progress.skipped),
                ));
            } else if self.awaiting_update.is_some() {
                ui.label("Waiting for index update…");
            } else if let Some(overview) = &self.overview {
                let stats = &overview.stats;
                let source_label = if stats.roots == 1 {
                    "source"
                } else {
                    "sources"
                };
                let text = format!(
                    "{} indexed entries · {} {source_label}",
                    count(stats.entries),
                    stats.roots
                );
                ui.label(RichText::new(text).color(MUTED));
                if let Some(report) = &self.report
                    && (report.skipped > 0 || !report.issues.is_empty())
                {
                    ui.menu_button(format!("{} skipped", count(report.skipped)), |ui| {
                        ui.set_width(300.0);
                        egui::ScrollArea::vertical()
                            .max_height(240.0)
                            .show(ui, |ui| {
                                for issue in &report.issues {
                                    ui.label(issue);
                                }
                            });
                    });
                }
            } else {
                let status = if self.error.is_some() || self.index_error.is_some() {
                    "Index unavailable"
                } else {
                    "Loading index…"
                };
                ui.label(RichText::new(status).color(MUTED));
            }
            if !self.unavailable_sources.is_empty() {
                ui.menu_button(
                    RichText::new(format!("{} offline", self.unavailable_sources.len()))
                        .color(AMBER),
                    |ui| {
                        ui.set_width(300.0);
                        ui.label("Reconnect these sources or remove them in Settings.");
                        egui::ScrollArea::vertical()
                            .max_height(180.0)
                            .show(ui, |ui| {
                                for (root, error) in &self.unavailable_sources {
                                    ui.label(RichText::new(root.to_string_lossy()).strong());
                                    ui.label(RichText::new(error).small().color(MUTED));
                                }
                            });
                    },
                );
            }
            if self.progress.is_none()
                && ui.available_width() > 290.0
                && self
                    .results
                    .as_ref()
                    .is_some_and(|found| !found.hits.is_empty())
            {
                ui.with_layout(Layout::right_to_left(Align::Center), |ui| {
                    let command = if cfg!(target_os = "macos") {
                        "Cmd+"
                    } else {
                        "Ctrl+"
                    };
                    ui.add(
                        egui::Label::new(
                            RichText::new(format!(
                                "Up/Down Select · Enter Open · {command}Enter Reveal"
                            ))
                            .color(MUTED)
                            .small(),
                        )
                        .truncate(),
                    );
                });
            }
        });
        if self.checking.is_some() || self.progress.is_some() || self.awaiting_update.is_some() {
            wiz_ui::activity_bar(ui);
        }
        if let Some(path) = self.checking.as_ref().or_else(|| {
            self.progress
                .as_ref()
                .and_then(|progress| progress.current_path.as_ref())
        }) {
            let path = path.to_string_lossy();
            ui.add(egui::Label::new(RichText::new(path.as_ref()).small().color(MUTED)).truncate())
                .on_hover_text(path.as_ref());
        }
        if let Some(error) = &self.watch_error {
            ui.colored_label(AMBER, error);
        }
        if let Some(path) = self
            .overview
            .as_ref()
            .and_then(|overview| overview.retained_copy.as_deref())
        {
            let note = format!("The previous index copy is still at {}", path.display());
            ui.add(egui::Label::new(RichText::new(&note).color(AMBER)).truncate())
                .on_hover_text(note);
        }
    }

    fn show_preferences(&mut self, context: &egui::Context) {
        let response = egui::Modal::new(Id::new("findwiz_settings"))
            .frame(card().inner_margin(Margin::same(18)))
            .show(context, |ui| {
                egui::ScrollArea::vertical()
                    .max_height((context.content_rect().height() - 52.0).max(100.0))
                    .show(ui, |ui| self.preferences_content(ui))
                    .inner
            });
        match response.inner {
            Some(SettingsAction::Close) => self.close_preferences(),
            Some(SettingsAction::Sources(action)) => self.apply_source_action(action),
            Some(SettingsAction::Storage(action)) => {
                let initial = self
                    .preferences
                    .as_ref()
                    .and_then(|prefs| prefs.index_directory.clone());
                self.apply_storage_action(action, initial);
            }
            Some(SettingsAction::Save(settings)) => self.save_settings(settings),
            Some(SettingsAction::SetLogin(enabled)) => self.set_login(enabled),
            None if response.should_close() && !self.picker_open && !self.settings_pending => {
                self.close_preferences();
            }
            None => {}
        }
    }

    fn preferences_content(&mut self, ui: &mut Ui) -> Option<SettingsAction> {
        let prefs = self.preferences.as_mut()?;
        ui.set_width((ui.ctx().content_rect().width() - 70.0).clamp(360.0, 620.0));
        let mut action = None;
        ui.horizontal(|ui| {
            ui.label(RichText::new("Settings").size(22.0).strong());
            ui.with_layout(Layout::right_to_left(Align::Center), |ui| {
                if ui
                    .add_enabled(
                        !self.picker_open && !self.settings_pending,
                        egui::Button::new("Close"),
                    )
                    .clicked()
                {
                    action = Some(SettingsAction::Close);
                }
            });
        });
        ui.add_space(5.0);
        ui.label(RichText::new("Search sources").strong());
        let source_action = ui
            .add_enabled_ui(!self.settings_pending, |ui| {
                source_controls(
                    ui,
                    &mut prefs.sources,
                    SourceOptions {
                        drives: self.drives.as_deref(),
                        suggested: &self.suggested,
                        unavailable: &self.unavailable_sources,
                        picker_open: self.picker_open,
                        show_drive_paths: cfg!(windows),
                    },
                    |ui, root| {
                        #[cfg(windows)]
                        windows_search_controls(
                            ui,
                            root,
                            &prefs.windows_search,
                            &mut prefs.windows_pending,
                            &self.workers,
                        );
                        #[cfg(not(windows))]
                        let _ = (ui, root);
                    },
                )
            })
            .inner;
        if let Some(source_action) = source_action {
            action = Some(SettingsAction::Sources(source_action));
        }
        #[cfg(windows)]
        if !prefs.sources.roots.is_empty() {
            ui.label(
                RichText::new("Windows Search uses its own index and decides when files appear.")
                    .color(MUTED)
                    .small(),
            );
        }
        ui.separator();
        let draft = self.preferences.as_ref()?.index_directory.as_deref();
        if let Some(storage_action) = self.index_storage_controls(ui, draft) {
            action = Some(SettingsAction::Storage(storage_action));
        }
        ui.separator();
        if let Some(enabled) = self.login_controls(ui) {
            action = Some(SettingsAction::SetLogin(enabled));
        }
        #[cfg(windows)]
        self.tray_shortcut(ui);
        if self.settings_pending {
            ui.horizontal(|ui| {
                ui.spinner();
                ui.label(self.settings_status());
            });
        } else if let Some(error) = &self.error {
            ui.colored_label(AMBER, error);
        }
        ui.add_space(3.0);
        let prefs = self.preferences.as_ref()?;
        let roots = &prefs.sources.roots;
        let sources_changed = self.settings.roots != *roots;
        let storage_changed = self.settings.index_directory != prefs.index_directory;
        let label = match (sources_changed, storage_changed) {
            (true, true) => "Save changes",
            (false, true) => "Save storage",
            (true, false) if roots.is_empty() => "Clear index",
            _ => "Save sources",
        };
        if ui
            .add_enabled(
                (sources_changed || storage_changed)
                    && !self.settings_pending
                    && !self.picker_open
                    && self.directory.is_some(),
                primary(label),
            )
            .clicked()
        {
            action = Some(SettingsAction::Save(Settings {
                roots: roots.clone(),
                index_directory: prefs.index_directory.clone(),
            }));
        }
        action
    }

    fn apply_source_action(&mut self, action: SourceAction) {
        match action {
            SourceAction::PickFolder => self.pick_folder(FolderPicker::Source, None),
            SourceAction::RefreshDrives => {
                self.drives = None;
                self.workers.discover_drives();
            }
        }
    }

    fn settings_status(&self) -> &'static str {
        let selected = self
            .preferences
            .as_ref()
            .map_or(&self.onboarding_index_directory, |preferences| {
                &preferences.index_directory
            });
        if self.storage_detached {
            if self.pending_storage_save.is_some() {
                "Preparing to move the index…"
            } else if !self.settings.roots.is_empty()
                || self
                    .overview
                    .as_ref()
                    .is_some_and(|overview| overview.disk_bytes.is_some())
            {
                "Moving and compacting the index…"
            } else {
                "Preparing index storage…"
            }
        } else if *selected != self.settings.index_directory {
            "Checking index folder…"
        } else {
            "Saving settings…"
        }
    }

    fn index_storage_controls(&self, ui: &mut Ui, draft: Option<&Path>) -> Option<StorageAction> {
        let mut action = None;
        let enabled = self.directory.is_some() && !self.settings_pending && !self.picker_open;
        ui.horizontal_wrapped(|ui| {
            ui.label(RichText::new("Index storage").strong());
            if ui
                .add_enabled(enabled, egui::Button::new("Choose index folder…").small())
                .clicked()
            {
                action = Some(StorageAction::Browse);
            }
            if draft.is_some()
                && ui
                    .add_enabled(enabled, egui::Button::new("Use default").small())
                    .clicked()
            {
                action = Some(StorageAction::Default);
            }
        });
        let database = self.directory.as_ref().map(|directory| {
            service::db_path_for(
                directory,
                &Settings {
                    index_directory: draft.map(Path::to_path_buf),
                    ..Settings::default()
                },
            )
        });
        if let Some(path) = database.as_deref().and_then(Path::parent) {
            let path = path.to_string_lossy();
            ui.add(egui::Label::new(RichText::new(path.as_ref()).color(MUTED)).truncate())
                .on_hover_text(path.as_ref());
        }
        if draft == self.settings.index_directory.as_deref()
            && let Some(bytes) = self
                .overview
                .as_ref()
                .and_then(|overview| overview.disk_bytes)
        {
            ui.label(
                RichText::new(format!("{} bytes on disk", count(bytes)))
                    .small()
                    .color(MUTED),
            );
        }
        if self.preferences.is_some()
            && draft.is_some()
            && draft == self.settings.index_directory.as_deref()
            && let Some(error) = &self.index_error
        {
            ui.colored_label(AMBER, error);
        }
        action
    }

    fn apply_storage_action(&mut self, action: StorageAction, initial: Option<PathBuf>) {
        match action {
            StorageAction::Browse => self.pick_folder(
                FolderPicker::IndexStorage,
                initial.or_else(|| self.directory.clone()),
            ),
            StorageAction::Default => self.set_index_directory(None),
        }
    }

    fn login_controls(&self, ui: &mut Ui) -> Option<bool> {
        let mut enabled = self.login.unwrap_or(false);
        let label = if cfg!(windows) {
            "Start FindWiz when I sign in"
        } else {
            "Keep the index updated after I sign in"
        };
        let changed = ui
            .add_enabled(
                !self.login_pending,
                egui::Checkbox::new(&mut enabled, label),
            )
            .changed();
        if self.login_pending {
            ui.label(
                RichText::new("Checking startup status…")
                    .small()
                    .color(MUTED),
            );
        } else if let Some(error) = &self.login_error {
            ui.colored_label(AMBER, error);
        }
        changed.then_some(enabled)
    }

    fn set_login(&mut self, enabled: bool) {
        self.login_pending = true;
        self.workers.set_login(enabled);
    }
}

fn source_controls(
    ui: &mut Ui,
    sources: &mut SourceSelection,
    options: SourceOptions<'_>,
    mut root_actions: impl FnMut(&mut Ui, &Path),
) -> Option<SourceAction> {
    let drives = options.drives.unwrap_or_default();
    let mut action = drive_controls(ui, sources, &options);
    ui.add_space(5.0);
    ui.horizontal_wrapped(|ui| {
        ui.label(RichText::new("Folders and shares").strong());
        if ui
            .add_enabled(
                !options.suggested.is_empty(),
                egui::Button::new("Suggested folders").small(),
            )
            .on_hover_text(
                options
                    .suggested
                    .iter()
                    .map(|path| path.display().to_string())
                    .collect::<Vec<_>>()
                    .join("\n"),
            )
            .clicked()
        {
            for path in options.suggested {
                sources.add(path.clone(), drives);
            }
        }
    });

    let mut remove = None;
    for (index, root) in sources.roots.iter().enumerate() {
        if !options.show_drive_paths && drives.iter().any(|drive| matches_drive(root, drive)) {
            continue;
        }
        let path = root.to_string_lossy();
        let offline = options
            .unavailable
            .iter()
            .find(|(source, _)| drives::same_root(root, source));
        ui.push_id(root, |ui| {
            card()
                .fill(SURFACE)
                .inner_margin(Margin::symmetric(9, 6))
                .show(ui, |ui| {
                    ui.horizontal(|ui| {
                        let (rect, _) = ui.allocate_exact_size(Vec2::splat(17.0), Sense::hover());
                        glyph(ui, rect, Glyph::Folder, ACCENT);
                        let width = (ui.available_width() - 84.0).max(70.0);
                        ui.add_sized([width, 25.0], egui::Label::new(path.as_ref()).truncate())
                            .on_hover_text(path.as_ref());
                        if ui.button("Remove").clicked() {
                            remove = Some(index);
                        }
                    });
                    if let Some((_, error)) = offline {
                        ui.label(RichText::new("Offline").small().color(AMBER))
                            .on_hover_text(error);
                    }
                    root_actions(ui, root);
                });
        });
    }
    if let Some(index) = remove {
        sources.roots.remove(index);
    }

    ui.horizontal(|ui| {
        let hint = if cfg!(windows) {
            r"Folder path or \\server\share"
        } else {
            "Folder or mounted share path"
        };
        let input = ui.add(
            wiz_ui::text_edit(ui, &mut sources.new_path)
                .hint_text(hint)
                .desired_width((ui.available_width() - 154.0).max(100.0)),
        );
        if input.changed() {
            sources.root_error = None;
        }
        let entered = input.lost_focus() && ui.input(|input| input.key_pressed(Key::Enter));
        let has_path = !sources.new_path.trim().is_empty();
        if ui.add_enabled(has_path, egui::Button::new("Add")).clicked() || (entered && has_path) {
            match drives::manual_root(&sources.new_path) {
                Ok(root) => {
                    sources.add(root.path, drives);
                    sources.new_path.clear();
                    sources.root_error = None;
                }
                Err(error) => sources.root_error = Some(error),
            }
        }
        if ui
            .add_enabled(!options.picker_open, egui::Button::new("Browse…"))
            .clicked()
        {
            action = Some(SourceAction::PickFolder);
        }
    });
    if let Some(error) = &sources.root_error {
        ui.colored_label(AMBER, error);
    }
    action
}

fn drive_controls(
    ui: &mut Ui,
    sources: &mut SourceSelection,
    options: &SourceOptions<'_>,
) -> Option<SourceAction> {
    let mut action = None;
    ui.horizontal(|ui| {
        ui.label(RichText::new("Available drives").strong());
        if ui
            .add_enabled(
                options.drives.is_some(),
                egui::Button::new("Refresh drives").small(),
            )
            .clicked()
        {
            action = Some(SourceAction::RefreshDrives);
        }
    });
    let Some(drives) = options.drives else {
        ui.horizontal(|ui| {
            ui.spinner();
            ui.label(RichText::new("Looking for drives…").color(MUTED));
        });
        return action;
    };
    if drives.is_empty() {
        ui.label(
            RichText::new("No drives detected. Browse or enter a folder or share below.")
                .color(MUTED),
        );
        return action;
    }
    let gap = 9.0;
    let available = ui.available_width();
    let columns = ((available + gap) / (150.0 + gap)).floor().max(1.0) as usize;
    let width = ((available + gap) / columns as f32 - gap)
        .floor()
        .min(224.0);
    for row in drives.chunks(columns) {
        ui.horizontal(|ui| {
            ui.spacing_mut().item_spacing.x = gap;
            for drive in row {
                let selected = sources.roots.iter().any(|root| matches_drive(root, drive));
                let offline = options
                    .unavailable
                    .iter()
                    .find(|(source, _)| matches_drive(source, drive));
                if drive_card(
                    ui,
                    drive,
                    width,
                    selected,
                    offline.map(|(_, error)| error.as_str()),
                ) {
                    sources.toggle_drive(drive);
                }
            }
        });
    }
    action
}

fn drive_card(
    ui: &mut Ui,
    drive: &DriveRoot,
    width: f32,
    selected: bool,
    offline: Option<&str>,
) -> bool {
    let (_, rect) = ui.allocate_space(vec2(width, 65.0));
    let response = ui.interact(rect, ui.make_persistent_id(&drive.path), Sense::click());
    let (icon, kind) = match drive.kind {
        DriveKind::Local => (Glyph::Drive, "Local drive"),
        DriveKind::Network => (Glyph::Network, "Network drive"),
    };
    response.widget_info(|| {
        WidgetInfo::selected(
            WidgetType::Checkbox,
            ui.is_enabled(),
            selected,
            format!("{} · {kind}", drive.label),
        )
    });
    if response.gained_focus() {
        response.scroll_to_me(None);
    }
    if ui.is_rect_visible(rect) {
        let highlighted = response.hovered() || response.has_focus();
        let border = if highlighted || selected {
            ACCENT
        } else {
            LINE
        };
        let fill = if selected { SELECTED } else { SURFACE };
        ui.painter().rect(
            rect,
            9,
            fill,
            Stroke::new(1.0_f32, border),
            egui::StrokeKind::Inside,
        );
        glyph(
            ui,
            Rect::from_min_size(rect.min + vec2(10.0, 20.0), Vec2::splat(24.0)),
            icon,
            ACCENT,
        );
        let detail = if offline.is_some() {
            RichText::new("Offline").small().color(AMBER)
        } else {
            RichText::new(kind).small().color(MUTED)
        };
        paint_labels(
            ui,
            Rect::from_min_max(rect.min + vec2(43.0, 10.0), rect.max - vec2(23.0, 8.0)),
            RichText::new(&drive.label).strong(),
            detail,
        );
        if selected {
            let origin = rect.right_top() + vec2(-19.0, 12.0);
            ui.painter().add(Shape::line(
                vec![origin, origin + vec2(3.0, 4.0), origin + vec2(9.0, -3.0)],
                Stroke::new(1.7_f32, ACCENT),
            ));
        }
    }
    let tooltip = if let Some(error) = offline {
        format!("{}\n{error}", drive.path.display())
    } else {
        drive
            .network_path
            .as_ref()
            .unwrap_or(&drive.path)
            .display()
            .to_string()
    };
    response
        .on_hover_text(tooltip)
        .on_hover_cursor(egui::CursorIcon::PointingHand)
        .clicked()
}

#[cfg(windows)]
fn windows_search_controls(
    ui: &mut Ui,
    root: &std::path::Path,
    status: &std::collections::HashMap<PathBuf, Result<bool, String>>,
    pending: &mut Option<PathBuf>,
    workers: &super::Workers,
) {
    let current = status.get(root);
    let include = matches!(current, Some(Ok(false)));
    if matches!(current, Some(Ok(true))) {
        ui.label(
            RichText::new("Included in Windows Search")
                .color(ACCENT)
                .small(),
        );
    } else {
        let label = if include {
            "Include in Windows Search"
        } else {
            "Check Windows Search"
        };
        if ui
            .add_enabled(pending.is_none(), egui::Button::new(label).small())
            .clicked()
        {
            *pending = Some(root.to_path_buf());
            workers.windows_search(root.to_path_buf(), include);
        }
        if pending.as_deref() == Some(root) {
            ui.label(
                RichText::new("Waiting for Windows Search…")
                    .color(MUTED)
                    .small(),
            );
        }
    }
    if let Some(Err(error)) = current {
        ui.label(RichText::new(error).color(AMBER).small());
    }
}

pub(super) fn result_row(ui: &mut Ui, hit: &SearchHit, selected: bool, index: usize) -> Response {
    let (_, rect) = ui.allocate_space(vec2(ui.available_width(), 52.0));
    let row = ui.interact(rect, ui.make_persistent_id(index), Sense::click());
    let path = hit.path.to_string_lossy();
    let name = hit
        .path
        .file_name()
        .map_or_else(|| path.clone(), |name| name.to_string_lossy());
    let location = hit
        .path
        .parent()
        .map_or_else(|| path.clone(), |parent| parent.to_string_lossy());
    let (icon, tone) = match hit.kind {
        EntryKind::Directory => (Glyph::Folder, ACCENT),
        _ => (Glyph::File, MUTED),
    };
    if ui.is_rect_visible(rect) {
        let fill = if selected {
            SELECTED
        } else if row.hovered() {
            SURFACE
        } else {
            PANEL
        };
        let border = if selected {
            ACCENT.gamma_multiply(0.5)
        } else {
            LINE
        };
        ui.painter().rect(
            rect,
            8,
            fill,
            Stroke::new(1.0_f32, border),
            egui::StrokeKind::Inside,
        );
        glyph(
            ui,
            Rect::from_min_size(rect.min + vec2(10.0, 16.0), Vec2::splat(20.0)),
            icon,
            tone,
        );
        paint_labels(
            ui,
            Rect::from_min_max(rect.min + vec2(41.0, 7.0), rect.max - vec2(10.0, 5.0)),
            RichText::new(name.as_ref()).strong(),
            RichText::new(location.as_ref()).small().color(MUTED),
        );
    }
    row.widget_info(|| WidgetInfo::labeled(WidgetType::Button, true, path.as_ref()));
    row.on_hover_text(path.as_ref())
        .on_hover_cursor(egui::CursorIcon::PointingHand)
}

fn paint_labels(ui: &Ui, rect: Rect, title: RichText, detail: RichText) {
    let painter = ui.painter().with_clip_rect(rect);
    let layout = |text| {
        egui::WidgetText::from(text).into_galley(
            ui,
            Some(egui::TextWrapMode::Truncate),
            rect.width(),
            egui::TextStyle::Body,
        )
    };
    let title = layout(title);
    let detail_position = rect.min + vec2(0.0, title.rect.height() + 3.0);
    let color = ui.visuals().text_color();
    painter.galley(rect.min, title, color);
    painter.galley(detail_position, layout(detail), color);
}

fn card() -> Frame {
    Frame::new()
        .fill(PANEL)
        .stroke(Stroke::new(1.0_f32, LINE))
        .corner_radius(10)
}

fn primary(text: &str) -> egui::Button<'_> {
    egui::Button::new(RichText::new(text).strong().color(BG)).fill(ACCENT)
}

fn count(value: u64) -> String {
    let digits = value.to_string();
    let mut formatted = String::new();
    for (index, digit) in digits.bytes().enumerate() {
        if index > 0 && (digits.len() - index).is_multiple_of(3) {
            formatted.push(',');
        }
        formatted.push(char::from(digit));
    }
    formatted
}

enum Glyph {
    Search,
    Folder,
    File,
    Drive,
    Network,
}

fn glyph(ui: &Ui, rect: Rect, glyph: Glyph, color: Color32) {
    let point = |x: f32, y: f32| -> Pos2 {
        pos2(
            rect.left() + x * rect.width(),
            rect.top() + y * rect.height(),
        )
    };
    let painter = ui.painter();
    let stroke = Stroke::new(1.55_f32, color);
    match glyph {
        Glyph::Search => {
            painter.circle_stroke(point(0.43, 0.43), 0.27 * rect.width(), stroke);
            painter.line_segment([point(0.62, 0.64), point(0.92, 0.92)], stroke);
        }
        Glyph::Folder => {
            painter.add(Shape::line(
                vec![
                    point(0.07, 0.83),
                    point(0.07, 0.23),
                    point(0.36, 0.23),
                    point(0.47, 0.35),
                    point(0.94, 0.35),
                    point(0.94, 0.83),
                    point(0.07, 0.83),
                ],
                stroke,
            ));
        }
        Glyph::File => {
            painter.add(Shape::line(
                vec![
                    point(0.23, 0.92),
                    point(0.23, 0.08),
                    point(0.61, 0.08),
                    point(0.81, 0.28),
                    point(0.81, 0.92),
                    point(0.23, 0.92),
                ],
                stroke,
            ));
            painter.line_segment([point(0.61, 0.09), point(0.61, 0.29)], stroke);
            painter.line_segment([point(0.61, 0.29), point(0.81, 0.29)], stroke);
        }
        Glyph::Drive => {
            painter.rect_stroke(
                Rect::from_min_max(point(0.06, 0.2), point(0.94, 0.8)),
                3,
                stroke,
                egui::StrokeKind::Inside,
            );
            painter.line_segment([point(0.08, 0.52), point(0.92, 0.52)], stroke);
            painter.circle_filled(point(0.77, 0.66), 1.15, color);
        }
        Glyph::Network => {
            painter.line_segment([point(0.5, 0.3), point(0.5, 0.58)], stroke);
            painter.line_segment([point(0.18, 0.58), point(0.82, 0.58)], stroke);
            for x in [0.18, 0.82] {
                painter.line_segment([point(x, 0.58), point(x, 0.71)], stroke);
                painter.circle_stroke(point(x, 0.82), 2.7, stroke);
            }
            painter.circle_stroke(point(0.5, 0.2), 3.1, stroke);
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn drive_cards_wrap_without_overlapping_and_select_from_their_full_rectangles() {
        let drives: Vec<_> = (0..8)
            .map(|index| DriveRoot {
                path: std::env::temp_dir().join(format!("test-drive-{index}")),
                label: format!("Long drive label that is truncated within the card {index}"),
                kind: if index % 2 == 0 {
                    DriveKind::Local
                } else {
                    DriveKind::Network
                },
                network_path: None,
            })
            .collect();
        let options = SourceOptions {
            drives: Some(&drives),
            suggested: &[],
            unavailable: &[],
            picker_open: false,
            show_drive_paths: false,
        };
        for (window_width, columns) in [(480.0, 2), (900.0, 5)] {
            let context = egui::Context::default();
            configure(&context);
            let mut sources = SourceSelection::default();
            let draw = |sources: &mut SourceSelection, events| {
                context.run_ui(
                    egui::RawInput {
                        screen_rect: Some(Rect::from_min_size(
                            Pos2::ZERO,
                            vec2(window_width, 540.0),
                        )),
                        events,
                        ..Default::default()
                    },
                    |ui| {
                        egui::CentralPanel::default().show_inside(ui, |ui| {
                            egui::ScrollArea::vertical().show(ui, |ui| {
                                drive_controls(ui, sources, &options);
                            });
                        });
                    },
                )
            };
            draw(&mut sources, Vec::new());
            let output = draw(&mut sources, Vec::new());
            let cards: Vec<_> = output
                .shapes
                .iter()
                .filter_map(|shape| match &shape.shape {
                    Shape::Rect(shape) if shape.fill == SURFACE && shape.rect.height() == 65.0 => {
                        Some(shape.rect)
                    }
                    _ => None,
                })
                .collect();
            assert_eq!(cards.len(), drives.len());
            for (index, card) in cards.iter().enumerate() {
                let column = index % columns;
                let row_start = index - column;
                assert_eq!(card.top(), cards[row_start].top());
                assert_eq!(card.left(), cards[column].left());
                assert!(card.right() <= window_width);
                for previous in &cards[..index] {
                    assert!(
                        !card.intersects(*previous),
                        "{card:?} intersects {previous:?}"
                    );
                }
            }
            for index in [0, 1, columns] {
                let card = cards[index];
                let pos = pos2(card.right() - 8.0, card.center().y);
                for pressed in [true, false] {
                    draw(
                        &mut sources,
                        vec![
                            egui::Event::PointerMoved(pos),
                            egui::Event::PointerButton {
                                pos,
                                button: egui::PointerButton::Primary,
                                pressed,
                                modifiers: Modifiers::NONE,
                            },
                        ],
                    );
                }
                assert_eq!(sources.roots.last(), Some(&drives[index].path));
            }
            assert_eq!(sources.roots.len(), 3);
        }
    }

    #[test]
    fn result_row_labels_do_not_change_interaction_spacing() {
        let context = egui::Context::default();
        let mut rows = Vec::new();
        let _ = context.run_ui(egui::RawInput::default(), |ui| {
            for index in 0..3 {
                let hit = SearchHit {
                    path: PathBuf::from("a long directory name".repeat(4))
                        .join(format!("file-{index}.txt")),
                    kind: EntryKind::File,
                };
                rows.push(result_row(ui, &hit, false, index).rect);
            }
        });
        for pair in rows.windows(2) {
            assert!(pair[0].bottom() < pair[1].top());
        }
    }
}
