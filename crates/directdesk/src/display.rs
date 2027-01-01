//! Choose presentation after glutin has made the window's real context current.
use eframe::{
    glow::{self, HasContext},
    CreationContext,
};

fn hardware(renderer: &str) -> bool {
    let name = renderer.to_ascii_lowercase();
    !name.is_empty()
        && ![
            "llvmpipe",
            "softpipe",
            "swiftshader",
            "software",
            "gdi generic",
            "basic render",
            "virtualbox",
            "virgl",
            "svga3d",
        ]
        .iter()
        .any(|v| name.contains(v))
}

pub fn gpu_textures(cc: &CreationContext<'_>) -> bool {
    // SAFETY: eframe's creation callback owns the current GL context.
    let Some(gl) = &cc.gl else { return false };
    if gl.version().is_embedded || !accelerated(cc) {
        return false;
    }
    #[cfg(windows)]
    {
        cc.get_proc_address.is_some_and(|resolve| {
            let address = resolve(c"wglDXOpenDeviceNV");
            !matches!(address as isize, -1..=3)
        })
    }
    #[cfg(target_os = "macos")]
    {
        gl.version().major >= 4 || (gl.version().major == 3 && gl.version().minor >= 2)
    }
    #[cfg(target_os = "linux")]
    {
        (unsafe { gl.get_parameter_string(glow::VENDOR) }) == "NVIDIA Corporation"
    }
}

pub fn accelerated(cc: &CreationContext<'_>) -> bool {
    cc.gl.as_ref().is_some_and(|gl| {
        // SAFETY: called in eframe's creation callback, on the GL thread.
        gl.version().major >= 3 && hardware(&unsafe { gl.get_parameter_string(glow::RENDERER) })
    })
}

#[cfg(target_os = "linux")]
pub fn immediate(_: &CreationContext<'_>) -> bool {
    use libloading::Library;
    use std::ffi::{c_int, c_ulong, c_void};
    type Display = *mut c_void;
    type GetDisplay = unsafe extern "C" fn() -> Display;
    type EglSwap = unsafe extern "C" fn(Display, c_int) -> u32;
    type GetDrawable = unsafe extern "C" fn() -> c_ulong;
    type GlxSwap = unsafe extern "C" fn(Display, c_ulong, c_int);
    type Query = unsafe extern "C" fn(Display, c_ulong, c_int, *mut u32);
    // SAFETY: use the current display/drawable only. Resolve both backends
    // lazily so a GLX-only system has no startup dependency on EGL.
    unsafe {
        if let Ok(egl) = Library::new("libEGL.so.1") {
            if let (Ok(current), Ok(swap)) = (
                egl.get::<GetDisplay>(b"eglGetCurrentDisplay"),
                egl.get::<EglSwap>(b"eglSwapInterval"),
            ) {
                let display = current();
                if !display.is_null() {
                    return swap(display, 0) != 0;
                }
            }
        }
        let Ok(gl) = Library::new("libGL.so.1") else {
            return false;
        };
        let (Ok(current), Ok(drawable), Ok(swap), Ok(query)) = (
            gl.get::<GetDisplay>(b"glXGetCurrentDisplay"),
            gl.get::<GetDrawable>(b"glXGetCurrentDrawable"),
            gl.get::<GlxSwap>(b"glXSwapIntervalEXT"),
            gl.get::<Query>(b"glXQueryDrawable"),
        ) else {
            return false;
        };
        let (display, window) = (current(), drawable());
        if display.is_null() || window == 0 {
            return false;
        }
        // GLX_SWAP_INTERVAL_EXT. Unsupported attributes leave the default.
        let mut interval = u32::MAX;
        swap(display, window, 0);
        query(display, window, 0x20F1, &mut interval);
        interval == 0
    }
}

#[cfg(windows)]
pub fn immediate(cc: &CreationContext<'_>) -> bool {
    let Some(resolve) = cc.get_proc_address else {
        return false;
    };
    let address = resolve(c"wglSwapIntervalEXT");
    if matches!(address as isize, -1..=3) {
        return false;
    }
    // SAFETY: WGL_EXT_swap_control uses WINAPI and an integer interval.
    unsafe {
        let swap: unsafe extern "system" fn(i32) -> i32 = std::mem::transmute(address);
        swap(0) != 0
    }
}

#[cfg(target_os = "macos")]
pub fn immediate(_: &CreationContext<'_>) -> bool {
    use std::ffi::c_void;
    #[link(name = "OpenGL", kind = "framework")]
    extern "C" {
        fn CGLGetCurrentContext() -> *mut c_void;
        fn CGLSetParameter(context: *mut c_void, key: i32, value: *const i32) -> i32;
    }
    // SAFETY: CGL only borrows the interval during this call.
    unsafe {
        let context = CGLGetCurrentContext();
        !context.is_null() && CGLSetParameter(context, 222, &0) == 0
    }
}

#[cfg(test)]
mod tests {
    #[test]
    fn auto_excludes_software_and_virtual_renderers() {
        for name in [
            "",
            "llvmpipe (LLVM 18)",
            "GDI Generic",
            "SwiftShader",
            "Apple Software Renderer",
            "SVGA3D",
        ] {
            assert!(!super::hardware(name));
        }
        for name in ["Apple M3", "NVIDIA RTX", "Mesa Intel UHD"] {
            assert!(super::hardware(name));
        }
    }
}
