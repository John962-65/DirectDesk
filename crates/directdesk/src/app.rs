use crate::{
    backend::{device_id, event_data, text, Action, Backend},
    desktop::{Kind, Session},
    devices::Devices,
    diagnostics::Diagnostics,
    lan::Lan,
    settings::Settings,
    theme,
};
use anyhow::Result;
use eframe::egui::{self, Color32, RichText, Ui, ViewportCommand};
use engine::{flutter_ffi as api, native::StreamSink};
use serde_json::{json, Value};
use std::{
    sync::mpsc::{self, Receiver},
    time::{Duration, Instant},
};
use zeroize::Zeroizing;

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Hash)]
pub enum Page {
    #[default]
    Home,
    Devices,
    Pair,
    Lan,
    Security,
    Acceleration,
    Diagnostics,
}

const NAV: [(Page, &str); 7] = [
    (Page::Home, "远程控制"),
    (Page::Devices, "我的设备"),
    (Page::Lan, "鼠标跨屏"),
    (Page::Pair, "配对与网络"),
    (Page::Security, "安全与访问"),
    (Page::Acceleration, "代理与加速"),
    (Page::Diagnostics, "网络诊断"),
];

pub fn run() -> Result<()> {
    let args: Vec<_> = std::env::args().skip(1).collect();
    let cm = matches!(
        args.first().map(String::as_str),
        Some("--cm" | "--cm-no-ui")
    );
    let launched_for_lan = args.first().is_some_and(|arg| arg == "--lan-screen");
    let (size, minimum) = if cm {
        ([490., 480.], [430., 330.])
    } else {
        ([1100., 780.], [820., 560.])
    };
    let title = if cm {
        "DirectDesk · 访问请求"
    } else {
        "DirectDesk"
    };
    let options = eframe::NativeOptions {
        viewport: egui::ViewportBuilder::default()
            .with_title(title)
            .with_icon(eframe::icon_data::from_png_bytes(include_bytes!(
                "../../../build/rustdesk/res/128x128@2x.png"
            ))?)
            .with_app_id("org.directdesk.directdesk")
            .with_inner_size(size)
            .with_min_inner_size(minimum)
            .with_drag_and_drop(true),
        ..Default::default()
    };
    api::main_init(String::new(), String::new());
    api::main_check_connect_status();
    let result = eframe::run_native(
        title,
        options,
        Box::new(move |cc| {
            theme::configure(&cc.egui_ctx);
            let ctx = cc.egui_ctx.clone();
            let (tx, rx) = mpsc::channel();
            let sink = StreamSink::new(move |message: String| {
                if let Ok(event) = serde_json::from_str::<Value>(&message) {
                    if tx.send(event).is_err() {
                        return false;
                    }
                    ctx.request_repaint();
                }
                true
            });
            api::start_global_event_stream(sink, if cm { "cm" } else { "main" }.into())?;
            if cm {
                api::cm_init();
                return Ok(Box::new(crate::incoming::Incoming::new(rx)));
            }
            api::main_start_dbus_server();
            api::main_start_ipc_url_server();
            let mut app = App::new(&cc.egui_ctx, rx)?;
            if launched_for_lan {
                app.page = Page::Lan;
                cc.egui_ctx
                    .send_viewport_cmd(ViewportCommand::Minimized(true));
            }
            if let [op, id, ..] = args.as_slice() {
                if let Some(kind) = Kind::from_flag(op) {
                    if let Some(target) = device_id(id) {
                        app.open(&cc.egui_ctx, target, kind, false);
                    }
                }
            }
            Ok(Box::new(app))
        }),
    );
    api::stop_global_event_stream(if cm { "cm" } else { "main" }.into());
    if !cm {
        api::main_on_main_window_close();
    }
    result.map_err(|err| anyhow::anyhow!("无法启动图形界面，{}", err))
}

struct App {
    page: Page,
    backend: Backend,
    global: Receiver<Value>,
    drop_zone: crate::drop_zone::DropZone,
    home: Home,
    devices: Devices,
    lan: Lan,
    settings: Settings,
    diagnostics: Diagnostics,
    sessions: Vec<Session>,
    active: Option<usize>,
    next_refresh: Instant,
    next_lan: Instant,
    notice: Option<(String, Instant)>,
}

impl App {
    fn new(ctx: &egui::Context, global: Receiver<Value>) -> Result<Self> {
        Ok(Self {
            page: Page::Home,
            backend: Backend::start(ctx)?,
            global,
            drop_zone: Default::default(),
            home: Home::default(),
            devices: Devices::default(),
            lan: Lan::default(),
            settings: Settings::default(),
            diagnostics: Diagnostics::default(),
            sessions: Vec::new(),
            active: None,
            next_refresh: Instant::now(),
            next_lan: Instant::now(),
            notice: None,
        })
    }

    fn notify(&mut self, message: impl Into<String>) {
        self.notice = Some((message.into(), Instant::now() + Duration::from_secs(5)));
    }

    fn activate(&mut self, target: Option<usize>) {
        if self.active == target {
            return;
        }
        // Keep cross-screen authorization while choosing files for the same
        // peer. A different peer, the home page or disconnect revokes it.
        let selected = target
            .and_then(|i| self.sessions.get(i))
            .map(|s| (s.peer.clone(), s.kind));
        for (index, session) in self.sessions.iter_mut().enumerate() {
            if self.active == Some(index) {
                session.release_input();
            }
            if !selected.as_ref().is_some_and(|(peer, kind)| {
                *peer == session.peer && matches!(kind, Kind::Desktop | Kind::Files)
            }) {
                session.deactivate();
            }
        }
        self.active = target;
        if let Some(session) = target.and_then(|n| self.sessions.get(n)) {
            // The file tab is a separate protocol session. Keep the exact
            // desktop as the keyboard/pointer owner for its live drop lease.
            let owner = self
                .sessions
                .iter()
                .find(|s| {
                    session.kind == Kind::Files
                        && s.peer == session.peer
                        && s.drop_target().is_some()
                })
                .unwrap_or(session);
            engine::flutter::set_cur_session_id(owner.id);
        } else {
            engine::flutter::set_cur_session_id(uuid::Uuid::nil());
        }
        self.home.hide_password();
        self.devices.hide_invite();
    }

    fn open(&mut self, ctx: &egui::Context, target: String, kind: Kind, approval: bool) {
        if target.eq_ignore_ascii_case(&self.home.id) {
            self.backend.error = Some("这是本机 ID，请输入对方的 ID");
            return;
        }
        if let Some(index) = self.sessions.iter().position(|s| {
            (s.peer == target || s.private_alias() == Some(&target)) && s.kind == kind
        }) {
            self.activate(Some(index));
            return;
        }
        let label = self.devices.label(&target);
        match Session::open(ctx, target, label, kind, approval) {
            Ok(session) => {
                self.sessions.push(session);
                self.activate(Some(self.sessions.len() - 1));
            }
            Err(_) => self.backend.error = Some("无法创建会话，请检查设备状态后重试"),
        }
    }

    fn close(&mut self, index: usize) {
        if let Some(active) = self.active {
            if active == index {
                self.activate(None);
            } else if active > index {
                self.active = Some(active - 1);
            }
        }
        self.sessions.remove(index);
        api::main_load_recent_peers();
        self.next_refresh = Instant::now();
    }

    fn navigate(&mut self, page: Page) {
        self.home.hide_password();
        self.devices.hide_invite();
        self.settings.clear_password();
        self.page = page;
        self.next_refresh = Instant::now();
        self.next_lan = Instant::now();
    }

    fn events(&mut self, ctx: &egui::Context) {
        while let Ok(event) = self.global.try_recv() {
            match text(&event, "name") {
                "load_recent_peers" => {
                    let recent = event_data(&event, "peers");
                    self.home.recent.clear();
                    for peer in recent.as_array().into_iter().flatten() {
                        if let Some(id) = device_id(text(peer, "id")) {
                            if id != self.home.id && !self.home.recent.contains(&id) {
                                self.home.recent.push(id);
                            }
                        }
                    }
                }
                "on_url_scheme_received" | "bring_to_front" => {
                    ctx.send_viewport_cmd(ViewportCommand::Minimized(false));
                    ctx.send_viewport_cmd(ViewportCommand::Focus);
                    if let Some((kind, id)) = activation(text(&event, "url")) {
                        self.open(ctx, id, kind, false);
                    }
                }
                _ => {}
            }
        }
        while let Some(reply) = self.backend.receive() {
            let key = reply.key;
            let Some(data) = reply.data else {
                self.backend.error = match key {
                    "list_peers" | "trust_status" | "device_key" | "acceleration"
                    | "lan_status" | "status" => self.backend.error,
                    "pair_join" => Some("入网失败，请检查配对码和当前网络"),
                    "ssh" => Some("SSH 启动失败，请检查客户端和对端服务"),
                    "export_diagnostics" => Some("导出失败，请选择可写目录"),
                    "set_password" => Some("无法保存密码，请检查后台服务"),
                    "lan_confirm" | "lan_pair" => Some("跨屏请求已失效，请重新发现设备"),
                    "diagnose" => Some("体检失败，请检查隧道状态并重试"),
                    _ => Some("操作未完成，请检查权限、网络与设备状态"),
                };
                if key.starts_with("lan_") {
                    self.lan.failed(key);
                }
                continue;
            };
            match key {
                "id" => {
                    self.home.id = device_id(text(&data, "id")).unwrap_or_default();
                    self.home.ready = data["status"].as_i64().is_some_and(|n| n > 0);
                }
                "snapshot" | "status" => self.devices.snapshot(data),
                "connect" => {
                    if let Some(alias) = data.as_str() {
                        self.open(ctx, alias.into(), Kind::Desktop, false);
                    }
                }
                "list_peers" => self.devices.peers(data),
                "trust_status" => self.devices.trust = data,
                "device_key" => self.devices.key = data.as_str().unwrap_or_default().into(),
                "pair_create" | "pair_code" => {
                    if self.page == Page::Pair && self.active.is_none() {
                        self.devices.invite(data);
                    }
                    self.next_refresh = Instant::now();
                }
                "pair_join" => {
                    self.devices.joined();
                    self.navigate(Page::Devices);
                    self.notify("已加入私有网络");
                }
                "copy_pair_code" => self.notify("配对码已复制，30 秒后自动清除"),
                "leave_network" => {
                    self.devices = Devices::default();
                    self.settings.clear_network();
                    self.diagnostics = Diagnostics::default();
                    for index in (0..self.sessions.len()).rev() {
                        if self.sessions[index].private_alias().is_some() {
                            self.close(index);
                        }
                    }
                    self.notify("已退出私有网络");
                }
                "ssh_username" => self.devices.username(data),
                "acceleration" => self.settings.update_acceleration(data),
                "diagnose" => self.diagnostics.report = Some(data),
                "export_diagnostics" => self.notify("脱敏报告已保存"),
                "wake_local" | "wake_via" => self.notify("已发送唤醒请求"),
                "set_password" => self.notify("固定密码已保存"),
                "options" => {
                    self.backend.submit("access", Action::AccessSettings);
                    self.notify("访问设置已保存");
                }
                "access" => self.settings.update_access(data),
                key if key.starts_with("lan_") => {
                    self.lan.receive(key, data, ctx, &mut self.backend)
                }
                _ => {
                    self.next_refresh = Instant::now();
                    self.notify("操作已完成");
                }
            }
        }
        let now = Instant::now();
        if self.next_refresh <= now {
            self.next_refresh = now + Duration::from_secs(3);
            self.backend.submit("id", Action::Refresh);
            if self.page == Page::Security && self.active.is_none() {
                self.backend.submit("access", Action::AccessSettings);
            }
            self.backend.network("status", json!({}));
            if self.devices.online() {
                self.backend.network("list_peers", json!({}));
                if matches!(self.page, Page::Devices | Page::Security) {
                    self.backend.network("trust_status", json!({}));
                    self.backend.network("device_key", json!({}));
                }
                if self.page == Page::Acceleration {
                    self.backend.network("acceleration", json!({}));
                }
            }
        }
        if self.next_lan <= now {
            self.next_lan = now + self.lan.interval(self.page == Page::Lan);
            self.backend.lan("lan_status", json!({}));
        }
        ctx.request_repaint_after(
            self.next_refresh
                .min(self.next_lan)
                .saturating_duration_since(now),
        );
    }

    fn tabs(&mut self, ctx: &egui::Context) {
        if self.sessions.is_empty() {
            return;
        }
        let mut close = None;
        let mut select = self.active;
        egui::TopBottomPanel::top("tabs").show(ctx, |ui| {
            egui::ScrollArea::horizontal().show(ui, |ui| {
                ui.horizontal(|ui| {
                    if ui.selectable_label(self.active.is_none(), "首页").clicked() {
                        select = None;
                    }
                    for (index, session) in self.sessions.iter().enumerate() {
                        ui.push_id(session.id, |ui| {
                            if ui
                                .selectable_label(self.active == Some(index), &session.label)
                                .clicked()
                            {
                                select = Some(index);
                            }
                            if ui.small_button("×").on_hover_text("结束会话").clicked() {
                                close = Some(index);
                            }
                        });
                    }
                });
            });
        });
        self.activate(select);
        if let Some(index) = close {
            self.close(index);
        }
    }

    fn dashboard(&mut self, ctx: &egui::Context) {
        egui::SidePanel::left("navigation")
            .exact_width(188.)
            .resizable(false)
            .frame(egui::Frame::new().fill(Color32::WHITE).inner_margin(16))
            .show(ctx, |ui| {
                ui.add_space(9.);
                theme::brand(ui);
                ui.add_space(22.);
                for (index, (page, title)) in NAV.into_iter().enumerate() {
                    if index == 3 {
                        ui.add_space(6.);
                        ui.separator();
                        ui.add_space(6.);
                    }
                    let selected = self.page == page;
                    let text = RichText::new(title).size(16.).color(if selected {
                        theme::ACCENT
                    } else {
                        theme::MUTED
                    });
                    let button = egui::Button::new(text)
                        .fill(if selected {
                            theme::TINT
                        } else {
                            Color32::TRANSPARENT
                        })
                        .stroke(egui::Stroke::NONE)
                        .corner_radius(8);
                    if ui.add_sized([ui.available_width(), 42.], button).clicked() {
                        self.navigate(page);
                    }
                }
                ui.with_layout(egui::Layout::bottom_up(egui::Align::Min), |ui| {
                    theme::note(
                        ui,
                        if self.devices.managed() {
                            "后台服务托管"
                        } else {
                            "本机运行"
                        },
                    );
                    theme::badge(ui, self.devices.phase_label(), self.devices.online());
                    ui.hyperlink_to("项目源码", source_url());
                });
            });
        let mut target = None;
        egui::CentralPanel::default()
            .frame(egui::Frame::new().fill(theme::BACKGROUND).inner_margin(26))
            .show(ctx, |ui| {
                egui::ScrollArea::vertical()
                    .id_salt(self.page)
                    .auto_shrink([false, false])
                    .show(ui, |ui| {
                        ui.horizontal(|ui| {
                            let title = NAV
                                .iter()
                                .find(|(p, _)| *p == self.page)
                                .map(|(_, s)| *s)
                                .unwrap_or_default();
                            ui.heading(title);
                            ui.with_layout(
                                egui::Layout::right_to_left(egui::Align::Center),
                                |ui| {
                                    if self.page != Page::Home && ui.button("刷新").clicked() {
                                        self.next_refresh = Instant::now();
                                        self.next_lan = Instant::now();
                                    }
                                },
                            );
                        });
                        ui.add_space(8.);
                        match self.page {
                            Page::Home => {
                                target = self.home.show(ui, &mut self.backend);
                                if self.devices.online() {
                                    self.devices.cards(ui, &mut self.backend, 4);
                                }
                            }
                            Page::Devices => {
                                if !self.devices.online() && ui.button("配对与网络").clicked()
                                {
                                    self.navigate(Page::Pair);
                                }
                                self.devices.devices(ui, &mut self.backend);
                            }
                            Page::Pair => self.devices.pair(ui, &mut self.backend),
                            Page::Lan => self.lan.show(ui, &mut self.backend),
                            Page::Security => {
                                self.settings.security(ui, &mut self.backend);
                                self.devices.access(ui, &mut self.backend);
                            }
                            Page::Acceleration => self.settings.acceleration(
                                ui,
                                &mut self.backend,
                                self.devices.online(),
                            ),
                            Page::Diagnostics => self.diagnostics.show(ui, &mut self.backend),
                        }
                    });
            });
        if let Some((id, kind, approval)) = target {
            self.open(ctx, id, kind, approval);
        }
    }
}

impl eframe::App for App {
    fn update(&mut self, ctx: &egui::Context, _frame: &mut eframe::Frame) {
        self.events(ctx);
        if !ctx.input(|i| i.focused) {
            self.home.hide_password();
            self.devices.hide_invite();
        }
        self.tabs(ctx);
        let mut open = None;
        for (index, session) in self.sessions.iter_mut().enumerate() {
            session.update(ctx, self.active == Some(index));
        }
        let desktop = self
            .active
            .and_then(|index| self.sessions[index].drop_target());
        let target = desktop.or_else(|| self.lan.drop_target());
        let files = self.drop_zone.update(ctx, target);
        if !files.is_empty() {
            if let (Some(index), Some(_)) = (self.active, desktop) {
                self.sessions[index].offer_files(ctx, files, &mut self.backend);
            } else {
                self.lan.select(files, &mut self.backend);
            }
        }
        if let Some(index) = self.active {
            let session = &mut self.sessions[index];
            if let Some(kind) = session.show(
                ctx,
                &mut self.backend,
                session
                    .private_alias()
                    .and_then(|alias| self.devices.path(alias)),
            ) {
                open = Some((session.peer.clone(), kind));
            }
        } else {
            self.dashboard(ctx);
        }
        if let Some((id, kind)) = open {
            self.open(ctx, id, kind, false);
        }
        if self.active.is_none() && self.page == Page::Lan {
            self.lan.drop_files(ctx, &mut self.backend);
        }
        self.lan.dialogs(ctx, &mut self.backend);
        if let Some(error) = self.backend.error.take() {
            self.notify(error);
        }
        if let Some((message, until)) = &self.notice {
            if *until > Instant::now() {
                egui::Area::new("notification".into())
                    .order(egui::Order::Foreground)
                    .anchor(egui::Align2::CENTER_BOTTOM, [0., -24.])
                    .show(ctx, |ui| {
                        egui::Frame::new()
                            .fill(theme::INK)
                            .inner_margin(12)
                            .corner_radius(8)
                            .show(ui, |ui| {
                                ui.colored_label(Color32::WHITE, message);
                            });
                    });
                ctx.request_repaint_after(until.saturating_duration_since(Instant::now()));
            } else {
                self.notice = None;
            }
        }
    }
}

fn source_url() -> String {
    let revision = option_env!("DIRECTDESK_REVISION")
        .filter(|s| s.len() == 40 && s.bytes().all(|c| c.is_ascii_hexdigit()))
        .unwrap_or("main");
    format!("https://github.com/John962-65/DirectDesk/tree/{revision}")
}

fn activation(url: &str) -> Option<(Kind, String)> {
    let command = url.strip_prefix("directdesk://")?;
    let (op, id) = command.split_once('/')?;
    let kind = Kind::from_flag(&format!("--{op}"))?;
    Some((kind, device_id(id)?))
}

#[derive(Default)]
struct Home {
    id: String,
    ready: bool,
    peer: String,
    recent: Vec<String>,
    password: Option<(Zeroizing<String>, Instant)>,
    focus_set: bool,
}

impl Home {
    fn hide_password(&mut self) {
        self.password = None;
    }
    fn show(&mut self, ui: &mut Ui, backend: &mut Backend) -> Option<(String, Kind, bool)> {
        let mut connect = None;
        theme::card(ui, |ui| {
            theme::label(ui, "连接远程设备");
            ui.horizontal(|ui| {
                let input = ui.add(
                    egui::TextEdit::singleline(&mut self.peer)
                        .hint_text("输入对方 ID")
                        .font(egui::FontId::proportional(21.))
                        .char_limit(32)
                        .desired_width((ui.available_width() - 258.).max(140.))
                        .margin(egui::Margin::symmetric(12, 9)),
                );
                theme::accessible_name(&input, "输入对方 ID");
                if !self.focus_set {
                    input.request_focus();
                    self.focus_set = true;
                }
                if (input.lost_focus() && ui.input(|i| i.key_pressed(egui::Key::Enter)))
                    || theme::primary(ui, "连接").clicked()
                {
                    connect = Some((Kind::Desktop, false));
                }
                ui.menu_button("更多方式", |ui| {
                    if ui.button("请求对方确认").clicked() {
                        connect = Some((Kind::Desktop, true));
                        ui.close();
                    }
                    for kind in [Kind::Files, Kind::Camera, Kind::Terminal, Kind::Tunnel] {
                        if ui.button(kind.title()).clicked() {
                            connect = Some((kind, false));
                            ui.close();
                        }
                    }
                });
            });
            theme::note(ui, "输入设备 ID 后，由对方确认或输入访问密码。");
        });
        theme::card(ui, |ui| {
            ui.horizontal(|ui| {
                theme::label(ui, "本机 ID");
                theme::badge(
                    ui,
                    if self.ready {
                        "服务已就绪"
                    } else {
                        "等待 ID 服务"
                    },
                    self.ready,
                );
            });
            ui.horizontal(|ui| {
                ui.label(
                    RichText::new(if self.id.is_empty() {
                        "正在获取…"
                    } else {
                        &self.id
                    })
                    .size(27.)
                    .strong(),
                );
                if ui
                    .add_enabled(!self.id.is_empty(), egui::Button::new("复制 ID"))
                    .clicked()
                {
                    ui.ctx().copy_text(self.id.clone());
                }
            });
            ui.separator();
            if self
                .password
                .as_ref()
                .is_some_and(|(_, t)| Instant::now() >= *t)
            {
                self.hide_password();
            }
            ui.horizontal(|ui| {
                ui.label("一次性密码");
                let value = self
                    .password
                    .as_ref()
                    .map(|(p, _)| p.as_str())
                    .unwrap_or("••••••");
                ui.add(egui::Label::new(RichText::new(value).size(18.)).selectable(false));
                if ui
                    .button(if self.password.is_some() {
                        "隐藏"
                    } else {
                        "显示"
                    })
                    .clicked()
                {
                    if self.password.is_some() {
                        self.hide_password();
                    } else {
                        let password = Zeroizing::new(api::main_get_temporary_password());
                        if password.is_empty() {
                            backend.error = Some("一次性密码未启用或后台服务尚未就绪");
                        } else {
                            self.password =
                                Some((password, Instant::now() + Duration::from_secs(15)));
                            ui.ctx().request_repaint_after(Duration::from_secs(15));
                        }
                    }
                }
                if ui.button("刷新密码").clicked() {
                    self.hide_password();
                    api::main_update_temporary_password();
                }
            });
        });
        if !self.recent.is_empty() {
            ui.horizontal_wrapped(|ui| {
                ui.label("最近连接");
                for id in self.recent.iter().take(6) {
                    if ui.button(id).clicked() {
                        self.peer = id.clone();
                        connect = Some((Kind::Desktop, false));
                    }
                }
            });
        }
        connect.and_then(|(kind, approval)| match device_id(&self.peer) {
            Some(id) => Some((id, kind, approval)),
            None => {
                backend.error = Some("请输入有效的设备 ID");
                None
            }
        })
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn deep_links_are_limited_to_the_current_id_directory() {
        assert_eq!(
            activation("directdesk://connect/123456"),
            Some((Kind::Desktop, "123456".into()))
        );
        assert!(activation("directdesk://connect/123?password=test").is_none());
        assert!(activation("directdesk://connect/directlink-peer").is_none());
    }
}
