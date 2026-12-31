//! Present NV12 at the canvas resolution. The CPU only uploads one luma
//! and one interleaved chroma plane. Keep the full RGBA path for other
//! codecs and for contexts without R8/RG8 or a working shader compiler.
use eframe::{egui, egui_glow, glow};
use engine::native::Frame;
use glow::HasContext;
use std::sync::Arc;

const VERTEX: &str = r#"
out vec2 uv;
uniform vec4 crop;
void main() {
    vec2 p = vec2(gl_VertexID == 1 ? 2.0 : 0.0, gl_VertexID == 2 ? 2.0 : 0.0);
    gl_Position = vec4(p * 2.0 - 1.0, 0.0, 1.0);
    uv = crop.xy + vec2(p.x, 1.0 - p.y) * crop.zw;
}"#;

// Match the limited-range BT.601 conversion used by libyuv's NV12ToABGR.
// egui_glow paints in gamma space with framebuffer sRGB conversion off.
const FRAGMENT: &str = r#"
in vec2 uv;
uniform sampler2D luma;
uniform sampler2D chroma;
out vec4 color;
void main() {
    float y = (texture(luma, uv).r - 16.0/255.0) * (255.0/219.0);
    vec2 c = texture(chroma, uv).rg - vec2(128.0/255.0);
    color = vec4(y + 1.596 * c.y, y - 0.392 * c.x - 0.813 * c.y,
                 y + 2.017 * c.x, 1.0);
}"#;

// Keep the extra driver allocation within one DCI 4K NV12 frame. Larger
// desktops can still upload both planes directly from the decoder's slices.
const MAX_UNPACK_BYTES: usize = 4096 * 2160 * 3 / 2;

fn nv12_length(width: usize, height: usize) -> Option<usize> {
    let valid = (2..=16384).contains(&width)
        && (2..=16384).contains(&height)
        && width % 2 == 0
        && height % 2 == 0;
    valid.then(|| width * height * 3 / 2)
}

pub(super) struct Renderer {
    gl: Arc<glow::Context>,
    program: glow::Program,
    vao: Option<glow::VertexArray>,
    textures: Vec<glow::Texture>,
    unpack: Option<glow::Buffer>,
    size: [usize; 2],
    crop: Option<glow::UniformLocation>,
}

impl Renderer {
    // Only create, update and destroy these objects on the UI thread, with
    // eframe's window context current. The decoding thread never touches GL.
    pub fn new(gl: &Arc<glow::Context>) -> Option<Self> {
        let version = gl.version();
        if version.major < 3 {
            return None;
        }
        let header = if version.is_embedded {
            "#version 300 es\nprecision highp float;\n"
        } else if version.major > 3 || version.minor >= 2 {
            "#version 150\n"
        } else {
            "#version 130\n"
        };
        // SAFETY: caller is eframe::App::update. Drop releases all objects
        // created so far, including when compilation or allocation fails.
        unsafe {
            let mut renderer = Self {
                gl: gl.clone(),
                program: gl.create_program().ok()?,
                vao: None,
                textures: Vec::with_capacity(2),
                unpack: None,
                size: [0, 0],
                crop: None,
            };
            for (kind, body) in [
                (glow::VERTEX_SHADER, VERTEX),
                (glow::FRAGMENT_SHADER, FRAGMENT),
            ] {
                let shader = gl.create_shader(kind).ok()?;
                gl.shader_source(shader, &format!("{header}{body}"));
                gl.compile_shader(shader);
                let compiled = gl.get_shader_compile_status(shader);
                if compiled {
                    gl.attach_shader(renderer.program, shader);
                }
                gl.delete_shader(shader);
                if !compiled {
                    return None;
                }
            }
            gl.link_program(renderer.program);
            if !gl.get_program_link_status(renderer.program) {
                return None;
            }
            renderer.vao = Some(gl.create_vertex_array().ok()?);
            renderer.crop = Some(gl.get_uniform_location(renderer.program, "crop")?);
            for name in ["luma", "chroma"] {
                let location = gl.get_uniform_location(renderer.program, name)?;
                let texture = gl.create_texture().ok()?;
                gl.use_program(Some(renderer.program));
                gl.uniform_1_i32(Some(&location), renderer.textures.len() as i32);
                gl.use_program(None);
                renderer.textures.push(texture);
                gl.bind_texture(glow::TEXTURE_2D, Some(texture));
                for key in [glow::TEXTURE_MIN_FILTER, glow::TEXTURE_MAG_FILTER] {
                    gl.tex_parameter_i32(glow::TEXTURE_2D, key, glow::LINEAR as i32);
                }
                for key in [glow::TEXTURE_WRAP_S, glow::TEXTURE_WRAP_T] {
                    gl.tex_parameter_i32(glow::TEXTURE_2D, key, glow::CLAMP_TO_EDGE as i32);
                }
                gl.bind_texture(glow::TEXTURE_2D, None);
            }
            if gl.get_error() != glow::NO_ERROR {
                return None;
            }
            // Mapped unpack buffers help desktop NVIDIA drivers. Mesa Intel
            // copies these through a slower path, so keep host uploads there.
            if !version.is_embedded && gl.get_parameter_string(glow::VENDOR) == "NVIDIA Corporation"
            {
                renderer.unpack = gl.create_buffer().ok();
            }
            Some(renderer)
        }
    }

    pub fn upload(&mut self, frame: &Frame) -> bool {
        let (width, height) = (frame.width, frame.height);
        if !frame.nv12 || nv12_length(width, height) != Some(frame.pixels.len()) {
            return false;
        }
        let gl = &self.gl;
        // SAFETY: the owning window's GL context is current for the whole upload.
        // A bound unpack buffer changes the meaning of every texture data pointer.
        unsafe {
            gl.active_texture(glow::TEXTURE0);
            let alignment = gl.get_parameter_i32(glow::UNPACK_ALIGNMENT);
            let previous = gl.get_parameter_buffer(glow::PIXEL_UNPACK_BUFFER_BINDING);
            gl.pixel_store_i32(glow::UNPACK_ALIGNMENT, 1);
            let mut uploaded = false;
            if let Some(buffer) = self
                .unpack
                .filter(|_| frame.pixels.len() <= MAX_UNPACK_BYTES)
            {
                gl.bind_buffer(glow::PIXEL_UNPACK_BUFFER, Some(buffer));
                uploaded = self.stage_frame(frame) && self.upload_planes(frame, true);
                if !uploaded {
                    // Retry this frame with host slices and retire the failed buffer.
                    gl.delete_buffer(buffer);
                    self.unpack = None;
                }
            }
            if !uploaded {
                gl.bind_buffer(glow::PIXEL_UNPACK_BUFFER, None);
                uploaded = self.upload_planes(frame, false);
            }
            gl.bind_buffer(glow::PIXEL_UNPACK_BUFFER, previous);
            gl.pixel_store_i32(glow::UNPACK_ALIGNMENT, alignment);
            gl.bind_texture(glow::TEXTURE_2D, None);
            if uploaded {
                self.size = [width, height];
            }
            uploaded
        }
    }

    // SAFETY: upload() bound our pixel unpack buffer and checked the packed
    // frame length. The largest allowed frame fits GL's signed size argument.
    unsafe fn stage_frame(&self, frame: &Frame) -> bool {
        let gl = &self.gl;
        let length = frame.pixels.len() as i32;
        if self.size != [frame.width, frame.height] {
            gl.buffer_data_size(glow::PIXEL_UNPACK_BUFFER, length, glow::STREAM_DRAW);
            if gl.get_error() != glow::NO_ERROR {
                return false;
            }
        }
        // Invalidate the old contents so GL can reuse or rename the storage
        // while the preceding draw is still reading from it.
        let mapped = gl.map_buffer_range(
            glow::PIXEL_UNPACK_BUFFER,
            0,
            length,
            glow::MAP_WRITE_BIT | glow::MAP_INVALIDATE_BUFFER_BIT,
        );
        if mapped.is_null() {
            gl.get_error();
            return false;
        }
        std::ptr::copy_nonoverlapping(frame.pixels.as_ptr(), mapped, frame.pixels.len());
        gl.unmap_buffer(glow::PIXEL_UNPACK_BUFFER);
        gl.get_error() == glow::NO_ERROR
    }

    // SAFETY: upload() validated the plane dimensions and selected matching
    // unpack state. The chroma plane immediately follows the luma plane.
    unsafe fn upload_planes(&self, frame: &Frame, buffered: bool) -> bool {
        let (width, height) = (frame.width, frame.height);
        let (y, uv) = frame.pixels.split_at(width * height);
        let gl = &self.gl;
        for (texture, plane, offset, scale, internal, format) in [
            (self.textures[0], y, 0, 1, glow::R8, glow::RED),
            (self.textures[1], uv, y.len(), 2, glow::RG8, glow::RG),
        ] {
            gl.bind_texture(glow::TEXTURE_2D, Some(texture));
            let w = width as i32 / scale;
            let h = height as i32 / scale;
            let data = if buffered {
                glow::PixelUnpackData::BufferOffset(offset as u32)
            } else {
                glow::PixelUnpackData::Slice(Some(plane))
            };
            if self.size == [width, height] {
                gl.tex_sub_image_2d(
                    glow::TEXTURE_2D,
                    0,
                    0,
                    0,
                    w,
                    h,
                    format,
                    glow::UNSIGNED_BYTE,
                    data,
                );
            } else {
                gl.tex_image_2d(
                    glow::TEXTURE_2D,
                    0,
                    internal as i32,
                    w,
                    h,
                    0,
                    format,
                    glow::UNSIGNED_BYTE,
                    data,
                );
            }
        }
        gl.get_error() == glow::NO_ERROR
    }

    pub fn paint(&self, ui: &egui::Ui, rect: egui::Rect) {
        // egui clamps callback viewports to the framebuffer. Crop the UVs
        // to the visible region as well, otherwise 1:1 zoom stretches video.
        let visible = rect.intersect(ui.clip_rect());
        if !visible.is_positive() {
            return;
        }
        let offset = (visible.min - rect.min) / rect.size();
        let extent = visible.size() / rect.size();
        let crop = self.crop;
        let program = self.program;
        let vao = self.vao;
        let textures = [self.textures[0], self.textures[1]];
        let draw = egui_glow::CallbackFn::new(move |_, painter| {
            let gl = painter.gl();
            // SAFETY: egui invokes this callback in the current paint pass,
            // setting the canvas viewport and restoring its own pipeline.
            unsafe {
                gl.use_program(Some(program));
                gl.uniform_4_f32(crop.as_ref(), offset.x, offset.y, extent.x, extent.y);
                gl.bind_vertex_array(vao);
                for (unit, texture) in textures.iter().enumerate() {
                    gl.active_texture(glow::TEXTURE0 + unit as u32);
                    gl.bind_texture(glow::TEXTURE_2D, Some(*texture));
                }
                // The NV12 shader always emits opaque pixels. Avoid reading the
                // destination for every pixel, then restore blending for egui.
                gl.disable(glow::BLEND);
                gl.draw_arrays(glow::TRIANGLES, 0, 3);
                gl.enable(glow::BLEND);
                gl.bind_texture(glow::TEXTURE_2D, None);
                gl.active_texture(glow::TEXTURE0);
                gl.bind_texture(glow::TEXTURE_2D, None);
                gl.bind_vertex_array(None);
                gl.use_program(None);
            }
        });
        ui.painter().add(egui::PaintCallback {
            rect: visible,
            callback: Arc::new(draw),
        });
    }
}

impl Drop for Renderer {
    fn drop(&mut self) {
        // SAFETY: sessions release resources during update or on_exit,
        // before eframe tears down the owning window's GL context.
        unsafe {
            if let Some(buffer) = self.unpack {
                self.gl.delete_buffer(buffer);
            }
            for &texture in &self.textures {
                self.gl.delete_texture(texture);
            }
            if let Some(vao) = self.vao {
                self.gl.delete_vertex_array(vao);
            }
            self.gl.delete_program(self.program);
        }
    }
}
// Count unique frames submitted by this window. A decoder can outrun
// presentation; painting the same texture again never counts as a new frame.
#[derive(Default)]
pub(super) struct Playback {
    recent: std::collections::VecDeque<(std::time::Instant, [std::time::Duration; 3])>,
    planes: bool,
}

impl Playback {
    pub fn submit(&mut self, frame: &Frame, planes: bool) {
        let Some(decoded) = frame.decoded_at else {
            return;
        };
        let now = std::time::Instant::now();
        self.planes = planes;
        while self
            .recent
            .front()
            .is_some_and(|(at, _)| now.duration_since(*at).as_secs() > 0)
            || self.recent.len() >= 240
        {
            self.recent.pop_front();
        }
        self.recent.push_back((
            now,
            [
                frame.queued,
                frame.decode,
                now.saturating_duration_since(decoded),
            ],
        ));
    }

    fn sample(&self, now: std::time::Instant) -> (usize, [f64; 3]) {
        let mut count = 0;
        let mut sums = [0.; 3];
        for (_, timing) in self
            .recent
            .iter()
            .rev()
            .take_while(|(at, _)| now.duration_since(*at).as_secs() == 0)
        {
            count += 1;
            for (sum, value) in sums.iter_mut().zip(timing) {
                *sum += value.as_secs_f64() * 1000.;
            }
        }
        (count, sums.map(|ms| ms / count.max(1) as f64))
    }

    pub fn show(&self, ui: &mut egui::Ui, decoded: &str) {
        let (fps, [queue, decode, paint]) = self.sample(std::time::Instant::now());
        let path = if self.planes { "NV12" } else { "RGBA" };
        let decoded = if decoded.is_empty() { "—" } else { decoded };
        ui.label(format!("实际解码 {decoded} · 提交绘制 {fps} FPS"));
        if fps > 0 {
            crate::theme::note(ui, format!("{path} · 最近 1 秒均值（毫秒）"));
            crate::theme::note(
                ui,
                format!("排队 {queue:.1}  解码 {decode:.1}  等待绘制 {paint:.1}"),
            );
        }
        ui.ctx()
            .request_repaint_after(std::time::Duration::from_millis(250));
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::time::{Duration, Instant};

    #[test]
    fn nv12_layout_is_bounded_before_computing_buffer_offsets() {
        for (width, height) in [(0, 2), (2, 1), (5, 2), (2, 5), (2, 16386), (usize::MAX, 2)] {
            assert_eq!(nv12_length(width, height), None);
        }
        assert_eq!(nv12_length(2, 2), Some(6));
        assert_eq!(nv12_length(3840, 2160), Some(12_441_600));
        assert_eq!(nv12_length(2160, 4096), Some(MAX_UNPACK_BYTES));
        assert!(nv12_length(7680, 4320).unwrap() > MAX_UNPACK_BYTES);
        assert!(nv12_length(16384, 16384).unwrap() <= i32::MAX as usize);
    }

    #[test]
    fn playback_counts_recent_submissions_without_idle_repaints() {
        let now = Instant::now();
        let timings = [Duration::from_millis(2); 3];
        let mut playback = Playback::default();
        playback.recent.push_back((now, timings));
        playback
            .recent
            .push_back((now + Duration::from_millis(500), timings));
        assert_eq!(
            playback.sample(now + Duration::from_millis(800)),
            (2, [2.; 3])
        );
        assert_eq!(playback.sample(now + Duration::from_secs(1)), (1, [2.; 3]));
        assert_eq!(playback.sample(now + Duration::from_secs(2)), (0, [0.; 3]));
    }
}
