use crate::{backend::text, theme};
use eframe::egui::{self, Context, Ui};
use engine::flutter_ffi as api;
use serde_json::Value;
use uuid::Uuid;

#[derive(Default)]
pub(super) struct Tools {
    pub show_chat: bool,
    messages: Vec<String>,
    draft: String,
    terminal: String,
    command: String,
    terminal_ready: bool,
    local: String,
    remote: String,
    port: Option<i32>,
    port_error: bool,
}

impl Tools {
    pub fn event(&mut self, e: &Value) {
        if text(e, "name") == "chat_client_mode" {
            self.add_message(text(e, "text").chars().take(4096).collect());
            self.show_chat = true;
            return;
        }
        match text(e, "type") {
            "opened" => self.terminal_ready = e["success"] == true,
            "data" => {
                if let Ok(bytes) = engine::common::decode64(text(e, "data")) {
                    self.terminal.push_str(&String::from_utf8_lossy(&bytes));
                    if self.terminal.len() > 256 * 1024 {
                        let cut = self.terminal.len() - 128 * 1024;
                        let at = self
                            .terminal
                            .char_indices()
                            .find(|(i, _)| *i >= cut)
                            .map(|(i, _)| i)
                            .unwrap_or(cut);
                        self.terminal.drain(..at);
                    }
                }
            }
            "closed" | "error" => self.terminal_ready = false,
            _ => {}
        }
    }

    fn add_message(&mut self, value: String) {
        if self.messages.len() >= 100 {
            self.messages.remove(0);
        }
        self.messages.push(value);
    }

    pub fn toolbar(&mut self, ui: &mut Ui, id: Uuid, current: usize, remote_cursor: &mut bool) {
        ui.menu_button("画质", |ui| {
            for (label, mode) in [("流畅", "low"), ("均衡", "balanced"), ("高画质", "best")]
            {
                if ui.button(label).clicked() {
                    api::session_set_image_quality(id, mode.into());
                    ui.close();
                }
            }
            ui.separator();
            let option = |name: &str| api::session_get_option(id, name.into()).unwrap_or_default();
            let selected =
                engine::native::fps_preference(&option("directdesk-fps"), &option("custom-fps"));
            if ui
                .selectable_label(selected.is_none(), "自动帧率")
                .clicked()
            {
                api::session_set_custom_fps(id, 0);
                ui.close();
            }
            for fps in [15, 30, 60] {
                if ui
                    .selectable_label(selected == Some(fps), format!("{fps} FPS"))
                    .clicked()
                {
                    api::session_set_custom_fps(id, fps);
                    ui.close();
                }
            }
        });
        ui.menu_button("工具", |ui| {
            if ui.button("刷新画面").clicked() {
                api::session_refresh(id, current);
                ui.close();
            }
            if ui.button("发送 Ctrl + Alt + Del").clicked() {
                api::session_ctrl_alt_del(id);
                ui.close();
            }
            if ui.button("锁定远端屏幕").clicked() {
                api::session_lock_screen(id);
                ui.close();
            }
            for (key, label) in [
                ("disable-audio", "静音"),
                ("disable-clipboard", "关闭剪贴板同步"),
            ] {
                let mut enabled = api::session_get_toggle_option(id, key.into()).unwrap_or(false);
                if ui.checkbox(&mut enabled, label).changed() {
                    api::session_toggle_option(id, key.into());
                }
            }
            if ui.checkbox(remote_cursor, "显示远端光标").changed() {
                api::session_toggle_option(id, "show-remote-cursor".into());
            }
            let mut recording = api::session_get_is_recording(id).0;
            if ui.checkbox(&mut recording, "录制会话").changed() {
                api::session_record_screen(id, recording);
            }
        });
        if ui.selectable_label(self.show_chat, "聊天").clicked() {
            self.show_chat = !self.show_chat;
        }
    }

    pub fn chat(&mut self, ctx: &Context, id: Uuid) {
        if !self.show_chat {
            return;
        }
        egui::SidePanel::right(egui::Id::new(("chat", id))).show(ctx, |ui| {
            ui.horizontal(|ui| {
                theme::label(ui, "会话消息");
                if ui.button("关闭").clicked() {
                    self.show_chat = false;
                }
            });
            egui::ScrollArea::vertical()
                .max_height((ui.available_height() - 96.).max(60.))
                .stick_to_bottom(true)
                .show(ui, |ui| {
                    for m in &self.messages {
                        ui.label(m);
                    }
                });
            ui.add(
                egui::TextEdit::singleline(&mut self.draft)
                    .char_limit(4096)
                    .desired_width(ui.available_width()),
            );
            if theme::primary(ui, "发送").clicked() && !self.draft.trim().is_empty() {
                let msg = std::mem::take(&mut self.draft);
                self.add_message(format!("我 · {msg}"));
                api::session_send_chat(id, msg);
            }
        });
    }

    pub fn terminal(&mut self, ui: &mut Ui, id: Uuid) {
        ui.horizontal(|ui| {
            theme::badge(
                ui,
                if self.terminal_ready {
                    "已连接"
                } else {
                    "等待终端"
                },
                self.terminal_ready,
            );
            if ui.button("中断").clicked() {
                api::session_send_terminal_input(id, 1, "\u{3}".into());
            }
        });
        egui::ScrollArea::both()
            .stick_to_bottom(true)
            .max_height((ui.available_height() - 60.).max(60.))
            .show(ui, |ui| {
                ui.monospace(&self.terminal);
            });
        ui.horizontal(|ui| {
            let response = ui.add(
                egui::TextEdit::singleline(&mut self.command)
                    .hint_text("输入命令")
                    .desired_width(ui.available_width() - 110.),
            );
            if self.terminal_ready
                && ((response.lost_focus() && ui.input(|i| i.key_pressed(egui::Key::Enter)))
                    || ui.button("发送").clicked())
            {
                self.command.push('\r');
                api::session_send_terminal_input(id, 1, std::mem::take(&mut self.command));
                response.request_focus();
            }
        });
    }

    pub fn tunnel(&mut self, ui: &mut Ui, id: Uuid) {
        theme::card(ui, |ui| {
            theme::label(ui, "TCP 隧道");
            if let Some(port) = self.port {
                ui.label(format!("本机 {port} → 远端 {}", self.remote));
                if ui.button("移除转发").clicked() {
                    api::session_remove_port_forward(id, port);
                    self.port = None;
                }
            } else {
                ui.horizontal(|ui| {
                    ui.label("本地端口");
                    ui.add(
                        egui::TextEdit::singleline(&mut self.local)
                            .char_limit(5)
                            .desired_width(100.),
                    );
                    ui.label("对方端口");
                    ui.add(
                        egui::TextEdit::singleline(&mut self.remote)
                            .char_limit(5)
                            .desired_width(100.),
                    );
                });
                if theme::primary(ui, "建立转发").clicked() {
                    let port = |s: &str| s.parse::<u16>().ok().filter(|p| *p != 0).map(i32::from);
                    if let (Some(local), Some(remote)) = (port(&self.local), port(&self.remote)) {
                        api::session_add_port_forward(id, local, String::new(), remote);
                        self.port = Some(local);
                        self.port_error = false;
                    } else {
                        self.port_error = true;
                    }
                }
                if self.port_error {
                    ui.colored_label(theme::ERROR, "请输入 1 到 65535 之间的端口号");
                }
            }
        });
    }
}
