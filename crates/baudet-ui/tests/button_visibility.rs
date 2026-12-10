use baudet_ui::{root_ui_id, TranscriptApp, PANEL_TOGGLES, SIDEBAR_ADD};
use eframe::egui;

const SCREEN: [f32; 2] = [1200.0, 800.0];

fn input() -> egui::RawInput {
    egui::RawInput {
        screen_rect: Some(egui::Rect::from_min_size(egui::Pos2::ZERO, egui::vec2(SCREEN[0], SCREEN[1]))),
        ..Default::default()
    }
}

fn paint_shapes(ctx: &egui::Context, app: &mut TranscriptApp) -> Vec<egui::Shape> {
    let mut out = ctx.run_ui(input(), |ui| app.paint(ui));
    let shapes: Vec<egui::Shape> = out.shapes.iter().map(|c| c.shape.clone()).collect();
    out.textures_delta.clear();
    shapes
}

fn contrast(a: egui::Color32, b: egui::Color32) -> f32 {
    fn linear(channel: u8) -> f32 {
        let u = f32::from(channel) / 255.0;
        if u <= 0.03928 {
            u / 12.92
        } else {
            ((u + 0.055) / 1.055).powf(2.4)
        }
    }
    fn luma(c: egui::Color32) -> f32 {
        0.2126 * linear(c.r()) + 0.7152 * linear(c.g()) + 0.0722 * linear(c.b())
    }
    let (x, y) = (luma(a), luma(b));
    let (hi, lo) = (x.max(y), x.min(y));
    (hi + 0.05) / (lo + 0.05)
}

fn button_addresses(ctx: &egui::Context) -> Vec<(&'static str, egui::Id)> {
    let root = root_ui_id(ctx);
    vec![
        ("Add project", root.with((SIDEBAR_ADD, "add"))),
        ("sidebar toggle", root.with((PANEL_TOGGLES, "sidebar"))),
        ("tree toggle", root.with((PANEL_TOGGLES, "filetree"))),
    ]
}

#[test]
fn every_button_paints_enough_contrast_on_the_panel() {
    let ctx = egui::Context::default();
    baudet_ui::palette::install(&ctx);
    let mut app = TranscriptApp::new(TranscriptApp::demo_backend());
    let shapes = paint_shapes(&ctx, &mut app);

    let fills: Vec<(egui::Rect, egui::Color32)> = shapes
        .iter()
        .filter_map(|s| match s {
            egui::Shape::Rect(r) if r.corner_radius.nw > 0 => Some((r.rect, r.fill)),
            _ => None,
        })
        .collect();
    assert!(!fills.is_empty(), "not a single rounded shape is painted: no button left");

    for (name, id) in button_addresses(&ctx) {
        let rect = ctx
            .read_response(id)
            .unwrap_or_else(|| panic!("button {name} draws no response, so nobody can find it"))
            .rect;
        let fill = fills
            .iter()
            .filter(|(r, fill)| *fill != egui::Color32::TRANSPARENT && r.contains_rect(rect))
            .min_by(|(a, _), (b, _)| a.area().partial_cmp(&b.area()).unwrap())
            .unwrap_or_else(|| panic!("button {name} on {rect:?} has no filled shape -- it is invisible"));
        let ratio = contrast(fill.1, baudet_ui::palette::PANEL);
        assert!(
            ratio >= 1.5,
            "button {name} fills {fill:?} = {ratio:.2}:1 on the panel; that is not a button",
            fill = fill.1
        );
    }
}

#[test]
fn the_palette_gives_buttons_the_field_the_painter_reads() {
    let ctx = egui::Context::default();
    baudet_ui::palette::install(&ctx);
    let widgets = &ctx.global_style().visuals.widgets;
    assert_eq!(widgets.inactive.weak_bg_fill, baudet_ui::palette::BUTTON);
    assert_eq!(widgets.hovered.weak_bg_fill, baudet_ui::palette::BUTTON_HOVER);
    assert_eq!(widgets.active.weak_bg_fill, baudet_ui::palette::BUTTON_PRESSED);
}

#[test]
fn given_a_narrow_composer_when_chat_actions_are_drawn_then_the_buttons_and_placeholder_are_fully_visible() {
    let ctx = egui::Context::default();
    baudet_ui::palette::install(&ctx);
    let mut app = TranscriptApp::new(TranscriptApp::demo_backend());
    let mut narrow = input();
    narrow.screen_rect = Some(egui::Rect::from_min_size(egui::Pos2::ZERO, egui::vec2(650.0, 360.0)));
    ctx.run_ui(narrow.clone(), |ui| app.paint(ui)).drop_without_applying_deltas();
    let out = ctx.run_ui(narrow, |ui| app.paint(ui));
    let composer =
        egui::containers::PanelState::load(&ctx, baudet_ui::panel_id(baudet_ui::root_ui_id(&ctx), &["composer"]))
            .unwrap()
            .outer_rect;
    let visible_text = |label| {
        out.shapes
            .iter()
            .find_map(|shape| {
                let egui::Shape::Text(text) = &shape.shape else { return None };
                let rect = text.visual_bounding_rect();
                (text.galley.text() == label && composer.contains_rect(rect) && shape.clip_rect.contains_rect(rect))
                    .then_some(rect)
            })
            .unwrap_or_else(|| panic!("{label} is not fully visible in {composer:?}"))
    };
    use baudet_i18n::{Key, Texts};
    let buttons = [Key::SendButton, Key::CompactButton, Key::StopButton].map(|key| visible_text(Texts::get(key)));
    let input = visible_text("Ask something…  (Ctrl+Enter sends)");
    for button in buttons {
        assert!(button.bottom() <= input.top(), "{button:?} belongs above the input field");
    }
    let [send, compact, stop] = buttons;
    assert!(compact.top() >= send.bottom() || compact.left() >= send.right());
    assert!(stop.left() > send.right().max(compact.right()));
    assert!((stop.top() - send.top()).abs() < 2.0);
    assert!(composer.right() - stop.right() < 30.0);
    out.drop_without_applying_deltas();
}

#[test]
fn the_header_line_stays_outside_the_hidden_files_text() {
    let ctx = egui::Context::default();
    baudet_ui::palette::install(&ctx);
    let mut app = TranscriptApp::new(TranscriptApp::demo_backend())
        .with_startup_status("http://localhost:1234/v1 • local endpoint".into());
    ctx.run_ui(input(), |ui| app.paint(ui)).drop_without_applying_deltas();
    let out = ctx.run_ui(input(), |ui| app.paint(ui));
    let label = baudet_i18n::Texts::get(baudet_i18n::Key::FileTreeHidden);
    let text_rect = out
        .shapes
        .iter()
        .find_map(|shape| match &shape.shape {
            egui::Shape::Text(text) if text.galley.text() == label => {
                Some(egui::Rect::from_min_size(text.pos, text.galley.size()))
            }
            _ => None,
        })
        .expect("Hidden files must be visible");
    for shape in &out.shapes {
        if let egui::Shape::LineSegment { points: [a, b], .. } = shape.shape {
            if a.y == b.y {
                let line = egui::Rect::from_two_pos(a, b).intersect(shape.clip_rect);
                assert!(!line.intersects(text_rect), "separator {line:?} crosses {label} at {text_rect:?}");
            }
        }
    }
    out.drop_without_applying_deltas();
}

#[test]
fn given_either_theme_when_chat_actions_are_drawn_then_their_button_frames_have_a_gap() {
    use baudet_i18n::{Key, Texts};

    for theme in [egui::Theme::Light, egui::Theme::Dark] {
        let ctx = egui::Context::default();
        baudet_ui::palette::install(&ctx);
        ctx.set_theme(theme);
        let mut app = TranscriptApp::new(TranscriptApp::demo_backend())
            .with_startup_status("http://localhost:1234/v1 • local endpoint".into());
        let shapes = paint_shapes(&ctx, &mut app);
        let buttons = [Key::SendButton, Key::CompactButton, Key::HideReasoning, Key::StopButton].map(|key| {
            let label = Texts::get(key);
            let center = shapes
                .iter()
                .find_map(|shape| match shape {
                    egui::Shape::Text(text)
                        if text.galley.text() == label
                            || (key == Key::HideReasoning && text.galley.text() == Texts::get(Key::ShowReasoning)) =>
                    {
                        Some(text.visual_bounding_rect().center())
                    }
                    _ => None,
                })
                .unwrap_or_else(|| panic!("missing action {label}"));
            shapes
                .iter()
                .filter_map(|shape| match shape {
                    egui::Shape::Rect(frame) if frame.corner_radius.nw > 0 && frame.rect.contains(center) => {
                        Some(frame.rect)
                    }
                    _ => None,
                })
                .min_by(|a, b| a.area().total_cmp(&b.area()))
                .unwrap_or_else(|| panic!("missing button frame for {label}"))
        });
        for pair in buttons.windows(2) {
            assert!(pair[1].left() - pair[0].right() >= 6.0, "{theme:?}: touching button frames {pair:?}");
        }
    }
}
