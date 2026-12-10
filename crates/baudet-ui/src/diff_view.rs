use crate::palette::{self, DiffLine};
use baudet_core::context::{probe_patch, FilePatch};
use baudet_i18n::{Key, Texts};
use baudet_projects::{FolderPermission, Project};
use baudet_tool::{
    diff::DiffLineKind,
    edit_file::{TextFileSaveError, TextFileSnapshot},
};
use eframe::egui::{self, text::LayoutJob, Color32, FontId, Id, Label, ScrollArea, TextFormat, Window};
use std::path::Path;
use std::sync::{mpsc, Arc};

const MAX_FILE_BYTES: u64 = 1_000_000;
const MAX_FILE_CHARS: usize = 60_000;

#[derive(Clone)]
pub(crate) struct Request {
    pub root: String,
    pub relative: String,
    pub in_repo: bool,
    pub old_path: Option<String>,
}

struct Document {
    patch: Arc<LayoutJob>,
    file: Option<String>,
    file_first: bool,
    editable: Option<Arc<TextFileSnapshot>>,
}

enum State {
    Loading(mpsc::Receiver<Document>),
    Loaded(Document),
}

struct Editor {
    draft: String,
    error: Option<String>,
    saving: Option<mpsc::Receiver<Result<Document, TextFileSaveError>>>,
}

pub(crate) struct DiffView {
    request: Request,
    project_id: Option<String>,
    state: State,
    shows_file: bool,
    editor: Option<Editor>,
    confirming_close: bool,
}

impl DiffView {
    // Keep Git and file reads off the paint thread.
    pub fn open(ctx: &egui::Context, request: Request, project_id: Option<String>) -> Self {
        let (tx, rx) = mpsc::channel();
        let ctx = ctx.clone();
        let request_to_load = request.clone();
        std::thread::spawn(move || {
            let _ = tx.send(load(request_to_load));
            ctx.request_repaint();
        });
        Self {
            request,
            project_id,
            state: State::Loading(rx),
            shows_file: false,
            editor: None,
            confirming_close: false,
        }
    }

    fn can_write(&self, project: Option<&Project>) -> bool {
        project.is_some_and(|project| {
            self.project_id.as_deref() == Some(project.id.as_str())
                && project.folder_path.as_deref().map(str::trim) == Some(self.request.root.as_str())
                && project.is_granted(FolderPermission::Read)
                && project.is_granted(FolderPermission::Write)
        })
    }

    fn dirty(&self) -> bool {
        match (&self.state, &self.editor) {
            (State::Loaded(document), Some(editor)) => document.file.as_deref() != Some(editor.draft.as_str()),
            _ => false,
        }
    }

    fn request_close(&mut self) -> bool {
        if self.editor.as_ref().is_some_and(|editor| editor.saving.is_some()) {
            return false;
        }
        if self.dirty() {
            self.confirming_close = true;
            return false;
        }
        true
    }

    fn start_save(&mut self, ctx: &egui::Context, project: Option<&Project>) {
        if !self.can_write(project) || !self.dirty() {
            return;
        }
        let State::Loaded(document) = &self.state else { return };
        let Some(snapshot) = document.editable.clone() else { return };
        let Some(editor) = self.editor.as_mut().filter(|editor| editor.saving.is_none()) else { return };
        let (tx, rx) = mpsc::channel();
        editor.saving = Some(rx);
        editor.error = None;
        let draft = editor.draft.clone();
        let request = self.request.clone();
        let ctx = ctx.clone();
        std::thread::spawn(move || {
            let result = snapshot.save(&draft).map(|()| load(request));
            let _ = tx.send(result);
            ctx.request_repaint();
        });
    }

    fn poll_save(&mut self) -> bool {
        let Some(editor) = &mut self.editor else { return false };
        let Some(receiver) = &editor.saving else { return false };
        let result = match receiver.try_recv() {
            Ok(result) => result,
            Err(mpsc::TryRecvError::Empty) => return false,
            Err(mpsc::TryRecvError::Disconnected) => Err(std::io::Error::other("file save worker stopped").into()),
        };
        editor.saving = None;
        match result {
            Ok(document) => {
                self.shows_file = document.file.is_some();
                self.state = State::Loaded(document);
                self.editor = None;
                true
            }
            Err(TextFileSaveError::Changed) => {
                editor.error = Some(Texts::get(Key::FileEditConflict).to_owned());
                false
            }
            Err(error) => {
                editor.error = Some(Texts::fmt(Key::FileEditFailed, &[&error.to_string()]));
                false
            }
        }
    }

    pub fn show(
        &mut self,
        ctx: &egui::Context,
        saved_size: Option<[f32; 2]>,
        project: Option<&Project>,
    ) -> (bool, Option<[f32; 2]>, bool) {
        let saved = self.poll_save();
        if let State::Loading(rx) = &self.state {
            let document = match rx.try_recv() {
                Ok(document) => Some(document),
                Err(mpsc::TryRecvError::Empty) => None,
                Err(mpsc::TryRecvError::Disconnected) => {
                    Some(document(Texts::get(Key::DiffUnavailable), None, false, false))
                }
            };
            if let Some(document) = document {
                self.shows_file = document.file_first;
                self.state = State::Loaded(document);
            }
        }

        if ctx.input_mut(|input| input.consume_key(egui::Modifiers::NONE, egui::Key::Escape)) {
            if self.confirming_close {
                self.confirming_close = false;
            } else if self.request_close() {
                return (false, None, saved);
            }
        }
        let can_write = self.can_write(project);
        let editor_id = Id::unique(("file-editor", &self.request.relative));
        let dirty = self.dirty();
        let mut save_clicked = false;
        let mut discard_clicked = false;
        let title = if self.shows_file { Key::FileTitle } else { Key::DiffTitle };
        let title = Texts::fmt(title, &[&self.request.relative]);
        let mut open = true;
        let saved_size = saved_size.filter(|size| size.iter().all(|n| n.is_finite() && *n > 0.0));
        let window = Window::new(title)
            .id(Id::unique("diff-view"))
            .open(&mut open)
            .order(egui::Order::Foreground)
            .collapsible(false)
            .default_size(saved_size.unwrap_or([720.0, 460.0]))
            .min_size([260.0, 150.0])
            .show(ctx, |ui| {
                let layer = ui.layer_id();
                ctx.memory_mut(|mem| mem.set_modal_layer(layer));
                if self.confirming_close {
                    ui.label(Texts::get(Key::FileEditUnsaved));
                    ui.horizontal_wrapped(|ui| {
                        ui.spacing_mut().item_spacing = palette::ACTION_SPACING;
                        if ui.button(Texts::get(Key::FileEditKeep)).clicked() {
                            self.confirming_close = false;
                        }
                        discard_clicked = ui.button(Texts::get(Key::FileEditDiscard)).clicked();
                    });
                    return;
                }
                match &self.state {
                    State::Loading(_) => {
                        ui.set_min_size(ui.available_size());
                        ui.spinner().on_hover_text(Texts::get(Key::DiffLoading));
                        ui.label(Texts::get(Key::DiffLoading));
                    }
                    State::Loaded(document) => {
                        let editing = self.editor.is_some();
                        let saving = self.editor.as_ref().is_some_and(|editor| editor.saving.is_some());
                        let mut cancel = false;
                        if document.file.is_some() {
                            ui.horizontal_wrapped(|ui| {
                                ui.spacing_mut().item_spacing = palette::ACTION_SPACING;
                                let key = if self.shows_file { Key::DiffShowPatch } else { Key::DiffShowFile };
                                if ui.add_enabled(!editing, egui::Button::new(Texts::get(key))).clicked() {
                                    self.shows_file = !self.shows_file;
                                    ctx.request_repaint();
                                }
                                if self.shows_file {
                                    if ui
                                        .add_enabled(
                                            !editing && document.editable.is_some() && can_write,
                                            egui::Button::new(Texts::get(Key::FileEditButton)),
                                        )
                                        .clicked()
                                    {
                                        self.editor = document.file.clone().map(|draft| Editor {
                                            draft,
                                            error: None,
                                            saving: None,
                                        });
                                    }
                                    save_clicked = ui
                                        .add_enabled(
                                            can_write && dirty && !saving,
                                            egui::Button::new(Texts::get(Key::SaveButton)),
                                        )
                                        .clicked();
                                    if editing {
                                        cancel = ui
                                            .add_enabled(!saving, egui::Button::new(Texts::get(Key::FileEditCancel)))
                                            .clicked();
                                    }
                                    if saving {
                                        ui.label(Texts::get(Key::FileEditSaving));
                                    }
                                }
                            });
                        }
                        if cancel {
                            self.editor = None;
                        }
                        if let Some(editor) = &mut self.editor {
                            if let Some(error) = &editor.error {
                                ui.label(error);
                            }
                            ScrollArea::both().id_salt("file-editor-scroll").auto_shrink(false).show(ui, |ui| {
                                let width = ui.available_width();
                                let field = ui.add_enabled(
                                    !saving,
                                    egui::TextEdit::multiline(&mut editor.draft)
                                        .id(editor_id)
                                        .font(egui::TextStyle::Monospace)
                                        .desired_width(width)
                                        .desired_rows(10)
                                        .code_editor(),
                                );
                                if !editing {
                                    field.request_focus();
                                    ctx.request_repaint();
                                }
                            });
                            return;
                        }
                        let content = match (self.shows_file, document.file.as_deref()) {
                            (true, Some(file)) => egui::WidgetText::from(egui::RichText::new(file).monospace()),
                            _ => egui::WidgetText::from(Arc::clone(&document.patch)),
                        };
                        ScrollArea::both()
                            .id_salt(("diff-content", &self.request.relative, self.shows_file))
                            .auto_shrink(false)
                            .show(ui, |ui| ui.add(Label::new(content).selectable(true).extend()));
                    }
                }
            });
        let size = window.map(|window| {
            let size = window.response.rect.size();
            [size.x, size.y]
        });
        if save_clicked {
            self.start_save(ctx, project);
        }
        let open = !discard_clicked && (open || !self.request_close());
        (open, size, saved)
    }
}

fn load(request: Request) -> Document {
    let (mut file, truncated, editable) = read_text(Path::new(&request.root), &request.relative)
        .map(|(text, truncated, snapshot)| (Some(text), truncated, snapshot))
        .unwrap_or_default();
    let (patch, file_first, append_plain) = if !request.in_repo {
        (Texts::get(Key::DiffNoGit).to_owned(), true, false)
    } else {
        match probe_patch(&request.root, &request.relative, request.old_path.as_deref()) {
            Some(FilePatch::Diff(patch)) => (patch, false, false),
            Some(FilePatch::Untracked) => {
                let intro = Texts::fmt(Key::DiffUntracked, &[&request.relative]);
                (new_file_patch(intro, &request.relative, file.as_deref(), truncated), false, false)
            }
            Some(FilePatch::Unchanged) => (Texts::fmt(Key::DiffNoChanges, &[&request.relative]), false, true),
            None => (Texts::get(Key::DiffUnavailable).to_owned(), false, false),
        }
    };
    if truncated {
        if let Some(text) = &mut file {
            text.push_str("\n\n");
            text.push_str(Texts::get(Key::DiffContentTruncated));
        }
    }
    let mut document = document(&patch, file, file_first, append_plain);
    document.editable = editable;
    document
}

fn new_file_patch(mut patch: String, relative: &str, text: Option<&str>, truncated: bool) -> String {
    let Some(text) = text else { return patch };
    patch.push_str("\n\n--- /dev/null\n+++ b/");
    patch.push_str(relative);
    patch.push('\n');
    for line in text.lines() {
        patch.push('+');
        patch.push_str(line);
        patch.push('\n');
    }
    if truncated {
        patch.push('\n');
        patch.push_str(Texts::get(Key::DiffContentTruncated));
    }
    patch
}

fn read_text(root: &Path, relative: &str) -> Option<(String, bool, Option<Arc<TextFileSnapshot>>)> {
    let snapshot = TextFileSnapshot::open(root, relative, MAX_FILE_BYTES)?;
    if let Some((end, _)) = snapshot.text().char_indices().nth(MAX_FILE_CHARS) {
        return Some((snapshot.text()[..end].to_owned(), true, None));
    }
    Some((snapshot.text().to_owned(), false, Some(Arc::new(snapshot))))
}

fn document(patch: &str, file: Option<String>, file_first: bool, append_plain: bool) -> Document {
    let mut job = LayoutJob::default();
    let format = |color| TextFormat { font_id: FontId::monospace(13.0), color, ..Default::default() };
    for line in patch.split_inclusive('\n') {
        job.append(line, 0.0, format(line_color(line)));
    }
    if append_plain {
        if let Some(file) = &file {
            job.append("\n\n", 0.0, format(palette::DIM));
            job.append(file, 0.0, format(palette::DIM));
        }
    }
    Document { patch: Arc::new(job), file_first: file_first && file.is_some(), file, editable: None }
}

fn line_color(line: &str) -> Color32 {
    let kind = match DiffLineKind::of(line) {
        DiffLineKind::Added => DiffLine::Added,
        DiffLineKind::Removed => DiffLine::Removed,
        DiffLineKind::FileHeader => DiffLine::Header,
        DiffLineKind::HunkHeader => DiffLine::Hunk,
        DiffLineKind::Context => DiffLine::Context,
        DiffLineKind::Meta => return palette::DIM,
    };
    palette::diff_ink(kind)
}

#[cfg(test)]
mod tests {
    use super::*;

    struct FileViewer {
        ctx: egui::Context,
        view: DiffView,
        project: Project,
    }

    impl FileViewer {
        fn new(path: &Path) -> Self {
            let root = path.parent().unwrap().to_string_lossy().into_owned();
            let request = Request {
                root: root.clone(),
                relative: path.file_name().unwrap().to_string_lossy().into_owned(),
                in_repo: false,
                old_path: None,
            };
            let mut project = Project::new("fixture".into(), "Fixture", 0);
            project.folder_path = Some(root);
            project.permissions =
                baudet_projects::Permissions::encode([FolderPermission::Read, FolderPermission::Write]);
            let view = DiffView {
                state: State::Loaded(load(request.clone())),
                request,
                project_id: Some(project.id.clone()),
                shows_file: true,
                editor: None,
                confirming_close: false,
            };
            Self { ctx: egui::Context::default(), view, project }
        }

        fn paint(&mut self, events: Vec<egui::Event>) -> (bool, Vec<egui::epaint::ClippedShape>) {
            let input = egui::RawInput {
                screen_rect: Some(egui::Rect::from_min_size(egui::Pos2::ZERO, egui::vec2(1200.0, 800.0))),
                events,
                ..Default::default()
            };
            let mut open = true;
            let out = self.ctx.run_ui(input, |ui| open = self.view.show(ui.ctx(), None, Some(&self.project)).0);
            let shapes = out.shapes.clone();
            out.drop_without_applying_deltas();
            (open, shapes)
        }

        fn click(&mut self, key: Key) {
            self.paint(Vec::new());
            let (_, shapes) = self.paint(Vec::new());
            let label = Texts::get(key);
            let pos = shapes
                .iter()
                .find_map(|shape| match &shape.shape {
                    egui::Shape::Text(text) if text.galley.text() == label => {
                        Some(text.visual_bounding_rect().center())
                    }
                    _ => None,
                })
                .unwrap_or_else(|| panic!("missing button {label}"));
            for pressed in [true, false] {
                self.paint(vec![
                    egui::Event::PointerMoved(pos),
                    egui::Event::PointerButton {
                        pos,
                        button: egui::PointerButton::Primary,
                        pressed,
                        modifiers: egui::Modifiers::NONE,
                    },
                ]);
            }
        }

        fn await_save(&mut self) {
            let deadline = std::time::Instant::now() + std::time::Duration::from_secs(5);
            while self.view.editor.as_ref().is_some_and(|editor| editor.saving.is_some()) {
                assert!(std::time::Instant::now() < deadline, "the save worker did not finish");
                self.paint(Vec::new());
                std::thread::yield_now();
            }
        }
    }

    #[test]
    fn given_a_file_is_shown_when_the_toolbar_is_drawn_then_edit_and_save_have_a_visible_gap() {
        let folder = tempfile::tempdir().unwrap();
        let file = folder.path().join("example.txt");
        std::fs::write(&file, "original").unwrap();
        for theme in [egui::Theme::Light, egui::Theme::Dark] {
            let mut viewer = FileViewer::new(&file);
            palette::install(&viewer.ctx);
            viewer.ctx.set_theme(theme);
            viewer.paint(Vec::new());
            let (_, shapes) = viewer.paint(Vec::new());
            let button = |key| {
                let center = shapes
                    .iter()
                    .find_map(|shape| match &shape.shape {
                        egui::Shape::Text(text) if text.galley.text() == Texts::get(key) => {
                            Some(text.visual_bounding_rect().center())
                        }
                        _ => None,
                    })
                    .unwrap();
                shapes
                    .iter()
                    .filter_map(|shape| match &shape.shape {
                        egui::Shape::Rect(rect) if rect.corner_radius.nw > 0 && rect.rect.contains(center) => {
                            Some(rect.rect)
                        }
                        _ => None,
                    })
                    .min_by(|a, b| a.area().total_cmp(&b.area()))
                    .unwrap()
            };
            let edit = button(Key::FileEditButton);
            let save = button(Key::SaveButton);
            assert!((edit.top() - save.top()).abs() < 1.0);
            assert!(save.left() - edit.right() >= 6.0, "{theme:?}: {edit:?}, {save:?}");
        }
    }

    #[test]
    fn given_a_writable_text_file_when_the_edit_is_saved_then_the_viewer_shows_the_updated_file() {
        let folder = tempfile::tempdir().unwrap();
        let file = folder.path().join("example.txt");
        std::fs::write(&file, "original").unwrap();
        let mut viewer = FileViewer::new(&file);
        viewer.click(Key::FileEditButton);
        viewer.paint(Vec::new());
        viewer.paint(vec![
            egui::Event::Key {
                key: egui::Key::A,
                physical_key: None,
                pressed: true,
                repeat: false,
                modifiers: egui::Modifiers::COMMAND,
            },
            egui::Event::Text("updated".into()),
        ]);

        viewer.click(Key::SaveButton);
        viewer.await_save();

        assert!(
            viewer.view.editor.is_none(),
            "save failed: {:?}",
            viewer.view.editor.as_ref().map(|editor| (&editor.draft, &editor.error))
        );
        assert_eq!(std::fs::read_to_string(&file).unwrap(), "updated");
        let (_, shapes) = viewer.paint(Vec::new());
        assert!(shapes
            .iter()
            .any(|shape| matches!(&shape.shape, egui::Shape::Text(text) if text.galley.text() == "updated")));
    }

    #[test]
    fn given_a_tracked_file_when_an_edit_is_saved_then_the_diff_view_reloads_the_patch() {
        let folder = tempfile::tempdir().unwrap();
        let file = folder.path().join("example.txt");
        std::fs::write(&file, "original\n").unwrap();
        let git = |args: &[&str]| {
            let result = std::process::Command::new("git").args(args).current_dir(folder.path()).output().unwrap();
            assert!(result.status.success(), "{args:?}: {}", String::from_utf8_lossy(&result.stderr));
        };
        git(&["init", "-q"]);
        git(&["add", "example.txt"]);
        git(&["-c", "user.name=Fixture", "-c", "user.email=fixture@example.invalid", "commit", "-qm", "Baseline"]);
        let mut viewer = FileViewer::new(&file);
        viewer.view.request.in_repo = true;
        viewer.view.state = State::Loaded(load(viewer.view.request.clone()));
        viewer.click(Key::FileEditButton);
        viewer.view.editor.as_mut().unwrap().draft = "updated\n".into();

        viewer.click(Key::SaveButton);
        viewer.await_save();
        viewer.click(Key::DiffShowPatch);

        let (_, shapes) = viewer.paint(Vec::new());
        assert!(shapes.iter().any(|shape| matches!(&shape.shape, egui::Shape::Text(text)
            if text.galley.text().contains("-original") && text.galley.text().contains("+updated"))));
    }

    #[test]
    fn given_an_unsaved_edit_when_the_user_cancels_then_the_file_stays_unchanged() {
        let folder = tempfile::tempdir().unwrap();
        let file = folder.path().join("example.txt");
        std::fs::write(&file, "original").unwrap();
        let mut viewer = FileViewer::new(&file);
        viewer.click(Key::FileEditButton);
        viewer.view.editor.as_mut().unwrap().draft = "draft".into();

        viewer.click(Key::FileEditCancel);

        assert_eq!(std::fs::read_to_string(&file).unwrap(), "original");
        assert!(viewer.view.editor.is_none());
    }

    #[test]
    fn given_an_external_change_when_the_user_saves_then_the_external_content_and_draft_are_kept() {
        let folder = tempfile::tempdir().unwrap();
        let file = folder.path().join("example.txt");
        std::fs::write(&file, "original").unwrap();
        let mut viewer = FileViewer::new(&file);
        viewer.click(Key::FileEditButton);
        viewer.view.editor.as_mut().unwrap().draft = "draft".into();
        std::fs::write(&file, "external").unwrap();

        viewer.click(Key::SaveButton);
        viewer.await_save();

        assert_eq!(std::fs::read_to_string(&file).unwrap(), "external");
        let editor = viewer.view.editor.as_ref().unwrap();
        assert_eq!(editor.draft, "draft");
        assert_eq!(editor.error.as_deref(), Some(Texts::get(Key::FileEditConflict)));
    }

    #[test]
    fn given_write_access_is_revoked_after_editing_when_save_is_clicked_then_the_draft_stays_open() {
        let folder = tempfile::tempdir().unwrap();
        let file = folder.path().join("example.txt");
        std::fs::write(&file, "original").unwrap();
        let mut viewer = FileViewer::new(&file);
        viewer.click(Key::FileEditButton);
        viewer.view.editor.as_mut().unwrap().draft = "draft".into();
        viewer.project.permissions = baudet_projects::Permissions::encode([FolderPermission::Read]);

        viewer.click(Key::SaveButton);
        viewer.await_save();

        assert_eq!(std::fs::read_to_string(&file).unwrap(), "original");
        assert_eq!(viewer.view.editor.as_ref().unwrap().draft, "draft");
    }

    #[test]
    fn given_an_unsaved_edit_when_the_viewer_is_closed_then_it_offers_to_keep_the_draft() {
        let folder = tempfile::tempdir().unwrap();
        let file = folder.path().join("example.txt");
        std::fs::write(&file, "original").unwrap();
        let mut viewer = FileViewer::new(&file);
        viewer.click(Key::FileEditButton);
        viewer.view.editor.as_mut().unwrap().draft = "draft".into();

        let (open, _) = viewer.paint(vec![egui::Event::Key {
            key: egui::Key::Escape,
            physical_key: None,
            pressed: true,
            repeat: false,
            modifiers: egui::Modifiers::NONE,
        }]);
        assert!(open);
        viewer.click(Key::FileEditKeep);
        assert_eq!(viewer.view.editor.as_ref().unwrap().draft, "draft");
        assert_eq!(std::fs::read_to_string(&file).unwrap(), "original");
    }

    #[test]
    fn file_previews_keep_text_inside_the_project_and_the_size_limit() {
        let folder = tempfile::tempdir().unwrap();
        let root = folder.path();
        std::fs::write(root.join("binary"), [0, 1, 2]).unwrap();
        std::fs::write(root.join("big"), vec![b'x'; MAX_FILE_BYTES as usize + 1]).unwrap();
        std::fs::write(root.join("text"), "é".repeat(MAX_FILE_CHARS + 1)).unwrap();
        assert!(read_text(root, "binary").is_none());
        assert!(read_text(root, "big").is_none());
        let (text, truncated, editable) = read_text(root, "text").unwrap();
        assert_eq!(text.chars().count(), MAX_FILE_CHARS);
        assert!(truncated);
        assert!(editable.is_none());
        #[cfg(unix)]
        {
            let outside = tempfile::NamedTempFile::new().unwrap();
            std::fs::write(outside.path(), "outside the project").unwrap();
            std::os::unix::fs::symlink(outside.path(), root.join("link")).unwrap();
            assert!(read_text(root, "link").is_none());
        }
    }

    #[test]
    fn a_saved_dialog_size_reopens_at_the_same_dimensions() {
        let size_after_opening = |size| {
            let ctx = egui::Context::default();
            let mut view = DiffView {
                request: Request {
                    root: String::new(),
                    relative: "example.txt".to_owned(),
                    in_repo: true,
                    old_path: None,
                },
                project_id: None,
                editor: None,
                confirming_close: false,
                state: State::Loaded(document("+example\n", Some("example\n".to_owned()), false, false)),
                shows_file: false,
            };
            let input = egui::RawInput {
                screen_rect: Some(egui::Rect::from_min_size(egui::Pos2::ZERO, egui::vec2(1200.0, 800.0))),
                ..Default::default()
            };
            let mut actual = None;
            for _ in 0..3 {
                ctx.run_ui(input.clone(), |ui| actual = view.show(ui.ctx(), Some(size), None).1)
                    .drop_without_applying_deltas();
            }
            actual.unwrap()
        };
        let saved = size_after_opening([640.0, 360.0]);
        assert_eq!(size_after_opening(saved), saved);
    }
}
