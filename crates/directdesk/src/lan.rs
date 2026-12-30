use crate::{
    backend::{list, text, Backend},
    desktop::files::dropped,
    theme,
};
use eframe::egui::{self, Context, Ui};
use serde_json::{json, Value};
use std::{path::PathBuf, time::Duration};

pub struct Lan {
    status: Value,
    edge: String,
    login: bool,
    forget: bool,
    selection: Option<Vec<PathBuf>>,
    choose: bool,
    prompt: String,
}

impl Default for Lan {
    fn default() -> Self {
        Self {
            status: Value::Null,
            edge: "right".into(),
            login: true,
            forget: false,
            selection: None,
            choose: false,
            prompt: String::new(),
        }
    }
}

fn phase_label(phase: &str) -> &'static str {
    match phase {
        "idle" => "等待发现",
        "port" => "局域网端口不可用",
        "locked" => "等待桌面解锁",
        "starting" => "正在启动",
        "discovering" => "正在发现附近设备",
        "connecting" => "正在连接",
        "confirm" => "等待两端核对",
        "waiting" => "等待对方上线",
        "authorizing" => "等待系统授权",
        "online" => "跨屏已连接",
        "policy" => "检查键鼠控制权限",
        "network" => "等待局域网",
        "paused" => "跨屏已暂停",
        _ => "跨屏已关闭",
    }
}

impl Lan {
    pub fn interval(&self, visible: bool) -> Duration {
        if self.status["enabled"] == true {
            Duration::from_millis(if visible || !self.status["files"]["transfer"].is_null() {
                240
            } else {
                480
            })
        } else if visible {
            Duration::from_secs(1)
        } else {
            Duration::from_secs(4)
        }
    }

    pub fn failed(&mut self, key: &str) {
        if key == "lan_begin_selection" {
            self.selection = None;
        }
    }

    pub fn receive(&mut self, key: &str, status: Value, ctx: &Context, backend: &mut Backend) {
        let pending = text(&status["pending"], "ticket");
        let files = &status["files"];
        let incoming = text(&files["transfer"], "stage") == "incoming";
        let prompt = if incoming {
            text(&files["transfer"], "id")
        } else if files["copied"].is_array() {
            text(files, "selection")
        } else {
            pending
        };
        if self.prompt != prompt {
            self.prompt = prompt.to_owned();
            if !self.prompt.is_empty() {
                self.login = true;
                ctx.send_viewport_cmd(egui::ViewportCommand::Minimized(false));
                ctx.send_viewport_cmd(egui::ViewportCommand::Focus);
            }
        }
        if let Some(edge) = status["edge"].as_str() {
            self.edge = edge.into();
        }
        if key == "lan_begin_selection" {
            ctx.send_viewport_cmd(egui::ViewportCommand::Minimized(false));
            ctx.send_viewport_cmd(egui::ViewportCommand::Focus);
            if let Some(paths) = self.selection.as_mut() {
                if paths.is_empty() {
                    *paths = rfd::FileDialog::new().pick_files().unwrap_or_default();
                }
                if paths.is_empty()
                    || paths.len() > 128
                    || paths
                        .iter()
                        .any(|p| !p.symlink_metadata().is_ok_and(|m| m.is_file()))
                {
                    backend.lan(
                        "lan_end_selection",
                        json!({"session":files["session"],"ticket":files["selection"]}),
                    );
                    if !paths.is_empty() {
                        backend.error = Some("请选择最多 128 个普通文件");
                    }
                    self.selection = None;
                }
            }
        } else if files["session"] != self.status["files"]["session"]
            || (!self.status["files"]["selection"].is_null()
                && self.status["files"]["selection"] != files["selection"])
        {
            self.selection = None;
        }
        let choose = files["choose"] == true;
        if choose && !self.choose && self.selection.is_none() {
            self.selection = Some(Vec::new());
            backend.lan("lan_begin_selection", json!({"session":files["session"]}));
        }
        self.choose = choose;
        self.status = status;
        ctx.request_repaint_after(self.interval(true));
    }

    pub fn show(&mut self, ui: &mut Ui, backend: &mut Backend) {
        let status = &self.status;
        let mut enabled = status["enabled"] == true;
        let phase = text(status, "phase");
        theme::card(ui, |ui| {
            ui.horizontal(|ui| {
                theme::label(ui, "局域网独立跨屏");
                theme::badge(
                    ui,
                    if status["active"] == true {
                        "正在跨屏"
                    } else {
                        phase_label(phase)
                    },
                    phase == "online",
                );
            });
            if ui.checkbox(&mut enabled, "启用鼠标跨屏").changed() {
                backend.lan("lan_enable", json!({"enabled":enabled}));
            }
            theme::note(
                ui,
                "两台电脑接入同一局域网并开启跨屏。用哪台电脑的鼠标，就在哪台电脑上发起配对。",
            );
            if let Some(name) = status["local"].as_str() {
                ui.label(format!("本机 · {name}"));
            }
            if let Some(issue) = status["issue"].as_str() {
                ui.colored_label(
                    theme::ERROR,
                    match issue {
                        "keyring" => "系统凭据库暂不可用",
                        "login" => "请检查登录启动项权限",
                        "storage" => "无法保存跨屏设置",
                        "connect" => "连接失败，请检查局域网和防火墙",
                        "declined" => "已拒绝配对，可在使用鼠标的一端重新发起。",
                        "expired" => "配对请求已过期，请重新配对。",
                        _ => "暂时无法启动跨屏，请检查系统输入权限",
                    },
                );
            }
        });
        if !enabled {
            return;
        }
        if let Some(peer) = status["peer"].as_str() {
            theme::card(ui, |ui| {
                theme::label(ui, peer);
                if status["edge"].is_string() {
                    if theme::direction(ui, &mut self.edge) {
                        backend.lan("lan_direction", json!({"edge":self.edge}));
                    }
                    theme::note(
                        ui,
                        "鼠标在相应屏幕边缘停留约 180 毫秒即可跨屏，从交界处移回。",
                    );
                } else {
                    theme::note(ui, "这台电脑接收对方的鼠标输入，键盘可单独授权。");
                }
                let keys = &status["keyboard"];
                let mut keyboard = keys["enabled"] == true;
                let available = phase == "online" && keys["peer"].is_boolean();
                ui.horizontal_wrapped(|ui| {
                    if ui
                        .add_enabled(
                            keyboard || available,
                            egui::Checkbox::new(&mut keyboard, "键盘跟随鼠标"),
                        )
                        .changed()
                    {
                        backend.lan(
                            "lan_keyboard",
                            json!({"session":status["files"]["session"],"enabled":keyboard}),
                        );
                    }
                    if keys["active"] == true {
                        theme::badge(ui, "键鼠已联动", true);
                        if status["edge"].is_string() {
                            theme::note(ui, "移回或按 Esc 返回本机");
                        }
                    } else if phase == "online" {
                        let hint = if !available {
                            "请确认双方已升级至支持键盘的版本"
                        } else if keyboard {
                            "等待对方允许键盘控制"
                        } else if keys["peer"] == true {
                            "对方已开启，请在本机确认"
                        } else {
                            "需在两台电脑上分别确认"
                        };
                        theme::note(ui, hint);
                    }
                });
                let mut login = status["login"] == true;
                if ui.checkbox(&mut login, "登录桌面后自动连接").changed() {
                    backend.lan("lan_login", json!({"enabled":login}));
                }
                ui.horizontal(|ui| {
                    if ui.button("重新连接").clicked() {
                        backend.lan("lan_retry", json!({}));
                    }
                    if ui.button("取消配对").clicked() {
                        self.forget = true;
                    }
                });
                if self.forget {
                    ui.horizontal(|ui| {
                        if ui.button("保留配对").clicked() {
                            self.forget = false;
                        }
                        if ui.button("确认取消配对").clicked() {
                            backend.lan("lan_forget", json!({}));
                            self.forget = false;
                        }
                    });
                }
            });
        } else {
            theme::card(ui, |ui| {
                ui.horizontal(|ui| {
                    theme::label(ui, "附近设备");
                    if ui.button("重新发现").clicked() {
                        backend.lan("lan_discover", json!({}));
                    }
                    if let Some(left) = status["discovery"].as_u64() {
                        theme::note(ui, format!("剩余 {left} 秒"));
                    }
                });
                theme::note(ui, "选择对方屏幕相对本机的位置，配对后用本机鼠标控制对方。");
                theme::direction(ui, &mut self.edge);
                for device in list(status, "nearby") {
                    ui.push_id(text(device, "id"), |ui| {
                        ui.horizontal(|ui| {
                            ui.label(text(device, "name"));
                            if ui
                                .add_enabled(phase == "discovering", egui::Button::new("配对"))
                                .clicked()
                            {
                                backend.lan(
                                    "lan_pair",
                                    json!({"device":device["id"],"edge":self.edge}),
                                );
                            }
                        })
                    });
                }
                if list(status, "nearby").is_empty() {
                    let hint = match phase {
                        "idle" => "请在两端点击「重新发现」，每次搜索持续 120 秒。",
                        "port" => "请检查 TCP 和 UDP 端口 45471 是否被占用。",
                        "network" => "请将两台电脑连接到同一个局域网。",
                        "discovering" => "等待对方开启发现。请确认两端的搜索倒计时都在进行。",
                        _ => "",
                    };
                    if !hint.is_empty() {
                        theme::note(ui, hint);
                    }
                }
            });
        }
        if phase == "online" {
            let files = &status["files"];
            let clip = &status["clipboard"];
            theme::card(ui, |ui| {
                let mut share = clip["enabled"] == true;
                let available = clip["allowed"] == true && clip["peer"].is_boolean();
                if ui
                    .add_enabled(
                        share || available,
                        egui::Checkbox::new(&mut share, "共享剪贴板"),
                    )
                    .changed()
                {
                    backend.lan(
                        "lan_clipboard",
                        json!({"session":files["session"], "enabled":share}),
                    );
                }
                let hint = if clip["allowed"] != true {
                    "请先在「安全与访问」中允许剪贴板访问。"
                } else if clip["peer"].is_null() {
                    "等待对方支持剪贴板，请确认两端都已升级。"
                } else if !share {
                    "两端开启后，双向同步新复制的文字和截图。文件发送前需确认。"
                } else if clip["peer"] != true {
                    "等待对方开启共享剪贴板。"
                } else if clip["active"] == true {
                    "剪贴板已共享。文件复制后请确认发送，在对方选择「接收到剪贴板」后粘贴。"
                } else {
                    "正在连接系统剪贴板。"
                };
                theme::note(ui, hint);
                if let Some(issue) = clip["notice"].as_str() {
                    match issue {
                        "skipped" => theme::note(ui, "内容过大或格式不支持，请用文件传输。"),
                        "denied" => theme::note(ui, "请在两端的「安全与访问」中允许文件传输。"),
                        "files" => theme::note(ui, "请等当前传输结束，再复制普通文件。"),
                        "failed" => theme::note(ui, "系统剪贴板不可用，请重试或重新开启共享。"),
                        _ => (),
                    }
                }
            });
            theme::card(ui, |ui| {
                theme::label(ui, "跨屏传文件");
                let available = status["keyboard"]["prompt"].is_null()
                    && clip["prompt"].is_null()
                    && files["allowed"] == true
                    && files["transfer"].is_null()
                    && self.selection.is_none();
                if ui
                    .add_enabled(available, egui::Button::new("选择文件"))
                    .clicked()
                {
                    self.selection = Some(Vec::new());
                    backend.lan("lan_begin_selection", json!({"session":files["session"]}));
                }
                theme::note(ui, "也可直接将文件拖入窗口。接收方确认保存位置后开始传输。");
                let transfer = &files["transfer"];
                if let Some(stage) = transfer["stage"].as_str() {
                    let total = transfer["total"].as_u64().unwrap_or_default();
                    let done = transfer["done"].as_u64().unwrap_or_default();
                    ui.label(match stage {
                        "sending" => "发送中",
                        "receiving" => "接收中",
                        _ => "等待确认",
                    });
                    ui.add(
                        egui::ProgressBar::new(done as f32 / total.max(1) as f32).show_percentage(),
                    );
                    if ui.button("取消传输").clicked() {
                        backend.lan(
                            "lan_cancel_files",
                            json!({"session":files["session"],"id":transfer["id"]}),
                        );
                    }
                }
                if let Some(notice) = files["notice"].as_str() {
                    ui.label(match notice {
                        "received" => "文件已接收",
                        "clipboard" if clip["notice"] == "pasted" => {
                            "文件已就绪，可在文件管理器中粘贴。"
                        }
                        "clipboard" => "已接收文件",
                        "sent" => "文件已发送",
                        "cancelled" => "传输已取消",
                        _ => "传输中止，请重试",
                    });
                }
            });
        }
    }

    pub fn dialogs(&mut self, ctx: &Context, backend: &mut Backend) {
        let status = &self.status;
        let pending = &status["pending"];
        if !pending.is_null() {
            egui::Modal::new("lan-pair".into()).show(ctx, |ui| {
                theme::label(ui, "核对两端的跨屏验证码");
                ui.label(format!("对方设备 · {}", text(pending, "name")));
                ui.heading(text(pending, "code"));
                let warning = if pending["edge"].is_null() {
                    "对方的鼠标将控制本机。若想用本机鼠标，请拒绝并从本机发起配对。"
                } else {
                    "本机的鼠标将控制对方。仅在两端验证码一致时确认。"
                };
                theme::note(ui, warning);
                ui.checkbox(&mut self.login, "登录桌面后自动连接");
                let approved = pending["approved"] == true;
                if approved {
                    ui.label("等待对方确认");
                }
                ui.horizontal(|ui| {
                    for (accept, label) in [(false, "拒绝"), (true, "一致，确认配对")] {
                        let button = egui::Button::new(label);
                        if ui.add_enabled(!accept || !approved, button).clicked() {
                            backend.lan(
                                "lan_confirm",
                                json!({
                                    "ticket": pending["ticket"],
                                    "accept": accept,
                                    "login": self.login,
                                }),
                            );
                        }
                    }
                });
            });
            return;
        }
        let files = &status["files"];
        let session = &files["session"];
        if session.is_null() {
            return;
        }
        if let Some(ticket) = status["keyboard"]["prompt"].as_str() {
            egui::Modal::new("lan-keyboard".into()).show(ctx, |ui| {
                theme::label(ui, &format!("与 {} 共用键盘", text(status, "peer")));
                if status["edge"].is_string() {
                    theme::note(ui, "鼠标跨到对方屏幕后，打字和快捷键都发给对方，可能包含密码。移回或按 Esc 返回本机。");
                } else {
                    theme::note(ui, "对方鼠标进入本机后，可用键盘打字、执行快捷键并操作当前桌面。");
                }
                theme::note(ui, "只对此配对生效，重连时自动恢复。可随时取消勾选。");
                ui.horizontal(|ui| {
                    for (accept, label) in [(false, "取消"), (true, "允许键盘控制")] {
                        if ui.button(label).clicked() {
                            backend.lan("lan_confirm_keyboard",json!({"session":session,"ticket":ticket,"accept":accept}));
                        }
                    }
                });
            });
            return;
        }
        let clip = &status["clipboard"];
        if let Some(ticket) = clip["prompt"].as_str() {
            egui::Modal::new("lan-clipboard".into()).show(ctx, |ui| {
                theme::label(ui, &format!("与 {} 共享剪贴板", text(status, "peer")));
                theme::note(
                    ui,
                    "双方开启后，新复制的文字和截图会自动发送给对方，可能包含密码等隐私。",
                );
                theme::note(ui, "仅对此配对生效，自动重连时继续共享。可随时取消勾选。");
                ui.horizontal(|ui| {
                    for (accept, label) in [(false, "取消"), (true, "允许共享剪贴板")] {
                        if ui.button(label).clicked() {
                            backend.lan(
                                "lan_confirm_clipboard",
                                json!({"session":session, "ticket":ticket, "accept":accept}),
                            );
                        }
                    }
                });
            });
            return;
        }
        let transfer = &files["transfer"];
        if transfer["stage"] == "incoming" {
            egui::Modal::new("lan-receive".into()).show(ctx, |ui| {
                theme::label(ui, &format!("{} 请求发送文件", text(status, "peer")));
                egui::ScrollArea::vertical()
                    .max_height(200.)
                    .show(ui, |ui| {
                        for item in list(transfer, "items") {
                            ui.label(format!("{} · {} 字节", text(item, "name"), item["size"]));
                        }
                    });
                ui.horizontal(|ui| {
                    if ui.button("拒绝接收").clicked() {
                        backend.lan(
                            "lan_cancel_files",
                            json!({"session":session,"id":transfer["id"]}),
                        );
                    }
                    if clip["active"] == true && ui.button("接收到剪贴板").clicked() {
                        backend.lan(
                            "lan_accept_clipboard_files",
                            json!({"session":session,"id":transfer["id"]}),
                        );
                    }
                    if theme::primary(ui, "保存到下载目录").clicked() {
                        backend.lan(
                            "lan_accept_files",
                            json!({"session":session,"id":transfer["id"],"directory":null}),
                        );
                    }
                    if ui.button("选择目录并接收").clicked() {
                        if let Some(folder) = rfd::FileDialog::new().pick_folder() {
                            backend.lan(
                                "lan_accept_files",
                                json!({"session":session,"id":transfer["id"],"directory":folder}),
                            );
                        }
                    }
                });
                if clip["active"] == true {
                    theme::note(
                        ui,
                        "接收到剪贴板的文件为临时副本，请在再次复制或断开跨屏前粘贴。",
                    );
                }
            });
        } else if !files["selection"].is_null()
            && (self.selection.is_some() || files["copied"].is_array())
        {
            let paths = if files["copied"].is_array() {
                &[][..]
            } else {
                self.selection.as_deref().unwrap_or_default()
            };
            let mut sent = false;
            egui::Modal::new("lan-send".into()).show(ctx, |ui| {
                theme::label(ui, &format!("发送至 {}", text(status, "peer")));
                if files["copied"].is_array() {
                    theme::note(ui, "已复制以下文件，确认后发送给对方。");
                }
                egui::ScrollArea::vertical()
                    .max_height(200.)
                    .show(ui, |ui| {
                        for name in list(files, "copied").iter().filter_map(Value::as_str) {
                            ui.label(name);
                        }
                        for path in paths {
                            ui.label(
                                path.file_name()
                                    .unwrap_or_default()
                                    .to_string_lossy()
                                    .as_ref(),
                            );
                        }
                    });
                ui.horizontal(|ui| {
                    let ticket = &files["selection"];
                    if ui.button("取消").clicked() {
                        sent = backend.lan(
                            "lan_end_selection",
                            json!({
                                "session": session, "ticket": ticket,
                            }),
                        );
                    }
                    if theme::primary(ui, "确认发送").clicked() {
                        let selected: Vec<_> = paths
                            .iter()
                            .filter_map(|path| {
                                let meta = path.symlink_metadata().ok()?;
                                meta.is_file()
                                    .then(|| json!({"path": path, "size": meta.len()}))
                            })
                            .collect();
                        if selected.len() == paths.len() {
                            sent = backend.lan(
                                "lan_send_files",
                                json!({
                                    "session": session, "ticket": ticket, "selected": selected,
                                }),
                            );
                        } else {
                            backend.error = Some("文件已变更，请重新选择");
                        }
                    }
                });
            });
            if sent {
                self.selection = None;
            }
        }
    }

    pub fn drop_target(&self) -> Option<(crate::drop_zone::Destination, bool)> {
        let files = &self.status["files"];
        let id = text(files, "session").parse().ok()?;
        (files["allowed"] == true
            && self.selection.is_none()
            && files["transfer"].is_null()
            && files["selection"].is_null()
            && self.status["clipboard"]["prompt"].is_null()
            && self.status["keyboard"]["prompt"].is_null())
        .then_some((
            crate::drop_zone::Destination::Lan(id),
            files["edge_drop"] == true,
        ))
    }

    pub fn drop_files(&mut self, ctx: &Context, backend: &mut Backend) {
        self.select(dropped(ctx), backend);
    }

    pub fn select(&mut self, paths: Vec<std::path::PathBuf>, backend: &mut Backend) {
        let files = &self.status["files"];
        if !paths.is_empty()
            && self.drop_target().is_some()
            && backend.lan("lan_begin_selection", json!({"session":files["session"]}))
        {
            self.selection = Some(paths);
        }
    }
}
