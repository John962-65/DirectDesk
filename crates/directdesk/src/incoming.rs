use crate::{backend::text, theme};
use eframe::egui::{self, Context, ViewportCommand};
use engine::flutter_ffi as api;
use serde_json::Value;
use std::{
    collections::HashMap,
    sync::mpsc::Receiver,
    time::{Duration, Instant, SystemTime, UNIX_EPOCH},
};

enum Action {
    Approve,
    Permission(&'static str, bool),
}

struct Confirmation {
    id: i32,
    peer: String,
    action: Action,
    clicked: Duration,
    due: Instant,
}

pub struct Incoming {
    events: Receiver<Value>,
    pending: Option<Confirmation>,
    connected: bool,
    notice: Option<&'static str>,
    messages: Vec<(i32, String)>,
    replies: HashMap<i32, String>,
}

impl Incoming {
    pub fn new(events: Receiver<Value>) -> Self {
        Self {
            events,
            pending: None,
            connected: false,
            notice: None,
            messages: Vec::new(),
            replies: HashMap::new(),
        }
    }

    fn confirm(&mut self, ctx: &Context, id: i32, peer: &str, action: Action) {
        if self.pending.is_some() {
            return;
        }
        let Ok(clicked) = SystemTime::now().duration_since(UNIX_EPOCH) else {
            return;
        };
        api::cm_check_click_time(id);
        let wait = Duration::from_millis(125);
        self.pending = Some(Confirmation {
            id,
            peer: peer.into(),
            action,
            clicked,
            due: Instant::now() + wait,
        });
        ctx.request_repaint_after(wait);
    }

    fn apply(&mut self, clients: &[Value]) {
        if self.pending.as_ref().is_none_or(|p| p.due > Instant::now()) {
            return;
        }
        let Some(request) = self.pending.take() else {
            return;
        };
        let present = clients.iter().any(|c| {
            c["id"] == request.id
                && text(c, "peer_id") == request.peer
                && c["disconnected"] == false
        });
        if !present || request.clicked.as_millis() as f64 - api::cm_get_click_time() <= 120. {
            self.notice = Some("请使用本机鼠标确认请求");
            return;
        }
        self.notice = None;
        match request.action {
            Action::Approve => api::cm_login_res(request.id, true),
            Action::Permission(key, on) => api::cm_switch_permission(request.id, key.into(), on),
        }
    }
}

impl eframe::App for Incoming {
    fn update(&mut self, ctx: &Context, _frame: &mut eframe::Frame) {
        while let Ok(event) = self.events.try_recv() {
            match text(&event, "name") {
                "add_connection" => {
                    ctx.send_viewport_cmd(ViewportCommand::Minimized(false));
                    ctx.send_viewport_cmd(ViewportCommand::Focus);
                }
                "chat_server_mode" => {
                    if let Ok(id) = text(&event, "id").parse() {
                        if self.messages.len() >= 60 {
                            self.messages.remove(0);
                        }
                        self.messages
                            .push((id, text(&event, "text").chars().take(4096).collect()));
                    }
                }
                _ => {}
            }
        }
        let clients =
            serde_json::from_str::<Vec<Value>>(&api::cm_get_clients_state()).unwrap_or_default();
        self.apply(&clients);
        // Drafts belong to one authorized connection. A concurrent request or
        // a connection that reuses an ID must never inherit the text.
        let active = |id: i32| {
            clients
                .iter()
                .any(|c| c["id"] == id && c["authorized"] == true && c["disconnected"] == false)
        };
        self.replies.retain(|id, _| active(*id));
        self.messages.retain(|(id, _)| active(*id));
        if self.connected && clients.is_empty() {
            ctx.send_viewport_cmd(ViewportCommand::Close);
        }
        self.connected |= !clients.is_empty();
        ctx.request_repaint_after(Duration::from_millis(350));
        egui::CentralPanel::default().show(ctx, |ui| {
            egui::ScrollArea::vertical().show(ui, |ui| {
                theme::brand(ui);
                if clients.is_empty() {
                    theme::note(ui, "等待连接请求…");
                }
                if let Some(note) = self.notice {
                    ui.colored_label(theme::ERROR, note);
                }
                for client in &clients {
                    let Some(id) = client["id"].as_i64().and_then(|n| i32::try_from(n).ok()) else {
                        continue;
                    };
                    let peer = text(client, "peer_id");
                    let kind = if client["is_file_transfer"] == true {
                        "传输文件"
                    } else if client["is_terminal"] == true {
                        "使用终端"
                    } else if client["is_view_camera"] == true {
                        "访问摄像头"
                    } else if !text(client, "port_forward").is_empty() {
                        "建立 TCP 隧道"
                    } else {
                        "远程控制"
                    };
                    ui.push_id(id, |ui| {
                        theme::card(ui, |ui| {
                            theme::label(ui, kind);
                            ui.label(format!("请求方 ID  {peer}"));
                            ui.label(text(client, "name"));
                            if client["disconnected"] == true {
                                if ui.button("移除已断开的会话").clicked() {
                                    api::cm_remove_disconnected_connection(id);
                                }
                                return;
                            }
                            ui.horizontal_wrapped(|ui| {
                                for (name, label) in [
                                    ("keyboard", "键盘鼠标"),
                                    ("clipboard", "剪贴板"),
                                    ("file", "文件"),
                                    ("audio", "声音"),
                                ] {
                                    let mut enabled = client[name] == true;
                                    if ui.checkbox(&mut enabled, label).changed() {
                                        self.confirm(
                                            ctx,
                                            id,
                                            peer,
                                            Action::Permission(name, enabled),
                                        );
                                    }
                                }
                            });
                            if client["authorized"] == true {
                                if ui.button("断开会话").clicked() {
                                    api::cm_close_connection(id);
                                }
                                for (_, msg) in
                                    self.messages.iter().filter(|(c, _)| *c == id).rev().take(5)
                                {
                                    ui.label(msg);
                                }
                                ui.horizontal(|ui| {
                                    let draft = self.replies.entry(id).or_default();
                                    ui.text_edit_singleline(draft);
                                    if ui.button("发送").clicked() && !draft.is_empty() {
                                        api::cm_send_chat(id, std::mem::take(draft));
                                    }
                                });
                            } else {
                                theme::note(ui, "请先核对对方身份和请求的权限。");
                                ui.horizontal(|ui| {
                                    if theme::primary(ui, "接受").clicked() {
                                        self.confirm(ctx, id, peer, Action::Approve);
                                    }
                                    if ui.button("拒绝").clicked() {
                                        if self.pending.as_ref().is_some_and(|p| p.id == id) {
                                            self.pending = None;
                                        }
                                        api::cm_login_res(id, false);
                                    }
                                });
                            }
                        })
                    });
                }
            });
        });
    }
}
