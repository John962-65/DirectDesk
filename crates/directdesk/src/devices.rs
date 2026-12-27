use crate::{
    backend::{list, text, Backend},
    settings::Signaling,
    theme,
};
use eframe::egui::{self, Color32, Ui};
use qrcodegen::{QrCode, QrCodeEcc};
use serde_json::{json, Value};
use std::time::{Duration, Instant};
use zeroize::Zeroizing;

#[derive(Default)]
pub struct Devices {
    status: Value,
    peers: Vec<Value>,
    pub trust: Value,
    pub key: String,
    network: String,
    name: String,
    signaling: Signaling,
    pasted: Zeroizing<String>,
    invite: Option<(QrCode, Instant)>,
    confirm_leave: bool,
    selected: String,
    ssh_user: String,
    mac: String,
    public_key: String,
    trust_confirm: bool,
    disconnect_confirm: bool,
}

fn path_label(link: &str) -> &'static str {
    match link {
        "lan" => "局域网",
        "p2p" => "P2P 直连",
        "relay" => "中继",
        "local" => "本机",
        "pending" => "等待直连",
        _ => "离线",
    }
}

pub fn route(peer: &Value) -> String {
    let link = text(peer, "link");
    let label = path_label(link);
    match (link, text(peer, "carrier")) {
        ("lan" | "p2p", carrier @ ("tcp" | "udp" | "kcp" | "quic" | "wg")) => {
            format!("{label} · {}", carrier.to_uppercase())
        }
        _ => label.into(),
    }
}

pub fn metrics(peer: &Value) -> String {
    let metric = |names: &[&str], unit: &str| {
        names
            .iter()
            .find_map(|name| peer[name].as_f64())
            .map(|x| format!("{x:.1} {unit}"))
            .unwrap_or_else(|| "—".into())
    };
    format!(
        "{}  ·  {} {}  ·  丢包 {}",
        route(peer),
        if peer["link"] == "relay" {
            "路由估算"
        } else {
            "隧道延迟"
        },
        metric(&["estimated_latency_ms", "latency_ms", "latency"], "ms"),
        metric(&["loss_percent", "loss"], "%")
    )
}

impl Devices {
    pub fn online(&self) -> bool {
        self.status["runtime"]["phase"] == "online"
    }
    pub fn managed(&self) -> bool {
        self.status["managed"] == true
    }
    pub fn phase_label(&self) -> &'static str {
        match text(&self.status["runtime"], "phase") {
            "online" => "私网在线",
            "starting" => "正在入网",
            "unpaired" => "私网未配对",
            "stopped" => "私网已暂停",
            "recovering" => "正在恢复连接",
            "error" => "私网连接失败",
            _ => "正在读取私网状态",
        }
    }
    pub fn snapshot(&mut self, status: Value) {
        self.status = status;
        if !self.online() {
            self.peers.clear();
            self.trust = Value::Null;
            self.key.clear();
            self.selected.clear();
            self.public_key.clear();
            self.ssh_user.clear();
            return;
        }
        for device in &mut self.peers {
            let Some(path) = list(&self.status["runtime"], "peers")
                .iter()
                .find(|p| p["device"] == device["id"])
            else {
                continue;
            };
            for key in [
                "link",
                "latency_ms",
                "estimated_latency_ms",
                "loss_percent",
                "carrier",
            ] {
                device[key] = path[key].clone();
            }
        }
    }
    pub fn peers(&mut self, peers: Value) {
        if !self.online() {
            return;
        }
        self.peers = peers.as_array().cloned().unwrap_or_default();
        self.peers
            .sort_by_key(|p| !matches!(text(p, "link"), "lan" | "p2p" | "relay"));
    }
    pub fn path(&self, alias: &str) -> Option<&Value> {
        let id = alias.strip_prefix("directlink-")?;
        list(&self.status["runtime"], "peers")
            .iter()
            .find(|p| p["device"] == id)
    }

    pub fn label(&self, alias: &str) -> String {
        let Some(id) = alias.strip_prefix("directlink-") else {
            return alias.into();
        };
        self.peers
            .iter()
            .find(|p| p["id"] == id)
            .map(|p| text(p, "name").to_owned())
            .unwrap_or_else(|| "私网设备".into())
    }
    pub fn hide_invite(&mut self) {
        self.invite = None;
    }
    pub fn invite(&mut self, value: Value) {
        if let Value::String(raw) = value {
            let code = Zeroizing::new(raw);
            self.invite = QrCode::encode_text(&code, QrCodeEcc::Medium)
                .ok()
                .map(|code| (code, Instant::now() + Duration::from_secs(60)));
        }
    }
    pub fn joined(&mut self) {
        self.pasted = Zeroizing::default();
        self.hide_invite();
    }
    pub fn username(&mut self, data: Value) {
        self.ssh_user = data.as_str().unwrap_or_default().into();
    }

    pub fn pair(&mut self, ui: &mut Ui, backend: &mut Backend) {
        if self.status["runtime"]["phase"] == "unpaired" {
            theme::card(ui, |ui| {
                theme::label(ui, "加入已有网络");
                let paste = ui.add(
                    egui::TextEdit::singleline(&mut *self.pasted)
                        .password(true)
                        .hint_text("粘贴配对码")
                        .desired_width(ui.available_width()),
                );
                theme::accessible_name(&paste, "粘贴配对码");
                if theme::primary(ui, "加入网络").clicked() && !self.pasted.trim().is_empty() {
                    backend.network(
                        "pair_join",
                        json!({"code":self.pasted.trim(),"name":self.local_name()}),
                    );
                }
            });
            theme::card(ui, |ui| {
                theme::label(ui, "创建私有网络");
                ui.horizontal(|ui| {
                    ui.label("网络名称");
                    let field = ui.add(
                        egui::TextEdit::singleline(&mut self.network)
                            .hint_text("网络名称")
                            .char_limit(48),
                    );
                    theme::accessible_name(&field, "输入网络名称");
                });
                self.signaling.show(ui);
                if theme::primary(ui, "创建网络").clicked() {
                    if self.network.trim().is_empty() || !self.signaling.ready() {
                        backend.error = Some("请填写网络名称和所选模式的节点地址");
                    } else {
                        backend.network(
                            "pair_create",
                            json!({
                                "network": {
                                    "network_name": self.network.trim(),
                                    "signaling": self.signaling.mode,
                                    "relay_urls": self.signaling.seeds(),
                                },
                                "name": self.local_name(),
                            }),
                        );
                    }
                }
            });
            ui.horizontal(|ui| {
                ui.label("本机名称");
                ui.add(
                    egui::TextEdit::singleline(&mut self.name)
                        .char_limit(48)
                        .hint_text("可选，默认使用计算机名"),
                );
            });
            return;
        }
        theme::card(ui, |ui| {
            theme::label(ui, self.phase_label());
            if self.status["runtime"]["phase"].is_null() {
                theme::note(ui, "正在连接本机服务，请稍候");
                return;
            }
            ui.horizontal(|ui| {
                if self.online() {
                    if theme::primary(ui, "复制配对码").clicked() {
                        backend.network("copy_pair_code", json!({}));
                    }
                    if self.invite.is_some() {
                        if ui.button("隐藏二维码").clicked() {
                            self.hide_invite();
                        }
                    } else if ui.button("显示二维码").clicked() {
                        backend.network("pair_code", json!({}));
                    }
                    if !self.managed() && ui.button("暂停网络").clicked() {
                        backend.network("stop", json!({}));
                    }
                } else if ui.button("重新入网").clicked() {
                    backend.network("start", json!({}));
                }
            });
            if self
                .invite
                .as_ref()
                .is_some_and(|(_, until)| Instant::now() >= *until)
            {
                self.hide_invite();
            }
            if let Some((code, until)) = &self.invite {
                let side = code.size() + 8;
                let scale = (300. / side as f32).floor().max(1.);
                let (rect, _) = ui.allocate_exact_size(
                    egui::Vec2::splat(side as f32 * scale),
                    egui::Sense::hover(),
                );
                ui.painter().rect_filled(rect, 0, Color32::WHITE);
                for y in 0..code.size() {
                    for x in 0..code.size() {
                        if code.get_module(x, y) {
                            let point =
                                rect.min + egui::vec2((x + 4) as f32, (y + 4) as f32) * scale;
                            ui.painter().rect_filled(
                                egui::Rect::from_min_size(point, egui::Vec2::splat(scale)),
                                0,
                                Color32::BLACK,
                            );
                        }
                    }
                }
                theme::note(
                    ui,
                    format!(
                        "二维码包含入网凭据，{} 秒后隐藏",
                        until.saturating_duration_since(Instant::now()).as_secs() + 1
                    ),
                );
                ui.ctx().request_repaint_after(Duration::from_secs(1));
            }
        });
        theme::card(ui, |ui| {
            if self.confirm_leave {
                ui.colored_label(
                    theme::ERROR,
                    "将断开私网会话并移除本机的网络凭据、信任与转发设置。",
                );
                ui.horizontal(|ui| {
                    if ui.button("取消").clicked() {
                        self.confirm_leave = false;
                    }
                    if ui.button("确认退出").clicked() {
                        self.hide_invite();
                        backend.network("leave_network", json!({}));
                        self.confirm_leave = false;
                    }
                });
            } else if ui.button("退出并切换网络").clicked() {
                self.confirm_leave = true;
            }
        });
    }

    fn local_name(&self) -> Option<&str> {
        (!self.name.trim().is_empty()).then(|| self.name.trim())
    }

    pub fn cards(&mut self, ui: &mut Ui, backend: &mut Backend, limit: usize) {
        if self.peers.is_empty() {
            theme::note(
                ui,
                if self.online() {
                    "等待已配对设备上线"
                } else {
                    "配对后可通过私有网络访问设备"
                },
            );
        }
        for peer in self.peers.iter().take(limit) {
            let id = text(peer, "id");
            let usable = matches!(text(peer, "link"), "lan" | "p2p" | "relay");
            ui.push_id(id, |ui| {
                theme::card(ui, |ui| {
                    ui.horizontal_wrapped(|ui| {
                        theme::label(ui, text(peer, "name"));
                        theme::badge(ui, text(peer, "os"), false);

                        ui.with_layout(egui::Layout::right_to_left(egui::Align::Center), |ui| {
                            ui.add_enabled_ui(usable, |ui| {
                                let desktop = theme::primary(ui, "远程桌面");
                                theme::accessible_name(
                                    &desktop,
                                    &format!("远程桌面 · {}", text(peer, "name")),
                                );
                                if desktop.clicked() {
                                    backend.network(
                                        "connect",
                                        json!({"peer":id,"in_main_window":true}),
                                    );
                                }
                                let ssh = ui.button("SSH");
                                theme::accessible_name(
                                    &ssh,
                                    &format!("SSH · {}", text(peer, "name")),
                                );
                                if ssh.clicked() {
                                    backend.network("ssh", json!({"peer":id}));
                                }
                            });
                        });
                    });
                    theme::note(ui, metrics(peer));
                    if limit == usize::MAX {
                        ui.horizontal(|ui| {
                            if ui
                                .selectable_label(self.selected == id, "设备设置")
                                .clicked()
                                && !backend.busy("ssh_username")
                            {
                                self.selected = id.into();
                                self.ssh_user.clear();
                                self.public_key.clear();
                                self.mac.clear();
                                backend.network("ssh_username", json!({"peer":id}));
                            }
                            if ui
                                .add_enabled(usable, egui::Button::new("通过此助手唤醒"))
                                .clicked()
                            {
                                backend.network("wake_via", json!({"peer":id}));
                            }
                        });
                    }
                })
            });
        }
    }

    pub fn devices(&mut self, ui: &mut Ui, backend: &mut Backend) {
        self.cards(ui, backend, usize::MAX);
        if self.online()
            && !self.selected.is_empty()
            && self.peers.iter().any(|p| p["id"] == self.selected)
        {
            theme::card(ui, |ui| {
                theme::label(ui, &self.label(&format!("directlink-{}", self.selected)));
                ui.horizontal(|ui| {
                    ui.label("SSH 用户名");
                    ui.text_edit_singleline(&mut self.ssh_user);
                    if ui.button("保存").clicked() {
                        let name = self.ssh_user.trim();
                        backend.network("set_ssh_username", json!({
                            "peer": self.selected, "username": (!name.is_empty()).then_some(name),
                        }));
                    }
                });
                ui.separator();
                theme::note(
                    ui,
                    "核对对方在「安全与访问」显示的设备公钥后，再授予具体权限。",
                );
                ui.add(
                    egui::TextEdit::singleline(&mut self.public_key)
                        .hint_text("对方设备公钥")
                        .desired_width(ui.available_width()),
                );
                if self.trust["enabled"] == true && ui.button("信任此设备免密访问").clicked()
                {
                    backend.network(
                        "trust_device",
                        json!({"peer":self.selected,"public_key":self.public_key.trim()}),
                    );
                }
                ui.horizontal_wrapped(|ui| {
                    ui.add(egui::TextEdit::singleline(&mut self.mac).hint_text("指定开机目标 MAC"));
                    if ui.button("允许此设备请求代发").clicked() {
                        backend.network(
                            "allow_wake",
                            json!({
                                "peer": self.selected,
                                "public_key": self.public_key.trim(),
                                "mac": self.mac.trim(),
                            }),
                        );
                    }
                });
            });
        }
        theme::card(ui, |ui| {
            theme::label(ui, "远程开机");
            ui.horizontal(|ui| {
                ui.add(
                    egui::TextEdit::singleline(&mut self.mac).hint_text("同局域网设备的 MAC 地址"),
                );
                if ui.button("发送唤醒包").clicked() {
                    backend.network("wake_local", json!({"mac":self.mac.trim()}));
                }
            });
        });
    }

    pub fn access(&mut self, ui: &mut Ui, backend: &mut Backend) {
        if !self.online() {
            return;
        }
        theme::card(ui, |ui| {
            theme::label(ui, "私网访问");
            let mut enabled = self.status["controlled"] == true;
            if ui
                .checkbox(&mut enabled, "允许被 DirectLink 同网控制")
                .changed()
            {
                backend.network("set_controlled", json!({"enabled":enabled}));
            }
            theme::note(
                ui,
                "关闭仅拒绝新连接。强制断开会重启隧道并终止已有私网会话。",
            );
            if ui.button("强制断开现有会话").clicked() {
                self.disconnect_confirm = true;
            }
            if self.disconnect_confirm {
                ui.horizontal(|ui| {
                    if ui.button("取消").clicked() {
                        self.disconnect_confirm = false;
                    }
                    if ui.button("确认重启隧道").clicked() {
                        backend.network("force_disconnect", json!({}));
                        self.disconnect_confirm = false;
                    }
                });
            }
            if !self.key.is_empty() {
                ui.label("本机设备公钥");
                ui.horizontal_wrapped(|ui| {
                    ui.label(&self.key);
                    if ui.button("复制公钥").clicked() {
                        ui.ctx().copy_text(self.key.clone());
                    }
                });
            }
            let mut trusted = self.trust["enabled"] == true;
            if ui
                .checkbox(&mut trusted, "允许受信任的同网设备免密控制")
                .changed()
            {
                if trusted {
                    self.trust_confirm = true;
                } else {
                    backend.network("set_trust_mode", json!({"enabled":false}));
                }
            }
            if self.trust_confirm {
                ui.colored_label(
                    theme::ERROR,
                    "已核对公钥的受信设备将能够直接进入桌面，无需再次确认或输入密码。",
                );
                ui.horizontal(|ui| {
                    if ui.button("取消").clicked() {
                        self.trust_confirm = false;
                    }
                    if ui.button("确认开启免密").clicked() {
                        backend.network("set_trust_mode", json!({"enabled":true}));
                        self.trust_confirm = false;
                    }
                });
            }
            for (key, action, label) in [
                ("devices", "revoke_trust", "撤销免密"),
                ("wake_controllers", "revoke_wake", "撤销代发"),
            ] {
                for peer in list(&self.trust, key).iter().filter_map(Value::as_str) {
                    ui.horizontal(|ui| {
                        ui.label(self.label(&format!("directlink-{peer}")));
                        ui.label(peer);
                        if ui.button(label).clicked() {
                            backend.network(action, json!({"peer":peer}));
                        }
                    });
                }
            }
        });
    }
}
