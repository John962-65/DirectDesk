mod cursor;
pub(crate) mod files;
mod gamepad;
mod input;
mod tools;
mod video;
mod view;
pub(crate) use view::Fullscreen;

use crate::{
    backend::{event_data, text, Backend},
    theme,
};
use anyhow::{ensure, Result};
use eframe::egui::{self, Color32, Context, TextureHandle, Ui};
use engine::{
    flutter_ffi::{self as api, EventToUI},
    native::{Frame, StreamSink, VideoOutput},
};
use input::{Display, Input};
use serde_json::{json, Value};
use std::{
    sync::{
        mpsc::{self, Receiver},
        Arc,
    },
    time::{Duration, Instant},
};
use uuid::Uuid;
use zeroize::Zeroizing;

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub enum Kind {
    Desktop,
    Files,
    Terminal,
    Camera,
    Tunnel,
}

impl Kind {
    pub fn from_flag(flag: &str) -> Option<Self> {
        match flag {
            "--connect" => Some(Self::Desktop),
            "--file-transfer" => Some(Self::Files),
            "--terminal" => Some(Self::Terminal),
            "--view-camera" => Some(Self::Camera),
            "--port-forward" => Some(Self::Tunnel),
            _ => None,
        }
    }
    pub fn title(self) -> &'static str {
        match self {
            Self::Desktop => "远程桌面",
            Self::Files => "传输文件",
            Self::Terminal => "终端",
            Self::Camera => "查看摄像头",
            Self::Tunnel => "TCP 隧道",
        }
    }
}

enum State {
    Connecting,
    Approval,
    Insecure,
    Challenge {
        two_factor: bool,
        retry: bool,
        focus: bool,
    },
    Ready,
    Failed(String),
}

pub struct Session {
    pub id: Uuid,
    pub peer: String,
    pub label: String,
    pub kind: Kind,
    events: Receiver<EventToUI>,
    state: State,
    password: Zeroizing<String>,
    remember: bool,
    video: VideoOutput,
    frame: Frame,
    texture: Option<TextureHandle>,
    renderer: Option<video::Renderer>,
    fallback: Vec<u8>,
    retry_nv12_at: Option<Instant>,
    upload: Option<Arc<egui::ColorImage>>,
    displays: Vec<Display>,
    view: view::View,
    current: usize,
    input: Input,
    controller: gamepad::Controller,
    cursor: cursor::Cursor,
    input_enabled: bool,
    route: String,
    alias: Option<String>,
    metrics: Metrics,
    tools: tools::Tools,
    files: files::Files,
    sharing: Option<String>,
    edge: String,
    next_poll: Instant,
    request_files: bool,
    requested: Instant,
    last_refresh: Instant,
    overlay_visible: bool,
    edge_captured: bool,
}

fn request_video_repaint(ctx: &Context) {
    // egui 0.33 schedules a second pass for zero-delay requests. The smallest
    // positive delay requests a single pass, due now after egui subtracts
    // the predicted frame time. VideoOutput already wakes us for each new frame.
    ctx.request_repaint_after(Duration::from_nanos(1));
}

impl Session {
    pub fn open(
        ctx: &Context,
        peer: String,
        name: String,
        kind: Kind,
        approval: bool,
    ) -> Result<Self> {
        let id = Uuid::new_v4();
        let added = api::session_add_sync(
            id,
            peer.clone(),
            kind == Kind::Files,
            kind == Kind::Camera,
            kind == Kind::Tunnel,
            false,
            kind == Kind::Terminal,
            String::new(),
            false,
            String::new(),
            false,
            None,
            if approval {
                "request-approval".into()
            } else {
                String::new()
            },
        );
        ensure!(added.0.is_empty(), "session unavailable");
        let label = if kind == Kind::Desktop {
            name
        } else {
            format!("{name} · {}", kind.title())
        };
        // Video is coalesced separately. Never discard an authentication or close event.
        let (send, events) = mpsc::channel();
        let window = ctx.clone();
        let video = VideoOutput::new(move || request_video_repaint(&window));
        let window = ctx.clone();
        let sink = StreamSink::new(move |event| {
            let ok = send.send(event).is_ok();
            window.request_repaint();
            ok
        })
        .with_video(video.clone());
        if let Err(error) = api::session_start(sink, id, peer.clone()) {
            api::session_close(id);
            return Err(error);
        }
        let now = Instant::now();
        Ok(Self {
            id,
            peer,
            label,
            kind,
            events,
            state: State::Connecting,
            password: Zeroizing::default(),
            remember: false,
            video,
            frame: Frame::default(),
            texture: None,
            renderer: None,
            fallback: Vec::new(),
            retry_nv12_at: None,
            upload: None,
            displays: Vec::new(),
            view: view::View::default(),
            current: 0,
            input: Input::default(),
            controller: Default::default(),
            cursor: Default::default(),
            input_enabled: true,
            route: "协商线路中".into(),
            alias: None,
            metrics: Metrics::default(),
            tools: tools::Tools::default(),
            files: files::Files::default(),
            sharing: None,
            edge: "right".into(),
            next_poll: now,
            request_files: false,
            requested: now,
            last_refresh: now,
            overlay_visible: false,
            edge_captured: false,
        })
    }

    pub fn private_alias(&self) -> Option<&str> {
        self.alias.as_deref().or_else(|| {
            self.peer
                .starts_with("directlink-")
                .then_some(self.peer.as_str())
        })
    }

    fn handle(&mut self, ctx: &Context, event: Value) {
        let name = text(&event, "name");
        match name {
            "connection_ready" => {
                self.tools.secure = text(&event, "secure") == "true";
                self.route = if text(&event, "direct") == "true" {
                    "直连".into()
                } else {
                    "中继".into()
                };
                self.metrics.set_trial("", "");
                self.alias = text(&event, "stream_type")
                    .strip_prefix("DirectLink:")
                    .and_then(|id| id.parse::<Uuid>().ok())
                    .map(|id| format!("directlink-{id}"));
                if self.private_alias().is_some() {
                    self.route = "私有网络".into();
                }
            }
            "msgbox" => {
                let ty = text(&event, "type");
                // RustDesk emits this hint after peer_info, when the session is already ready.
                if ty == "success" {
                    return;
                }
                self.release_input();
                self.state = match ty {
                    "insecure-connection-nocancel-hasclose" => State::Insecure,
                    "input-password"
                    | "re-input-password"
                    | "input-2fa"
                    | "terminal-admin-login-password" => State::Challenge {
                        two_factor: ty == "input-2fa",
                        retry: ty == "re-input-password",
                        focus: true,
                    },
                    "wait-remote-accept-nook"
                    | "wait-remote-accept"
                    | "terminal-admin-login-request-approval" => State::Approval,
                    "connecting" | "progress" => State::Connecting,
                    _ => {
                        self.stop_sharing();
                        self.files = Default::default();
                        self.texture = None;
                        self.renderer = None;
                        State::Failed(message(&event))
                    }
                };
            }
            "sync_platform_additions" => self.view.platform(&event),
            "peer_info" | "sync_peer_info" => {
                self.displays =
                    serde_json::from_value(event_data(&event, "displays")).unwrap_or_default();
                if name == "peer_info" {
                    let capabilities = event_data(&event, "platform_additions");
                    self.controller.supported = capabilities["directdesk_gamepad"] == 1;
                    self.controller.held_keys = capabilities["directdesk_gamepad_keys"] == 2;
                    self.current = text(&event, "current_display").parse().unwrap_or(0);
                    self.cursor.embedded = event_data(&event, "displays")
                        .get(self.current)
                        .is_some_and(|d| d["cursor_embedded"] == 1 || d["cursor_embedded"] == true);
                    self.cursor.remote =
                        api::session_get_toggle_option(self.id, "show-remote-cursor".into())
                            .unwrap_or(false);
                    self.input.mac = text(&event, "platform").eq_ignore_ascii_case("mac os");
                    self.input_enabled &=
                        !api::session_get_toggle_option(self.id, "view-only".into())
                            .unwrap_or_default();
                    self.state = State::Ready;
                    self.last_refresh = Instant::now();
                    self.files.windows = text(&event, "platform").eq_ignore_ascii_case("windows");
                    match self.kind {
                        Kind::Desktop | Kind::Camera => {
                            api::session_on_waiting_for_image_dialog_show(self.id)
                        }
                        Kind::Files => api::session_read_remote_dir(self.id, String::new(), false),
                        Kind::Terminal => api::session_open_terminal(self.id, 1, 30, 100),
                        Kind::Tunnel => {}
                    }
                }
                self.view.observe(&event, self.current, self.display());
            }
            "switch_display" | "follow_current_display" => {
                let key = if name == "switch_display" {
                    "display"
                } else {
                    "display_idx"
                };
                self.current = text(&event, key).parse().unwrap_or(self.current);
                if let Some(display) = self.displays.get_mut(self.current) {
                    display.x = text(&event, "x").parse().unwrap_or(display.x);
                    display.y = text(&event, "y").parse().unwrap_or(display.y);
                    display.width = text(&event, "width").parse().unwrap_or(display.width);
                    display.height = text(&event, "height").parse().unwrap_or(display.height);
                }
                self.view.observe(&event, self.current, self.display());
                if let Some(embedded) = event.get("cursor_embedded") {
                    self.cursor.embedded = embedded == "1" || embedded == "true";
                }
                self.stop_sharing();
            }
            "permission" => {
                if event.get("keyboard").is_some() {
                    self.input_enabled = text(&event, "keyboard") == "true"
                        && !api::session_get_toggle_option(self.id, "view-only".into())
                            .unwrap_or_default();
                    if !self.input_enabled {
                        self.deactivate();
                    }
                }
                self.tools.permissions(self.id, &event);
            }
            "cursor_position" => {
                self.cursor.position = text(&event, "x")
                    .parse()
                    .ok()
                    .zip(text(&event, "y").parse().ok());
            }
            "cursor_id" => self.cursor.restore(ctx, self.id, text(&event, "id")),
            "update_quality_status" => self.metrics.update(&event),
            "terminal_response" | "chat_client_mode" => self.tools.event(&event),
            _ if self.kind == Kind::Files => self.files.event(self.id, &event),
            _ => {}
        }
    }

    pub fn update(&mut self, ctx: &Context, active: bool) {
        for index in 0..256 {
            let Ok(event) = self.events.try_recv() else {
                break;
            };
            if index == 255 {
                ctx.request_repaint();
            }
            if let EventToUI::Event(data) = event {
                if data == "close" {
                    self.state = State::Failed("连接已结束".into());
                    self.deactivate();
                    self.files = Default::default();
                } else if let Ok(event) = serde_json::from_str::<Value>(&data) {
                    self.handle(ctx, event);
                }
            } else if let EventToUI::Cursor {
                id,
                hotx,
                hoty,
                width,
                height,
                colors,
            } = event
            {
                self.cursor.set(
                    ctx,
                    id,
                    api::CursorShape {
                        hotx,
                        hoty,
                        width,
                        height,
                        colors,
                    },
                );
            }
        }
        if self.video_id().is_none() && active && self.kind == Kind::Desktop {
            self.tools.clipboard.enable(self.id, false);
        }
        if let Some(display) = self.display().filter(|_| self.sharing.is_some()) {
            // A physical grab warps the pointer into the canvas. Read the
            // actor before forwarding that event to avoid a second movement.
            let pointer_event = ctx.input(|i| {
                i.events.iter().any(|e| {
                    matches!(
                        e,
                        egui::Event::PointerMoved(_) | egui::Event::PointerButton { .. }
                    )
                })
            });
            if self.next_poll <= Instant::now() || pointer_event {
                self.next_poll = Instant::now() + Duration::from_millis(130);
                let status =
                    cross(self.id, json!({"action":"poll","remote":display})).unwrap_or_default();
                self.overlay_visible = status == "drop_zone";
                self.edge_captured = status == "remote";
                match status.as_str() {
                    Some("off") | None => self.stop_sharing(),
                    Some("files") if active => self.request_files = true,
                    _ => {}
                }
            }
            ctx.request_repaint_after(self.next_poll.saturating_duration_since(Instant::now()));
        }
    }

    fn display(&self) -> Option<Display> {
        self.displays
            .get(self.current)
            .copied()
            .filter(|d| d.width > 0 && d.height > 0)
    }

    fn stop_sharing(&mut self) {
        if self.sharing.take().is_some() {
            let _stopped = cross(self.id, json!({"action":"stop"}));
        }
        self.overlay_visible = false;
        self.edge_captured = false;
        self.request_files = false;
    }

    pub fn drop_target(&self) -> Option<(crate::drop_zone::Destination, bool)> {
        self.sharing.as_ref().map(|_| {
            (
                crate::drop_zone::Destination::Desktop(self.id),
                self.overlay_visible,
            )
        })
    }

    pub fn offer_files(
        &mut self,
        ctx: &Context,
        paths: Vec<std::path::PathBuf>,
        open_files: bool,
        backend: &mut Backend,
    ) {
        if paths.is_empty() {
            return;
        }
        if cross(self.id, json!({"action":"offer_files","paths":paths})).is_ok() {
            ctx.send_viewport_cmd(egui::ViewportCommand::Minimized(false));
            ctx.send_viewport_cmd(egui::ViewportCommand::Focus);
            self.request_files = open_files;
        } else {
            backend.error = Some("无法添加这些文件，请检查文件传输权限");
        }
    }

    fn upload_video(&mut self, ctx: &Context, gl: Option<&Arc<eframe::glow::Context>>) {
        let size = [self.frame.width, self.frame.height];
        if self.frame.nv12 && self.retry_nv12_at.is_none_or(|at| Instant::now() >= at) {
            if self.renderer.is_none() {
                self.renderer = gl.and_then(video::Renderer::new);
            }
            if self
                .renderer
                .as_mut()
                .is_some_and(|gpu| gpu.upload(&mut self.frame))
            {
                self.texture = None;
                self.upload = None;
                self.retry_nv12_at = None;
                self.tools.playback.submit(&self.frame, true);
                // The registered textures own the pixels after unmap.
                self.frame.surface = None;
                return;
            }
            self.retry_nv12_at = Some(Instant::now() + Duration::from_secs(2));
        }
        self.renderer = None;
        let options = egui::TextureOptions::LINEAR;
        let rgba = if self.frame.nv12 {
            if !self.frame.ensure_cpu_pixels() || !self.frame.convert_to_rgba(&mut self.fallback) {
                self.deactivate();
                self.state = State::Failed("解码画面失败，请尝试重新连接".into());
                return;
            }
            &self.fallback
        } else {
            &self.frame.pixels
        };
        match &mut self.texture {
            Some(texture) if texture.size() == size => {
                if let Some((origin, image)) = changed_image(&mut self.upload, size, rgba) {
                    texture.set_partial(origin, image, options);
                } else {
                    return;
                }
            }
            Some(texture) => texture.set(upload_frame(&mut self.upload, size, rgba), options),
            None => {
                let image = upload_frame(&mut self.upload, size, rgba);
                self.texture = Some(ctx.load_texture("remote desktop", image, options));
            }
        }
        self.tools.playback.submit(&self.frame, false);
    }

    pub fn release_input(&mut self) {
        self.controller.release(self.id);
        self.input.release(self.id);
        self.tools.clipboard.enable(self.id, false);
    }

    pub fn deactivate(&mut self) {
        self.upload = None;
        self.release_input();
        self.stop_sharing();
    }

    fn reconnect(&mut self) {
        self.deactivate();
        self.state = State::Connecting;
        self.texture = None;
        self.renderer = None;
        self.files = Default::default();
        self.tools = Default::default();
        self.displays.clear();
        self.view = view::View::default();
        self.metrics = Default::default();
        self.cursor = Default::default();
        self.route = "协商线路中".into();
        self.alias = None;
        self.requested = Instant::now();
        self.input_enabled = true;
        self.controller = Default::default();
        api::session_reconnect(self.id, false);
    }

    pub fn pending_gpu_frame(&self) -> Option<Duration> {
        self.tools.playback.pending_gpu_frame(Instant::now())
    }

    pub fn video_id(&self) -> Option<Uuid> {
        (matches!(self.kind, Kind::Desktop | Kind::Camera) && matches!(self.state, State::Ready))
            .then_some(self.id)
    }

    fn display_menu(&mut self, ui: &mut Ui, fullscreen: &mut Fullscreen) {
        let full = fullscreen.active();
        if ui
            .button(if full { "退出全屏" } else { "全屏" })
            .on_hover_text("F11 切换全屏 · 移至顶部中央显示工具栏")
            .clicked()
        {
            fullscreen.toggle(ui.ctx(), self.id);
        }
        self.view.menu(
            ui,
            self.id,
            self.current,
            self.input_enabled && self.kind == Kind::Desktop,
        );
    }

    fn toolbar(
        &mut self,
        ui: &mut Ui,
        backend: &mut Backend,
        path: Option<&Value>,
        fullscreen: &mut Fullscreen,
    ) {
        ui.spacing_mut().item_spacing = egui::vec2(6., 4.);
        ui.spacing_mut().button_padding = egui::vec2(9., 5.);
        ui.horizontal_wrapped(|ui| {
            if let Some(peer) = path {
                theme::badge(
                    ui,
                    &crate::devices::metrics(peer),
                    matches!(text(peer, "link"), "lan" | "p2p"),
                );
            } else {
                theme::badge(ui, &self.route, self.route == "直连");
            }
            if self.metrics.saved_relay
                && matches!(self.state, State::Ready)
                && (self.texture.is_some() || self.renderer.is_some())
                && ui
                    .button("恢复自动选路")
                    .on_hover_text(
                        "仅对此设备生效。直连试测会向对方提供候选地址，试测期间继续使用中继。",
                    )
                    .clicked()
                && !engine::native::restore_automatic_route(self.id)
            {
                backend.error = Some("会话已结束，请重新连接");
            }
            if ui.button("重连").clicked() {
                self.reconnect();
            }
            if !matches!(self.state, State::Ready) {
                if let Some(trial) = &self.metrics.trial {
                    theme::note(ui, trial);
                }
                theme::note(ui, self.metrics.label());
                return;
            }
            if self.video_id().is_some() {
                self.display_menu(ui, fullscreen);
            }
            if self.displays.len() > 1 {
                ui.menu_button("显示器", |ui| {
                    for index in 0..self.displays.len() {
                        if ui
                            .selectable_label(self.current == index, format!("屏幕 {}", index + 1))
                            .clicked()
                        {
                            self.stop_sharing();
                            api::session_switch_display(true, self.id, vec![index as i32]);
                            ui.close();
                        }
                    }
                });
            }
            if self.kind == Kind::Desktop {
                self.tools.clipboard_menu(ui, self.id, self.input_enabled);
                self.controller
                    .menu(ui, self.id, self.input_enabled && self.tools.secure);
                if ui.button("传输文件").clicked() {
                    self.request_files = true;
                }
                ui.menu_button(
                    if self.sharing.is_some() {
                        "跨屏已开启"
                    } else {
                        "鼠标跨屏"
                    },
                    |ui| {
                        if self.sharing.is_some() && ui.button("停止跨屏").clicked() {
                            self.stop_sharing();
                            ui.close();
                        }
                        theme::direction(ui, &mut self.edge);
                        if ui
                            .add_enabled(self.input_enabled, egui::Button::new("开启跨屏"))
                            .clicked()
                        {
                            if let Some(display) = self.display() {
                                let result = cross(
                                    self.id,
                                    json!({"action":"start","edge":self.edge,"remote":display}),
                                );
                                if result.is_ok() {
                                    self.sharing = Some(self.edge.clone());
                                    self.next_poll = Instant::now();
                                } else {
                                    backend.error = Some("跨屏失败，请检查系统权限和输入授权");
                                }
                            }
                            ui.close();
                        }
                    },
                );
                self.tools
                    .toolbar(ui, self.id, self.current, &mut self.cursor, &self.metrics);
            }
            // Changing metrics must not shift a button between press and release.
            if let Some(trial) = &self.metrics.trial {
                theme::note(ui, trial);
            }
            theme::note(ui, self.metrics.label());
        });
    }

    fn canvas(
        &mut self,
        ui: &mut Ui,
        backend: &mut Backend,
        gl: Option<&Arc<eframe::glow::Context>>,
    ) {
        let fresh = self.video.read_latest(&mut self.frame);
        if fresh {
            let max = ui.input(|i| i.max_texture_side);
            if self.frame.width > max || self.frame.height > max {
                self.deactivate();
                self.state = State::Failed("屏幕超过显卡纹理上限，请降低远端分辨率".into());
                return;
            }
            self.current = self.frame.display;
        } else if self.texture.is_none() && self.renderer.is_none() {
            ui.centered_and_justified(|ui| {
                ui.spinner();
                ui.label("已认证，等待画面…");
            });
            if self.last_refresh.elapsed() >= Duration::from_secs(3) {
                api::session_refresh(self.id, self.current);
                self.last_refresh = Instant::now();
            }
            ui.ctx().request_repaint_after(Duration::from_secs(1));
            return;
        }
        let size = egui::vec2(self.frame.width as f32, self.frame.height as f32);
        let zoomed = self
            .view
            .size(size, ui.available_size(), ui.ctx().pixels_per_point());
        egui::ScrollArea::both()
            .id_salt(("zoom", self.id, self.current))
            .scroll_source(egui::scroll_area::ScrollSource::SCROLL_BAR)
            .auto_shrink([false, false])
            .show(ui, |ui| {
                let area = ui.available_rect_before_wrap();
                let content = egui::Rect::from_min_size(area.min, zoomed.max(area.size()));
                ui.allocate_rect(content, egui::Sense::hover());
                let rect = egui::Rect::from_center_size(content.center(), zoomed);
                self.draw_frame(ui, rect, fresh, gl);
            });
        if self.sharing.is_some() {
            self.offer_files(ui.ctx(), files::dropped(ui.ctx()), true, backend);
        }
    }

    fn draw_frame(
        &mut self,
        ui: &mut Ui,
        rect: egui::Rect,
        fresh: bool,
        gl: Option<&Arc<eframe::glow::Context>>,
    ) {
        // Send input using this frame's geometry before a large texture
        // upload can stall the window thread. Paint the cursor last.
        let response = ui.interact(
            rect,
            egui::Id::new(("canvas", self.id)),
            egui::Sense::click_and_drag(),
        );
        let cursor = if self.kind == Kind::Desktop {
            let display = self.display().unwrap_or(Display {
                x: 0,
                y: 0,
                width: self.frame.width as i32,
                height: self.frame.height as i32,
            });
            let control = self.input_enabled
                && !self.tools.show_chat
                && !self.edge_captured
                && !egui::Popup::is_any_open(ui.ctx());
            self.controller
                .poll(ui.ctx(), self.id, control && self.tools.secure);
            if control {
                self.input
                    .send(self.id, &response, display, &self.tools.clipboard);
            } else {
                self.input.release(self.id);
            }
            Some((display, control))
        } else {
            None
        };
        if fresh {
            self.upload_video(ui.ctx(), gl);
        }
        if let Some(renderer) = &self.renderer {
            renderer.paint(ui, rect);
        } else if let Some(texture) = &self.texture {
            ui.painter().image(
                texture.id(),
                rect,
                egui::Rect::from_min_max(egui::Pos2::ZERO, egui::pos2(1., 1.)),
                Color32::WHITE,
            );
        }
        if let Some((display, control)) = cursor {
            self.cursor.draw(ui, &response, display, control);
        }
    }

    fn challenge(&mut self, ui: &mut Ui) {
        let State::Challenge {
            two_factor,
            retry,
            focus,
        } = &mut self.state
        else {
            return;
        };
        theme::label(
            ui,
            if *two_factor {
                "双重验证"
            } else {
                "输入访问密码"
            },
        );
        if *retry {
            ui.colored_label(theme::ERROR, "密码错误，请重试");
        }
        let edit = ui.add(
            egui::TextEdit::singleline(&mut *self.password)
                .password(true)
                .char_limit(128)
                .hint_text(if *two_factor { "验证码" } else { "密码" })
                .desired_width(300.),
        );
        theme::accessible_name(
            &edit,
            if *two_factor {
                "输入验证码"
            } else {
                "访问密码输入框"
            },
        );
        if *focus {
            edit.request_focus();
            *focus = false;
        }
        if !*two_factor {
            ui.checkbox(&mut self.remember, "在这台设备上记住密码");
        }
        let submitted = edit.lost_focus() && ui.input(|i| i.key_pressed(egui::Key::Enter));
        if (theme::primary(ui, "确定").clicked() || submitted) && !self.password.is_empty() {
            let password = std::mem::take(&mut self.password);
            if *two_factor {
                api::session_send2fa(self.id, password.to_string(), false);
            } else {
                api::session_login(
                    self.id,
                    String::new(),
                    String::new(),
                    password.to_string(),
                    self.remember,
                );
            }
            self.state = State::Connecting;
            self.requested = Instant::now();
        }
    }

    pub fn show(
        &mut self,
        ctx: &Context,
        gl: Option<&Arc<eframe::glow::Context>>,
        fullscreen: &mut Fullscreen,
        backend: &mut Backend,
        path: Option<&Value>,
    ) -> Option<Kind> {
        if fullscreen.active() {
            if fullscreen.show_bar(ctx) {
                let bar = egui::Area::new(egui::Id::new(("fullscreen-tools", self.id)))
                    .order(egui::Order::Foreground)
                    .anchor(egui::Align2::CENTER_TOP, [0., 0.])
                    .movable(false)
                    .show(ctx, |ui| {
                        let width = (ctx.content_rect().width() - 32.).min(1050.);
                        ui.set_max_width(width);
                        egui::Frame::popup(ui.style())
                            .inner_margin(egui::Margin::symmetric(12, 7))
                            .corner_radius(12)
                            .show(ui, |ui| self.toolbar(ui, backend, path, fullscreen));
                    });
                fullscreen.remember_bar(bar.response.rect);
            }
        } else {
            egui::TopBottomPanel::top(egui::Id::new(("remote-tools", self.id)))
                .frame(
                    egui::Frame::new()
                        .fill(Color32::WHITE)
                        .inner_margin(egui::Margin::symmetric(12, 6)),
                )
                .show(ctx, |ui| self.toolbar(ui, backend, path, fullscreen));
        }
        self.tools.chat(ctx, self.id);
        let mut panel = egui::CentralPanel::default();
        if self.video_id().is_some() {
            // App::clear_color already covers the canvas and its margins.
            panel = panel.frame(egui::Frame::NONE);
        }
        panel.show(ctx, |ui| {
            if matches!(self.state, State::Ready) {
                match self.kind {
                    Kind::Desktop | Kind::Camera => self.canvas(ui, backend, gl),
                    Kind::Terminal => self.tools.terminal(ui, self.id),
                    Kind::Tunnel => self.tools.tunnel(ui, self.id),
                    Kind::Files => self.files.show(ui, self.id, &self.label, backend),
                }
            } else {
                ui.add_space((ui.available_height() * 0.25).max(10.));
                ui.vertical_centered(|ui| {
                    ui.heading(&self.label);
                    match &self.state {
                        State::Challenge { .. } => self.challenge(ui),
                        State::Insecure => {
                            theme::label(ui, "连接身份未验证");
                            ui.label("当前连接缺少可验证的服务器签名。请先核对对方设备身份。");
                            for (label, accept) in [("取消", false), ("继续连接", true)] {
                                if ui.button(label).clicked() {
                                    api::session_set_common(
                                        self.id,
                                        "continue-insecure-connection".into(),
                                        if accept { "Y" } else { "N" }.into(),
                                    );
                                    self.state = if accept {
                                        State::Connecting
                                    } else {
                                        State::Failed("已取消连接".into())
                                    };
                                }
                            }
                        }
                        State::Approval => {
                            ui.spinner();
                            ui.label("等待对方确认");
                        }
                        State::Failed(reason) => {
                            ui.colored_label(theme::ERROR, reason);
                            if theme::primary(ui, "重新连接").clicked() {
                                self.reconnect();
                            }
                        }
                        State::Connecting => {
                            ui.spinner();
                            ui.label(format!(
                                "正在连接 · {} 秒",
                                self.requested.elapsed().as_secs()
                            ));
                            ctx.request_repaint_after(Duration::from_secs(1));
                        }
                        State::Ready => {}
                    }
                });
            }
        });
        std::mem::take(&mut self.request_files).then_some(Kind::Files)
    }
}

// Desktop edits often change just a few rows. Compare whole RGBA rows so
// the GPU receives only the changed band. Prefer the reusable full image
// for motion, rotation and frames still owned by the painter.
fn changed_image(
    scratch: &mut Option<Arc<egui::ColorImage>>,
    size: [usize; 2],
    rgba: &[u8],
) -> Option<([usize; 2], egui::ImageData)> {
    if let Some(previous) = scratch
        .as_mut()
        .filter(|image| image.size == size)
        .and_then(Arc::get_mut)
    {
        let stride = size[0] * 4;
        let rows = previous
            .as_raw()
            .chunks_exact(stride)
            .zip(rgba.chunks_exact(stride));
        let mut rows = rows.enumerate().filter(|(_, (old, new))| old != new);
        let first = rows.next()?.0;
        let end = rows.next_back().map_or(first + 1, |(last, _)| last + 1);
        if end - first <= size[1] / 2 {
            let range = first * stride..end * stride;
            let band = &rgba[range.clone()];
            previous.as_raw_mut()[range].copy_from_slice(band);
            let image = egui::ColorImage::from_rgba_premultiplied([size[0], end - first], band);
            return Some(([0, first], image.into()));
        }
    }
    Some(([0, 0], upload_frame(scratch, size, rgba)))
}

// Only reuse a buffer after the painter releases its reference. The decoder
// keeps its byte-aligned allocation and egui keeps aligned Color32 storage.
fn upload_frame(
    scratch: &mut Option<Arc<egui::ColorImage>>,
    size: [usize; 2],
    rgba: &[u8],
) -> egui::ImageData {
    if let Some(image) = scratch.as_mut().filter(|i| i.size == size) {
        if let Some(unique) = Arc::get_mut(image) {
            unique.as_raw_mut().copy_from_slice(rgba);
            return egui::ImageData::Color(image.clone());
        }
    }
    let image = Arc::new(egui::ColorImage::from_rgba_premultiplied(size, rgba));
    *scratch = Some(image.clone());
    egui::ImageData::Color(image)
}

impl Drop for Session {
    fn drop(&mut self) {
        self.deactivate();
        api::session_close(self.id);
    }
}

fn cross(session: Uuid, mut request: Value) -> Result<Value> {
    request["session"] = Value::from(session.to_string());
    let data = api::directlink_request(json!({"cross_screen":request}).to_string())?;
    Ok(serde_json::from_str(&data)?)
}

fn message(event: &Value) -> String {
    let message = text(event, "text");
    if message.contains("offline") {
        "设备离线，请检查对方的 ID 服务".into()
    } else if message.contains("timeout") {
        "连接超时，请检查网络后重试".into()
    } else if message.contains("closed") || message.contains("reset by") {
        "连接已关闭".into()
    } else if message.contains("denied") || message.contains("reject") {
        "对方拒绝了访问请求".into()
    } else {
        format!(
            "连接失败 · {}",
            text(event, "title").chars().take(80).collect::<String>()
        )
    }
}

#[derive(Default)]
struct Metrics {
    trial: Option<String>,
    saved_relay: bool,
    delay: String,
    codec: String,
    chroma: String,
    speed: String,
    fps: String,
    decoder_limit: Option<u32>,
}

fn trial_status(status: &str, millis: &str) -> Option<String> {
    let name = match status {
        "relay_forced" => "此设备已设置强制中继",
        "relay_save_failed" => "选路设置保存失败，仍使用中继",
        "relay_session" => "本次连接仅使用中继",
        "relay_proxy" => "应用代理限制直连",
        "relay_websocket" => "WebSocket 连接限制直连",
        "relay_restricted" => "当前会话限制线路切换",
        "relay_unverified" => "身份未验证，保留中继",
        "relay_no_offer" => "对端未提供可用的直连通道",
        "relay_webrtc_off" => "本机已关闭 WebRTC 打洞",
        "ice" => "正在尝试 ID 直连",
        "ice_failed" => "ID 打洞未成功，稍后重试",
        "ice_mapped" => "正在试测 IPv4 公网映射",
        "preview_timeout" => "直连试帧超时",
        "preview_interrupted" => "直连验证中断",
        "commit_declined" => "直连切换未确认",
        "ice_signal" => "直连协商未完成",
        "ice_local_mapping" => "本机未获得公网映射",
        "ice_peer_mapping" => "未收到对端公网映射",
        "ice_no_mapping" => "双方均无公网映射",
        "ice_unreachable" => "已有映射，直连未通",
        "ice_handshake" => "直连握手未完成",
        "ice_identity" => "直连身份验证未通过",
        "waiting" => "等待私网直连",
        "probing" => "测试直连速度",
        "verifying" => "验证直连画面",
        "slow" => "直连延迟较高",
        "slow_frame" => "画面传输较慢",
        "retry" => "稍后重试直连",
        _ => return None,
    };
    let measurement = match (status, millis.parse::<u32>()) {
        ("slow", Ok(ms @ 1..=5000)) => format!(" · 直连试测 {ms} ms"),
        ("slow_frame", Ok(ms @ 1..=5000)) => format!(" · 试帧往返 {ms} ms"),
        _ => String::new(),
    };
    Some(format!("{name}{measurement}"))
}

impl Metrics {
    fn set_trial(&mut self, status: &str, millis: &str) {
        self.saved_relay = matches!(status, "relay_forced" | "relay_save_failed");
        self.trial = trial_status(status, millis);
    }

    fn update(&mut self, e: &Value) {
        if let Some(status) = e["directdesk_trial"].as_str() {
            self.set_trial(status, text(e, "directdesk_rtt"));
        }
        for (key, to) in [
            ("delay", &mut self.delay),
            ("codec_format", &mut self.codec),
            ("chroma", &mut self.chroma),
            ("speed", &mut self.speed),
        ] {
            if !text(e, key).is_empty() {
                *to = text(e, key).to_owned();
            }
        }
        // Delay and route events can arrive between complete video samples.
        if let Some(limit) = e["decoder_limit"]
            .as_str()
            .filter(|value| !value.is_empty())
        {
            self.decoder_limit = limit.parse().ok().filter(|fps| (1..=120).contains(fps));
        }
        let fps = event_data(e, "fps");
        if let Some(value) = fps
            .as_object()
            .and_then(|v| v.values().next())
            .and_then(Value::as_u64)
        {
            self.fps = format!("{value} FPS");
        }
    }

    fn label(&self) -> String {
        let mut data = Vec::new();
        if !self.delay.is_empty() {
            data.push(format!("{} ms", self.delay));
        }
        for value in [&self.fps, &self.codec, &self.speed] {
            if !value.is_empty() {
                data.push(value.to_owned());
            }
        }
        data.join("  ")
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn temporary_decoder_limit_survives_partial_updates_and_clears_on_recovery() {
        let mut metrics = Metrics::default();
        metrics.update(&json!({"decoder_limit":"96"}));
        metrics.update(&json!({"delay":"18", "decoder_limit":""}));
        assert_eq!(metrics.decoder_limit, Some(96));
        metrics.update(&json!({"decoder_limit":"0"}));
        assert_eq!(metrics.decoder_limit, None);
        metrics.update(&json!({"decoder_limit":"121"}));
        assert_eq!(metrics.decoder_limit, None);
    }

    #[test]
    fn video_wakes_the_window_immediately_for_one_pass() {
        let ctx = Context::default();
        let draw = || {
            let _ = ctx.run(egui::RawInput::default(), |_| {});
        };
        // Drain the initial layout passes before a real decoder would start.
        draw();
        draw();
        assert!(!ctx.has_requested_repaint());

        let (send, wakes) = mpsc::channel();
        ctx.set_request_repaint_callback(move |request| send.send(request.delay).unwrap());
        for _ in 0..3 {
            request_video_repaint(&ctx);
            assert_eq!(wakes.try_recv(), Ok(Duration::ZERO));
            draw();
            assert!(!ctx.has_requested_repaint());
            assert!(wakes.try_recv().is_err());
        }
    }

    #[test]
    fn changed_rows_include_gaps_and_identical_frames_need_no_upload() {
        let mut scratch = None;
        let size = [2, 8];
        let mut rgba = vec![0; 64];
        drop(upload_frame(&mut scratch, size, &rgba));
        assert!(changed_image(&mut scratch, size, &rgba).is_none());
        rgba[16] = 1;
        rgba[39] = 2;
        let (origin, egui::ImageData::Color(band)) =
            changed_image(&mut scratch, size, &rgba).unwrap();
        assert_eq!(origin, [0, 2]);
        assert_eq!(band.size, [2, 3]);
        assert_eq!(band.as_raw(), &rgba[16..40]);
        assert!(changed_image(&mut scratch, size, &rgba).is_none());
        rgba[0] = 3;
        rgba[63] = 4;
        let (_, egui::ImageData::Color(full)) = changed_image(&mut scratch, size, &rgba).unwrap();
        assert_eq!(full.as_raw(), rgba);
        rgba[63] = 5;
        let (_, egui::ImageData::Color(pending)) =
            changed_image(&mut scratch, size, &rgba).unwrap();
        assert_eq!(pending.as_raw(), rgba);
        assert_eq!(full.as_raw()[63], 4);
    }

    #[test]
    fn video_upload_reuses_idle_storage_and_preserves_pending_images() {
        let mut scratch = None;
        let egui::ImageData::Color(first) = upload_frame(&mut scratch, [2, 1], &[1; 8]);
        let egui::ImageData::Color(second) = upload_frame(&mut scratch, [2, 1], &[2; 8]);
        assert_eq!(first.as_raw(), &[1; 8]);
        assert_eq!(second.as_raw(), &[2; 8]);
        let ptr = second.as_raw().as_ptr();
        drop(second);
        let egui::ImageData::Color(third) = upload_frame(&mut scratch, [2, 1], &[3; 8]);
        assert_eq!(third.as_raw().as_ptr(), ptr);
        assert_eq!(third.as_raw(), &[3; 8]);
    }

    #[test]
    fn video_upload_handles_rotation_and_resolution_changes() {
        let mut scratch = None;
        for size in [[1, 2], [2, 1], [4, 4], [1, 1]] {
            let bytes = vec![127; size[0] * size[1] * 4];
            let egui::ImageData::Color(image) = upload_frame(&mut scratch, size, &bytes);
            assert_eq!(image.size, size);
            assert_eq!(image.as_raw(), bytes);
        }
    }

    #[test]
    fn trial_measurements_never_replace_live_session_latency() {
        let mut metrics = Metrics::default();
        metrics.update(&json!({"delay":"71","codec_format":"H265","fps":"{\"0\":60}"}));
        metrics.update(&json!({"directdesk_trial":"slow_frame","directdesk_rtt":"321"}));
        assert_eq!(metrics.label(), "71 ms  60 FPS  H265");
        assert_eq!(
            metrics.trial.as_deref(),
            Some("画面传输较慢 · 试帧往返 321 ms")
        );
        metrics.update(&json!({"directdesk_trial":"slow","directdesk_rtt":"400"}));
        assert_eq!(
            metrics.trial.as_deref(),
            Some("直连延迟较高 · 直连试测 400 ms")
        );
        metrics.update(&json!({"directdesk_trial":"","delay":"13"}));
        assert!(metrics.trial.is_none());
        assert_eq!(metrics.label(), "13 ms  60 FPS  H265");
    }

    #[test]
    fn relay_reason_survives_quality_updates_until_the_route_changes() {
        let mut metrics = Metrics::default();
        metrics.update(&json!({"directdesk_trial":"relay_forced"}));
        metrics.update(&json!({"delay":"91","fps":"{}"}));
        assert_eq!(metrics.trial.as_deref(), Some("此设备已设置强制中继"));
        assert!(metrics.saved_relay);
        metrics.update(&json!({"directdesk_trial":"relay_save_failed"}));
        assert!(metrics.saved_relay);
        metrics.update(&json!({"directdesk_trial":"ice"}));
        assert!(!metrics.saved_relay);
        assert_eq!(metrics.trial.as_deref(), Some("正在尝试 ID 直连"));
        metrics.update(&json!({"directdesk_trial":""}));
        assert!(metrics.trial.is_none());
    }

    #[test]
    fn only_a_saved_peer_policy_offers_route_reset() {
        let mut metrics = Metrics::default();
        for label in [
            "relay_session",
            "relay_proxy",
            "relay_websocket",
            "relay_unverified",
            "relay_restricted",
            "relay_no_offer",
            "relay_webrtc_off",
            "ice_failed",
            "",
        ] {
            metrics.set_trial("relay_forced", "");
            metrics.set_trial(label, "");
            assert!(!metrics.saved_relay, "{label}");
        }
    }

    #[test]
    fn only_known_trial_states_and_bounded_measurements_are_displayed() {
        assert!(trial_status("invalid", "52").is_none());
        for bad in ["", "0", "-1", "5001", "invalid"] {
            assert_eq!(trial_status("slow", bad).as_deref(), Some("直连延迟较高"));
        }
        assert_eq!(
            trial_status("ice_no_mapping", "42").as_deref(),
            Some("双方均无公网映射")
        );
    }
}
