use std::path::PathBuf;
use std::sync::atomic::Ordering;
use std::time::Duration;

use eframe::egui::{
    self, Align, Color32, CornerRadius, FontId, Frame, Id, Key, Layout, Margin, Modifiers, Pos2,
    Rect, Response, RichText, Sense, Shape, Stroke, Ui, Vec2, WidgetInfo, WidgetType, pos2, vec2,
};
use findwiz::index::{EntryKind, SearchHit};

use super::FindWiz;

const BG: Color32 = Color32::from_rgb(17, 21, 28);
const PANEL: Color32 = Color32::from_rgb(23, 28, 37);
const SURFACE: Color32 = Color32::from_rgb(30, 36, 47);
const LINE: Color32 = Color32::from_rgb(45, 54, 67);
const TEXT: Color32 = Color32::from_rgb(235, 239, 244);
const MUTED: Color32 = Color32::from_rgb(150, 164, 182);
const ACCENT: Color32 = Color32::from_rgb(111, 226, 189);
const AMBER: Color32 = Color32::from_rgb(246, 180, 95);
const SELECTED: Color32 = Color32::from_rgb(31, 57, 57);
const SEARCH_ID: &str = "findwiz_query";

pub(super) fn configure(context: &egui::Context) {
    let style = egui::Style {
        visuals: egui::Visuals::dark(),
        ..Default::default()
    };
    let mut style = style;
    style.visuals.panel_fill = BG;
    style.visuals.window_fill = PANEL;
    style.visuals.extreme_bg_color = BG;
    style.visuals.faint_bg_color = SURFACE;
    style.visuals.override_text_color = Some(TEXT);
    style.visuals.selection.bg_fill = SELECTED;
    style.visuals.selection.stroke = Stroke::new(1.0_f32, ACCENT);
    for (state, fill) in [
        (&mut style.visuals.widgets.inactive, SURFACE),
        (
            &mut style.visuals.widgets.hovered,
            Color32::from_rgb(43, 55, 66),
        ),
        (
            &mut style.visuals.widgets.active,
            Color32::from_rgb(49, 72, 72),
        ),
    ] {
        state.bg_fill = fill;
        state.weak_bg_fill = fill;
        state.bg_stroke = Stroke::new(1.0_f32, LINE);
        state.corner_radius = CornerRadius::same(7);
    }
    style.spacing.item_spacing = vec2(8.0, 8.0);
    style.spacing.button_padding = vec2(12.0, 7.0);
    style.spacing.interact_size.y = 31.0;
    style
        .text_styles
        .insert(egui::TextStyle::Body, FontId::proportional(14.0));
    style
        .text_styles
        .insert(egui::TextStyle::Button, FontId::proportional(14.0));
    style
        .text_styles
        .insert(egui::TextStyle::Small, FontId::proportional(12.0));
    context.set_global_style(style);
}

enum ResultAction {
    Open(usize),
    Reveal(usize),
}

enum SettingsAction {
    Close,
    PickFolder,
    Save(Vec<PathBuf>),
    SetLogin(bool),
}

impl FindWiz {
    pub(super) fn show(&mut self, root_ui: &mut Ui, context: &egui::Context) {
        let keyboard_action = if self.preferences.is_none() {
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
                self.search_field(ui);
                if let Some((generation, action)) = keyboard_action
                    && generation == self.generation
                    && self.preferences.is_none()
                {
                    self.perform(action);
                }
                if let Some(error) = &self.error {
                    ui.colored_label(AMBER, error);
                } else if let Some(notice) = &self.notice {
                    ui.label(RichText::new(notice).color(MUTED));
                }
                if self.has_index_scope() {
                    self.search_body(ui);
                } else {
                    self.first_run(ui);
                }
            });
        if self.preferences.is_some() {
            self.show_preferences(context);
        }
    }

    fn has_index_scope(&self) -> bool {
        !self.settings.roots.is_empty()
            || self
                .overview
                .as_ref()
                .is_some_and(|overview| overview.stats.roots > 0)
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
                    .button("Settings")
                    .on_hover_text("Manage indexed folders and startup")
                    .clicked()
                {
                    self.open_preferences();
                }
                if self.rebuild.is_none()
                    && self.has_index_scope()
                    && ui.button("Rebuild index").clicked()
                {
                    self.start_rebuild(None);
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
                    let edit = egui::TextEdit::singleline(&mut self.query)
                        .id(Id::new(SEARCH_ID))
                        .frame(Frame::NONE)
                        .font(FontId::proportional(17.0))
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
        ui.add_space(18.0);
        card().inner_margin(Margin::same(20)).show(ui, |ui| {
            ui.set_width(ui.available_width());
            ui.label(RichText::new("Choose where to search").size(21.0).strong());
            ui.label(
                RichText::new("FindWiz indexes file names in the folders you choose and keeps the index on this device.")
                    .color(MUTED),
            );
            ui.add_space(7.0);
            ui.horizontal_wrapped(|ui| {
                if ui
                    .add_enabled(
                        !self.suggested.is_empty() && self.rebuild.is_none(),
                        primary("Review personal folders"),
                    )
                    .on_hover_text(self.suggested.iter().map(|root| root.display().to_string()).collect::<Vec<_>>().join("\n"))
                    .clicked()
                {
                    self.open_preferences();
                    if let Some(preferences) = &mut self.preferences {
                        preferences.roots.clone_from(&self.suggested);
                    }
                }
                if ui
                    .add_enabled(self.directory.is_some() && self.rebuild.is_none(), egui::Button::new("Choose a folder"))
                    .clicked()
                {
                    self.pick_folder();
                }
            });
        });
    }

    fn search_body(&mut self, ui: &mut Ui) {
        if self.query.trim().is_empty() {
            ui.add_space(14.0);
            ui.label(RichText::new("Type a name to search your indexed folders.").color(MUTED));
            return;
        }
        if self.search.is_some() || self.due.is_some() {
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
            ui.label(RichText::new("No matches").size(18.0).strong());
            ui.label(
                RichText::new("Try a shorter name or check your indexed folders.").color(MUTED),
            );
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
            if let Some(cancelled) = &self.rebuild {
                ui.spinner();
                let stopping = cancelled.load(Ordering::Relaxed);
                ui.label(if stopping {
                    "Stopping index update…"
                } else {
                    "Updating index…"
                });
                if ui
                    .add_enabled(!stopping, egui::Button::new("Stop"))
                    .clicked()
                {
                    cancelled.store(true, Ordering::Relaxed);
                }
            } else if let Some(overview) = &self.overview {
                let stats = &overview.stats;
                let folder_label = if stats.roots == 1 {
                    "folder"
                } else {
                    "folders"
                };
                let text = format!(
                    "{} indexed entries · {} {folder_label}",
                    count(stats.entries),
                    stats.roots
                );
                ui.label(RichText::new(text).color(MUTED));
                if self.index_out_of_date() {
                    ui.colored_label(AMBER, "Rebuild to apply folder changes.");
                }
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
                let status = if self.error.is_some() {
                    "Index unavailable"
                } else {
                    "Loading index…"
                };
                ui.label(RichText::new(status).color(MUTED));
            }
            if ui.available_width() > 266.0
                && self
                    .results
                    .as_ref()
                    .is_some_and(|found| !found.hits.is_empty())
            {
                ui.with_layout(Layout::right_to_left(Align::Center), |ui| {
                    let command = if cfg!(target_os = "macos") {
                        "⌘"
                    } else {
                        "Ctrl+"
                    };
                    ui.label(
                        RichText::new(format!("↑ ↓ Select    Enter Open    {command}Enter Reveal"))
                            .color(MUTED)
                            .small(),
                    );
                });
            }
        });
    }

    fn show_preferences(&mut self, context: &egui::Context) {
        let response = egui::Modal::new(Id::new("findwiz_settings"))
            .frame(card().inner_margin(Margin::same(18)))
            .show(context, |ui| self.preferences_content(ui));
        match response.inner {
            Some(SettingsAction::Close) => self.close_preferences(),
            Some(SettingsAction::PickFolder) => self.pick_folder(),
            Some(SettingsAction::Save(roots)) => {
                self.start_rebuild(Some(roots));
                self.close_preferences();
            }
            Some(SettingsAction::SetLogin(enabled)) => {
                self.login_pending = true;
                self.workers.set_login(enabled);
            }
            None if response.should_close() && !self.picker_open => self.close_preferences(),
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
                    .add_enabled(!self.picker_open, egui::Button::new("Close"))
                    .clicked()
                {
                    action = Some(SettingsAction::Close);
                }
            });
        });
        ui.add_space(5.0);
        ui.label(RichText::new("Indexed folders").strong());
        if prefs.roots.is_empty() {
            ui.label(RichText::new("No folders selected.").color(MUTED));
        }
        let mut remove = None;
        egui::ScrollArea::vertical()
            .id_salt("configured_folders")
            .max_height((ui.ctx().content_rect().height() - 330.0).clamp(84.0, 240.0))
            .show(ui, |ui| {
                for (index, root) in prefs.roots.iter().enumerate() {
                    let path = root.to_string_lossy();
                    ui.push_id(index, |ui| {
                        card()
                            .fill(SURFACE)
                            .inner_margin(Margin::symmetric(9, 6))
                            .show(ui, |ui| {
                                ui.horizontal(|ui| {
                                    let (rect, _) =
                                        ui.allocate_exact_size(Vec2::splat(17.0), Sense::hover());
                                    glyph(ui, rect, Glyph::Folder, ACCENT);
                                    let width = (ui.available_width() - 82.0).max(70.0);
                                    ui.add_sized(
                                        [width, 25.0],
                                        egui::Label::new(path.as_ref()).truncate(),
                                    )
                                    .on_hover_text(path.as_ref());
                                    if ui.button("Remove").clicked() {
                                        remove = Some(index);
                                    }
                                });
                                #[cfg(windows)]
                                windows_search_controls(
                                    ui,
                                    root,
                                    &prefs.windows_search,
                                    &mut prefs.windows_pending,
                                    &self.workers,
                                );
                            });
                    });
                }
            });
        if let Some(index) = remove {
            prefs.roots.remove(index);
        }
        ui.horizontal(|ui| {
            let input = ui.add(
                egui::TextEdit::singleline(&mut prefs.new_path)
                    .hint_text("Absolute folder path")
                    .desired_width((ui.available_width() - 140.0).max(110.0)),
            );
            if input.changed() {
                prefs.root_error = None;
            }
            let entered = input.lost_focus() && ui.input(|input| input.key_pressed(Key::Enter));
            if ui
                .add_enabled(!prefs.new_path.trim().is_empty(), egui::Button::new("Add"))
                .clicked()
                || entered
            {
                let path = PathBuf::from(&prefs.new_path);
                if !path.is_absolute() {
                    prefs.root_error = Some("Enter an absolute folder path.");
                } else {
                    if !prefs.roots.contains(&path) {
                        prefs.roots.push(path);
                    }
                    prefs.new_path.clear();
                    prefs.root_error = None;
                }
            }
            if ui
                .add_enabled(!self.picker_open, egui::Button::new("Browse…"))
                .clicked()
            {
                action = Some(SettingsAction::PickFolder);
            }
        });
        if let Some(error) = prefs.root_error {
            ui.colored_label(AMBER, error);
        }
        #[cfg(windows)]
        if !prefs.roots.is_empty() {
            ui.label(
                RichText::new("Windows Search uses its own index and decides when files appear.")
                    .color(MUTED)
                    .small(),
            );
        }
        ui.separator();
        let mut enabled = self.login.unwrap_or(false);
        if ui
            .add_enabled(
                !self.login_pending,
                egui::Checkbox::new(
                    &mut enabled,
                    "Refresh the index in the background after login",
                ),
            )
            .changed()
        {
            action = Some(SettingsAction::SetLogin(enabled));
        }
        if let Some(error) = &self.login_error {
            ui.colored_label(AMBER, error);
        }
        ui.add_space(3.0);
        let changed = self.settings.roots != prefs.roots;
        let label = if changed && prefs.roots.is_empty() {
            "Clear index"
        } else {
            "Save and rebuild"
        };
        if ui
            .add_enabled(changed && self.rebuild.is_none(), primary(label))
            .clicked()
        {
            action = Some(SettingsAction::Save(prefs.roots.clone()));
        }
        action
    }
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

fn result_row(ui: &mut Ui, hit: &SearchHit, selected: bool, index: usize) -> Response {
    let (rect, row) = ui
        .push_id(index, |ui| {
            ui.allocate_exact_size(vec2(ui.available_width(), 52.0), Sense::click())
        })
        .inner;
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
        let labels = Rect::from_min_max(rect.min + vec2(41.0, 7.0), rect.max - vec2(10.0, 5.0));
        ui.scope_builder(
            egui::UiBuilder::new()
                .max_rect(labels)
                .layout(Layout::top_down(Align::Min)),
            |ui| {
                ui.spacing_mut().item_spacing.y = 3.0;
                ui.add(
                    egui::Label::new(RichText::new(name.as_ref()).strong())
                        .truncate()
                        .sense(Sense::hover()),
                );
                ui.add(
                    egui::Label::new(RichText::new(location.as_ref()).small().color(MUTED))
                        .truncate()
                        .sense(Sense::hover()),
                );
            },
        );
    }
    row.widget_info(|| WidgetInfo::labeled(WidgetType::Button, true, path.as_ref()));
    row.on_hover_text(path.as_ref())
        .on_hover_cursor(egui::CursorIcon::PointingHand)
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
    }
}
