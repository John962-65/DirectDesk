use engine::native::gamepad::Report;

#[cfg(windows)]
#[derive(Default)]
pub(super) struct Source {
    slot: Option<u32>,
}

#[cfg(windows)]
impl Source {
    pub fn open() -> Option<Self> {
        Some(Self::default())
    }

    pub fn poll(&mut self) -> Option<Report> {
        #[repr(C)]
        #[derive(Default)]
        struct State {
            packet: u32,
            buttons: u16,
            triggers: [u8; 2],
            axes: [i16; 4],
        }
        #[link(name = "xinput9_1_0")]
        extern "system" {
            fn XInputGetState(index: u32, state: *mut State) -> u32;
        }
        let mut state = State::default();
        // SAFETY: the structure matches XINPUT_STATE and lives across the call.
        let mut read = |slot| unsafe { XInputGetState(slot, &mut state) == 0 };
        self.slot = match self.slot {
            Some(slot) => read(slot).then_some(slot),
            None => (0..4).find(|&slot| read(slot)),
        };
        self.slot?;
        let buttons = Report::from_xinput_buttons(state.buttons);
        let [lx, ly, rx, ry] = state.axes;
        Some(Report {
            buttons,
            sticks: [lx, ly.saturating_neg(), rx, ry.saturating_neg()],
            triggers: state.triggers,
        })
    }
}

#[cfg(not(windows))]
pub(super) use sdl::Source;

#[cfg(not(windows))]
mod sdl {
    use super::Report;
    use libloading::Library;
    use std::ffi::c_void;
    const GAMECONTROLLER: u32 = 0x2000;
    type Handle = *mut c_void;

    // Hold the dynamic library until the controller is closed. On the UI
    // thread only, including SDL's joystick updates and hotplug detection.
    pub struct Source {
        _library: Library,
        handle: Handle,
        update: unsafe extern "C" fn(),
        count: unsafe extern "C" fn() -> i32,
        open: unsafe extern "C" fn(i32) -> Handle,
        attached: unsafe extern "C" fn(Handle) -> i32,
        button: unsafe extern "C" fn(Handle, i32) -> u8,
        axis: unsafe extern "C" fn(Handle, i32) -> i16,
        close: unsafe extern "C" fn(Handle),
        active: bool,
        quit: unsafe extern "C" fn(u32),
    }

    impl Source {
        pub fn open() -> Option<Self> {
            #[cfg(target_os = "linux")]
            let names = ["libSDL2-2.0.so.0"];
            #[cfg(target_os = "macos")]
            let names = [
                "/Library/Frameworks/SDL2.framework/SDL2",
                "/opt/homebrew/lib/libSDL2.dylib",
                "/usr/local/lib/libSDL2.dylib",
            ];
            // SAFETY: resolve the complete SDL2 interface before initializing
            // it. All function pointers are kept alive by _library.
            unsafe {
                let lib = names.iter().find_map(|name| Library::new(name).ok())?;
                let init = *lib
                    .get::<unsafe extern "C" fn(u32) -> i32>(b"SDL_InitSubSystem")
                    .ok()?;
                let mut source = Self {
                    active: false,
                    handle: std::ptr::null_mut(),
                    update: *lib.get(b"SDL_GameControllerUpdate").ok()?,
                    count: *lib.get(b"SDL_NumJoysticks").ok()?,
                    open: *lib.get(b"SDL_GameControllerOpen").ok()?,
                    attached: *lib.get(b"SDL_GameControllerGetAttached").ok()?,
                    button: *lib.get(b"SDL_GameControllerGetButton").ok()?,
                    axis: *lib.get(b"SDL_GameControllerGetAxis").ok()?,
                    close: *lib.get(b"SDL_GameControllerClose").ok()?,
                    quit: *lib.get(b"SDL_QuitSubSystem").ok()?,
                    _library: lib,
                };
                source.active = init(GAMECONTROLLER) == 0;
                source.active.then_some(source)
            }
        }

        pub fn poll(&mut self) -> Option<Report> {
            // SAFETY: handles are only obtained from SDL and closed once.
            unsafe {
                (self.update)();
                if !self.handle.is_null() && (self.attached)(self.handle) == 0 {
                    (self.close)(self.handle);
                    self.handle = std::ptr::null_mut();
                    return None;
                }
                if self.handle.is_null() {
                    for i in 0..(self.count)() {
                        self.handle = (self.open)(i);
                        if !self.handle.is_null() {
                            break;
                        }
                    }
                }
                if self.handle.is_null() {
                    return None;
                }
                let buttons = (0..15).fold(0, |mask, i| {
                    mask | (u16::from((self.button)(self.handle, i) != 0) << i)
                });
                let axis = |i| (self.axis)(self.handle, i);
                Some(Report {
                    buttons,
                    sticks: [axis(0), axis(1), axis(2), axis(3)],
                    triggers: [axis(4), axis(5)].map(|v| (v.max(0) >> 7) as u8),
                })
            }
        }
    }
    #[cfg(all(test, target_os = "linux"))]
    #[test]
    #[ignore = "requires SDL 2.0.14+ in an isolated desktop"]
    fn virtual_controller_hotplug_and_axis_roundtrip() {
        let mut source = Source::open().expect("SDL2 controller subsystem");
        // SAFETY: create an in-process SDL joystick only. The library and
        // joystick both outlive the updates, then detach our own index.
        unsafe {
            let lib = &source._library;
            let attach = *lib
                .get::<unsafe extern "C" fn(i32, i32, i32, i32) -> i32>(
                    b"SDL_JoystickAttachVirtual",
                )
                .unwrap();
            let detach = *lib
                .get::<unsafe extern "C" fn(i32) -> i32>(b"SDL_JoystickDetachVirtual")
                .unwrap();
            let open = *lib
                .get::<unsafe extern "C" fn(i32) -> Handle>(b"SDL_JoystickOpen")
                .unwrap();
            let close = *lib
                .get::<unsafe extern "C" fn(Handle)>(b"SDL_JoystickClose")
                .unwrap();
            let press = *lib
                .get::<unsafe extern "C" fn(Handle, i32, u8) -> i32>(
                    b"SDL_JoystickSetVirtualButton",
                )
                .unwrap();
            let move_axis = *lib
                .get::<unsafe extern "C" fn(Handle, i32, i16) -> i32>(b"SDL_JoystickSetVirtualAxis")
                .unwrap();
            assert_eq!((source.count)(), 0);
            let index = attach(1, 6, 15, 1);
            assert_eq!(index, 0);
            let handle = open(index);
            assert!(!handle.is_null());
            assert_eq!(press(handle, 0, 1), 0);
            assert_eq!(move_axis(handle, 0, 15000), 0);
            let report = source.poll().unwrap();
            assert_eq!(report.buttons & 1, 1);
            assert_eq!(report.sticks[0], 15000);
            assert_eq!(press(handle, 0, 0), 0);
            assert_eq!(source.poll().unwrap().buttons & 1, 0);
            close(handle);
            assert_eq!(detach(index), 0);
            assert!(source.poll().is_none());
        }
    }

    impl Drop for Source {
        fn drop(&mut self) {
            // SAFETY: closing precedes the matching subsystem teardown.
            unsafe {
                if !self.handle.is_null() {
                    (self.close)(self.handle);
                }
                if self.active {
                    (self.quit)(GAMECONTROLLER);
                }
            }
        }
    }
}
