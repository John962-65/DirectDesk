use eframe::egui::{
    self, Color32, FontData, FontDefinitions, FontFamily, FontId, Frame, RichText, Stroke,
    TextStyle, Ui,
};

pub const ACCENT: Color32 = Color32::from_rgb(0, 98, 86);
pub const INK: Color32 = Color32::from_rgb(21, 42, 52);
pub const MUTED: Color32 = Color32::from_rgb(82, 101, 110);
pub const LINE: Color32 = Color32::from_rgb(218, 228, 229);
pub const BACKGROUND: Color32 = Color32::from_rgb(244, 248, 248);
pub const TINT: Color32 = Color32::from_rgb(218, 241, 234);
pub const ERROR: Color32 = Color32::from_rgb(174, 41, 46);

pub fn configure(ctx: &egui::Context) {
    let mut db = fontdb::Database::new();
    db.load_system_fonts();
    let families = [
        "Microsoft YaHei UI",
        "Microsoft YaHei",
        "PingFang SC",
        "Noto Sans CJK SC",
        "Source Han Sans SC",
        "WenQuanYi Micro Hei",
        "SimHei",
        "Arial Unicode MS",
    ]
    .map(fontdb::Family::Name);
    if let Some(id) = db.query(&fontdb::Query {
        families: &families,
        ..Default::default()
    }) {
        db.with_face_data(id, |bytes, index| {
            let mut definitions = FontDefinitions::default();
            let mut face = FontData::from_owned(bytes.to_vec());
            face.index = index;
            definitions
                .font_data
                .insert("system-cjk".into(), face.into());
            for family in [FontFamily::Proportional, FontFamily::Monospace] {
                definitions
                    .families
                    .entry(family)
                    .or_default()
                    .push("system-cjk".into());
            }
            ctx.set_fonts(definitions);
        });
    }
    let mut style = (*ctx.style()).clone();
    let mut visuals = egui::Visuals::light();
    visuals.override_text_color = Some(INK);
    visuals.panel_fill = BACKGROUND;
    visuals.window_fill = Color32::WHITE;
    visuals.extreme_bg_color = Color32::WHITE;
    visuals.faint_bg_color = BACKGROUND;
    visuals.selection.bg_fill = TINT;
    visuals.selection.stroke = Stroke::new(1.5, ACCENT);
    visuals.hyperlink_color = ACCENT;
    visuals.widgets.inactive.weak_bg_fill = BACKGROUND;
    visuals.widgets.inactive.bg_stroke = Stroke::new(1.0, LINE);
    visuals.widgets.hovered.weak_bg_fill = TINT;
    visuals.widgets.hovered.bg_stroke = Stroke::new(1.0, ACCENT);
    visuals.widgets.active.weak_bg_fill = TINT;
    visuals.widgets.noninteractive.bg_stroke = Stroke::new(1.0, LINE);
    style.visuals = visuals;
    style.spacing.item_spacing = egui::vec2(10.0, 10.0);
    style.spacing.interact_size = egui::vec2(36.0, 32.0);
    style.spacing.button_padding = egui::vec2(12.0, 6.0);
    for (kind, size) in [
        (TextStyle::Body, 15.),
        (TextStyle::Button, 15.),
        (TextStyle::Heading, 23.),
        (TextStyle::Small, 13.),
    ] {
        style.text_styles.insert(kind, FontId::proportional(size));
    }
    ctx.set_style(style);
}

pub fn accessible_name(response: &egui::Response, name: &str) {
    response
        .ctx
        .accesskit_node_builder(response.id, |node| node.set_label(name));
}

pub fn card(ui: &mut Ui, content: impl FnOnce(&mut Ui)) {
    Frame::new()
        .fill(Color32::WHITE)
        .stroke(Stroke::new(1., LINE))
        .inner_margin(18)
        .corner_radius(12)
        .show(ui, |ui| {
            ui.set_min_width(ui.available_width());
            content(ui)
        });
}

pub fn label(ui: &mut Ui, title: &str) {
    ui.label(RichText::new(title).size(17.).strong());
}

pub fn note(ui: &mut Ui, message: impl Into<String>) {
    ui.label(RichText::new(message).color(MUTED).size(14.));
}

pub fn primary(ui: &mut Ui, title: &str) -> egui::Response {
    ui.add(
        egui::Button::new(RichText::new(title).strong().color(Color32::WHITE))
            .fill(ACCENT)
            .stroke(Stroke::NONE)
            .corner_radius(7)
            .min_size(egui::vec2(84., 36.)),
    )
}

pub fn badge(ui: &mut Ui, title: &str, active: bool) {
    Frame::new()
        .inner_margin(egui::Margin::symmetric(9, 4))
        .fill(if active { TINT } else { BACKGROUND })
        .corner_radius(7)
        .show(ui, |ui| {
            ui.label(
                RichText::new(title)
                    .size(13.)
                    .color(if active { ACCENT } else { MUTED }),
            );
        });
}

pub fn direction(ui: &mut Ui, edge: &mut String) -> bool {
    let mut changed = false;
    ui.horizontal(|ui| {
        ui.label("对方屏幕在");
        for (value, label) in [
            ("left", "左侧"),
            ("right", "右侧"),
            ("top", "上方"),
            ("bottom", "下方"),
        ] {
            changed |= ui.selectable_value(edge, value.into(), label).changed();
        }
    });
    changed
}

pub fn brand(ui: &mut Ui) {
    ui.horizontal(|ui| {
        let (r, _) = ui.allocate_exact_size(egui::vec2(33., 33.), egui::Sense::hover());
        ui.painter().rect_filled(r, 9, ACCENT);
        for (x, y) in [(6., 7.), (12., 14.)] {
            let screen = egui::Rect::from_min_size(r.min + egui::vec2(x, y), egui::vec2(15., 11.));
            ui.painter().rect(
                screen,
                2,
                ACCENT,
                Stroke::new(1.7, Color32::WHITE),
                egui::StrokeKind::Inside,
            );
        }
        ui.label(RichText::new("DirectDesk").strong().size(21.));
    });
}
