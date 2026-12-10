use baudet_ui::{panels, root_ui_id, TranscriptApp, TREE_REFRESH};
use eframe::egui;

const SCREEN: [f32; 2] = [1200.0, 800.0];

fn input() -> egui::RawInput {
    egui::RawInput {
        screen_rect: Some(egui::Rect::from_min_size(egui::Pos2::ZERO, egui::vec2(SCREEN[0], SCREEN[1]))),
        ..Default::default()
    }
}

fn addressable_context() -> egui::Context {
    let ctx = egui::Context::default();
    baudet_ui::palette::install(&ctx);
    ctx
}

#[test]
fn an_existing_folder_moves_the_workspace() {
    let dir = std::env::temp_dir();
    let mut workspace = panels::Workspace::default();
    assert_eq!(workspace.cwd(), None, "a fresh workspace already claims a folder");
    workspace.open(dir.to_str().expect("temp dir is valid UTF-8"));
    assert_eq!(workspace.cwd(), Some(dir.to_str().unwrap()), "open did not set the cwd");
}

#[test]
fn the_tree_header_has_its_refresh_and_hidden_checkbox() {
    let ctx = addressable_context();
    let mut app = TranscriptApp::new(TranscriptApp::demo_backend());
    let id = root_ui_id(&ctx).with((TREE_REFRESH, "refresh"));
    let output = ctx.run_ui(input(), |ui| app.paint(ui));
    let refresh = ctx.read_response(id).expect("Refresh has an addressable control").rect;
    assert!(output.shapes.iter().any(|shape| matches!(
        &shape.shape,
        egui::Shape::Rect(frame) if frame.fill == baudet_ui::palette::BUTTON && frame.rect.contains(refresh.center())
    )));
    let hidden = baudet_i18n::Texts::get(baudet_i18n::Key::FileTreeHidden);
    assert!(output.shapes.iter().any(|shape| matches!(
        &shape.shape,
        egui::Shape::Text(text) if text.galley.text() == hidden
            && text.pos.x > refresh.right()
            && refresh.y_range().contains(text.visual_bounding_rect().center().y)
    )));
    output.drop_without_applying_deltas();
    assert!(!app.show_hidden_tree(), "the checkbox starts off, as in `FileTreePanel`");
}
