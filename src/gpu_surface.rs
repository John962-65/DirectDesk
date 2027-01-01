//! A reference to a decoded hardware surface. Only the UI thread owns GL objects.
use std::ffi::{c_int, c_void};
use std::ptr::{self, NonNull};
use std::sync::atomic::{AtomicBool, Ordering};

static INTEROP: AtomicBool = AtomicBool::new(false);

pub fn enable_interop(enable: bool) {
    INTEROP.store(enable, Ordering::Release);
}

extern "C" {
    fn dd_decode_surface(
        decoder: *mut c_void,
        bytes: *const u8,
        length: c_int,
        output: *mut c_void,
        frame: *mut *mut c_void,
        size: *mut c_int,
    ) -> c_int;
    fn dd_surface_drop(frame: *mut c_void);
    fn dd_surface_download(frame: *mut c_void, dst: *mut u8, size: usize) -> c_int;
    fn dd_surface_upload(frame: *mut c_void, textures: *mut *mut c_void, y: u32, uv: u32) -> c_int;
    fn dd_textures_drop(textures: *mut c_void);
}

pub struct Surface {
    frame: NonNull<c_void>,
    size: [usize; 2],
}

// SAFETY: an owned av_frame_clone holds refcounted, immutable decoder data.
// The UI takes exclusive ownership and never shares the frame across threads.
unsafe impl Send for Surface {}

impl Drop for Surface {
    fn drop(&mut self) {
        unsafe { dd_surface_drop(self.frame.as_ptr()) }
    }
}

impl Surface {
    pub fn dimensions(&self) -> [usize; 2] {
        self.size
    }

    pub fn download(&self, dst: &mut Vec<u8>) -> bool {
        let [width, height] = self.size;
        let len = width * height * 3 / 2;
        dst.clear();
        if dst.try_reserve(len).is_err() {
            return false;
        }
        // SAFETY: C checks the length and initializes both planes on success.
        unsafe {
            if dd_surface_download(self.frame.as_ptr(), dst.as_mut_ptr(), len) == 0 {
                return false;
            }
            dst.set_len(len);
        }
        true
    }
}

#[derive(Default)]
pub struct TextureRegistration {
    inner: *mut c_void,
}

impl TextureRegistration {
    /// # Safety
    /// The caller owns both GL names in the current context. They must be
    /// allocated at the plane sizes and kept until this registration is dropped.
    pub unsafe fn upload(&mut self, frame: &Surface, y: u32, uv: u32) -> bool {
        dd_surface_upload(frame.frame.as_ptr(), &mut self.inner, y, uv) != 0
    }
}

impl Drop for TextureRegistration {
    fn drop(&mut self) {
        unsafe { dd_textures_drop(self.inner) }
    }
}

pub(super) unsafe fn decode(
    decoder: *mut c_void,
    packet: &[u8],
    length: c_int,
    output: *mut c_void,
    surface: Option<&mut Option<Surface>>,
) -> c_int {
    let Some(slot) = surface.filter(|_| INTEROP.load(Ordering::Acquire)) else {
        return super::ffmpeg_ram_decode(decoder, packet.as_ptr(), length, output);
    };
    let mut owned = ptr::null_mut();
    let mut size = [0; 2];
    let result = dd_decode_surface(
        decoder,
        packet.as_ptr(),
        length,
        output,
        &mut owned,
        size.as_mut_ptr(),
    );
    if let Some(frame) = NonNull::new(owned) {
        let retained = Surface {
            frame,
            size: [size[0] as usize, size[1] as usize],
        };
        if result >= 0 {
            *slot = Some(retained);
        }
    }
    result
}
