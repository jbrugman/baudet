use crate::app::root_ui_id;
use crate::layout::{self};
use crate::palette;
use crate::sidebar::{Confirm, NameAsk, PermissionState, Selection, SidebarModel, UNASSIGNED};
use baudet_core::{probe_changes, probe_git, ChangeKind, ChangedFile, GitMeta};
use baudet_i18n::{Key, Texts};
use egui::{Color32, Panel, ScrollArea, Ui};
use std::collections::HashMap;
use std::path::{Path, PathBuf};

pub(crate) const IGNORED_DIRS: &[&str] = &["target", "node_modules", "build", "dist", "out"];

pub const NO_FOLDER: &str = "Select a project with a linked folder to see its files.";

pub const NO_READ: &str = "Read access is not granted for this project's folder.";

const MAX_DEPTH: usize = 4;

const MAX_ENTRIES_PER_DIR: usize = 200;

const KEEP_TAIL: usize = 22;

#[derive(Default)]
pub struct Workspace {
    cwd: String,
    message: Option<&'static str>,
    show_hidden: bool,
}

pub struct DirListing {
    pub dirs: Vec<PathBuf>,
    pub files: Vec<PathBuf>,
    pub truncated: bool,
}

impl DirListing {
    fn unreadable() -> DirListing {
        DirListing { dirs: Vec::new(), files: Vec::new(), truncated: false }
    }
}

impl Workspace {
    pub fn open(&mut self, path: &str) {
        self.cwd = path.trim().to_string();
        self.message = None;
    }

    pub fn show_message(&mut self, text: &'static str) {
        self.cwd.clear();
        self.message = Some(text);
    }

    pub fn message(&self) -> Option<&'static str> {
        self.message
    }

    pub fn show_hidden(&self) -> bool {
        self.show_hidden
    }

    pub fn set_show_hidden(&mut self, show: bool) {
        self.show_hidden = show;
    }

    pub fn cwd(&self) -> Option<&str> {
        (!self.cwd.is_empty()).then_some(self.cwd.as_str())
    }

    pub fn tree_at(&mut self, dir: &Path) -> DirListing {
        let Ok(read_dir) = std::fs::read_dir(dir) else { return DirListing::unreadable() };
        let mut names: Vec<(String, PathBuf, bool)> = Vec::new();
        for entry in read_dir.flatten() {
            let Ok(file_type) = entry.file_type() else { continue };
            let is_dir = file_type.is_dir() && !file_type.is_symlink();
            let name = entry.file_name().to_string_lossy().into_owned();
            if (!self.show_hidden && name.starts_with('.')) || (is_dir && IGNORED_DIRS.contains(&name.as_str())) {
                continue;
            }
            names.push((name, entry.path(), is_dir));
        }
        names.sort_by(|a, b| b.2.cmp(&a.2).then_with(|| a.0.to_lowercase().cmp(&b.0.to_lowercase())));
        let truncated = names.len() > MAX_ENTRIES_PER_DIR;
        if truncated {
            names.truncate(MAX_ENTRIES_PER_DIR);
        }
        let mut dirs = Vec::new();
        let mut files = Vec::new();
        for (_, path, is_dir) in names {
            if is_dir {
                dirs.push(path);
            } else {
                files.push(path);
            }
        }
        DirListing { dirs, files, truncated }
    }
}

#[derive(Default)]
pub struct Changes {
    meta: Option<GitMeta>,
    paths: Vec<ChangedFile>,
    unavailable: bool,
}

impl Changes {
    pub fn refresh(&mut self, path: Option<&str>) {
        self.meta = None;
        self.paths.clear();
        self.unavailable = false;
        let Some(cwd) = path else { return };
        let Some(meta) = probe_git(cwd) else { return };
        match probe_changes(cwd) {
            Some(paths) => {
                self.meta = Some(meta);
                self.paths = paths;
            }
            None => self.unavailable = true,
        }
    }

    pub fn meta(&self) -> Option<&GitMeta> {
        self.meta.as_ref()
    }

    pub fn paths(&self) -> &[ChangedFile] {
        &self.paths
    }
}

fn file_tree_controls(
    ui: &mut Ui,
    workspace: &mut Workspace,
    meta: Option<&GitMeta>,
    changes: &[ChangedFile],
    actions: &mut FileRowActions,
) -> bool {
    let refresh_clicked = {
        let root = crate::app::root_ui_id(ui.ctx());
        let refresh_clicked = ui
            .horizontal_wrapped(|ui| {
                ui.spacing_mut().item_spacing = palette::ACTION_SPACING;
                let refresh = ui
                    .scope_builder(egui::UiBuilder::new().scope_id(root.with((TREE_REFRESH, "refresh"))), |ui| {
                        ui.button(Texts::get(Key::FileTreeRefreshButton))
                            .on_hover_text(Texts::get(Key::TipFileTreeRefresh))
                            .clicked()
                    })
                    .inner;
                let mut hidden = workspace.show_hidden();
                if ui.checkbox(&mut hidden, Texts::get(Key::FileTreeHidden)).changed() {
                    workspace.set_show_hidden(hidden);
                }
                refresh
            })
            .inner;
        ui.separator();
        let chosen = workspace.cwd().map(|s| s.to_string());
        let status = FileStatus::build(chosen.as_deref(), changes);
        match &chosen {
            None => {
                let text = match workspace.message() {
                    Some(NO_READ) => Texts::get(Key::FolderReadDenied),
                    Some(NO_FOLDER) | None => Texts::get(Key::SelectLinkedFolder),
                    Some(other) => other,
                };
                ui.label(dim(text));
            }
            Some(cwd) => {
                let root = PathBuf::from(cwd);
                ui.label(folder_name(cwd)).on_hover_text(cwd.clone());
                if let Some(meta) = meta {
                    branch_line(ui, meta);
                }
                ui.add(egui::Separator::default().spacing(0.0));
                ScrollArea::both().min_scrolled_height(0.0).auto_shrink([false, false]).show(ui, |ui| {
                    if !root.is_dir() {
                        ui.label(dim(Texts::get(Key::FolderReadDenied)));
                        return;
                    }
                    compact_tree(ui);
                    egui::CollapsingHeader::new(folder_name(cwd))
                        .icon(compact_chevron)
                        .id_salt(cwd.clone())
                        .default_open(true)
                        .show(ui, |ui| tree(ui, workspace, &root, 1, &status, &root, actions));
                });
            }
        }
        refresh_clicked && workspace.cwd().is_some()
    };
    refresh_clicked
}

pub const SIDEBAR_ADD: &str = "sidebar-add-project";

pub(crate) const CONTENT_SCOPE: &str = "content";

/// The [`egui::Id`] a panel is stored under: a panel salts the scope of the ui it is shown in.
pub fn panel_id(root: egui::Id, salts: &[&str]) -> egui::Id {
    salts.iter().fold(root, |id, salt| id.with_salt(egui::IdSalt::new(salt)))
}

/// The [`egui::Id`] of a panel shown inside the content of the side panel called `panel`.
pub fn side_panel_id(root: egui::Id, panel: &str, salt: &str) -> egui::Id {
    panel_id(root, &[panel, CONTENT_SCOPE, salt])
}

/// The [`egui::Id`] of a panel shown inside the central column, which egui nests in two unnamed child ui's.
pub fn central_panel_id(root: egui::Id, salt: &str) -> egui::Id {
    // A child ui salts its parent with `Id::with`, which re-hashes the salt, unlike a panel.
    let child = |id: egui::Id| id.with(egui::IdSalt::new("child"));
    child(child(root)).with_salt(egui::IdSalt::new(salt))
}

pub const ASK_OK: &str = "sidebar-ask-ok";
pub const CONFIRM_YES: &str = "sidebar-confirm-yes";

pub const PERMISSIONS_TITLE: &str = "Folder permissions";
pub const FOLDER_LABEL: &str = "folder:";
pub const FOLDER_NONE: &str = "no folder linked";

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum SidebarIntent {
    OpenSession(String),
    DeleteSession(String),
    ProjectDeleted,
    ProjectSettingsError(String),
}

fn split_grip(ui: &mut Ui, rect: egui::Rect, id: egui::Id, vertical: bool) -> egui::Response {
    let cursor = if vertical { egui::CursorIcon::ResizeHorizontal } else { egui::CursorIcon::ResizeVertical };
    let grip = ui.interact(rect, id, egui::Sense::drag()).on_hover_and_drag_cursor(cursor);
    let color = if grip.hovered() || grip.dragged() { palette::ACCENT } else { palette::DIM };
    let center = rect.center();
    let painter = ui.painter();
    if vertical {
        painter.vline(center.x, rect.y_range(), egui::Stroke::new(1.0, palette::CHECK_BORDER));
    } else {
        painter.hline(rect.x_range(), center.y, egui::Stroke::new(1.0, palette::CHECK_BORDER));
    }
    for offset in [-5.0, 0.0, 5.0] {
        let offset = if vertical { egui::vec2(0.0, offset) } else { egui::vec2(offset, 0.0) };
        painter.circle_filled(center + offset, 1.5, color);
    }
    grip
}

pub(crate) const SPLIT_GRIP_HEIGHT: f32 = 8.0;

pub(crate) fn horizontal_grip(ui: &mut Ui, id: &str) -> egui::Response {
    let strip = ui.allocate_space(egui::vec2(ui.available_width(), SPLIT_GRIP_HEIGHT)).1;
    split_grip(ui, strip, ui.make_persistent_id(id), false)
}

pub(crate) fn released_split(ui: &mut Ui, id: &str, range: std::ops::RangeInclusive<f32>) -> Option<f32> {
    let grip = horizontal_grip(ui, id);
    let origin_id = grip.id.with("press-y");
    if grip.drag_started() {
        if let Some(origin) = ui.input(|input| input.pointer.press_origin()) {
            ui.data_mut(|data| data.insert_temp(origin_id, origin.y));
        }
    }
    let origin = ui.data(|data| data.get_temp::<f32>(origin_id));
    let delta = origin
        .zip(grip.interact_pointer_pos())
        .map(|(origin, position)| (position.y - origin).clamp(*range.start(), *range.end()));
    if grip.dragged() {
        if let Some(delta) = delta {
            let y = grip.rect.center().y + delta;
            let layer = egui::LayerId::new(egui::Order::Foreground, grip.id.with("preview"));
            ui.ctx().layer_painter(layer).hline(grip.rect.x_range(), y, egui::Stroke::new(2.0, palette::ACCENT));
        }
    }
    if grip.drag_stopped() {
        ui.data_mut(|data| data.remove::<f32>(origin_id));
        return delta.filter(|delta| *delta != 0.0);
    }
    None
}

// Measure contents in a clipped child so only the resize handle changes the width.
fn side_panel(
    ui: &mut Ui,
    panel: Panel,
    id: &str,
    width: &mut f32,
    visible: f32,
    max: f32,
    body: impl FnOnce(&mut Ui),
) {
    let max = max.min(ui.available_width()).floor().max(0.0);
    let visible = visible.min(max);
    let left = id == "projects";
    let content_id = panel_id(root_ui_id(ui.ctx()), &[id, CONTENT_SCOPE]);
    let response = panel
        .resizable(false)
        .show_separator_line(false)
        .exact_size(visible)
        .frame(egui::Frame::side_top_panel(ui.style()))
        .show(ui, |ui| {
            if visible > 0.0 {
                let mut content = ui.new_child(egui::UiBuilder::new().scope_id(content_id));
                content.set_clip_rect(ui.clip_rect().intersect(content.max_rect()));
                body(&mut content);
            }
        });
    let rect = response.response.rect;
    let inset = (visible * 0.5).min(2.0);
    let edge = if left { rect.right() - inset } else { rect.left() + inset };
    let strip = egui::Rect::from_center_size(egui::pos2(edge, rect.center().y), egui::vec2(8.0, rect.height()));
    let delta = split_grip(ui, strip, ui.make_persistent_id((id, "split")), true).drag_delta().x;
    if delta != 0.0 {
        let delta = if left { delta } else { -delta };
        *width = (visible + delta).clamp(0.0, max).round();
        ui.request_repaint();
    }
}

pub fn project_sidebar(
    ui: &mut Ui,
    model: &mut SidebarModel,
    width: &mut f32,
    visible: f32,
    max: f32,
    settings_tx: &std::sync::mpsc::Sender<crate::settings::SettingsCommand>,
) -> Vec<SidebarIntent> {
    let mut intents = Vec::new();
    side_panel(ui, Panel::left("projects"), "projects", width, visible, max, |ui| {
        if let Some(error) = model.refresh_catalog() {
            ui.colored_label(ui.visuals().warn_fg_color, error);
        }
        ui.ctx().request_repaint_after(std::time::Duration::from_secs(1));
        let root = crate::app::root_ui_id(ui.ctx());
        if ui
            .scope_builder(
                egui::UiBuilder::new().scope_id(root.with((SIDEBAR_ADD, "add"))).sense(egui::Sense::click()),
                |ui| {
                    ui.add(egui::Button::new(Texts::get(Key::AddProjectButton)).sense(egui::Sense::hover()))
                        .on_hover_text(Texts::get(Key::TipAdd));
                },
            )
            .response
            .clicked()
        {
            model.cancel_confirm();
            model.start_name(NameAsk::NewProject, None);
        }

        // Reserve space for project permissions before allocating the scrolling tree.
        let footer_salt = "project-details";
        let footer_id = side_panel_id(root_ui_id(ui.ctx()), "projects", footer_salt);
        let previous = egui::containers::PanelState::load(ui.ctx(), footer_id);
        let footer =
            Panel::bottom(footer_salt).frame(egui::Frame::NONE).show(ui, |ui| match model.permission_state() {
                None => {
                    ui.horizontal(|ui| {
                        ui.label(Texts::get(Key::LinkedFolderLabel));
                        ui.label(dim(Texts::get(Key::NoLinkedFolder)));
                    });
                }
                Some(state) => {
                    egui::Frame::group(ui.style()).show(ui, |ui| {
                        ui.strong(Texts::get(Key::FolderPermissionsTitle));
                        ScrollArea::horizontal().id_salt("project-folder").show(ui, |ui| {
                            ui.horizontal(|ui| {
                                ui.label(Texts::get(Key::LinkedFolderLabel));
                                ui.add(
                                    egui::Label::new(
                                        state.folder.as_deref().unwrap_or_else(|| Texts::get(Key::NoLinkedFolder)),
                                    )
                                    .extend(),
                                );
                            });
                        });
                        if let Some(capability) = &state.disk_capability {
                            ui.label(dim(capability.clone()));
                        }
                        permission_boxes(ui, &state, model);
                        if let Some(project) = model.selected_project() {
                            let mut codex_mode = project.codex_mode_enabled();
                            let hint = if !baudet_projects::Project::supports_codex_mode() {
                                Key::CodexModeUnsupported
                            } else if !project.can_enable_codex_mode() {
                                Key::CodexModeNeedsExecute
                            } else {
                                Key::TipCodexMode
                            };
                            let toggle = ui
                                .add_enabled(
                                    project.can_enable_codex_mode(),
                                    egui::Checkbox::new(&mut codex_mode, Texts::get(Key::CodexMode)),
                                )
                                .on_disabled_hover_text(Texts::get(hint))
                                .on_hover_text(Texts::get(hint));
                            if toggle.changed() {
                                if let Err(error) = model.catalog().set_codex_mode(&project.id, codex_mode) {
                                    intents.push(SidebarIntent::ProjectSettingsError(error.to_string()));
                                }
                            }
                            if hint == Key::CodexModeUnsupported {
                                ui.label(dim(Texts::get(hint)));
                            }
                            if codex_mode {
                                ui.colored_label(crate::palette::DIFF_REMOVED, Texts::get(Key::WarningCodexMode));
                                let mut trust_elevated = project.trust_elevated_enabled();
                                let trust_toggle = ui
                                    .add_enabled(
                                        codex_mode,
                                        egui::Checkbox::new(&mut trust_elevated, Texts::get(Key::TrustElevated)),
                                    )
                                    .on_hover_text(Texts::get(Key::TipTrustElevated));
                                if trust_toggle.changed() {
                                    if let Err(error) = model.catalog().set_trust_elevated(&project.id, trust_elevated)
                                    {
                                        intents.push(SidebarIntent::ProjectSettingsError(error.to_string()));
                                    }
                                }
                            }
                            let mut enabled = project.agent_instructions;
                            let toggle = ui
                                .add_enabled(
                                    project.can_load_agent_instructions(),
                                    egui::Checkbox::new(&mut enabled, Texts::get(Key::ProjectInstructionsSkills)),
                                )
                                .on_hover_text(Texts::get(Key::TipProjectInstructionsSkills));
                            if toggle.changed() {
                                let _ = model.catalog().set_agent_instructions(&project.id, enabled);
                            }
                        }
                    });
                }
            });
        if previous.map(|state| state.size().y) != Some(footer.response.rect.height()) {
            ui.ctx().request_repaint();
        }

        ui.add(egui::Separator::default().spacing(0.0));

        ScrollArea::both().id_salt("project-tree").min_scrolled_height(0.0).auto_shrink([false, false]).show(
            ui,
            |ui| {
                compact_tree(ui);
                let projects = model.catalog().list_projects();
                for project in &projects {
                    let sessions = model.catalog().sessions_in(Some(&project.id));
                    let open = model.is_sidebar_open(&project.id);
                    let response = egui::CollapsingHeader::new(project_label(&project.name, project.archived))
                        .icon(compact_chevron)
                        .id_salt(project.id.clone())
                        .open(Some(open))
                        .show(ui, |ui| {
                            for session in &sessions {
                                session_row(ui, model, Some(project.id.clone()), session, &mut intents);
                            }
                        });
                    if let Some(command) =
                        model.remember_sidebar_open(&project.id, open ^ response.header_response.clicked())
                    {
                        let _ = settings_tx.send(command);
                    }
                    row_menu(ui, &response.header_response, model, Some(project.id.clone()), None, &mut intents);
                }

                let inbox = model.catalog().sessions_in(None);
                let inbox_label = if model.selection() == Some(&Selection::Unassigned) {
                    egui::RichText::new(Texts::get(Key::InboxNode)).strong()
                } else {
                    egui::RichText::new(Texts::get(Key::InboxNode))
                };
                let open = model.is_sidebar_open(UNASSIGNED);
                let response = egui::CollapsingHeader::new(inbox_label)
                    .icon(compact_chevron)
                    .id_salt(UNASSIGNED)
                    .open(Some(open))
                    .show(ui, |ui| {
                        for session in &inbox {
                            session_row(ui, model, None, session, &mut intents);
                        }
                    });
                if let Some(command) =
                    model.remember_sidebar_open(UNASSIGNED, open ^ response.header_response.clicked())
                {
                    let _ = settings_tx.send(command);
                }
                row_menu(ui, &response.header_response, model, None, None, &mut intents);
            },
        );
    });
    intents
}

fn session_row(
    ui: &mut Ui,
    model: &mut SidebarModel,
    project: Option<String>,
    session: &baudet_projects::SessionSummary,
    intents: &mut Vec<SidebarIntent>,
) {
    let selected = model.selected_session_id() == Some(session.id.as_str());
    let row = ui
        .push_id(session.id.clone(), |ui| {
            let button = egui::Button::new(&session.title)
                .truncate()
                .frame(false)
                .min_size(egui::vec2(ui.available_width(), 0.0));
            let button = if selected {
                let fill =
                    if ui.visuals().dark_mode { palette::ACTIVE_SESSION } else { ui.visuals().selection.bg_fill };
                button.frame(true).fill(fill).stroke(egui::Stroke::NONE)
            } else {
                button
            };
            ui.add(button).on_hover_text(session.title.clone())
        })
        .inner;
    if row.clicked() {
        model.select_session(&session.id);
        intents.push(SidebarIntent::OpenSession(session.id.clone()));
    }
    row_menu(ui, &row, model, project, Some(session.id.clone()), intents);
}

fn permission_boxes(ui: &mut Ui, state: &PermissionState, model: &mut SidebarModel) {
    let mut read = state.read;
    let mut write = state.write;
    let mut execute = state.execute;
    ui.horizontal_wrapped(|ui| {
        let previous = ui.style().visuals.widgets.clone();
        let style = ui.style_mut();
        for widget in
            [&mut style.visuals.widgets.inactive, &mut style.visuals.widgets.hovered, &mut style.visuals.widgets.active]
        {
            widget.bg_fill = palette::CHECK;
            widget.weak_bg_fill = palette::CHECK;
        }
        style.visuals.widgets.inactive.bg_stroke = egui::Stroke::new(1.0, palette::CHECK_BORDER);
        style.visuals.widgets.hovered.bg_stroke = egui::Stroke::new(1.0, palette::ACCENT);
        style.visuals.widgets.active.bg_stroke = egui::Stroke::new(1.0, palette::ACCENT);
        ui.add_enabled_ui(state.checkbox_enabled, |ui| {
            ui.checkbox(&mut read, Texts::get(Key::PermRead));
            ui.checkbox(&mut write, Texts::get(Key::PermWrite));
            ui.checkbox(&mut execute, Texts::get(Key::PermExecute));
        });
        ui.style_mut().visuals.widgets = previous;
    });
    if (read, write, execute) != (state.read, state.write, state.execute) {
        if !read && state.read {
            write = false;
            execute = false;
        } else if !write && state.write {
            execute = false;
        }
        let _ = model.set_permissions(read, write, execute);
    }
}

pub fn ask_dialog(ui: &mut Ui, model: &mut SidebarModel) -> Vec<SidebarIntent> {
    let mut intents = Vec::new();
    if model.ask_name.is_none() && model.confirm.is_none() {
        return intents;
    }
    let (origin, size) = ask_dialog_geometry(ui.ctx());
    egui::Window::new(Texts::get(ask_title(model)))
        .id(egui::Id::unique("ask-dialog"))
        .current_pos(origin)
        .default_size(size)
        .movable(false)
        .resizable(false)
        .collapsible(false)
        .title_bar(false)
        .auto_sized()
        .frame(egui::Frame::popup(ui.style()))
        .show(ui.ctx(), |ui| {
            ask_and_confirm(ui, model, &mut intents);
        });
    intents
}

fn ask_title(model: &SidebarModel) -> Key {
    match &model.confirm {
        Some(Confirm::DeleteProject(..)) => Key::DeleteProjectButton,
        Some(Confirm::DeleteSession(..)) => Key::DeleteConversationButton,
        None => match &model.ask_name {
            Some(ask) => ask.prompt_key(),
            None => Key::ProjectNamePrompt,
        },
    }
}

pub fn ask_dialog_geometry(ctx: &egui::Context) -> (egui::Pos2, egui::Vec2) {
    let size = egui::vec2(280.0, 76.0);
    let viewport = ctx.viewport_rect();
    let left = viewport.min.x;
    let right = (viewport.max.x - size.x).max(left);
    let x = (left + (right - left) / 2.0 - size.x / 2.0).clamp(left, right);
    (egui::pos2(x, viewport.center().y - size.y / 2.0), size)
}

const ASK_FIELD_WIDTH: f32 = 90.0;

fn ask_and_confirm(ui: &mut Ui, model: &mut SidebarModel, intents: &mut Vec<SidebarIntent>) {
    if let Some(ask) = model.ask_name.clone() {
        ui.horizontal_wrapped(|ui| {
            ui.spacing_mut().item_spacing = palette::ACTION_SPACING;
            ui.label(ask.prompt());
            let field = ui.add(
                egui::TextEdit::singleline(&mut model.name_entry)
                    .hint_text(Texts::get(Key::NamePlaceholder))
                    .desired_width(ASK_FIELD_WIDTH),
            );
            field.request_focus();
            let submitted = field.has_focus() && ui.input(|i| i.key_pressed(egui::Key::Enter));
            let ok = ui
                .scope_builder(
                    egui::UiBuilder::new()
                        .scope_id(root_ui_id(ui.ctx()).with((ASK_OK, "ok")))
                        .sense(egui::Sense::click()),
                    |ui| {
                        ui.add(egui::Button::new(Texts::get(Key::Yes)).sense(egui::Sense::hover()));
                    },
                )
                .response
                .clicked();
            if ok || submitted {
                model.answer_name();
            }
            if ui.button(Texts::get(Key::No)).clicked() {
                model.cancel_name();
            }
        });
        return;
    }
    if let Some(confirm) = model.confirm.clone() {
        ui.horizontal_wrapped(|ui| {
            ui.spacing_mut().item_spacing = palette::ACTION_SPACING;
            ui.label(confirm.prompt(model));
            let yes = ui
                .scope_builder(
                    egui::UiBuilder::new()
                        .scope_id(root_ui_id(ui.ctx()).with((CONFIRM_YES, "yes")))
                        .sense(egui::Sense::click()),
                    |ui| {
                        ui.add(egui::Button::new(Texts::get(Key::DeleteButton)).sense(egui::Sense::hover()));
                    },
                )
                .response
                .clicked();
            if yes {
                match model.answer_confirm(true) {
                    Some(crate::sidebar::SidebarOutcome::DeleteSession(id)) => {
                        intents.push(SidebarIntent::DeleteSession(id))
                    }
                    Some(crate::sidebar::SidebarOutcome::DeletedProject) => intents.push(SidebarIntent::ProjectDeleted),
                    None => {}
                }
            }
            if ui.button(Texts::get(Key::No)).clicked() {
                model.cancel_confirm();
            }
        });
    }
}

fn project_label(name: &str, archived: bool) -> String {
    if archived {
        format!("{name} (archived)")
    } else {
        name.to_string()
    }
}

fn row_menu(
    _ui: &mut Ui,
    row: &egui::Response,
    model: &mut SidebarModel,
    project: Option<String>,
    session: Option<String>,
    intents: &mut Vec<SidebarIntent>,
) {
    let picked = egui::Popup::context_menu(row)
        .show(|ui: &mut Ui| {
            ui.scope_builder(egui::UiBuilder::new().scope_id(crate::app::root_ui_id(ui.ctx()).with(ROW_MENU)), |ui| {
                menu_item(ui, model, project.as_deref(), session.as_deref())
            })
            .inner
        })
        .and_then(|response| response.inner);
    match picked {
        Some(MenuAction::NewSession) => {
            if let Ok(created) = model.add_session(project.as_deref()) {
                intents.push(SidebarIntent::OpenSession(created.id));
            }
        }
        Some(MenuAction::Open) => {
            if let Some(session) = &session {
                model.select_session(session);
                intents.push(SidebarIntent::OpenSession(session.clone()));
            }
        }
        Some(MenuAction::Rename) => match (&project, &session) {
            (_, Some(session)) => {
                let title = model.session_title(session);
                model.start_name(NameAsk::RenameSession(title), Some(session.clone()));
            }
            (Some(project), None) => {
                let name = model.project_name(project).unwrap_or_default();
                model.start_name(NameAsk::RenameProject(name), Some(project.clone()));
            }
            (None, None) => {}
        },
        Some(MenuAction::ToggleArchive) => {
            if let Some(project) = &project {
                let archived = model.project_archived(project).unwrap_or(false);
                let _ = model.set_archived(project, !archived);
            }
        }
        Some(MenuAction::LinkFolder) => {
            let start = project.as_deref().and_then(|id| model.project_folder(id));
            if let (Some(project), Some(chosen)) = (&project, pick_folder(start.as_deref())) {
                let _ = model.link_folder(project, Some(&chosen));
                model.select_project(Some(project));
            }
        }
        Some(MenuAction::UnlinkFolder) => {
            if let Some(project) = &project {
                let _ = model.link_folder(project, None);
                model.select_project(Some(project));
            }
        }
        Some(MenuAction::DeleteProject) => {
            if let Some(project) = &project {
                let count = model.session_count(project);
                model.start_confirm(Confirm::DeleteProject(project.clone(), count));
            }
        }
        Some(MenuAction::DeleteSession) => {
            if let Some(session) = &session {
                model.start_confirm(Confirm::DeleteSession(session.clone()));
            }
        }
        None => {}
    }
}

enum MenuAction {
    NewSession,
    Open,
    Rename,
    ToggleArchive,
    LinkFolder,
    UnlinkFolder,
    DeleteProject,
    DeleteSession,
}

fn menu_item(ui: &mut Ui, model: &SidebarModel, project: Option<&str>, session: Option<&str>) -> Option<MenuAction> {
    match (project, session) {
        (Some(project), None) => {
            if ui.button(Texts::get(Key::NewSessionButton)).clicked() {
                return Some(MenuAction::NewSession);
            }
            if ui.button(Texts::get(Key::RenameButton)).clicked() {
                return Some(MenuAction::Rename);
            }
            let archived = model.project_archived(project).unwrap_or(false);
            let archive_label =
                if archived { Texts::get(Key::UnarchiveProjectButton) } else { Texts::get(Key::ArchiveProjectButton) };
            if ui.button(archive_label).clicked() {
                return Some(MenuAction::ToggleArchive);
            }
            let link =
                ui.push_id(ROW_MENU_LINK, |ui| ui.add(egui::Button::new(Texts::get(Key::LinkFolderButton)))).inner;
            if link.clicked() {
                return Some(MenuAction::LinkFolder);
            }
            if model.project_folder(project).is_some() && ui.button(Texts::get(Key::UnlinkFolderButton)).clicked() {
                return Some(MenuAction::UnlinkFolder);
            }
            ui.separator();
            if ui.button(Texts::get(Key::DeleteProjectButton)).clicked() {
                return Some(MenuAction::DeleteProject);
            }
            None
        }
        (_, Some(_)) => {
            if ui.button(Texts::get(Key::OpenSessionButton)).clicked() {
                return Some(MenuAction::Open);
            }
            if ui.button(Texts::get(Key::RenameButton)).clicked() {
                return Some(MenuAction::Rename);
            }
            if ui.button(Texts::get(Key::DeleteConversationButton)).clicked() {
                return Some(MenuAction::DeleteSession);
            }
            None
        }
        (None, None) => {
            if ui.button(Texts::get(Key::NewSessionButton)).clicked() {
                return Some(MenuAction::NewSession);
            }
            None
        }
    }
}

pub const TREE_REFRESH: &str = "file-tree-refresh";

fn pick_folder(start: Option<&str>) -> Option<String> {
    let mut dialog = rfd::FileDialog::new().set_title(Texts::get(Key::LinkFolderButton));
    if let Some(path) = start.filter(|p| Path::new(p).is_dir()) {
        dialog = dialog.set_directory(path);
    }
    dialog.pick_folder().map(|path| path.display().to_string())
}

pub const ROW_MENU: &str = "row-menu";

pub const ROW_MENU_LINK: &str = "link";

fn copy_path_menu(row: &egui::Response, root: Option<&Path>, path: Option<&Path>) -> Option<String> {
    let text = crate::clipboard::display_path(root, path);
    let enabled = crate::clipboard::copyable(path);
    let chosen = egui::Popup::context_menu(row)
        .show(|ui: &mut Ui| {
            let item =
                ui.add_enabled(enabled, egui::Button::new(egui::RichText::new(crate::clipboard::COPY_PATH).weak()));
            item.clicked().then_some(())
        })
        .and_then(|response| response.inner);
    chosen.map(|()| text)
}

#[derive(Default)]
struct FileRowActions {
    copy: Option<String>,
    preview: Option<PathBuf>,
}

impl FileRowActions {
    fn interact(&mut self, ui: &mut Ui, id: egui::Id, root: &Path, path: &Path) {
        ui.set_min_width(ui.available_width().max(ui.min_rect().width()));
        let row = ui.interact(ui.min_rect(), id, egui::Sense::click());
        if row.double_clicked_by(egui::PointerButton::Primary) {
            self.preview = Some(path.to_owned());
        }
        if let Some(text) = copy_path_menu(&row, Some(root), Some(path)) {
            self.copy = Some(text);
        }
    }
}

fn compact_tree(ui: &mut Ui) {
    ui.visuals_mut().collapsing_header_frame = false;
    ui.spacing_mut().icon_width = 11.0;
    ui.spacing_mut().indent = 14.0;
    ui.spacing_mut().button_padding.y = 1.0;
    ui.spacing_mut().item_spacing.y = 2.0;
}

pub(crate) fn compact_chevron(ui: &mut Ui, openness: f32, response: &egui::Response) {
    let rotation = egui::emath::Rot2::from_angle(openness * std::f32::consts::FRAC_PI_2);
    let center = response.rect.center();
    let points =
        [egui::vec2(-2.0, -3.0), egui::vec2(1.0, 0.0), egui::vec2(-2.0, 3.0)].map(|point| center + rotation * point);
    ui.painter().line(points.to_vec(), egui::Stroke::new(1.2, palette::TEXT));
}

fn tree(
    ui: &mut Ui,
    workspace: &mut Workspace,
    dir: &Path,
    depth: usize,
    status: &FileStatus,
    root: &Path,
    actions: &mut FileRowActions,
) {
    let listing = workspace.tree_at(dir);
    for path in &listing.dirs {
        let name = path.file_name().map(|n| n.to_string_lossy().into_owned()).unwrap_or_default();
        egui::CollapsingHeader::new(truncate_head(&name, KEEP_TAIL))
            .icon(compact_chevron)
            .id_salt(path.display().to_string())
            .show(ui, |ui| {
                if depth >= MAX_DEPTH {
                    ui.label(dim("…"));
                } else {
                    tree(ui, workspace, path, depth + 1, status, root, actions);
                }
            });
    }
    for path in &listing.files {
        file_row(ui, path, status.get(path), root, actions);
    }
    if listing.truncated {
        ui.label(dim(Texts::fmt(Key::FolderListingLimit, &[&MAX_ENTRIES_PER_DIR])));
    }
    if listing.files.is_empty() && listing.dirs.is_empty() {
        ui.label(dim(Texts::get(Key::EmptyFolder)));
    }
}

fn file_row(ui: &mut Ui, path: &Path, change: Option<ChangeKind>, root: &Path, actions: &mut FileRowActions) {
    let name = path.file_name().map(|n| n.to_string_lossy().into_owned()).unwrap_or_default();
    let colour = change.map_or(palette::DIM, ink_for);
    ui.scope_builder(egui::UiBuilder::new().sense(egui::Sense::hover()), |ui| {
        ui.horizontal(|ui| {
            ui.add(
                egui::Label::new(egui::RichText::new(truncate_head(&name, KEEP_TAIL)).color(colour)).selectable(false),
            )
            .on_hover_text(path.display().to_string());
        });
        actions.interact(ui, egui::Id::unique(("file-row", path)), root, path);
    });
}

// Reserve the bottom list before laying out the file tree.
fn changes_band(
    ui: &mut Ui,
    changes: &Changes,
    chosen: Option<&str>,
    dividers: &mut layout::Dividers,
    actions: &mut FileRowActions,
) {
    let column = ui.available_height();
    let stored = if dividers.files > 0 { dividers.files as f32 } else { layout::CHANGES_HEIGHT };
    let header = ui.text_style_height(&egui::TextStyle::Heading) + ui.spacing().item_spacing.y;
    let max = (column - 100.0).max(0.0);
    let floor = (layout::CHANGES_MIN + header).min(max);
    let band = stored.clamp(floor, max);
    Panel::bottom("filetree-changes").exact_size(band).frame(egui::Frame::NONE).show_separator_line(false).show(
        ui,
        |ui| {
            let delta = horizontal_grip(ui, "files-split-handle").drag_delta().y;
            if delta != 0.0 {
                dividers.files = (band - delta).clamp(floor, max).round() as i32;
                ui.request_repaint();
            }
            changes_body(ui, changes, chosen, actions);
        },
    );
}

fn changes_body(ui: &mut Ui, changes: &Changes, chosen: Option<&str>, actions: &mut FileRowActions) {
    ui.strong(if chosen.is_none() {
        " ".to_string()
    } else if changes.unavailable {
        Texts::get(Key::FileTreeGitUnavailable).to_owned()
    } else if changes.meta.is_none() {
        Texts::get(Key::FileTreeChangesNotGit).to_owned()
    } else if changes.paths.is_empty() {
        Texts::get(Key::FileTreeChangesClean).to_owned()
    } else {
        Texts::fmt(Key::FileTreeChangesHeader, &[&changes.paths.len()])
    });
    let Some(root) = chosen.map(Path::new) else { return };
    ScrollArea::both().min_scrolled_height(0.0).auto_shrink([false, false]).show(ui, |ui| {
        if changes.unavailable || changes.meta.is_none() {
            return;
        }
        for file in &changes.paths {
            change_row(ui, file, root, actions);
        }
    });
}

pub(crate) fn file_tree(
    ui: &mut Ui,
    workspace: &mut Workspace,
    changes: &Changes,
    dividers: &mut layout::Dividers,
    width: &mut f32,
    visible: f32,
    max: f32,
) -> (bool, Option<crate::diff_view::Request>) {
    let chosen = workspace.cwd().map(str::to_owned);
    let mut refresh = false;
    let mut actions = FileRowActions::default();
    side_panel(ui, Panel::right("filetree"), "filetree", width, visible, max, |ui| {
        changes_band(ui, changes, chosen.as_deref(), dividers, &mut actions);
        refresh = file_tree_controls(ui, workspace, changes.meta(), changes.paths(), &mut actions);
    });
    if let Some(text) = actions.copy {
        let _ = crate::clipboard::copy(&text);
    }

    let preview = actions.preview.zip(chosen).and_then(|(path, root)| {
        let relative = relative_to(&root, &path)?;
        let change = changes.paths.iter().find(|file| file.path == relative);
        Some(crate::diff_view::Request {
            root,
            relative,
            in_repo: changes.meta.is_some() || changes.unavailable,
            old_path: change.and_then(|file| file.old_path.clone()),
        })
    });
    (refresh, preview)
}

fn change_row(ui: &mut Ui, file: &ChangedFile, root: &Path, actions: &mut FileRowActions) {
    let ink = ink_for(file.change);
    let letter = match file.change {
        ChangeKind::Modified => "M",
        ChangeKind::Untracked => "?",
        ChangeKind::Added | ChangeKind::Copied => "A",
        ChangeKind::Deleted | ChangeKind::Removed => "D",
        ChangeKind::Renamed => "R",
        ChangeKind::Unmerged | ChangeKind::Other => "~",
    };
    let body_ink = if file.change.exists_on_disk() { palette::TEXT } else { palette::DIM };
    ui.scope_builder(egui::UiBuilder::new().sense(egui::Sense::hover()), |ui| {
        ui.horizontal(|ui| {
            ui.add_sized(
                [16.0, 0.0],
                egui::Label::new(egui::RichText::new(letter).monospace().color(ink)).selectable(false),
            )
            .on_hover_text(file.change.word());
            ui.add(
                egui::Label::new(egui::RichText::new(truncate_head(&file.name(), KEEP_TAIL)).color(body_ink).strong())
                    .selectable(false),
            )
            .on_hover_text(&file.path);
            if let Some(old) = &file.old_path {
                let old =
                    Path::new(old).file_name().map(|n| n.to_string_lossy().into_owned()).unwrap_or_else(|| old.clone());
                ui.label(dim(truncate_head(&format!("← {old}"), KEEP_TAIL)));
            }
            if let (Some(a), Some(d)) = (file.additions, file.deletions) {
                ui.with_layout(egui::Layout::right_to_left(egui::Align::Center), |ui| {
                    if d > 0 {
                        ui.label(egui::RichText::new(format!("−{d}")).color(palette::DIFF_REMOVED).size(11.0));
                    }
                    if a > 0 {
                        ui.label(egui::RichText::new(format!("+{a}")).color(palette::DIFF_ADDED).size(11.0));
                    }
                });
            }
        });
        actions.interact(ui, egui::Id::unique(("change-row", &file.path)), root, &root.join(&file.path));
    });
}

fn branch_line(ui: &mut Ui, meta: &GitMeta) {
    match (&meta.branch, &meta.commit_hash) {
        (Some(branch), Some(hash)) => {
            ui.label(format!("{branch}@{}", short(hash)));
        }
        (Some(branch), None) => {
            ui.label(format!("{branch} (no commits yet)"));
        }
        (None, Some(hash)) => {
            ui.label(Texts::fmt(Key::GitDetachedHead, &[&short(hash)]));
        }
        (None, None) => {
            ui.label(dim(Texts::get(Key::NoGitBranch)));
        }
    }
    if let Some(url) = &meta.repository_url {
        ui.label(dim(truncate_head(url, KEEP_TAIL))).on_hover_text(url.clone());
    }
}

fn ink_for(change: ChangeKind) -> Color32 {
    match change {
        ChangeKind::Added | ChangeKind::Modified | ChangeKind::Renamed | ChangeKind::Copied => palette::GIT_ADDED,
        ChangeKind::Deleted | ChangeKind::Removed => palette::GIT_DELETED,
        ChangeKind::Untracked => palette::GIT_UNTRACKED,
        ChangeKind::Unmerged | ChangeKind::Other => palette::DIM,
    }
}

fn relative_to(root: &str, path: &Path) -> Option<String> {
    path.strip_prefix(root).ok().and_then(Path::to_str).map(|rel| rel.replace(std::path::MAIN_SEPARATOR, "/"))
}

struct FileStatus {
    root: Option<String>,
    statuses: HashMap<String, ChangeKind>,
}

impl FileStatus {
    fn build(cwd: Option<&str>, files: &[ChangedFile]) -> Self {
        let mut statuses = HashMap::with_capacity(files.len());
        for file in files {
            statuses.insert(file.path.clone(), file.change);
        }
        Self { root: cwd.filter(|_| !statuses.is_empty()).map(str::to_owned), statuses }
    }

    fn get(&self, path: &Path) -> Option<ChangeKind> {
        let rel = relative_to(self.root.as_deref()?, path)?;
        self.statuses.get(&rel).copied()
    }
}

pub const PANEL_TOGGLES: &str = "panel-toggles";

pub const TOGGLE_SIZE: f32 = 28.0;

pub const TOGGLE_WIDTH: f32 = 34.0;

pub fn toggle_rect(band: egui::Rect, right_side: bool) -> egui::Rect {
    let height = band.height().min(TOGGLE_SIZE);
    let x = if right_side { band.max.x - TOGGLE_WIDTH } else { band.min.x };
    let min = egui::pos2(x, band.min.y);
    egui::Rect::from_min_size(min, egui::vec2(TOGGLE_WIDTH, height))
}

pub const TOGGLE_ICON: egui::Vec2 = egui::vec2(20.0, 18.0);

pub fn toggle_rail_fraction(right_side: bool) -> f32 {
    if right_side {
        0.66
    } else {
        0.34
    }
}

pub fn toggle_icon_rect(band: egui::Rect) -> egui::Rect {
    egui::Rect::from_center_size(band.center(), TOGGLE_ICON)
}

pub struct Toggle {
    id: egui::Id,
    right_side: bool,
}

impl Toggle {
    pub fn new(id: egui::Id, right_side: bool) -> Self {
        Self { id, right_side }
    }
}

impl egui::Widget for Toggle {
    fn ui(self, ui: &mut Ui) -> egui::Response {
        let right_side = self.right_side;
        let response = ui
            .scope_builder(egui::UiBuilder::new().scope_id(self.id).sense(egui::Sense::click()), |ui| {
                ui.add(
                    egui::Button::new("").min_size(egui::vec2(TOGGLE_WIDTH, TOGGLE_SIZE)).sense(egui::Sense::hover()),
                );
            })
            .response;
        paint_toggle_icon(ui, toggle_icon_rect(response.rect), right_side);
        response.on_hover_text(if right_side {
            Texts::get(Key::ToggleFileTree)
        } else {
            Texts::get(Key::ToggleSidebar)
        })
    }
}

fn paint_toggle_icon(ui: &Ui, icon: egui::Rect, right_side: bool) {
    let state = if ui.rect_contains_pointer(icon) {
        egui::widget_style::WidgetState::Hovered
    } else {
        egui::widget_style::WidgetState::Inactive
    };
    let colour = ui.style().visuals.widgets.state(state).fg_stroke.color;
    let line = egui::Stroke::new(1.5, colour);
    let painter = ui.painter();
    let min = icon.min + egui::vec2(1.0, 1.0);
    let box_rect = egui::Rect::from_min_max(min, min + egui::vec2(icon.width() - 2.0, icon.height() - 2.0));
    painter.rect_stroke(box_rect, 3.0, line, egui::StrokeKind::Inside);
    let rail_x = box_rect.min.x + (box_rect.width() * toggle_rail_fraction(right_side)).trunc();
    painter.line_segment([egui::pos2(rail_x, box_rect.min.y), egui::pos2(rail_x, box_rect.max.y)], line);
}

fn dim(text: impl Into<String>) -> egui::WidgetText {
    egui::RichText::new(text.into()).color(palette::DIM).into()
}

fn folder_name(path: &str) -> String {
    Path::new(path).file_name().map(|n| n.to_string_lossy().into_owned()).unwrap_or_else(|| path.to_string())
}

fn short(hash: &str) -> String {
    hash.chars().take(7).collect()
}

fn truncate_head(text: &str, keep_tail: usize) -> String {
    let count = text.chars().count();
    if count <= keep_tail {
        return text.to_string();
    }
    let skip = count - keep_tail;
    let tail: String = text.chars().skip(skip).collect();
    format!("…{tail}")
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn given_a_project_name_is_entered_when_enter_is_pressed_then_the_project_is_created() {
        let home = tempfile::tempdir().unwrap();
        let mut model = SidebarModel::new(baudet_projects::Catalog::open(home.path()).unwrap());
        model.start_name(NameAsk::NewProject, None);
        model.name_entry = "Fixture project".to_owned();
        let ctx = egui::Context::default();
        for pressed in [false, true] {
            let events = pressed
                .then_some(egui::Event::Key {
                    key: egui::Key::Enter,
                    physical_key: None,
                    pressed: true,
                    repeat: false,
                    modifiers: egui::Modifiers::default(),
                })
                .into_iter()
                .collect();
            ctx.run_ui(egui::RawInput { events, ..Default::default() }, |ui| {
                ask_and_confirm(ui, &mut model, &mut Vec::new());
            })
            .drop_without_applying_deltas();
        }
        assert!(model.catalog().list_projects().iter().any(|project| project.name == "Fixture project"));
    }

    fn name_of(path: &Path) -> String {
        path.file_name().map(|n| n.to_string_lossy().into_owned()).unwrap_or_default()
    }

    #[test]
    fn the_git_colours_are_the_values_of_the_originator() {
        assert_eq!(palette::GIT_ADDED, Color32::from_rgb(46, 160, 67));
        assert_eq!(palette::GIT_DELETED, Color32::from_rgb(210, 70, 70));
        assert_eq!(palette::GIT_UNTRACKED, Color32::from_rgb(130, 170, 220));
    }

    #[test]
    fn git_states_read_as_the_colour_table() {
        assert_eq!(ink_for(ChangeKind::Added), palette::GIT_ADDED);
        assert_eq!(ink_for(ChangeKind::Modified), palette::GIT_ADDED);
        assert_eq!(ink_for(ChangeKind::Renamed), palette::GIT_ADDED);
        assert_eq!(ink_for(ChangeKind::Copied), palette::GIT_ADDED);
        assert_eq!(ink_for(ChangeKind::Deleted), palette::GIT_DELETED);
        assert_eq!(ink_for(ChangeKind::Removed), palette::GIT_DELETED);
        assert_eq!(ink_for(ChangeKind::Untracked), palette::GIT_UNTRACKED);
        assert_eq!(ink_for(ChangeKind::Unmerged), palette::DIM);
        assert_eq!(ink_for(ChangeKind::Other), palette::DIM);
    }

    #[test]
    fn a_path_gets_its_relative_name_or_none() {
        assert_eq!(relative_to("/repo", Path::new("/repo/src/app.rs")).as_deref(), Some("src/app.rs"));
        assert_eq!(relative_to("/repo", Path::new("/repo")).as_deref(), Some(""));
        assert_eq!(relative_to("/repo", Path::new("/other/src/app.rs")), None);
    }

    #[test]
    fn the_status_index_looks_up_by_git_name() {
        let files = vec![ChangedFile {
            path: "src/app.rs".to_string(),
            additions: None,
            deletions: None,
            change: ChangeKind::Modified,
            old_path: None,
        }];
        let status = FileStatus::build(Some("/repo"), &files);
        assert_eq!(status.get(Path::new("/repo/src/app.rs")), Some(ChangeKind::Modified));
        assert_eq!(status.get(Path::new("/repo/src/other.rs")), None);
        assert_eq!(status.get(Path::new("/elsewhere/src/app.rs")), None);
    }

    #[test]
    fn a_name_that_fits_is_left_alone() {
        assert_eq!(truncate_head("main.rs", KEEP_TAIL), "main.rs");
    }

    #[test]
    fn a_long_path_keeps_its_tail_and_says_so() {
        assert_eq!(truncate_head("crates/baudet-ui/src/app.rs", KEEP_TAIL), "…s/baudet-ui/src/app.rs");
        assert_eq!(truncate_head("crates/baudet-core/src/context.rs", 12), "…c/context.rs");
    }

    #[test]
    fn the_cut_counts_characters_not_bytes() {
        assert_eq!(truncate_head("naam_with_éééën_to_a_long_path.rs", 8), "…_path.rs");
    }

    #[test]
    fn a_folder_without_a_path_has_nothing_to_show() {
        let mut workspace = Workspace::default();
        assert_eq!(workspace.cwd(), None);
        let missing = workspace.tree_at(Path::new("/no/such/folder/at/all"));
        assert!(missing.dirs.is_empty() && missing.files.is_empty(), "nothing chosen means nothing listed");
        assert!(!missing.truncated, "an unreadable level does not claim to have been cut");
        let changes = Changes::default();
        assert!(changes.meta().is_none());
        assert!(!changes.unavailable);
    }

    #[test]
    fn moving_to_an_absent_folder_leaves_no_stale_listing() {
        let mut workspace = Workspace::default();
        let dir = tempfile::TempDir::new().unwrap();
        std::fs::write(dir.path().join("source.rs"), "x\n").unwrap();
        workspace.open(&dir.path().to_string_lossy());
        let here = workspace.tree_at(dir.path());
        assert_eq!(here.files.len(), 1, "the real folder lists the file written into it");
        assert_eq!(here.dirs.len(), 0);

        let gone = dir.path().join("removed");
        workspace.open(&gone.to_string_lossy());
        assert_eq!(workspace.cwd(), Some(gone.to_string_lossy().as_ref()));
        let there = workspace.tree_at(gone.as_path());
        assert!(there.files.is_empty() && there.dirs.is_empty(), "a folder that does not exist has no tree");
    }

    #[test]
    fn build_output_and_dotfiles_are_not_offerings_to_the_tree() {
        let dir = tempfile::TempDir::new().unwrap();
        std::fs::create_dir_all(dir.path().join("target")).unwrap();
        std::fs::create_dir_all(dir.path().join("src")).unwrap();
        std::fs::create_dir_all(dir.path().join(".git")).unwrap();
        std::fs::write(dir.path().join("target").join("artifact"), "x").unwrap();
        std::fs::write(dir.path().join("main.rs"), "x\n").unwrap();
        std::fs::write(dir.path().join(".hidden"), "x").unwrap();
        let mut workspace = Workspace::default();
        let listing = workspace.tree_at(dir.path());
        let folders: Vec<String> = listing.dirs.iter().map(|p| name_of(p.as_path())).collect();
        let files: Vec<String> = listing.files.iter().map(|p| name_of(p.as_path())).collect();
        assert_eq!(folders, vec!["src".to_string()], "source folders show, build output does not");
        assert_eq!(files, vec!["main.rs".to_string()], "the files of the level show, dot files do not");
    }

    #[test]
    fn a_selection_without_a_folder_darkens_the_tree_with_its_reason() {
        let mut workspace = Workspace::default();
        workspace.show_message(NO_FOLDER);
        assert_eq!(workspace.cwd(), None, "a notice leaves the folder of an earlier project standing");
        assert_eq!(workspace.message(), Some(NO_FOLDER), "the tree says there is no folder");
    }

    #[test]
    fn a_selection_replaces_the_manually_chosen_folder() {
        let dir = tempfile::TempDir::new().unwrap();
        let mut workspace = Workspace::default();
        workspace.open(&dir.path().to_string_lossy());
        workspace.show_message(NO_FOLDER);
        assert_eq!(workspace.cwd(), None, "the project without a folder replaces the browsed folder");
        assert_eq!(workspace.message(), Some(NO_FOLDER));
        workspace.open(&dir.path().to_string_lossy());
        assert_eq!(workspace.cwd(), Some(dir.path().to_string_lossy().as_ref()), "the new link shows");
        assert_eq!(workspace.message(), None, "with a folder there is nothing left to say");
    }

    #[test]
    fn the_last_selection_decides_the_reason() {
        let mut workspace = Workspace::default();
        workspace.show_message(NO_READ);
        assert_eq!(workspace.message(), Some(NO_READ), "no read access is a reason of its own");
        workspace.show_message(NO_FOLDER);
        assert_eq!(workspace.message(), Some(NO_FOLDER), "the youngest selection is what stands");
    }

    #[test]
    fn an_opened_folder_keeps_no_reason_left() {
        let dir = tempfile::TempDir::new().unwrap();
        let mut workspace = Workspace::default();
        workspace.show_message(NO_FOLDER);
        workspace.open(&dir.path().to_string_lossy());
        assert_eq!(workspace.message(), None, "whoever chooses a folder needs no explanation");
        assert_eq!(workspace.cwd(), Some(dir.path().to_string_lossy().as_ref()));
    }

    #[test]
    fn the_letter_under_the_tree_uses_the_words_from_key_kt() {
        assert_eq!(PERMISSIONS_TITLE, "Folder permissions");
        assert_eq!(FOLDER_LABEL, "folder:");
        assert_eq!(FOLDER_NONE, "no folder linked");
        assert_eq!(UNASSIGNED, "Unassigned");
        assert_eq!(Texts::get(Key::InboxNode), UNASSIGNED);
    }

    static HOME_LOCK: std::sync::Mutex<()> = std::sync::Mutex::new(());

    fn private_data_home() -> (std::sync::MutexGuard<'static, ()>, tempfile::TempDir) {
        let guard = HOME_LOCK.lock().unwrap_or_else(|poisoned| poisoned.into_inner());
        let dir = tempfile::TempDir::new().expect("scratch dir for BAUDET_HOME");
        std::env::set_var("BAUDET_HOME", dir.path());
        (guard, dir)
    }

    #[test]
    fn without_a_selection_there_is_no_folder_and_the_boxes_are_off() {
        let (_guard, _home) = private_data_home();
        let model = SidebarModel::open_default();
        assert!(model.selected_project().is_none(), "a fresh model claims a selection");
        assert!(model.permission_state().is_none(), "without a selection the source draws no rights box");
    }

    #[test]
    fn a_folder_gives_the_boxes_and_their_disk_line() {
        let (_guard, _home) = private_data_home();
        let dir = std::env::temp_dir();
        let path = dir.to_str().expect("temp dir is valid UTF-8");
        let mut model = SidebarModel::open_default();
        let project = model.add_project("words").expect("project created");
        model.select_project(Some(&project.id));
        model.link_folder(&project.id, Some(path)).expect("folder linked");
        let state = model.permission_state().expect("with a selection the source draws the box");
        assert_eq!(state.folder.as_deref(), Some(path));
        assert!(state.checkbox_enabled, "with a folder the boxes are not off");
        assert!(state.disk_capability.is_some(), "with a folder the disk line belongs there");
    }

    #[test]
    fn hidden_pieces_may_come_along_to_the_checkbox() {
        let dir = tempfile::TempDir::new().unwrap();
        std::fs::create_dir_all(dir.path().join(".github")).unwrap();
        std::fs::create_dir_all(dir.path().join("target")).unwrap();
        std::fs::write(dir.path().join(".env"), "x").unwrap();
        std::fs::write(dir.path().join("main.rs"), "x\n").unwrap();
        let mut workspace = Workspace::default();
        assert!(!workspace.show_hidden(), "the originator starts without a tick (`JCheckBox` on)");
        let closed = workspace.tree_at(dir.path());
        assert_eq!(closed.files.iter().map(|p| name_of(p)).collect::<Vec<_>>(), vec!["main.rs".to_string()]);
        workspace.set_show_hidden(true);
        let open = workspace.tree_at(dir.path());
        assert_eq!(
            open.files.iter().map(|p| name_of(p)).collect::<Vec<_>>(),
            vec![".env".to_string(), "main.rs".to_string()]
        );
        assert_eq!(
            open.dirs.iter().map(|p| name_of(p)).collect::<Vec<_>>(),
            vec![".github".to_string()],
            "`target` is not a hidden name but build output"
        );
    }
    #[test]
    fn folders_are_listed_before_files() {
        let dir = tempfile::TempDir::new().unwrap();
        std::fs::write(dir.path().join("aaa.txt"), "x\n").unwrap();
        std::fs::create_dir_all(dir.path().join("zzz")).unwrap();
        let mut workspace = Workspace::default();
        let listing = workspace.tree_at(dir.path());
        assert_eq!(listing.dirs.iter().map(|p| name_of(p.as_path())).collect::<Vec<_>>(), vec!["zzz".to_string()]);
        assert_eq!(listing.files.iter().map(|p| name_of(p.as_path())).collect::<Vec<_>>(), vec!["aaa.txt".to_string()]);
        let paint_order: Vec<String> =
            listing.dirs.iter().chain(listing.files.iter()).map(|p| name_of(p.as_path())).collect();
        assert_eq!(paint_order, vec!["zzz".to_string(), "aaa.txt".to_string()], "directories lead");
    }
}
