//! Given a Codex project, when the user clicks the trust row in the sidebar, then the
//! catalogue stores the opt-in, and a second handle sees it for the next turn.

use baudet_i18n::{Key, Texts};
use baudet_ui::TranscriptApp;
use eframe::egui;

const SCREEN: [f32; 2] = [1200.0, 800.0];

fn input() -> egui::RawInput {
    egui::RawInput {
        screen_rect: Some(egui::Rect::from_min_size(egui::Pos2::ZERO, egui::vec2(SCREEN[0], SCREEN[1]))),
        ..Default::default()
    }
}

fn paint(ctx: &egui::Context, app: &mut TranscriptApp) {
    ctx.run_ui(input(), |ui| app.paint(ui)).drop_without_applying_deltas();
}

fn label_at(ctx: &egui::Context, app: &mut TranscriptApp, label: &str) -> egui::Pos2 {
    let output = ctx.run_ui(input(), |ui| app.paint(ui));
    let pos = output.shapes.iter().find_map(|shape| match &shape.shape {
        egui::Shape::Text(text) if text.galley.text() == label => Some(text.pos + text.galley.size() / 2.0),
        _ => None,
    });
    output.drop_without_applying_deltas();
    pos.unwrap_or_else(|| panic!("missing label: {label}"))
}

fn click(ctx: &egui::Context, app: &mut TranscriptApp, center: egui::Pos2) {
    for pressed in [true, false] {
        let mut frame = input();
        frame.events.push(egui::Event::PointerMoved(center));
        frame.events.push(egui::Event::PointerButton {
            pos: center,
            button: egui::PointerButton::Primary,
            pressed,
            modifiers: egui::Modifiers::default(),
        });
        ctx.run_ui(frame, |ui| app.paint(ui)).drop_without_applying_deltas();
    }
}

fn codex_project(
    home: &std::path::Path,
    workspace: &std::path::Path,
) -> (baudet_projects::Catalog, baudet_projects::Project) {
    let catalog = baudet_projects::Catalog::open(home).unwrap();
    let project = catalog.create_project("Vertrouwen").unwrap();
    catalog
        .set_folder(
            &project.id,
            workspace.to_str(),
            baudet_projects::Permissions::encode([
                baudet_projects::FolderPermission::Read,
                baudet_projects::FolderPermission::Write,
                baudet_projects::FolderPermission::Execute,
            ]),
        )
        .unwrap();
    catalog.set_codex_mode(&project.id, true).unwrap();
    let stored = catalog.project(&project.id).unwrap();
    (catalog, stored)
}

fn app_for(catalog: &baudet_projects::Catalog, project_id: &str) -> TranscriptApp {
    let mut sidebar = baudet_ui::SidebarModel::new(catalog.clone());
    sidebar.select_project(Some(project_id));
    let mut app = TranscriptApp::new(TranscriptApp::demo_backend()).with_sidebar_model(sidebar);
    let ctx = egui::Context::default();
    baudet_ui::palette::install(&ctx);
    paint(&ctx, &mut app);
    let center = label_at(&ctx, &mut app, Texts::get(Key::TrustElevated));
    click(&ctx, &mut app, center);
    app
}

#[test]
fn given_a_codex_project_when_the_trust_row_is_clicked_then_the_catalogue_stores_it() {
    let home = tempfile::tempdir().unwrap();
    let workspace = tempfile::tempdir().unwrap();
    let (catalog, project) = codex_project(home.path(), workspace.path());
    app_for(&catalog, &project.id);

    assert!(catalog.project(&project.id).unwrap().trust_elevated_enabled(), "the click stored the opt-in");
    // A turn reads the project back through its own handle; it must see the same thing.
    assert!(
        baudet_projects::Catalog::open(home.path()).unwrap().project(&project.id).unwrap().trust_elevated_enabled(),
        "the next turn reads the opt-in back from disk"
    );
}

#[test]
fn given_a_trusted_project_when_the_trust_row_is_clicked_again_then_it_is_off_again() {
    let home = tempfile::tempdir().unwrap();
    let workspace = tempfile::tempdir().unwrap();
    let (catalog, project) = codex_project(home.path(), workspace.path());
    catalog.set_trust_elevated(&project.id, true).unwrap();
    app_for(&catalog, &project.id);

    assert!(!catalog.project(&project.id).unwrap().trust_elevated_enabled(), "the second click removed the opt-in");
}

#[test]
fn given_a_project_without_codex_mode_when_the_sidebar_paints_then_there_is_no_trust_row() {
    let home = tempfile::tempdir().unwrap();
    let workspace = tempfile::tempdir().unwrap();
    let catalog = baudet_projects::Catalog::open(home.path()).unwrap();
    let project = catalog.create_project("Zonder Codex").unwrap();
    catalog
        .set_folder(
            &project.id,
            workspace.path().to_str(),
            baudet_projects::Permissions::encode([baudet_projects::FolderPermission::Execute]),
        )
        .unwrap();

    let mut sidebar = baudet_ui::SidebarModel::new(catalog.clone());
    sidebar.select_project(Some(&project.id));
    let mut app = TranscriptApp::new(TranscriptApp::demo_backend()).with_sidebar_model(sidebar);
    let ctx = egui::Context::default();
    baudet_ui::palette::install(&ctx);

    let output = ctx.run_ui(input(), |ui| app.paint(ui));
    let shown = output.shapes.iter().any(
        |shape| matches!(&shape.shape, egui::Shape::Text(text) if text.galley.text() == Texts::get(Key::TrustElevated)),
    );
    output.drop_without_applying_deltas();
    assert!(!shown, "trust only exists while Codex mode is on");
}
