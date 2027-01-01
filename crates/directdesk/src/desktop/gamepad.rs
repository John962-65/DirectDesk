//! Controller input is scoped to the active, focused viewer.
mod source;

use super::input;
use crate::theme;
use eframe::egui::{self, Context, Modifiers, Ui};
use engine::{
    flutter_ffi as api,
    native::gamepad::{self, Report},
};
use source::Source;
use std::time::{Duration, Instant};
use uuid::Uuid;

#[derive(Default, PartialEq, Eq, Clone, Copy)]
enum Mode {
    #[default]
    Off,
    Keys,
    Native,
}

const KEYS: [&str; 19] = [
    "SPACE", "ENTER", "ESCAPE", "TAB", "LEFT", "RIGHT", "UP", "DOWN", "A", "D", "W", "S", "J", "K",
    "L", "E", "Q", "F", "R",
];
const PRESET: [usize; 4] = [0, 2, 12, 13];

#[derive(Default)]
pub(super) struct Controller {
    mode: Mode,
    source: Option<Source>,
    next: Option<Instant>,
    last: Option<(Report, Instant)>,
    keys: u32,
    mapping: Option<[usize; 4]>,
    pub supported: bool,
    disconnected: bool,
}

fn mapped(report: Report, mapping: [usize; 4]) -> u32 {
    let down = |button: u32| report.buttons & (1 << button) != 0;
    let [x, y, _, _] = report.sticks;
    let mut keys = 0;
    for (button, key) in mapping.into_iter().enumerate() {
        if down(button as u32) {
            keys |= 1 << key;
        }
    }
    for (key, pressed) in [
        (4, down(13)),
        (5, down(14)),
        (6, down(11)),
        (7, down(12)),
        (8, x < -13000),
        (9, x > 13000),
        (10, y < -13000),
        (11, y > 13000),
        (15, down(10)),
        (16, down(9)),
        (1, down(6)),
        (3, down(4)),
    ] {
        if pressed {
            keys |= 1 << key;
        }
    }
    keys
}

impl Controller {
    pub fn menu(&mut self, ui: &mut Ui, id: Uuid, allowed: bool) {
        ui.menu_button("手柄", |ui| {
            ui.set_min_width(230.);
            let mut mode = self.mode;
            ui.radio_value(&mut mode, Mode::Off, "关闭");
            ui.add_enabled_ui(allowed, |ui| {
                ui.radio_value(&mut mode, Mode::Keys, "映射为键盘");
                ui.add_enabled_ui(self.supported, |ui| {
                    ui.radio_value(&mut mode, Mode::Native, "原生手柄透传");
                });
            });
            if !self.supported {
                theme::note(ui, "远端未提供虚拟手柄，可用按键映射。");
            }
            if mode != self.mode {
                self.release(id);
                self.mode = mode;
                self.disconnected = false;
                self.source = (mode != Mode::Off).then(Source::open).flatten();
                self.next = None;
            }
            if mode == Mode::Off {
                return;
            }
            if self.source.is_none() {
                theme::note(ui, "无法打开手柄接口，请检查 SDL2 和设备权限。");
            } else if self.disconnected {
                theme::note(ui, "等待接入手柄");
            } else {
                theme::note(ui, "仅控制当前会话，离开窗口会释放按键。");
            }
            if mode == Mode::Keys {
                let mapping = self.mapping.get_or_insert_with(|| {
                    let saved = api::main_get_local_option("directdesk-controller-keys".into()).0;
                    parse_mapping(&saved).unwrap_or(PRESET)
                });
                let previous = *mapping;
                ui.separator();
                theme::note(ui, "左摇杆 WASD · 十字键方向键 · LB / RB 对应 Q / E");
                for (index, name) in ["A", "B", "X", "Y"].iter().enumerate() {
                    egui::ComboBox::from_label(*name)
                        .selected_text(KEYS[mapping[index]])
                        .show_ui(ui, |ui| {
                            for (i, key) in KEYS.iter().enumerate() {
                                ui.selectable_value(&mut mapping[index], i, *key);
                            }
                        });
                }
                if ui.button("恢复默认按键").clicked() {
                    *mapping = PRESET;
                }
                if previous != *mapping {
                    api::main_set_local_option(
                        "directdesk-controller-keys".into(),
                        mapping.map(|i| KEYS[i]).join(","),
                    );
                }
            }
        });
    }

    fn update_keys(&mut self, id: Uuid, next: u32) {
        for (i, name) in KEYS.iter().enumerate() {
            if (self.keys ^ next) & (1 << i) != 0 {
                input::key(
                    id,
                    &format!("VK_{name}"),
                    next & (1 << i) != 0,
                    Modifiers::NONE,
                );
            }
        }
        self.keys = next;
    }

    pub fn release(&mut self, id: Uuid) {
        if self.last.take().is_some() && self.mode == Mode::Native {
            gamepad::send(id, None);
        }
        if self.keys != 0 {
            self.update_keys(id, 0);
        }
    }

    pub fn poll(&mut self, ctx: &Context, id: Uuid, control: bool) {
        if !control || !ctx.input(|i| i.focused) || self.mode == Mode::Off {
            self.release(id);
            return;
        }
        let Some(source) = &mut self.source else {
            return;
        };
        let now = Instant::now();
        if let Some(next) = self.next.filter(|&next| next > now) {
            ctx.request_repaint_after(next - now);
            return;
        }
        let report = source.poll();
        self.disconnected = report.is_none();
        let interval = Duration::from_millis(if self.disconnected { 750 } else { 8 });
        self.next = Some(now + interval);
        ctx.request_repaint_after(interval);
        let Some(report) = report else {
            self.release(id);
            return;
        };
        if self.last.is_some_and(|(old, at)| {
            old == report && now.duration_since(at) < Duration::from_millis(150)
        }) {
            return;
        }
        self.last = Some((report, now));
        match self.mode {
            Mode::Native if self.supported => {
                gamepad::send(id, Some(report));
            }
            Mode::Keys => self.update_keys(id, mapped(report, self.mapping.unwrap_or(PRESET))),
            _ => self.release(id),
        }
    }
}

fn parse_mapping(saved: &str) -> Option<[usize; 4]> {
    let mut names = saved.split(',');
    let mut keys = [0; 4];
    for key in &mut keys {
        let name = names.next()?;
        *key = KEYS.iter().position(|&k| k == name)?;
    }
    names.next().is_none().then_some(keys)
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn mapping_is_bounded_and_merges_overlapping_buttons() {
        assert_eq!(parse_mapping("SPACE,ESCAPE,J,K"), Some(PRESET));
        assert_eq!(parse_mapping("SPACE,ESCAPE,J,invalid"), None);
        assert_eq!(parse_mapping("A,B"), None);
        assert_eq!(parse_mapping("J,J,J,J,J"), None);
        let mut report = Report {
            buttons: 3,
            sticks: [400, -700, 0, 0],
            ..Default::default()
        };
        assert_eq!(mapped(report, [0; 4]), 1);
        report.buttons = 1;
        assert_eq!(mapped(report, [0; 4]), 1);
        report.buttons = 0;
        report.sticks[1] = -30000;
        assert_eq!(mapped(report, PRESET), 1 << 10);
        assert_eq!(mapped(Report::default(), PRESET), 0);
    }
}
