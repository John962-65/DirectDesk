use super::Display;
use eframe::egui::{self, Context, Pos2, Rect, TextureHandle, Vec2};
use engine::flutter_ffi::{self as api, CursorShape};
use uuid::Uuid;

#[derive(Default)]
pub(super) struct Cursor {
    shape: Option<(String, TextureHandle, Vec2)>,
    pub position: Option<(i32, i32)>,
    pub embedded: bool,
    pub remote: bool,
    pub use_shape: bool,
}

fn shape_size(shape: &CursorShape) -> Option<[usize; 2]> {
    if !(1..=512).contains(&shape.width)
        || !(1..=512).contains(&shape.height)
        || !(0..shape.width).contains(&shape.hotx)
        || !(0..shape.height).contains(&shape.hoty)
    {
        return None;
    }
    let size = [shape.width as usize, shape.height as usize];
    (shape.colors.len() == size[0] * size[1] * 4).then_some(size)
}

impl Cursor {
    pub fn set(&mut self, ctx: &Context, name: String, shape: CursorShape) {
        self.shape = shape_size(&shape).map(|size| {
            let image = egui::ColorImage::from_rgba_unmultiplied(size, &shape.colors);
            let texture = ctx.load_texture("remote pointer", image, egui::TextureOptions::LINEAR);
            (
                name,
                texture,
                egui::vec2(shape.hotx as f32, shape.hoty as f32),
            )
        });
    }

    pub fn restore(&mut self, ctx: &Context, id: Uuid, name: &str) {
        if self
            .shape
            .as_ref()
            .is_some_and(|(current, _, _)| current == name)
        {
            return;
        }
        if let Some(shape) = api::session_get_cursor_shape(id, name.to_owned()) {
            self.set(ctx, name.to_owned(), shape);
        } else {
            self.shape = None;
        }
    }

    pub fn draw(&self, ui: &egui::Ui, response: &egui::Response, display: Display, control: bool) {
        // Keep the platform cursor independent of the video and swap intervals.
        if self.embedded || (control && !self.remote && !self.use_shape) {
            return;
        }
        let Some((_, texture, hot)) = &self.shape else {
            return;
        };
        let rect = response.rect;
        let scale = rect.size() / egui::vec2(display.width as f32, display.height as f32);
        let local = response.hover_pos().filter(|_| control && !self.remote);
        let pos = if let Some(point) = local {
            ui.ctx().set_cursor_icon(egui::CursorIcon::None);
            point
        } else if let Some((x, y)) = self.position.filter(|_| self.remote || !control) {
            rect.min + egui::vec2(x as f32 - display.x as f32, y as f32 - display.y as f32) * scale
        } else {
            return;
        };
        ui.painter().with_clip_rect(rect).image(
            texture.id(),
            Rect::from_min_size(pos - *hot * scale, texture.size_vec2() * scale),
            Rect::from_min_max(Pos2::ZERO, egui::pos2(1., 1.)),
            egui::Color32::WHITE,
        );
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn cursor_shape_requires_matching_dimensions_hotspot_and_buffer() {
        let mut shape = CursorShape {
            hotx: 0,
            hoty: 1,
            width: 1,
            height: 2,
            colors: vec![0; 8],
        };
        assert_eq!(shape_size(&shape), Some([1, 2]));
        shape.colors.pop();
        assert_eq!(shape_size(&shape), None);
        shape.colors.push(0);
        shape.hotx = 1;
        assert_eq!(shape_size(&shape), None);
        shape.width = i32::MAX;
        assert_eq!(shape_size(&shape), None);
    }
}
