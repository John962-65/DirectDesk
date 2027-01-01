use crate::{backend::text, theme};
use eframe::egui::{self, Context, Ui};
use engine::flutter_ffi as api;
use serde_json::Value;
use uuid::Uuid;

#[derive(Default)]
pub(super) struct Tools {
    pub show_chat: bool,
    pub secure: bool,
    clipboard_denied: bool,
    files_denied: bool,
    clipboard_notice: Option<&'static str>,
    pub clipboard: engine::native::FileClipboard,
    pub playback: super::video::Playback,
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

    fn quality(&self, ui: &mut Ui, id: Uuid, metrics: &super::Metrics) {
        let button = ui.button("画质");
        egui::Popup::menu(&button)
            .close_behavior(egui::PopupCloseBehavior::CloseOnClickOutside)
            .width(300.)
            .show(|ui| {
                ui.spacing_mut().item_spacing.y = 7.;
                let quality = api::session_get_image_quality(id).unwrap_or_default();
                let quality = if quality.is_empty() {
                    "balanced"
                } else {
                    &quality
                };
                let mut selected_quality = quality;
                ui.horizontal(|ui| {
                    for (label, mode) in [("流畅", "low"), ("均衡", "balanced"), ("高画质", "best")]
                    {
                        ui.radio_value(&mut selected_quality, mode, label);
                    }
                });
                if selected_quality != quality {
                    api::session_set_image_quality(id, selected_quality.into());
                }
                ui.separator();
                ui.strong("目标帧率");
                let option =
                    |name: &str| api::session_get_option(id, name.into()).unwrap_or_default();
                let fps = engine::native::fps_preference(
                    &option("directdesk-fps"),
                    &option("custom-fps"),
                );
                let mut selected_fps = fps;
                egui::Grid::new("frame_rate")
                    .num_columns(3)
                    .spacing([12., 7.])
                    .show(ui, |ui| {
                        ui.radio_value(&mut selected_fps, None, "自动");
                        for rate in [15, 30, 60, 90, 120] {
                            if rate == 60 {
                                ui.end_row();
                            }
                            ui.radio_value(&mut selected_fps, Some(rate), format!("{rate} FPS"));
                        }
                    });
                if selected_fps != fps {
                    api::session_set_custom_fps(id, selected_fps.unwrap_or(0));
                }
                ui.separator();
                Self::color(ui, id, metrics);
                self.playback.show(ui, &metrics.fps);
                if let Some(limit) = metrics.decoder_limit {
                    theme::note(ui, format!("本机解码调节 · 暂时请求上限 {limit} FPS"));
                } else {
                    theme::note(ui, "静止画面按需更新，拥塞时自动降帧。");
                }
                if selected_fps.is_some_and(|fps| fps > 60) {
                    theme::note(ui, "高帧率取决于双方设备性能、屏幕刷新率和带宽。");
                }
            });
    }

    fn color(ui: &mut Ui, id: Uuid, metrics: &super::Metrics) {
        let get = |key: &str| api::session_get_option(id, key.into()).unwrap_or_default();
        let mut full = get("i444") == "Y";
        if ui
            .checkbox(&mut full, "真彩 4:4:4")
            .on_hover_text("优先保留彩色文字和细线。使用 VP9 或 AV1，需要双方支持，帧率可能下降。")
            .changed()
        {
            let codec = get("codec-preference");
            let (next, previous) = color_codec(full, &codec, &get("directdesk-color-previous"));
            api::session_peer_option(id, "directdesk-color-previous".into(), previous);
            api::session_peer_option(id, "codec-preference".into(), next);
            api::session_peer_option(
                id,
                "i444".into(),
                if full { "Y".into() } else { String::new() },
            );
            api::session_change_prefer_codec(id);
        }
        if full {
            theme::note(
                ui,
                match metrics.chroma.as_str() {
                    "4:4:4" => "已协商 4:4:4",
                    "4:2:0" => "当前为 4:2:0，等待双方协商真彩",
                    _ => "正在获取色彩采样状态",
                },
            );
        }
    }

    pub fn permissions(&mut self, id: Uuid, event: &Value) {
        if event.get("clipboard").is_some() {
            self.clipboard_denied = text(event, "clipboard") != "true";
        }
        if event.get("file").is_some() {
            self.files_denied = text(event, "file") != "true";
        }
        if self.clipboard_denied || self.files_denied {
            self.clipboard.enable(id, false);
        }
    }

    pub fn clipboard_menu(&mut self, ui: &mut Ui, id: Uuid, control: bool) {
        let permitted = self.secure && control && !self.clipboard_denied;
        let mut enabled = permitted
            && !api::session_get_toggle_option(id, "disable-clipboard".into()).unwrap_or(true);
        let button = ui
            .add(egui::Button::selectable(enabled, "剪贴板"))
            .on_hover_text(if enabled {
                "正在共享文字和图片"
            } else {
                "剪贴板同步已暂停"
            });
        let menu = egui::Popup::menu(&button);
        if !menu.is_open() {
            self.clipboard_notice = None;
        }
        menu.width(296.)
            .close_behavior(egui::PopupCloseBehavior::CloseOnClickOutside)
            .show(|ui| {
                ui.spacing_mut().item_spacing.y = 7.;
                theme::label(ui, "共享剪贴板");
                if !permitted {
                    theme::note(
                        ui,
                        if self.secure {
                            "需要对方允许键鼠控制和剪贴板访问。"
                        } else {
                            "共享剪贴板需要加密连接。"
                        },
                    );
                    return;
                }
                if ui.checkbox(&mut enabled, "双向同步文字和图片").changed() {
                    if !enabled {
                        self.clipboard.enable(id, false);
                    }
                    self.clipboard_notice = None;
                    api::session_toggle_option(id, "disable-clipboard".into());
                }
                theme::note(
                    ui,
                    if enabled {
                        "仅当前远控标签同步新复制的内容。"
                    } else {
                        "已暂停共享，粘贴使用远端自己的剪贴板。"
                    },
                );
                if ui
                    .add_enabled(enabled, egui::Button::new("发送本机文字或图片"))
                    .on_hover_text("把连接前复制的文字或图片放到对方剪贴板")
                    .clicked()
                {
                    self.clipboard_notice = Some(if engine::native::send_clipboard(id) {
                        "已请求同步，受保护的内容会自动跳过。"
                    } else {
                        "无法同步，请检查权限后重试。"
                    });
                }
                if let Some(message) = self.clipboard_notice {
                    theme::note(ui, message);
                }
                ui.separator();
                let mut share = self.clipboard.state().active();
                if ui
                    .add_enabled(
                        enabled && !self.files_denied,
                        egui::Checkbox::new(&mut share, "双向文件剪贴板"),
                    )
                    .changed()
                {
                    self.clipboard.enable(id, share);
                }
                theme::note(
                    ui,
                    if self.files_denied {
                        "对方尚未允许文件传输。"
                    } else {
                        "文件共享仅限本次会话。每次最多 128 个普通文件，合计 256 MiB。"
                    },
                );
                if share
                    && ui
                        .add_enabled(
                            !self.clipboard.state().busy(),
                            egui::Button::new("发送剪贴板文件"),
                        )
                        .clicked()
                {
                    self.clipboard.paste(id);
                    ui.close();
                }
            });
    }

    pub fn toolbar(
        &mut self,
        ui: &mut Ui,
        id: Uuid,
        current: usize,
        cursor: &mut super::cursor::Cursor,
        metrics: &super::Metrics,
    ) {
        self.quality(ui, id, metrics);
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
            let mut muted =
                api::session_get_toggle_option(id, "disable-audio".into()).unwrap_or(false);
            if ui.checkbox(&mut muted, "静音").changed() {
                api::session_toggle_option(id, "disable-audio".into());
            }
            if ui.checkbox(&mut cursor.remote, "显示远端光标").changed() {
                api::session_toggle_option(id, "show-remote-cursor".into());
            }
            if !cursor.remote && !cursor.embedded {
                ui.checkbox(&mut cursor.use_shape, "使用远端光标样式")
                    .on_hover_text("关闭后使用本机系统指针，移动不必等待下一帧。");
            }
            let mut recording = api::session_get_is_recording(id).0;
            if ui.checkbox(&mut recording, "录制会话").changed() {
                api::session_record_screen(id, recording);
            }
        });
        use engine::native::ClipboardState;
        let state = self.clipboard.state();
        if state.active() {
            ui.ctx()
                .request_repaint_after(std::time::Duration::from_millis(100));
        }
        let progress;
        let status: &str = match state {
            ClipboardState::Off => "",
            ClipboardState::Opening => "正在连接文件剪贴板",
            ClipboardState::Ready => "文件剪贴板已连接",
            ClipboardState::Sending(p) => {
                progress = format!("正在发送文件 {p}%");
                &progress
            }
            ClipboardState::Receiving(p) => {
                progress = format!("正在接收文件 {p}%");
                &progress
            }
            ClipboardState::Copied => "已复制到本机，可粘贴",
            ClipboardState::Pasted => "已到远端，可右键粘贴",
            ClipboardState::Failed => "文件复制失败，请使用传输文件",
            ClipboardState::Unavailable => "文件剪贴板不可用，请检查双方版本和权限",
        };
        if !status.is_empty() {
            theme::note(ui, status);
        }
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

// VP9 is the baseline software codec. Prefer an existing AV1 choice and
// restore any explicit hardware preference when returning to motion mode.
fn color_codec(enable: bool, current: &str, previous: &str) -> (String, String) {
    if enable {
        let selected = if current == "av1" { "av1" } else { "vp9" };
        (selected.into(), current.into())
    } else {
        let restored = match previous {
            "h264" | "h265" | "vp8" | "vp9" | "av1" => previous,
            _ => "",
        };
        (restored.into(), String::new())
    }
}

#[test]
fn full_color_preserves_explicit_codec_and_restores_auto() {
    for codec in ["", "vp9", "av1", "h265", "h264", "vp8"] {
        let (enabled, saved) = color_codec(true, codec, "");
        assert_eq!(enabled, if codec == "av1" { "av1" } else { "vp9" });
        assert_eq!(
            color_codec(false, &enabled, &saved),
            (codec.into(), String::new())
        );
    }
    assert_eq!(color_codec(false, "vp9", "invalid").0, "");
}
