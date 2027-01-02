use eframe::egui::{
    self, Color32, FontData, FontDefinitions, FontFamily, FontId, Frame, RichText, Stroke,
    TextStyle, Ui,
};

use qrcodegen::{QrCode, QrCodeEcc};
use std::time::{Duration, Instant};

pub const ACCENT: Color32 = Color32::from_rgb(29, 97, 207);
pub const INK: Color32 = Color32::from_rgb(21, 45, 80);
pub const MUTED: Color32 = Color32::from_rgb(78, 102, 136);
pub const LINE: Color32 = Color32::from_rgb(215, 229, 247);
pub const BACKGROUND: Color32 = Color32::from_rgb(241, 247, 255);
pub const TINT: Color32 = Color32::from_rgb(222, 237, 255);
pub const CANVAS: Color32 = Color32::from_rgb(15, 26, 45);
pub const ERROR: Color32 = Color32::from_rgb(177, 47, 69);
const HOVER: Color32 = Color32::from_rgb(235, 244, 255);
const SOFT_SHADOW: egui::Shadow = egui::Shadow {
    offset: [0, 4],
    blur: 16,
    spread: 0,
    color: Color32::from_rgba_premultiplied(3, 10, 21, 16),
};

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
    visuals.faint_bg_color = HOVER;
    visuals.selection.bg_fill = TINT;
    visuals.selection.stroke = Stroke::new(1.6, ACCENT);
    visuals.hyperlink_color = ACCENT;
    visuals.window_corner_radius = 14.into();
    visuals.menu_corner_radius = 12.into();
    visuals.window_stroke = Stroke::new(1., LINE);
    visuals.popup_shadow = egui::Shadow {
        offset: [0, 6],
        blur: 24,
        spread: 1,
        color: Color32::from_rgba_premultiplied(2, 9, 19, 36),
    };
    visuals.window_shadow = visuals.popup_shadow;
    for (widget, fill, edge, text) in [
        (
            &mut visuals.widgets.noninteractive,
            Color32::WHITE,
            LINE,
            INK,
        ),
        (
            &mut visuals.widgets.inactive,
            Color32::from_rgb(249, 252, 255),
            LINE,
            MUTED,
        ),
        (
            &mut visuals.widgets.hovered,
            HOVER,
            Color32::from_rgb(149, 191, 247),
            ACCENT,
        ),
        (&mut visuals.widgets.active, TINT, ACCENT, ACCENT),
        (&mut visuals.widgets.open, TINT, LINE, ACCENT),
    ] {
        widget.weak_bg_fill = fill;
        widget.bg_fill = fill;
        widget.bg_stroke = Stroke::new(1., edge);
        widget.fg_stroke = Stroke::new(1.6, text);
        widget.corner_radius = 8.into();
        widget.expansion = 0.;
    }
    visuals.widgets.inactive.bg_fill = Color32::from_rgb(217, 232, 252);
    visuals.widgets.hovered.bg_fill = Color32::from_rgb(189, 218, 255);
    visuals.interact_cursor = Some(egui::CursorIcon::PointingHand);
    style.spacing.menu_margin = egui::Margin::same(10);
    style.visuals = visuals;
    style.spacing.item_spacing = egui::vec2(10.0, 10.0);
    style.spacing.interact_size = egui::vec2(36.0, 32.0);
    style.spacing.button_padding = egui::vec2(12.0, 6.0);
    for (kind, size) in [
        (TextStyle::Body, 15.),
        (TextStyle::Button, 15.),
        (TextStyle::Heading, 25.),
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
        .inner_margin(19)
        .shadow(SOFT_SHADOW)
        .corner_radius(16)
        .show(ui, |ui| {
            ui.set_min_width(ui.available_width());
            content(ui)
        });
}

pub fn label(ui: &mut Ui, title: &str) {
    ui.label(RichText::new(title).size(18.).color(INK).strong());
}

pub fn note(ui: &mut Ui, message: impl Into<String>) {
    ui.label(RichText::new(message).color(MUTED).size(14.));
}

pub struct TimedQr {
    code: QrCode,
    until: Instant,
}

impl TimedQr {
    pub fn new(text: &str) -> Option<Self> {
        Some(Self {
            code: QrCode::encode_text(text, QrCodeEcc::Medium).ok()?,
            until: Instant::now() + Duration::from_secs(60),
        })
    }

    pub fn show(ui: &mut Ui, slot: &mut Option<Self>, message: &str) {
        let Some(Self { code, until }) = slot.as_ref() else {
            return;
        };
        let remaining = until.saturating_duration_since(Instant::now());
        if remaining.is_zero() {
            *slot = None;
            return;
        }
        // Preserve a four-module quiet zone on each side. Align the module
        // boundaries to physical pixels even at fractional display scaling.
        let pixels = ui.ctx().pixels_per_point();
        let side = (code.size() + 8) as f32;
        let step = (ui.available_width().min(300.) * pixels / side)
            .floor()
            .max(1.)
            / pixels;
        let (rect, _) =
            ui.allocate_exact_size(egui::Vec2::splat(side * step), egui::Sense::hover());
        let start = egui::pos2(
            (rect.min.x * pixels).round() / pixels,
            (rect.min.y * pixels).round() / pixels,
        );
        ui.painter().rect_filled(rect, 0, Color32::WHITE);
        for y in 0..code.size() {
            for x in 0..code.size() {
                if code.get_module(x, y) {
                    let point = start + egui::vec2((x + 4) as f32, (y + 4) as f32) * step;
                    ui.painter().rect_filled(
                        egui::Rect::from_min_size(point, egui::Vec2::splat(step)),
                        0,
                        Color32::BLACK,
                    );
                }
            }
        }
        note(
            ui,
            format!(
                "{message}，{} 秒后隐藏",
                remaining.as_secs_f32().ceil() as u64
            ),
        );
        ui.ctx()
            .request_repaint_after(remaining.min(Duration::from_secs(1)));
    }
}

pub fn primary(ui: &mut Ui, title: &str) -> egui::Response {
    ui.add(
        egui::Button::new(RichText::new(title).strong().color(Color32::WHITE))
            .fill(ACCENT)
            .stroke(Stroke::NONE)
            .corner_radius(9)
            .min_size(egui::vec2(88., 38.)),
    )
}

pub fn badge(ui: &mut Ui, title: &str, active: bool) {
    Frame::new()
        .inner_margin(egui::Margin::symmetric(9, 4))
        .fill(if active { TINT } else { BACKGROUND })
        .corner_radius(16)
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

pub fn navigation(
    ui: &mut Ui,
    page: crate::app::Page,
    title: &str,
    selected: bool,
) -> egui::Response {
    use crate::app::Page;
    let (rect, response) =
        ui.allocate_exact_size(egui::vec2(ui.available_width(), 44.), egui::Sense::click());
    response.widget_info(|| {
        egui::WidgetInfo::selected(egui::WidgetType::Button, true, selected, title)
    });
    let painter = ui.painter();
    let highlight = response.hovered() || response.has_focus();
    if selected || highlight {
        painter.rect_filled(rect, 10., if selected { TINT } else { HOVER });
    }
    let color = if selected || highlight { ACCENT } else { MUTED };
    let origin = rect.left_center() + egui::vec2(14., -10.);
    let at = |x, y| origin + egui::vec2(x, y);
    let pen = Stroke::new(1.6, color);
    let line = |points: &[(f32, f32)]| {
        painter.add(egui::Shape::line(
            points.iter().map(|&(x, y)| at(x, y)).collect(),
            pen,
        ));
    };
    let outline = |x, y, w, h| {
        painter.rect_stroke(
            egui::Rect::from_min_size(at(x, y), egui::vec2(w, h)),
            2.,
            pen,
            egui::StrokeKind::Middle,
        );
    };
    match page {
        Page::Home => {
            outline(1., 2., 18., 13.);
            line(&[(10., 15.), (10., 18.)]);
            line(&[(6., 18.), (14., 18.)]);
        }
        Page::Devices => {
            outline(1., 2., 14., 11.);
            line(&[(4., 16.), (9., 16.)]);
            painter.rect_filled(
                egui::Rect::from_min_max(at(10., 7.), at(20., 19.)),
                2.,
                if selected {
                    TINT
                } else if highlight {
                    HOVER
                } else {
                    Color32::WHITE
                },
            );
            outline(12., 8., 7., 11.);
        }
        Page::Lan => {
            line(&[(3., 2.), (17., 9.), (11., 11.), (9., 17.), (3., 2.)]);
            line(&[(12., 12.), (18., 18.)]);
        }
        Page::Pair => {
            line(&[(6., 6.), (10., 14.), (15., 6.), (6., 6.)]);
            for (x, y) in [(4., 5.), (16., 5.), (10., 16.)] {
                painter.circle(at(x, y), 2.7, Color32::WHITE, pen);
            }
        }
        Page::Security => {
            line(&[
                (10., 1.),
                (18., 4.),
                (17., 12.),
                (14., 16.),
                (10., 19.),
                (6., 16.),
                (3., 12.),
                (2., 4.),
                (10., 1.),
            ]);
            line(&[(6., 9.), (9., 12.), (14., 7.)]);
        }
        Page::Acceleration => {
            line(&[
                (12., 1.),
                (3., 11.),
                (9., 11.),
                (8., 19.),
                (17., 8.),
                (11., 8.),
                (12., 1.),
            ]);
        }
        Page::Diagnostics => {
            line(&[
                (0., 10.),
                (5., 10.),
                (8., 3.),
                (12., 17.),
                (15., 10.),
                (20., 10.),
            ]);
        }
    }
    painter.text(
        rect.left_center() + egui::vec2(48., 0.),
        egui::Align2::LEFT_CENTER,
        title,
        FontId::proportional(16.),
        color,
    );
    response
}

// Compact illustration in the ID panel, drawn at the current DPI.
pub fn screens(ui: &Ui) {
    let area = ui.available_rect_before_wrap();
    if area.width() < 650. {
        return;
    }
    let origin = area.right_top() + egui::vec2(-242., 1.);
    let p = ui.painter();
    let at = |x, y| origin + egui::vec2(x, y);
    let rect = |x, y, w, h| egui::Rect::from_min_size(at(x, y), egui::vec2(w, h));
    let pale = Color32::from_rgb(231, 242, 255);
    let mist = Color32::from_rgb(204, 226, 255);
    let blue = Color32::from_rgb(114, 171, 246);
    p.circle_filled(at(114., 65.), 64., BACKGROUND);
    p.circle_stroke(at(114., 65.), 70., Stroke::new(1.2, pale));
    for (x, y, r) in [(30., 58., 4.), (186., 19., 3.), (213., 104., 5.)] {
        p.circle_filled(at(x, y), r, mist);
    }
    p.rect_filled(rect(85., 87., 21., 21.), 2., mist);
    p.rect_filled(rect(67., 105., 56., 5.), 3., blue);
    let screen = |bounds: egui::Rect, frame, glass| {
        p.rect_filled(bounds.expand(3.), 9., Color32::WHITE);
        p.rect_filled(bounds, 7., frame);
        let pane = bounds.shrink(4.);
        p.rect_filled(pane, 4., glass);
        let glass = ui.painter().with_clip_rect(pane);
        let center = pane.right_bottom();
        glass.circle_filled(center, pane.height() * 0.85, Color32::from_white_alpha(48));
        glass.circle_filled(center, pane.height() * 0.56, Color32::from_white_alpha(52));
    };
    screen(rect(39., 22., 112., 69.), blue, mist);
    screen(rect(120., 67., 75., 47.), ACCENT, blue);
    p.rect_filled(rect(113., 112., 89., 6.), 3., ACCENT);
    p.rect_filled(rect(150., 112., 16., 2.), 1., mist);
    for points in [
        [at(77., 51.), at(105., 51.), at(101., 47.)],
        [at(105., 58.), at(77., 58.), at(81., 62.)],
    ] {
        p.add(egui::Shape::line(points.to_vec(), Stroke::new(2., ACCENT)));
    }
}

pub fn connect_panel(ui: &mut Ui, content: impl FnOnce(&mut Ui)) {
    Frame::new()
        .fill(Color32::from_rgb(227, 240, 255))
        .stroke(Stroke::new(1., Color32::from_rgb(202, 224, 253)))
        .inner_margin(22)
        .corner_radius(18)
        .show(ui, |ui| {
            ui.set_min_width(ui.available_width());
            content(ui);
        });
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
        ui.label(RichText::new("DirectDesk").strong().size(21.).color(INK));
    });
}
