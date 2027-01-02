use crate::{
    backend::{list, text, Action, Backend},
    theme,
};
use eframe::egui::{self, Ui};
use engine::flutter_ffi as api;
use serde_json::{json, Value};
use zeroize::Zeroizing;

const LOW_LATENCY_DISPLAY: &str = "directdesk-low-latency-display";

pub const PERMISSIONS: [(&str, &str); 7] = [
    ("enable-keyboard", "键盘和鼠标"),
    ("enable-clipboard", "剪贴板"),
    ("enable-file-transfer", "文件传输"),
    ("enable-audio", "声音"),
    ("enable-camera", "摄像头"),
    ("enable-terminal", "终端"),
    ("enable-tunnel", "TCP 隧道"),
];

pub struct Signaling {
    pub mode: String,
    addresses: String,
}
impl Default for Signaling {
    fn default() -> Self {
        Self {
            mode: "lan".into(),
            addresses: String::new(),
        }
    }
}
impl Signaling {
    pub fn seeds(&self) -> Vec<&str> {
        let mut seeds = Vec::new();
        if self.mode != "lan" {
            for address in self
                .addresses
                .split(|c: char| c.is_whitespace() || c == ',')
            {
                if !address.is_empty() && !seeds.contains(&address) {
                    seeds.push(address);
                }
            }
        }
        seeds
    }
    pub fn ready(&self) -> bool {
        self.mode == "lan" || !self.seeds().is_empty()
    }
    pub fn show(&mut self, ui: &mut Ui) {
        ui.horizontal_wrapped(|ui| {
            for (mode, title) in [
                ("lan", "仅局域网"),
                ("community", "社区公共打洞"),
                ("self-hosted", "自建中继"),
            ] {
                ui.selectable_value(&mut self.mode, mode.into(), title);
            }
        });
        theme::note(
            ui,
            match self.mode.as_str() {
                "lan" => "同网段设备通过局域网发现，无需服务器。",
                "community" => "公共节点仅用于打洞撮合。数据端到端加密，只允许直连。",
                _ => "优先直连，直连失败时允许通过自建中继转发。",
            },
        );
        if self.mode != "lan" {
            ui.add(
                egui::TextEdit::multiline(&mut self.addresses)
                    .desired_width(ui.available_width())
                    .desired_rows(2)
                    .hint_text("输入节点地址，每行一个"),
            );
        }
    }
}

#[derive(Default)]
pub struct Settings {
    automatic_display: bool,
    hardware_display: bool,
    #[cfg(windows)]
    hdr_highlights: Option<bool>,
    #[cfg(windows)]
    hdr_failed: bool,
    low_latency_at_start: bool,
    low_latency: bool,
    acceleration: Value,
    directory: Option<(engine::native::Directory, bool)>,
    editing_directory: bool,
    mobile_qr: Option<theme::TimedQr>,
    restart_directory: bool,
    directory_error: Option<&'static str>,
    signaling: Signaling,
    transport: String,
    cidrs: String,
    confirm_restart: bool,
    password: Zeroizing<String>,
    repeat: Zeroizing<String>,
    confirm_password: bool,
    access: Value,
    approval: Option<String>,
    verification: Option<String>,
}

impl Settings {
    pub fn load() -> Self {
        Self::with_display_option(&api::main_get_local_option(LOW_LATENCY_DISPLAY.into()).0)
    }

    fn with_display_option(value: &str) -> Self {
        let low_latency = value == "Y";
        Self {
            automatic_display: matches!(value, "" | "auto"),
            low_latency_at_start: low_latency,
            low_latency,
            ..Self::default()
        }
    }

    pub fn resolve_display(&mut self, cc: &eframe::CreationContext<'_>) {
        self.hardware_display = crate::display::accelerated(cc);
        if self.automatic_display {
            self.low_latency = self.hardware_display && crate::display::immediate(cc);
            self.low_latency_at_start = self.low_latency;
        }
        engine::native::configure_display(self.hardware_display, self.low_latency);
        engine::native::gpu_surface::enable_interop(crate::display::gpu_textures(cc));
    }

    // The window's swap interval is set when its OpenGL surface is created.
    pub fn vsync(&self, approval_window: bool) -> bool {
        approval_window || !self.low_latency_at_start
    }

    fn display_restart_pending(&self) -> bool {
        self.low_latency != self.low_latency_at_start
    }

    fn display_panel(&mut self, ui: &mut Ui) {
        if ui.checkbox(&mut self.low_latency, "低延迟显示").changed() {
            self.automatic_display = false;
            api::main_set_local_option(
                LOW_LATENCY_DISPLAY.into(),
                if self.low_latency { "Y" } else { "N" }.into(),
            );
        }
        if self.automatic_display {
            theme::note(
                ui,
                if self.low_latency {
                    "自动 · 硬件渲染，优先减少显示等待"
                } else {
                    "自动 · 使用垂直同步"
                },
            );
        } else if ui.small_button("恢复自动判断").clicked() {
            self.automatic_display = true;
            self.low_latency = self.hardware_display;
            api::main_set_local_option(LOW_LATENCY_DISPLAY.into(), "auto".into());
        }
        theme::note(ui, "低延迟可能增加功耗或出现撕裂，可手动关闭。");
        #[cfg(windows)]
        {
            let enabled = self.hdr_highlights.get_or_insert_with(|| {
                api::main_get_option("directdesk-hdr-highlights".into()) != "N"
            });
            if ui.checkbox(enabled, "本机 HDR 高光压缩").changed() {
                self.hdr_failed = api::main_set_option(
                    "directdesk-hdr-highlights".into(),
                    if *enabled { "Y" } else { "N" }.into(),
                )
                .is_err();
                if self.hdr_failed {
                    *enabled = !*enabled;
                }
            }
            theme::note(
                ui,
                if self.hdr_failed {
                    "设置保存失败，请检查本机服务。"
                } else {
                    "共享 Windows HDR 屏幕时保留更多高光层次，接收端以 SDR 显示。"
                },
            );
        }
        if self.display_restart_pending() {
            ui.colored_label(theme::ACCENT, "退出并重新打开主界面后生效");
        }
    }

    pub fn clear_password(&mut self) {
        self.password = Zeroizing::default();
        self.repeat = Zeroizing::default();
        self.confirm_password = false;
    }
    pub fn clear_network(&mut self) {
        self.acceleration = Value::Null;
        self.signaling = Signaling::default();
        self.transport.clear();
        self.cidrs.clear();
        self.confirm_restart = false;
    }

    pub fn update_acceleration(&mut self, value: Value) {
        if self.acceleration.is_null() {
            self.signaling.mode = text(&value, "mode").into();
            self.signaling.addresses = list(&value, "relays")
                .iter()
                .filter_map(Value::as_str)
                .collect::<Vec<_>>()
                .join("\n");
            self.transport = text(&value, "transport").into();
            self.cidrs = list(&value["options"], "direct_cidrs")
                .iter()
                .filter_map(Value::as_str)
                .collect::<Vec<_>>()
                .join("\n");
        }
        self.acceleration = value;
    }

    pub fn update_access(&mut self, options: Value) {
        self.access = options;
    }
    pub fn security(&mut self, ui: &mut Ui, backend: &mut Backend) {
        if self.access.is_null() {
            theme::note(ui, "正在读取访问设置…");
            return;
        }
        theme::card(ui, |ui| {
            theme::label(ui, "ID 访问");
            let approval = self
                .approval
                .get_or_insert_with(|| text(&self.access["approve-mode"], "value").to_owned());
            let verification = self.verification.get_or_insert_with(|| {
                text(&self.access["verification-method"], "value").to_owned()
            });
            if !["password", "click"].contains(&approval.as_str()) {
                *approval = "both".into();
            }
            if !["use-temporary-password", "use-permanent-password"]
                .contains(&verification.as_str())
            {
                *verification = "use-both-passwords".into();
            }
            ui.horizontal_wrapped(|ui| {
                ui.label("连接确认");
                for (value, title) in [
                    ("both", "确认或密码"),
                    ("click", "仅本机确认"),
                    ("password", "仅密码"),
                ] {
                    ui.selectable_value(approval, value.into(), title);
                }
            });
            if approval != "click" {
                ui.horizontal_wrapped(|ui| {
                    ui.label("允许密码");
                    for (value, title) in [
                        ("use-both-passwords", "两者均可"),
                        ("use-temporary-password", "一次性密码"),
                        ("use-permanent-password", "固定密码"),
                    ] {
                        ui.selectable_value(verification, value.into(), title);
                    }
                });
            }
            if ui
                .add_enabled(
                    self.access["approve-mode"]["fixed"] != true
                        && self.access["verification-method"]["fixed"] != true
                        && !backend.busy("options"),
                    egui::Button::new("保存访问方式"),
                )
                .clicked()
            {
                backend.submit(
                    "options",
                    Action::Options(vec![
                        ("approve-mode".into(), approval.clone()),
                        ("verification-method".into(), verification.clone()),
                    ]),
                );
            }
            ui.separator();
            if !self.confirm_password {
                if ui.button("设置固定密码").clicked() {
                    self.confirm_password = true;
                }
            } else {
                ui.horizontal_wrapped(|ui| {
                    ui.add(
                        egui::TextEdit::singleline(&mut *self.password)
                            .password(true)
                            .hint_text("输入新密码")
                            .char_limit(128),
                    );
                    ui.add(
                        egui::TextEdit::singleline(&mut *self.repeat)
                            .password(true)
                            .hint_text("再次输入")
                            .char_limit(128),
                    );
                });
                ui.horizontal(|ui| {
                    if ui.button("取消").clicked() {
                        self.clear_password();
                    }
                    if theme::primary(ui, "确认设置").clicked() {
                        if self.password.is_empty() || self.password != self.repeat {
                            backend.error = Some("请填写两次相同的新密码");
                        } else {
                            backend.submit(
                                "set_password",
                                Action::SetPassword(std::mem::take(&mut self.password)),
                            );
                            self.clear_password();
                        }
                    }
                });
            }
        });
        theme::card(ui, |ui| {
            theme::label(ui, "本机允许的操作");
            ui.horizontal_wrapped(|ui| {
                for (key, title) in PERMISSIONS {
                    let mut enabled = self.access[key]["value"] != "N";
                    ui.add_enabled_ui(
                        self.access[key]["fixed"] != true && !backend.busy("options"),
                        |ui| {
                            if ui.checkbox(&mut enabled, title).changed() {
                                backend.submit(
                                    "options",
                                    Action::Options(vec![(
                                        key.into(),
                                        if enabled { "Y" } else { "N" }.into(),
                                    )]),
                                );
                            }
                        },
                    );
                }
            });
        });
    }

    pub fn update_directory(&mut self, data: Value) {
        self.directory = serde_json::from_value(data).ok();
    }

    pub fn hide_mobile_qr(&mut self) {
        self.mobile_qr = None;
    }

    pub fn directory_saved(&mut self) {
        self.hide_mobile_qr();
        self.restart_directory = true;
        self.editing_directory = false;
        self.directory = None;
    }

    fn directory_panel(&mut self, ui: &mut Ui, backend: &mut Backend) {
        let Some((draft, custom)) = self.directory.as_mut() else {
            backend.submit("directory", Action::ReadDirectory);
            return;
        };
        let busy = backend.busy("save_directory");
        theme::label(ui, "ID 服务器与中继");
        if self.restart_directory {
            theme::note(ui, "设置已保存。重启后台服务和客户端后生效，也可重启设备。");
        }
        if !self.editing_directory {
            let active =
                engine::native::Directory::active().filter(|_| !self.restart_directory && !busy);
            ui.horizontal_wrapped(|ui| {
                ui.label(if *custom {
                    "已选择自建服务"
                } else {
                    "使用默认配置"
                });
                if ui.button("自定义 ID 与中继").clicked() {
                    self.editing_directory = true;
                    self.mobile_qr = None;
                    self.directory_error = None;
                }
                if let Some(current) = active {
                    if self.mobile_qr.is_some() {
                        if ui.button("隐藏配置码").clicked() {
                            self.mobile_qr = None;
                        }
                    } else if ui.button("手机扫码配置").clicked() {
                        self.mobile_qr = current
                            .mobile_setup()
                            .and_then(|text| theme::TimedQr::new(&text));
                    }
                }
                if *custom
                    && ui
                        .add_enabled(!busy, egui::Button::new("恢复默认配置"))
                        .clicked()
                {
                    self.mobile_qr = None;
                    backend.submit("save_directory", Action::SaveDirectory(None));
                }
            });
            if self.mobile_qr.is_some() {
                theme::note(
                    ui,
                    "在手机连接页点右上角扫码并核对服务器。连接电脑时仍需授权。",
                );
                theme::TimedQr::show(
                    ui,
                    &mut self.mobile_qr,
                    "仅含 ID 服务器、首个中继和验证公钥",
                );
            }
            return;
        }
        theme::note(
            ui,
            "两端使用同一套 ID 服务与公钥。中继可填 1–6 个地址，用逗号分隔，建连时自动测速。",
        );
        for (caption, value, hint, public_key) in [
            (
                "ID 服务器",
                &mut draft.server,
                "id.example.org:21116",
                false,
            ),
            (
                "中继服务器",
                &mut draft.relay,
                "留空使用 ID 服务器端口 + 1",
                false,
            ),
            (
                "签名公钥",
                &mut draft.key,
                "粘贴服务器的签名公钥（id_ed25519.pub）",
                true,
            ),
        ] {
            ui.horizontal(|ui| {
                ui.add_sized([90., 28.], egui::Label::new(caption));
                let response = ui.add(
                    egui::TextEdit::singleline(value)
                        .password(public_key)
                        .hint_text(hint)
                        .char_limit(if public_key { 48 } else { 960 })
                        .desired_width(ui.available_width()),
                );
                theme::accessible_name(&response, caption);
                if response.changed() {
                    self.directory_error = None;
                }
            });
        }
        if let Some(problem) = self.directory_error {
            ui.colored_label(egui::Color32::DARK_RED, problem);
        }
        let mut cancel = false;
        ui.horizontal(|ui| {
            if ui
                .add_enabled(!busy, egui::Button::new("保存 ID 与中继"))
                .clicked()
            {
                draft.server = draft.server.trim().to_owned();
                draft.relay = draft.relay.trim().to_owned();
                draft.key = draft.key.trim().to_owned();
                if let Err(error) = draft.validate() {
                    self.directory_error = Some(error);
                } else {
                    backend.submit("save_directory", Action::SaveDirectory(Some(draft.clone())));
                }
            }
            cancel = ui.add_enabled(!busy, egui::Button::new("取消")).clicked();
        });
        if cancel {
            self.editing_directory = false;
            self.directory = None;
        }
    }

    pub fn acceleration(&mut self, ui: &mut Ui, backend: &mut Backend, online: bool) {
        theme::card(ui, |ui| self.directory_panel(ui, backend));
        theme::card(ui, |ui| self.display_panel(ui));
        theme::card(ui, |ui| {
            theme::label(ui, "ID 直连");
            for (key, title, default) in [
                ("enable-webrtc", "WebRTC 打洞", true),
                ("enable-tcp-punch", "TCP 打洞", true),
                ("enable-directdesk-id-campus", "局域网和上级私网直连", true),
                ("allow-directdesk-id-uplink", "直连优先使用出口网卡", false),
                (
                    "allow-directdesk-id-mapping",
                    "允许 ID 会话临时映射 UDP 端口（UPnP / PCP / NAT-PMP）",
                    false,
                ),
            ] {
                let value = api::main_get_local_option(key.into()).0;
                let mut enabled = if default { value != "N" } else { value == "Y" };
                if ui.checkbox(&mut enabled, title).changed() {
                    api::main_set_local_option(key.into(), if enabled { "Y" } else { "N" }.into());
                }
            }
            theme::note(ui,"使用出口网卡可能绕过系统 TUN。开启上级私网直连时，已认证的对端可以获得路由器的映射地址。");
            theme::note(ui,"临时映射需要允许局域网发现。仅在你管理的路由器上开启。登录后可向已认证的对端提供公网地址，临时开放一个加密 UDP 端口，会话结束时自动释放。");
        });
        if !online || self.acceleration.is_null() {
            theme::note(
                ui,
                if online {
                    "正在读取私网设置…"
                } else {
                    "加入私有网络后可管理隧道和代理协同。"
                },
            );
            return;
        }
        let status = &self.acceleration["status"];
        let proxy = &status["proxy"];
        let discovery = &status["discovery"];
        let pba = &status["pba"];
        let options = &self.acceleration["options"];
        let mut changes = None;
        theme::card(ui, |ui| {
            theme::label(ui, "Clash Verge / Mihomo");
            ui.label(format!(
                "控制器 {}   ·   {}   ·   TUN {}",
                text(proxy, "controller"),
                text(proxy, "state"),
                match proxy["tun_enabled"].as_bool() {
                    Some(true) => "开启",
                    Some(false) => "关闭",
                    None => "未知",
                }
            ));
            toggle(
                ui,
                options,
                "proxy_guard",
                "自动维护直连排除规则",
                &mut changes,
            );
            ui.collapsing(
                format!("当前排除列表（{}）", list(proxy, "exclusions").len()),
                |ui| {
                    for address in list(proxy, "exclusions").iter().filter_map(Value::as_str) {
                        ui.label(address);
                    }
                },
            );
            ui.add(
                egui::TextEdit::multiline(&mut self.cidrs)
                    .desired_width(ui.available_width())
                    .desired_rows(2)
                    .hint_text("自定义直连 CIDR，每行一个"),
            );
            if ui.button("保存直连网段").clicked() {
                let mut next = options.clone();
                next["direct_cidrs"] = json!(self.cidrs.split_whitespace().collect::<Vec<_>>());
                changes = Some(next);
            }
        });
        theme::card(ui, |ui| {
            theme::label(ui, "直连加速");
            toggle(ui, options, "bind_device", "绑定出站网卡", &mut changes);
            toggle(ui, options, "lan", "局域网广播发现", &mut changes);
            toggle(ui, options, "upnp", "校园网 UPnP 映射", &mut changes);
            theme::note(
                ui,
                format!(
                    "局域网 {}   ·   路由器 {}   ·   已管理连接 {}",
                    text(discovery, "lan"),
                    text(discovery, "gateway"),
                    discovery["owned_connectors"]
                ),
            );
            toggle(ui, options, "pba", "CGNAT PBA 端口块探测", &mut changes);
            ui.label(text(pba, "state"));
            for block in list(pba, "blocks") {
                ui.label(format!(
                    "Block {}   {}–{}   {}",
                    block["block"],
                    block["first"],
                    block["last"],
                    text(block, "mapping")
                ));
            }
            if let Some(command) = pba["command"].as_str() {
                ui.monospace(command);
            }
        });
        if let Some(options) = changes {
            backend.network("set_acceleration", json!({"options":options}));
        }
        theme::card(ui, |ui| {
            theme::label(ui, "私网信令与传输");
            self.signaling.show(ui);
            ui.horizontal(|ui| {
                for protocol in ["kcp", "quic", "plain"] {
                    ui.selectable_value(
                        &mut self.transport,
                        protocol.to_owned(),
                        protocol.to_uppercase(),
                    );
                }
            });
            if self.confirm_restart {
                ui.colored_label(theme::ERROR, "应用会重启隧道并断开现有私网会话。");
                ui.horizontal(|ui| {
                    if ui.button("取消").clicked() {
                        self.confirm_restart = false;
                    }
                    if ui
                        .add_enabled(self.signaling.ready(), egui::Button::new("确认应用"))
                        .clicked()
                    {
                        backend.network(
                            "set_signaling",
                            json!({
                                "mode": self.signaling.mode,
                                "relays": self.signaling.seeds(),
                                "transport": self.transport,
                            }),
                        );
                        self.confirm_restart = false;
                    }
                });
            } else if ui
                .add_enabled(self.signaling.ready(), egui::Button::new("应用信令设置"))
                .clicked()
            {
                self.confirm_restart = true;
            }
        });
    }
}

fn toggle(ui: &mut Ui, options: &Value, key: &str, title: &str, changes: &mut Option<Value>) {
    let mut enabled = options[key] == true;
    if ui.checkbox(&mut enabled, title).changed() {
        let mut next = options.clone();
        next[key] = Value::Bool(enabled);
        *changes = Some(next);
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn start_synchronized_until_auto_detect_confirms_the_renderer() {
        assert!(Settings::default().vsync(false));
        for value in ["", "N", "true", "y", "Y"] {
            let settings = Settings::with_display_option(value);
            assert_eq!(settings.vsync(false), value != "Y");
            assert_eq!(settings.automatic_display, value.is_empty());
            assert!(settings.vsync(true));
            assert!(!settings.display_restart_pending());
        }
    }

    #[test]
    fn reverting_display_changes_cancels_the_restart_hint() {
        for value in ["N", "Y"] {
            let mut settings = Settings::with_display_option(value);
            let vsync = settings.vsync(false);
            settings.low_latency = !settings.low_latency;
            assert!(settings.display_restart_pending());
            assert_eq!(settings.vsync(false), vsync);
            settings.low_latency = !settings.low_latency;
            assert!(!settings.display_restart_pending());
        }
    }

    #[test]
    fn lan_drops_seeds_and_public_modes_require_an_address() {
        let mut s = Signaling {
            mode: "lan".into(),
            addresses: "udp://example.test:3100, udp://example.test:3100".into(),
        };
        assert!(s.seeds().is_empty());
        s.mode = "community".into();
        assert_eq!(s.seeds(), ["udp://example.test:3100"]);
        s.addresses.clear();
        assert!(!s.ready());
    }
}
