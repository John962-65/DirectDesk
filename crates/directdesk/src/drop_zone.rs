//! A native drop destination only exists for a locally armed, authorized drag.
use crate::{desktop::files::dropped, theme};
use eframe::egui::{self, Context, Pos2, ViewportBuilder, ViewportId};
use std::{
    path::PathBuf,
    time::{Duration, Instant},
};
use uuid::Uuid;

#[derive(Clone, Copy, PartialEq)]
pub enum Destination {
    Lan(Uuid),
    Desktop(Uuid),
}

struct Popup {
    destination: Destination,
    position: Pos2,
    last_armed: Instant,
    #[cfg(target_os = "linux")]
    next_refresh: Instant,
}

#[derive(Default)]
pub struct DropZone(Option<Popup>);

impl DropZone {
    /// Preserve the destination briefly after mouse-up so the system can
    /// finish asynchronously delivering the file URLs to the window.
    pub fn update(&mut self, ctx: &Context, target: Option<(Destination, bool)>) -> Vec<PathBuf> {
        let Some((destination, armed)) = target else {
            self.0 = None;
            return Vec::new();
        };
        let now = Instant::now();
        if self.0.as_ref().is_some_and(|p| {
            p.destination != destination
                || (!armed && p.last_armed.elapsed() > Duration::from_millis(500))
        }) {
            self.0 = None;
        }
        let size = egui::vec2(248., 86.);
        if self.0.is_none() && armed {
            // macOS returns screen positions in logical points.
            let scale = if cfg!(target_os = "macos") {
                1.
            } else {
                ctx.pixels_per_point()
            };
            if let Some((x, y)) =
                engine::native::drop_position((size.x * scale) as i32, (size.y * scale) as i32)
            {
                self.0 = Some(Popup {
                    destination,
                    position: egui::pos2(x as f32 / scale, y as f32 / scale),
                    last_armed: now,
                    #[cfg(target_os = "linux")]
                    next_refresh: now,
                });
            }
        }
        let Some(popup) = self.0.as_mut() else {
            return Vec::new();
        };
        if armed {
            popup.last_armed = now;
        }
        let window = ViewportBuilder::default()
            .with_title("DirectDesk Drop")
            .with_position(popup.position)
            .with_inner_size(size)
            .with_resizable(false)
            .with_decorations(false)
            .with_active(false)
            .with_drag_and_drop(true)
            .with_always_on_top();
        ctx.request_repaint_after(Duration::from_millis(45));
        let paths =
            ctx.show_viewport_immediate(ViewportId::from_hash_of("edge-drop"), window, |sub, _| {
                egui::CentralPanel::default()
                    .frame(egui::Frame::new().fill(theme::ACCENT).inner_margin(12))
                    .show(sub, |ui| {
                        ui.vertical_centered(|ui| {
                            ui.colored_label(egui::Color32::WHITE, "DirectDesk");
                            ui.colored_label(egui::Color32::WHITE, "松开文件，确认发送");
                        });
                    });
                dropped(sub)
            });
        #[cfg(target_os = "linux")]
        if armed && paths.is_empty() && now >= popup.next_refresh {
            // Opening a viewport can trigger several immediate frames before
            // the WM maps it. A stationary drag must still discover it later.
            engine::native::refresh_drag_target();
            popup.next_refresh = now + Duration::from_millis(160);
        }
        if !paths.is_empty() {
            self.0 = None;
        }
        paths
    }
}
