use baudet_ui::{root_ui_id, tab_size, Tab, TranscriptApp, TABSTRIP, TAB_GAP};
use eframe::egui;

const SCREEN: [f32; 2] = [1200.0, 800.0];

fn input() -> egui::RawInput {
    egui::RawInput {
        screen_rect: Some(egui::Rect::from_min_size(egui::Pos2::ZERO, egui::vec2(SCREEN[0], SCREEN[1]))),
        ..Default::default()
    }
}

fn paint_with(ctx: &egui::Context, app: &mut TranscriptApp, frame: egui::RawInput) -> Vec<egui::Shape> {
    let out = ctx.run_ui(frame, |ui| app.paint(ui));
    let shapes: Vec<egui::Shape> = out.shapes.clone().iter().map(|c| c.shape.clone()).collect();
    out.drop_without_applying_deltas();
    shapes
}

fn paint(ctx: &egui::Context, app: &mut TranscriptApp) -> Vec<egui::Shape> {
    paint_with(ctx, app, input())
}

fn tab_rects(ctx: &egui::Context, slot: &mut Option<egui::Vec2>) -> Vec<egui::Rect> {
    let mut rects = Vec::new();
    let output = ctx.run_ui(input(), |ui| {
        *slot = Some(tab_size(ui));
        rects = Tab::ALL
            .iter()
            .map(|tab| {
                ctx.read_response(root_ui_id(ctx).with((TABSTRIP, tab.label())))
                    .unwrap_or_else(|| panic!("tab button {} draws no response", tab.label()))
                    .rect
            })
            .collect();
    });
    output.drop_without_applying_deltas();
    rects
}

fn click(ctx: &egui::Context, app: &mut TranscriptApp, target: Tab) {
    let center = {
        paint(ctx, app);
        ctx.read_response(root_ui_id(ctx).with((TABSTRIP, target.label())))
            .unwrap_or_else(|| panic!("tab button {} draws no response", target.label()))
            .rect
            .center()
    };
    for pressed in [true, false] {
        let mut frame = input();
        frame.events.push(egui::Event::PointerMoved(center));
        frame.events.push(egui::Event::PointerButton {
            pos: center,
            button: egui::PointerButton::Primary,
            pressed,
            modifiers: egui::Modifiers::default(),
        });
        paint_with(ctx, app, frame);
    }
}

fn tab_fill(shapes: &[egui::Shape], rect: egui::Rect) -> Option<(egui::Rect, egui::Color32)> {
    shapes
        .iter()
        .filter_map(|s| match s {
            egui::Shape::Rect(r) if r.corner_radius.nw > 0 && r.fill != egui::Color32::TRANSPARENT => {
                Some((r.rect, r.fill))
            }
            _ => None,
        })
        .filter(|(r, _)| r.contains_rect(rect))
        .min_by(|(a, _), (b, _)| a.area().partial_cmp(&b.area()).unwrap())
}

#[test]
fn both_tab_buttons_paint_a_fill_before_anything_is_clicked() {
    let ctx = egui::Context::default();
    baudet_ui::palette::install(&ctx);
    let mut app = TranscriptApp::new(TranscriptApp::demo_backend());
    let shapes = paint(&ctx, &mut app);
    for tab in Tab::ALL {
        let rect = ctx
            .read_response(root_ui_id(&ctx).with((TABSTRIP, tab.label())))
            .unwrap_or_else(|| panic!("tab button {} draws no response", tab.label()))
            .rect;
        assert!(
            tab_fill(&shapes, rect).is_some(),
            "tab button {name} on {rect:?} paints no fill: the strip looks like loose text",
            name = tab.label()
        );
    }
}

#[test]
fn after_a_click_all_tab_buttons_keep_painting_a_fill() {
    let ctx = egui::Context::default();
    baudet_ui::palette::install(&ctx);
    let mut app = TranscriptApp::new(TranscriptApp::demo_backend());
    let target = Tab::Settings;
    click(&ctx, &mut app, target);
    assert_eq!(app.tab(), target, "the click did not reach the tab -- then this proves nothing");
    let shapes = paint(&ctx, &mut app);
    for tab in Tab::ALL {
        let rect = ctx
            .read_response(root_ui_id(&ctx).with((TABSTRIP, tab.label())))
            .expect("tab button leaves no response")
            .rect;
        assert!(
            tab_fill(&shapes, rect).is_some(),
            "after a click on {target:?} {name} paints no fill any more: the strip falls back to flat text",
            name = tab.label()
        );
    }
}

#[test]
fn the_active_tab_is_told_apart_from_the_others() {
    let ctx = egui::Context::default();
    baudet_ui::palette::install(&ctx);
    let mut app = TranscriptApp::new(TranscriptApp::demo_backend());
    let shapes = paint(&ctx, &mut app);
    let fills: Vec<egui::Color32> = Tab::ALL
        .iter()
        .map(|tab| {
            let rect = ctx
                .read_response(root_ui_id(&ctx).with((TABSTRIP, tab.label())))
                .expect("tab button leaves no response")
                .rect;
            tab_fill(&shapes, rect).unwrap_or_else(|| panic!("tab button {} paints no fill", tab.label())).1
        })
        .collect();
    assert_ne!(fills[0], fills[1], "both tabs fill {first:?}: no difference to see", first = fills[0]);
}

#[test]
fn the_tab_buttons_do_not_stick_to_each_other() {
    let ctx = egui::Context::default();
    baudet_ui::palette::install(&ctx);
    let mut app = TranscriptApp::new(TranscriptApp::demo_backend());
    let shapes = paint(&ctx, &mut app);
    let mut slot = None;
    let rects = tab_rects(&ctx, &mut slot);
    let slot = slot.expect("the strip measures no tab size");
    for rect in &rects {
        assert!(
            (rect.width() - slot.x).abs() < 0.5 && (rect.height() - slot.y).abs() < 0.5,
            "tab button {rect:?} does not fill its slot of {slot:?}: the strip hands out wider cells than it paints",
        );
    }
    for pair in rects.windows(2) {
        let (previous, next) = (pair[0], pair[1]);
        assert!(
            next.min.x - previous.max.x >= TAB_GAP - 0.5,
            "tab buttons {previous:?} and {next:?} leave {gap:.1} pt of air, less than the {gap_size:.0} pt of TAB_GAP",
            gap = next.min.x - previous.max.x,
            gap_size = TAB_GAP
        );
        assert!(
            (next.min.y - previous.min.y).abs() < 0.5 && (next.max.y - previous.max.y).abs() < 0.5,
            "the buttons {previous:?} and {next:?} do not hang on one line: the strip breaks",
        );
        assert!(
            tab_fill(&shapes, previous).is_some(),
            "the tab button on {previous:?} holds no filled shape: the strip looks like loose text",
        );
    }
}

#[test]
fn given_either_theme_when_tabs_are_drawn_then_their_frames_meet_the_separator_without_clipping() {
    for theme in [egui::Theme::Light, egui::Theme::Dark] {
        let ctx = egui::Context::default();
        baudet_ui::palette::install(&ctx);
        ctx.set_theme(theme);
        let mut app = TranscriptApp::new(TranscriptApp::demo_backend());
        let output = ctx.run_ui(input(), |ui| app.paint(ui));
        let shapes = output.shapes.clone();
        output.drop_without_applying_deltas();
        for tab in Tab::ALL {
            let rect = ctx.read_response(root_ui_id(&ctx).with((TABSTRIP, tab.label()))).unwrap().rect;
            let frame = shapes
                .iter()
                .filter_map(|shape| match &shape.shape {
                    egui::Shape::Rect(frame)
                        if frame.corner_radius.nw == 6
                            && frame.corner_radius.sw == 0
                            && frame.rect.contains_rect(rect) =>
                    {
                        Some((shape.clip_rect, frame.rect))
                    }
                    _ => None,
                })
                .next()
                .expect("each tab has a top-rounded frame");
            assert!(frame.0.contains_rect(frame.1), "{theme:?} {tab:?}: {frame:?}");
            let meets_separator = shapes.iter().any(|shape| match &shape.shape {
                egui::Shape::LineSegment { points: [left, right], stroke } => {
                    left.x < rect.left()
                        && right.x > rect.right()
                        && left.y == right.y
                        && (left.y - stroke.width / 2.0 - frame.1.bottom()).abs() <= 0.5
                }
                _ => false,
            });
            assert!(meets_separator, "{theme:?} {tab:?}: the frame should meet the tab strip separator");
        }
    }
}
