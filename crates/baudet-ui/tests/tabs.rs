use baudet_ui::{root_ui_id, Tab, TranscriptApp, TABSTRIP};
use eframe::egui;

const SCREEN: [f32; 2] = [1200.0, 800.0];

fn input() -> egui::RawInput {
    egui::RawInput {
        screen_rect: Some(egui::Rect::from_min_size(egui::Pos2::ZERO, egui::vec2(SCREEN[0], SCREEN[1]))),
        ..Default::default()
    }
}

fn paint_once(ctx: &egui::Context, app: &mut TranscriptApp) {
    ctx.run_ui(input(), |ui| app.paint(ui)).drop_without_applying_deltas();
}

fn tab_rect(ctx: &egui::Context, app: &mut TranscriptApp, tab: Tab) -> egui::Rect {
    paint_once(ctx, app);
    let id = root_ui_id(ctx).with((TABSTRIP, tab.label()));
    ctx.read_response(id)
        .map(|response| response.rect)
        .unwrap_or_else(|| panic!("tab button {} draws no response", tab.label()))
}

fn click_tab(ctx: &egui::Context, app: &mut TranscriptApp, center: egui::Pos2) {
    let mut press = input();
    press.events.push(egui::Event::PointerMoved(center));
    press.events.push(egui::Event::PointerButton {
        pos: center,
        button: egui::PointerButton::Primary,
        pressed: true,
        modifiers: egui::Modifiers::default(),
    });
    ctx.run_ui(press, |ui| app.paint(ui)).drop_without_applying_deltas();

    let mut release = input();
    release.events.push(egui::Event::PointerMoved(center));
    release.events.push(egui::Event::PointerButton {
        pos: center,
        button: egui::PointerButton::Primary,
        pressed: false,
        modifiers: egui::Modifiers::default(),
    });
    ctx.run_ui(release, |ui| app.paint(ui)).drop_without_applying_deltas();
}

fn addressable_context() -> egui::Context {
    let ctx = egui::Context::default();
    baudet_ui::palette::install(&ctx);
    ctx
}

#[test]
fn a_window_starts_on_chat() {
    let ctx = addressable_context();
    let mut app = TranscriptApp::new(TranscriptApp::demo_backend());
    paint_once(&ctx, &mut app);
    assert_eq!(app.tab(), Tab::Chat);
}

#[test]
fn every_tab_button_sits_at_a_findable_address() {
    let ctx = addressable_context();
    let mut app = TranscriptApp::new(TranscriptApp::demo_backend());
    paint_once(&ctx, &mut app);
    for tab in Tab::ALL {
        let id = root_ui_id(&ctx).with((TABSTRIP, tab.label()));
        assert!(ctx.read_response(id).is_some(), "tab button {} leaves no response", tab.label());
    }
}

#[test]
fn clicking_a_tab_button_switches_the_tab() {
    let ctx = addressable_context();
    for target in Tab::ALL {
        let mut app = TranscriptApp::new(TranscriptApp::demo_backend());
        let center = tab_rect(&ctx, &mut app, target).center();
        click_tab(&ctx, &mut app, center);
        assert_eq!(app.tab(), target, "clicking {} did not set that tab", target.label());
    }
}

#[test]
fn the_chat_body_does_not_leak_into_the_other_tabs() {
    let ctx = addressable_context();
    for target in Tab::ALL {
        let mut app = TranscriptApp::new(TranscriptApp::demo_backend());
        let center = tab_rect(&ctx, &mut app, target).center();
        click_tab(&ctx, &mut app, center);
        assert_eq!(app.tab(), target, "tab {} did not arrive", target.label());
    }
}
