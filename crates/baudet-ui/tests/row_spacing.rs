use baudet_ui::{palette, settings_body, SettingsView, GROUP_GAP, ROW_GAP};
use eframe::egui;

const SCREEN: [f32; 2] = [1200.0, 1600.0];

const FRAME_CLEARANCE: f32 = ROW_GAP;

const FORM_WIDTH: std::ops::Range<f32> = 300.0..1000.0;

const FORM_TOP: f32 = 90.0;

fn input() -> egui::RawInput {
    egui::RawInput {
        screen_rect: Some(egui::Rect::from_min_size(egui::Pos2::ZERO, egui::vec2(SCREEN[0], SCREEN[1]))),
        ..Default::default()
    }
}

struct Painted {
    shapes: Vec<egui::Shape>,
    centre: std::ops::RangeInclusive<f32>,
}

fn settings() -> Painted {
    let ctx = egui::Context::default();
    palette::install(&ctx);
    let mut view = SettingsView::new();
    let (commands, _received) = std::sync::mpsc::channel();
    let out = ctx.run_ui(input(), |ui| {
        egui::Panel::left("projects").exact_size(280.0).show(ui, |_| {});
        egui::Panel::right("filetree").exact_size(320.0).show(ui, |_| {});
        egui::Panel::top("fixture-header").exact_size(70.0).show(ui, |_| {});
        egui::CentralPanel::default().show(ui, |ui| {
            settings_body(ui, &mut view, &commands);
        });
    });
    let shapes: Vec<egui::Shape> = out.shapes.iter().map(|c| c.shape.clone()).collect();
    let panel = |id| {
        egui::containers::PanelState::load(&ctx, baudet_ui::panel_id(baudet_ui::root_ui_id(&ctx), &[id]))
            .unwrap()
            .outer_rect
    };
    let centre = panel("projects").right()..=panel("filetree").left();
    out.drop_without_applying_deltas();
    drop(ctx);
    Painted { shapes, centre }
}

fn separators(painted: &Painted) -> Vec<f32> {
    let mut ys: Vec<f32> = painted
        .shapes
        .iter()
        .filter_map(|shape| match shape {
            egui::Shape::LineSegment { points, .. } => {
                let [p0, p1] = *points;
                ((p0.y - p1.y).abs() < 0.5
                    && p0.y >= FORM_TOP
                    && painted.centre.contains(&p0.x)
                    && painted.centre.contains(&p1.x)
                    && (p1.x - p0.x).abs() > 180.0)
                    .then_some(p0.y)
            }
            _ => None,
        })
        .collect();
    ys.sort_by(|a, b| a.partial_cmp(b).unwrap());
    ys.dedup();
    ys
}

fn in_form_column(r: &egui::Rect) -> bool {
    FORM_WIDTH.contains(&r.min.x) && FORM_WIDTH.contains(&r.max.x) && r.min.y >= FORM_TOP
}

fn fills(shapes: &[egui::Shape]) -> Vec<egui::Rect> {
    let mut rects: Vec<egui::Rect> = shapes
        .iter()
        .filter_map(|shape| match shape {
            egui::Shape::Rect(r)
                if r.fill != egui::Color32::TRANSPARENT && r.stroke.width > 0.0 && r.rect.height() > 6.0 =>
            {
                Some(r.rect)
            }
            _ => None,
        })
        .collect();
    rects.sort_by(|a, b| a.min.y.partial_cmp(&b.min.y).unwrap());
    rects
}

#[test]
fn the_form_paints_its_group_separators() {
    let painted = settings();
    let ys = separators(&painted);
    assert!(
        ys.len() >= 6,
        "the settings form paints only {count} group separators: the body was not painted",
        count = ys.len()
    );
}

#[test]
fn two_group_bands_do_not_touch_each_other() {
    let painted = settings();
    let ys = separators(&painted);
    assert!(ys.len() >= 2, "too few bands to measure air between them: {ys:?}");
    for pair in ys.windows(2) {
        let gap = pair[1] - pair[0];
        assert!(
            gap >= GROUP_GAP,
            "group separators at {y0:.0} and {y1:.0} leave only {gap:.1} pt: less than one group band of \
             {band:.0} pt, so the groups read as one block",
            y0 = pair[0],
            y1 = pair[1],
            band = GROUP_GAP
        );
    }
}

#[test]
fn no_field_flattens_against_the_one_below_it() {
    let painted = settings();
    let fills: Vec<egui::Rect> = fills(&painted.shapes).into_iter().filter(in_form_column).collect();
    assert!(fills.len() >= 6, "the form paints only {count} field fills", count = fills.len());
    let mut neighbours = 0;
    for (i, upper) in fills.iter().enumerate() {
        for lower in &fills[i + 1..] {
            if lower.max.x <= upper.max.x && upper.min.x >= lower.min.x && lower.max.y <= upper.max.y {
                continue;
            }
            if lower.max.x <= upper.min.x || lower.min.x >= upper.max.x {
                continue;
            }
            if lower.min.y < upper.max.y && upper.min.y < lower.max.y {
                panic!("fills {upper:?} and {lower:?} overlap in y: that is sticking");
            }
            if lower.min.y < upper.max.y {
                continue;
            }
            let gap = lower.min.y - upper.max.y;
            assert!(
                gap >= FRAME_CLEARANCE,
                "fills {upper:?} and {lower:?} leave only {gap:.1} pt: a row with [`ROW_GAP`] of {row:.0} pt \
                 keeps {frame:.0} pt of it",
                row = ROW_GAP,
                frame = FRAME_CLEARANCE
            );
            neighbours += 1;
        }
    }
    assert!(neighbours >= 6, "only {neighbours} neighbour pairs checked in {fills:?}: the measurement is too thin");
}

#[test]
fn the_two_named_neighbours_breathe() {
    let painted = settings();
    let fills = fills(&painted.shapes);
    let field_column: Vec<egui::Rect> = fills.iter().copied().filter(in_form_column).collect();
    assert!(field_column.len() >= 6, "too few fields in the column to find the complaints: {field_column:?}");
    let address =
        *field_column.iter().find(|r| r.min.y < 150.0 && r.min.x < 700.0).expect("the endpoint address field");
    let beside = field_column
        .iter()
        .filter(|r| r.min.y >= address.max.y - 40.0 && r.min.y < address.max.y + 80.0 && **r != address)
        .min_by(|a, b| a.min.y.total_cmp(&b.min.y))
        .expect("no control found below the address field");
    let gap = beside.min.y - address.max.y;
    assert!(
        gap >= FRAME_CLEARANCE,
        "the button below the address ({beside:?}) stands {gap:.1} pt below the address itself ({address:?})"
    );

    let pickers: Vec<egui::Rect> =
        field_column.iter().copied().filter(|r| r.min.y > address.max.y && r.min.y < 400.0).collect();
    assert!(pickers.len() >= 3, "the sampling band is too thin to find the reasoning picker: {pickers:?}");
    let lowest = pickers.iter().max_by(|a, b| a.min.y.total_cmp(&b.min.y)).copied().unwrap();
    let above = pickers
        .iter()
        .filter(|r| r.max.y <= lowest.min.y)
        .max_by(|a, b| a.max.y.total_cmp(&b.max.y))
        .copied()
        .expect("no box above the reasoning picker");
    let gap = lowest.min.y - above.max.y;
    assert!(
        gap >= ROW_GAP,
        "the reasoning picker ({lowest:?}) sticks to the box above it ({above:?}): {gap:.1} pt free"
    );
}
#[test]
fn the_margins_are_the_measured_values_and_not_taste() {
    const { assert!(ROW_GAP >= 8.0 && GROUP_GAP > ROW_GAP) }
}
