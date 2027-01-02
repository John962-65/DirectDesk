//! A reference to a decoded hardware surface. Only the UI thread owns GL objects.
use std::ffi::{c_int, c_void};
use std::ptr::{self, NonNull};
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant};

static INTEROP: AtomicBool = AtomicBool::new(false);

pub fn enable_interop(enable: bool) {
    INTEROP.store(enable, Ordering::Release);
}

// The GL capability is shared by the window. Failed resource registrations
// belong only to the decoder/device that supplied the affected surface.
#[derive(Default, Clone)]
pub(super) struct Interop(Arc<Mutex<Retry>>);

#[derive(Default)]
struct Retry {
    after: Option<Instant>,
    failures: u32,
}

impl Interop {
    fn available(&self, now: Instant) -> bool {
        self.0.lock().unwrap().after.is_none_or(|at| now >= at)
    }

    fn failed(&self, now: Instant) {
        let mut retry = self.0.lock().unwrap();
        // A second decoded frame may already be on its way to the UI.
        if retry.after.is_some_and(|at| now < at) {
            return;
        }
        let delay = Duration::from_millis(250) * (1 << retry.failures);
        retry.after = Some(now + delay);
        retry.failures = (retry.failures + 1).min(5);
    }

    fn recovered(&self) {
        *self.0.lock().unwrap() = Retry::default();
    }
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
    interop: Interop,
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

    pub fn presented(&self) {
        self.interop.recovered();
    }

    pub fn download(&self, dst: &mut Vec<u8>) -> bool {
        self.interop.failed(Instant::now());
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
    interop: &Interop,
    packet: &[u8],
    length: c_int,
    output: *mut c_void,
    surface: Option<&mut Option<Surface>>,
) -> c_int {
    let Some(slot) =
        surface.filter(|_| INTEROP.load(Ordering::Acquire) && interop.available(Instant::now()))
    else {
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
            interop: interop.clone(),
            size: [size[0] as usize, size[1] as usize],
        };
        if result >= 0 {
            *slot = Some(retained);
        }
    }
    result
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn failed_registration_only_pauses_its_decoder_and_success_resets_backoff() {
        let decoder = Interop::default();
        let surface = decoder.clone();
        let other = Interop::default();
        let mut now = Instant::now();
        for ms in [250, 500, 1000, 2000, 4000, 8000, 8000] {
            let delay = Duration::from_millis(ms);
            assert!(decoder.available(now));
            surface.failed(now);
            surface.failed(now + delay / 2);
            assert!(other.available(now));
            now += delay;
            assert!(!decoder.available(now - Duration::from_millis(1)));
        }
        surface.recovered();
        assert!(decoder.available(now));
        surface.failed(now);
        assert!(decoder.available(now + Duration::from_millis(250)));
    }
}
