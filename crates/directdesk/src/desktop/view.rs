//! Local zoom and server display modes are independent. Only a selection
//! advertised for this monitor can generate a resolution request.
use super::Display;
use crate::{backend::event_data, theme};
use eframe::egui::{self, Context, Ui, Vec2};
use engine::flutter_ffi as api;
use serde_json::Value;
use std::time::{Duration, Instant};
use uuid::Uuid;

const CONFIRM_TIMEOUT: Duration = Duration::from_secs(10);

#[derive(Clone, Copy, PartialEq, Eq, Debug)]
struct Mode {
    width: i32,
    height: i32,
}

impl Mode {
    fn new(width: i32, height: i32) -> Option<Self> {
        let valid = 1..=32768;
        (valid.contains(&width) && valid.contains(&height)).then_some(Self { width, height })
    }

    fn read(value: &Value, w: &str, h: &str) -> Option<Self> {
        let dimension = |field: &str| {
            let n = &value[field];
            n.as_i64()
                .and_then(|v| i32::try_from(v).ok())
                .or_else(|| n.as_str()?.parse().ok())
        };
        Self::new(dimension(w)?, dimension(h)?)
    }

    fn label(self) -> String {
        format!("{} × {}", self.width, self.height)
    }
}

#[derive(Default)]
pub(super) struct View {
    virtual_displays: Option<VirtualDisplays>,
    monitor: Option<usize>,
    modes: Vec<Mode>,
    original: Option<Mode>,
    current: Option<Mode>,
    pending: Option<(Mode, Instant)>,
    failed: bool,
    mac: bool,
    scale: Option<f64>,
    zoom: Option<u16>,
}

#[derive(Debug, PartialEq)]
enum VirtualDisplays {
    Amyuni(u8),
    Idd([bool; 4]),
}

impl VirtualDisplays {
    fn read(data: &Value) -> Option<Self> {
        match data["idd_impl"].as_str()? {
            "amyuni_idd" => {
                let count = data
                    .get("amyuni_virtual_displays")
                    .map_or(Some(0), Value::as_u64)?;
                (count <= 4).then_some(Self::Amyuni(count as u8))
            }
            "rustdesk_idd" => {
                let mut active = [false; 4];
                if let Some(list) = data.get("rustdesk_virtual_displays") {
                    for index in list.as_array()? {
                        let i = usize::try_from(index.as_u64()?).ok()?.checked_sub(1)?;
                        *active.get_mut(i)? = true;
                    }
                }
                Some(Self::Idd(active))
            }
            _ => None,
        }
    }

    fn menu(&self, ui: &mut Ui, id: Uuid) {
        ui.horizontal_wrapped(|ui| {
            ui.strong("虚拟显示器");
            let toggle = |ui: &mut Ui, index, on, label: &str, enabled| {
                if ui.add_enabled(enabled, egui::Button::new(label)).clicked() {
                    api::session_toggle_virtual_display(id, index, on);
                    ui.close();
                }
            };
            match self {
                Self::Amyuni(count) => {
                    ui.label(count.to_string());
                    toggle(ui, 0, true, "添加", *count < 4);
                    toggle(ui, 0, false, "移除", *count > 0);
                }
                Self::Idd(active) => {
                    for (i, &on) in active.iter().enumerate() {
                        let label = format!("{} {}", if on { "移除" } else { "添加" }, i + 1);
                        toggle(ui, i as i32 + 1, !on, &label, true);
                    }
                }
            }
        });
        theme::note(
            ui,
            "由远端 Windows 服务管理，首次使用可能需要安装显示驱动。",
        );
    }
}

impl View {
    pub fn platform(&mut self, event: &Value) {
        self.virtual_displays = VirtualDisplays::read(&event_data(event, "platform_additions"));
    }

    pub fn observe(&mut self, event: &Value, index: usize, display: Option<Display>) {
        let changed = self.monitor != Some(index);
        if changed || event["name"] == "peer_info" {
            self.monitor = Some(index);
            self.pending = None;
            self.failed = false;
            self.original = None;
            self.scale = None;
            self.modes.clear();
        }
        if event["name"] == "peer_info" {
            self.mac = crate::backend::text(event, "platform").eq_ignore_ascii_case("mac os");
            self.platform(event);
        }
        let Some(display) = display else {
            self.current = None;
            self.modes.clear();
            self.pending = None;
            return;
        };
        let displays = event_data(event, "displays");
        let detail = displays.get(index).unwrap_or(event);
        let mut current = Mode::new(display.width, display.height);
        if self.mac {
            // SwitchDisplay lacks the scale carried by the display list.
            if let Some(width) = detail["scaled_width"].as_i64().filter(|w| *w > 0) {
                self.scale = Some(display.width as f64 / width as f64);
            }
            if let Some(scale) = self.scale {
                let logical = |n: i32| (n as f64 / scale).round() as i32;
                current = Mode::new(logical(display.width), logical(display.height)).or(current);
            }
        }
        self.current = current;
        self.original = Mode::read(detail, "original_width", "original_height")
            .or(self.original)
            .or(current);
        if event.get("resolutions").is_some() {
            let list = event_data(event, "resolutions");
            let list = list.get("resolutions").unwrap_or(&list);
            self.modes = list
                .as_array()
                .into_iter()
                .flatten()
                .filter_map(|v| Mode::read(v, "width", "height"))
                .collect();
            self.modes
                .sort_unstable_by_key(|r| std::cmp::Reverse((r.width, r.height)));
            self.modes.dedup();
        }
        if self.pending.is_some_and(|(mode, _)| Some(mode) == current) {
            self.pending = None;
            self.failed = false;
        }
    }

    fn can_request(&self, index: usize, mode: Mode, control: bool) -> bool {
        control
            && self.monitor == Some(index)
            && self.pending.is_none()
            && self.current.is_some_and(|now| now != mode)
            && self.modes.contains(&mode)
    }

    fn expire(&mut self, now: Instant) {
        if self.pending.is_some_and(|(_, until)| now >= until) {
            self.pending = None;
            self.failed = true;
        }
    }

    pub fn menu(&mut self, ui: &mut Ui, id: Uuid, index: usize, control: bool) {
        self.expire(Instant::now());
        let button = ui.button("显示").on_hover_text("本地缩放与远端分辨率");
        egui::Popup::menu(&button)
            .close_behavior(egui::PopupCloseBehavior::CloseOnClickOutside)
            .width(304.)
            .show(|ui| {
                ui.spacing_mut().item_spacing = egui::vec2(5., 6.);
                ui.strong("本地缩放");
                ui.horizontal_wrapped(|ui| {
                    for (amount, label) in [
                        (None, "适应窗口"),
                        (Some(100), "原始大小"),
                        (Some(125), "125%"),
                        (Some(150), "150%"),
                    ] {
                        if ui.selectable_value(&mut self.zoom, amount, label).changed() {
                            ui.close();
                        }
                    }
                });
                ui.separator();
                ui.horizontal(|ui| {
                    ui.strong("远端分辨率");
                    if let Some(now) = self.current.filter(|_| self.monitor == Some(index)) {
                        theme::badge(ui, &now.label(), true);
                    }
                });
                if !control {
                    theme::note(ui, "远端未允许控制，可调整本地缩放。");
                    return;
                }
                if let Some(displays) = &self.virtual_displays {
                    displays.menu(ui, id);
                }
                if self.monitor != Some(index)
                    || !self.modes.iter().any(|m| Some(*m) != self.current)
                {
                    theme::note(ui, "此屏幕没有其他可用模式。");
                    return;
                }
                theme::note(ui, "更改会影响对方屏幕，仅本次连接生效。");
                let mut request = None;
                if let Some((mode, until)) = self.pending {
                    theme::note(ui, format!("正在切换到 {}", mode.label()));
                    ui.ctx()
                        .request_repaint_after(until.saturating_duration_since(Instant::now()));
                } else if self.failed {
                    ui.colored_label(theme::ERROR, "远端未确认切换，请选择其他模式或重试。");
                }
                egui::ScrollArea::vertical()
                    .max_height(214.)
                    .show(ui, |ui| {
                        ui.set_width(284.);
                        for &mode in &self.modes {
                            let selected = self.current == Some(mode);
                            let mut label = mode.label();
                            if self.original == Some(mode) {
                                label.push_str("   初始");
                            }
                            let button = egui::Button::selectable(selected, label)
                                .min_size(egui::vec2(ui.available_width(), 31.));
                            if ui.add_enabled(self.pending.is_none(), button).clicked() && !selected
                            {
                                request = Some(mode);
                            }
                        }
                    });
                if let Some(mode) = request.filter(|m| self.can_request(index, *m, control)) {
                    self.pending = Some((mode, Instant::now() + CONFIRM_TIMEOUT));
                    self.failed = false;
                    api::session_change_resolution(id, index as i32, mode.width, mode.height);
                    ui.ctx().request_repaint_after(CONFIRM_TIMEOUT);
                }
            });
    }

    pub fn size(&self, frame: Vec2, area: Vec2, pixels_per_point: f32) -> Vec2 {
        let scale = match self.zoom {
            Some(percent) => f32::from(percent) / (100. * pixels_per_point),
            None => (area.x / frame.x).min(area.y / frame.y),
        };
        frame * scale
    }
}

/// Fullscreen belongs to a single video tab. A file transfer, a failed
/// login, or an activation from another process must restore navigation.
#[derive(Default)]
pub(crate) struct Fullscreen {
    owner: Option<Uuid>,
    observed: bool,
    visible_until: Option<Instant>,
    toolbar: Option<egui::Rect>,
}

impl Fullscreen {
    pub fn active(&self) -> bool {
        self.owner.is_some()
    }

    pub fn sync(&mut self, ctx: &Context, video: Option<Uuid>) {
        let fullscreen = ctx.input(|i| i.viewport().fullscreen);
        if self.active() {
            if self.observed && fullscreen == Some(false) {
                *self = Self::default();
            } else if video != self.owner {
                self.set(ctx, None);
            } else if fullscreen == Some(true) {
                self.observed = true;
            }
        }
        if let Some(id) = video {
            if ctx.input_mut(|i| take_fullscreen_key(&mut i.events)) {
                self.toggle(ctx, id);
            }
        }
    }

    pub fn toggle(&mut self, ctx: &Context, id: Uuid) {
        self.set(ctx, (!self.active()).then_some(id));
    }

    fn set(&mut self, ctx: &Context, owner: Option<Uuid>) {
        self.owner = owner;
        self.observed = false;
        self.toolbar = None;
        self.visible_until = owner.map(|_| Instant::now() + Duration::from_secs(2));
        egui::Popup::close_all(ctx);
        ctx.send_viewport_cmd(egui::ViewportCommand::Fullscreen(self.active()));
        ctx.request_repaint();
    }

    pub fn show_bar(&mut self, ctx: &Context) -> bool {
        let now = Instant::now();
        let hovering = ctx.input(|input| {
            let screen = input.content_rect();
            input.pointer.hover_pos().is_some_and(|p| {
                (p.y <= screen.top() + 5. && (p.x - screen.center().x).abs() < 150.)
                    || self.toolbar.is_some_and(|r| r.expand(8.).contains(p))
            })
        });
        if hovering || egui::Popup::is_any_open(ctx) {
            self.visible_until = Some(now + Duration::from_millis(650));
        }
        if let Some(until) = self.visible_until.filter(|t| *t > now) {
            ctx.request_repaint_after(until - now);
            true
        } else {
            self.toolbar = None;
            false
        }
    }

    pub fn remember_bar(&mut self, rect: egui::Rect) {
        self.toolbar = Some(rect);
    }
}

fn take_fullscreen_key(events: &mut Vec<egui::Event>) -> bool {
    let mut toggle = false;
    events.retain(|event| {
        if let egui::Event::Key {
            key: egui::Key::F11,
            pressed,
            repeat,
            modifiers,
            ..
        } = event
        {
            if modifiers.is_none() {
                toggle |= *pressed && !repeat;
                return false;
            }
        }
        true
    });
    toggle
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    #[test]
    fn virtual_display_controls_follow_the_reported_driver_and_bounded_slots() {
        use serde_json::json;
        assert_eq!(VirtualDisplays::read(&json!({})), None);
        assert_eq!(
            VirtualDisplays::read(&json!({"idd_impl":"amyuni_idd"})),
            Some(VirtualDisplays::Amyuni(0))
        );
        assert_eq!(
            VirtualDisplays::read(&json!({"idd_impl":"amyuni_idd","amyuni_virtual_displays":5})),
            None
        );
        assert_eq!(
            VirtualDisplays::read(
                &json!({"idd_impl":"rustdesk_idd","rustdesk_virtual_displays":[2,4]})
            ),
            Some(VirtualDisplays::Idd([false, true, false, true]))
        );
        assert_eq!(
            VirtualDisplays::read(
                &json!({"idd_impl":"rustdesk_idd","rustdesk_virtual_displays":[0]})
            ),
            None
        );
    }

    #[test]
    fn modes_follow_the_screen_and_confirmation_not_the_request() {
        let info = json!({"name":"peer_info", "resolutions": [
            {"width":1280,"height":720}, {"width":1920,"height":1080},
            {"width":0,"height":720}, {"width":1280,"height":720},
            {"width":18446744073709551615u64,"height":10}
        ]});
        let current = Display {
            x: -1920,
            y: 0,
            width: 1920,
            height: 1080,
        };
        let target = Display {
            width: 1280,
            height: 720,
            ..current
        };
        let hd = Mode::new(1280, 720).unwrap();
        let mut view = View::default();
        view.observe(&info, 0, Some(current));
        assert_eq!(view.modes.len(), 2);
        assert!(view.can_request(0, hd, true));
        assert!(!view.can_request(0, hd, false));
        assert!(!view.can_request(1, hd, true));
        assert!(!view.can_request(0, Mode::new(1024, 768).unwrap(), true));
        let now = Instant::now();
        view.pending = Some((hd, now));
        assert!(!view.can_request(0, hd, true));
        view.expire(now);
        assert!(view.failed && view.can_request(0, hd, true));
        view.pending = Some((hd, now + CONFIRM_TIMEOUT));
        view.observe(&json!({"name":"sync_peer_info"}), 0, Some(target));
        assert!(view.pending.is_none() && !view.failed);
        assert_eq!(view.original, Mode::new(1920, 1080));
        assert!(!view.can_request(0, hd, true));
        view.observe(&json!({"name":"follow_current_display"}), 1, Some(current));
        assert!(view.modes.is_empty());
    }

    #[test]
    fn retina_and_zoom_use_logical_and_physical_pixels_respectively() {
        let mut view = View::default();
        let info = json!({"name":"peer_info","platform":"Mac OS",
            "displays":[{"scaled_width":1440,"original_width":1440,"original_height":900}],
            "resolutions": r#"[{"width":1440,"height":900}]"#});
        view.observe(
            &info,
            0,
            Some(Display {
                x: 0,
                y: 0,
                width: 2880,
                height: 1800,
            }),
        );
        assert_eq!(view.current, Mode::new(1440, 900));
        assert_eq!(view.modes.first(), view.current.as_ref());
        view.observe(
            &json!({"name":"switch_display"}),
            0,
            Some(Display {
                x: 0,
                y: 0,
                width: 2560,
                height: 1600,
            }),
        );
        assert_eq!(view.current, Mode::new(1280, 800));
        assert_eq!(view.original, Mode::new(1440, 900));
        let frame = egui::vec2(2880., 1800.);
        let area = egui::vec2(960., 820.);
        assert_eq!(view.size(frame, area, 2.), egui::vec2(960., 600.));
        view.zoom = Some(100);
        assert_eq!(view.size(frame, area, 2.), egui::vec2(1440., 900.));
    }

    #[test]
    fn fullscreen_eats_both_halves_of_local_shortcut_and_ignores_repeat() {
        let key = |pressed, repeat, modifiers| egui::Event::Key {
            key: egui::Key::F11,
            physical_key: None,
            pressed,
            repeat,
            modifiers,
        };
        let modified = key(true, false, egui::Modifiers::CTRL);
        let mut input = vec![key(true, false, egui::Modifiers::NONE), modified.clone()];
        assert!(take_fullscreen_key(&mut input));
        assert_eq!(input, vec![modified]);
        let mut input = vec![
            key(true, true, egui::Modifiers::NONE),
            key(false, false, egui::Modifiers::NONE),
        ];
        assert!(!take_fullscreen_key(&mut input));
        assert!(input.is_empty());
    }
}
