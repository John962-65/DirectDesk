use super::{Input, Point, Rect, Sample};
use crate::{common::input::*, platform};
use hbb_common::{
    anyhow::{anyhow, ensure},
    ResultType,
};
use std::{
    cell::{Cell, RefCell},
    mem,
    ptr::null_mut,
};
use winapi::{
    shared::{
        minwindef::{LPARAM, LRESULT, WPARAM},
        windef::{HHOOK, HWND},
    },
    um::{libloaderapi::GetModuleHandleW, winuser::*},
};

// A low-level mouse hook is called on the installing thread. Only enqueue here:
// the network and the Flutter locks must never block the Windows hook chain.
thread_local! {
    static WHEEL: Cell<Point> = const { Cell::new((0, 0)) };
    static EVENTS: RefCell<Vec<Input>> = const { RefCell::new(Vec::new()) };
}

unsafe extern "system" fn mouse(code: i32, kind: WPARAM, data: LPARAM) -> LRESULT {
    if code < 0 {
        return CallNextHookEx(null_mut(), code, kind, data);
    }
    let info = &*(data as *const MSLLHOOKSTRUCT);
    let kind = kind as u32;
    let high = (info.mouseData >> 16) as i16;
    let event = match kind {
        WM_MOUSEMOVE => {
            let Some((x, y)) = platform::get_cursor_pos() else {
                return CallNextHookEx(null_mut(), code, kind as _, data);
            };
            Input::Move(info.pt.x - x, info.pt.y - y)
        }
        WM_LBUTTONDOWN | WM_LBUTTONUP => Input::Button(MOUSE_BUTTON_LEFT, kind == WM_LBUTTONDOWN),
        WM_RBUTTONDOWN | WM_RBUTTONUP => Input::Button(MOUSE_BUTTON_RIGHT, kind == WM_RBUTTONDOWN),
        WM_MBUTTONDOWN | WM_MBUTTONUP => Input::Button(MOUSE_BUTTON_WHEEL, kind == WM_MBUTTONDOWN),
        WM_XBUTTONDOWN | WM_XBUTTONUP => {
            let button = if high == 1 {
                MOUSE_BUTTON_BACK
            } else {
                MOUSE_BUTTON_FORWARD
            };
            Input::Button(button, kind == WM_XBUTTONDOWN)
        }
        WM_MOUSEWHEEL | WM_MOUSEHWHEEL => {
            // Precision wheels can send only part of a notch in each message.
            let (mut x, mut y) = WHEEL.get();
            if kind == WM_MOUSEWHEEL {
                y += i32::from(high);
            } else {
                x -= i32::from(high);
            }
            let step = i32::from(WHEEL_DELTA);
            WHEEL.set((x % step, y % step));
            if x / step == 0 && y / step == 0 {
                return 1;
            }
            Input::Scroll(x / step, y / step)
        }
        _ => return CallNextHookEx(null_mut(), code, kind as _, data),
    };
    EVENTS.with(|events| events.borrow_mut().push(event));
    1
}

// Installed and removed with the active, locally approved pointer grab.
// Only physical events from this crossing are eligible for forwarding.
unsafe extern "system" fn keyboard(code: i32, kind: WPARAM, data: LPARAM) -> LRESULT {
    if code != HC_ACTION {
        return CallNextHookEx(null_mut(), code, kind, data);
    }
    let info = &*(data as *const KBDLLHOOKSTRUCT);
    if info.flags & LLKHF_INJECTED != 0 {
        return CallNextHookEx(null_mut(), code, kind, data);
    }
    let down = match kind as u32 {
        WM_KEYDOWN | WM_SYSKEYDOWN => true,
        WM_KEYUP | WM_SYSKEYUP => false,
        _ => return CallNextHookEx(null_mut(), code, kind, data),
    };
    let mut scan = info.scanCode;
    if info.flags & LLKHF_EXTENDED != 0 && scan != 0x36 {
        scan |= 0xe000;
    }
    let key = rdev::win_key_from_scancode(scan);
    if let Some(event) = super::keyboard::input(key, down) {
        EVENTS.with(|events| events.borrow_mut().push(event));
        return 1;
    }
    CallNextHookEx(null_mut(), code, kind, data)
}

fn pressed(key: i32) -> bool {
    unsafe { GetAsyncKeyState(key) < 0 }
}

pub(super) struct Pointer {
    hook: HHOOK,
    keys: HHOOK,
    shield: HWND,
    anchor: Point,
}

impl Pointer {
    pub fn open() -> ResultType<Self> {
        Ok(Self {
            hook: null_mut(),
            keys: null_mut(),
            shield: null_mut(),
            anchor: (0, 0),
        })
    }

    pub fn sample(&self) -> ResultType<Sample> {
        let local = unsafe {
            Rect {
                x: GetSystemMetrics(SM_XVIRTUALSCREEN),
                y: GetSystemMetrics(SM_YVIRTUALSCREEN),
                width: GetSystemMetrics(SM_CXVIRTUALSCREEN),
                height: GetSystemMetrics(SM_CYVIRTUALSCREEN),
            }
        };
        Ok(Sample {
            local,
            pos: platform::get_cursor_pos().ok_or_else(|| anyhow!("pointer unavailable"))?,
            dragging: [VK_LBUTTON, VK_MBUTTON, VK_RBUTTON, VK_XBUTTON1, VK_XBUTTON2]
                .into_iter()
                .any(pressed),
            shift: pressed(VK_SHIFT),
        })
    }

    pub fn grab(&mut self, _local: Rect, with_keyboard: bool) -> ResultType<bool> {
        if with_keyboard
            && [VK_SHIFT, VK_CONTROL, VK_MENU, VK_LWIN, VK_RWIN, VK_ESCAPE]
                .into_iter()
                .any(pressed)
        {
            return Ok(false);
        }
        unsafe {
            // Keep a hidden cursor over our own window, away from monitor boundaries.
            // A one-pixel-alpha STATIC window receives no focus and never changes the system cursor.
            let x = GetSystemMetrics(SM_CXSCREEN) / 2;
            let y = GetSystemMetrics(SM_CYSCREEN) / 2;
            let class: Vec<u16> = "STATIC\0".encode_utf16().collect();
            let module = GetModuleHandleW(null_mut());
            self.shield = CreateWindowExW(
                WS_EX_NOACTIVATE | WS_EX_TOOLWINDOW | WS_EX_TOPMOST | WS_EX_LAYERED,
                class.as_ptr(),
                null_mut(),
                WS_POPUP,
                x - 1,
                y - 1,
                3,
                3,
                null_mut(),
                null_mut(),
                module,
                null_mut(),
            );
            ensure!(!self.shield.is_null(), "pointer window unavailable");
            ensure!(
                SetLayeredWindowAttributes(self.shield, 0, 1, LWA_ALPHA) != 0,
                "pointer window unavailable"
            );
            ShowWindow(self.shield, SW_SHOWNOACTIVATE);
            ensure!(platform::set_cursor_pos(x, y), "cannot move pointer");
            self.anchor = (x, y);
            SetCursor(null_mut());
            WHEEL.set((0, 0));
            EVENTS.with(|events| events.borrow_mut().clear());
            self.hook = SetWindowsHookExW(WH_MOUSE_LL, Some(mouse), module, 0);
            ensure!(!self.hook.is_null(), "pointer grab unavailable");
            if with_keyboard {
                self.keys = SetWindowsHookExW(WH_KEYBOARD_LL, Some(keyboard), module, 0);
                ensure!(!self.keys.is_null(), "keyboard grab unavailable");
            }
        }
        Ok(true)
    }

    pub fn events(&self) -> ResultType<Vec<Input>> {
        unsafe {
            let mut msg: MSG = mem::zeroed();
            while PeekMessageW(&mut msg, null_mut(), 0, 0, PM_REMOVE) != 0 {
                TranslateMessage(&msg);
                DispatchMessageW(&msg);
            }
        }
        if pressed(VK_ESCAPE) || platform::get_cursor_pos() != Some(self.anchor) {
            return Ok(vec![Input::Escape]);
        }
        Ok(EVENTS.with(|events| mem::take(&mut *events.borrow_mut())))
    }

    fn detach(&mut self) {
        unsafe {
            if !self.keys.is_null() {
                UnhookWindowsHookEx(self.keys);
                self.keys = null_mut();
            }
            EVENTS.with(|events| events.borrow_mut().clear());
            if !self.hook.is_null() {
                UnhookWindowsHookEx(self.hook);
                self.hook = null_mut();
            }
            if !self.shield.is_null() {
                DestroyWindow(self.shield);
                self.shield = null_mut();
            }
        }
    }

    pub fn release(&mut self, at: Point) -> ResultType<()> {
        self.detach();
        ensure!(
            platform::set_cursor_pos(at.0, at.1),
            "cannot return pointer"
        );
        Ok(())
    }
}

impl Drop for Pointer {
    fn drop(&mut self) {
        self.detach();
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn active_crossing_translates_shortcuts_arrows_and_local_escape() {
        let send = |scan, flags, message: u32| {
            let mut info: KBDLLHOOKSTRUCT = unsafe { mem::zeroed() };
            info.scanCode = scan;
            info.flags = flags;
            assert_eq!(
                unsafe { keyboard(0, message as _, &info as *const _ as _) },
                1
            );
        };
        send(0x1d, LLKHF_EXTENDED, WM_KEYDOWN);
        send(0x2e, 0, WM_KEYDOWN);
        send(0x2e, LLKHF_UP, WM_KEYUP);
        send(0x1d, LLKHF_EXTENDED | LLKHF_UP, WM_KEYUP);
        send(0x4b, LLKHF_EXTENDED, WM_KEYDOWN);
        send(1, 0, WM_KEYDOWN);
        assert_eq!(
            EVENTS.with(|events| mem::take(&mut *events.borrow_mut())),
            [
                Input::Key(0xe4, true),
                Input::Key(6, true),
                Input::Key(6, false),
                Input::Key(0xe4, false),
                Input::Key(0x50, true),
                Input::Escape
            ]
        );
    }

    #[test]
    fn hook_preserves_partial_wheel_steps_and_extended_buttons() {
        // Exercise the hook locally without installing it on the runner.
        let dispatch = |message: u32, high: i16| {
            let mut info: MSLLHOOKSTRUCT = unsafe { mem::zeroed() };
            info.mouseData = (high as u32) << 16;
            let result = unsafe { mouse(0, message as WPARAM, &info as *const _ as LPARAM) };
            assert_eq!(result, 1);
        };
        dispatch(WM_MOUSEWHEEL, 30);
        dispatch(WM_MOUSEHWHEEL, 60);
        dispatch(WM_MOUSEWHEEL, 90);
        dispatch(WM_MOUSEHWHEEL, 60);
        dispatch(WM_MOUSEWHEEL, -240);
        dispatch(WM_XBUTTONDOWN, 1);
        dispatch(WM_XBUTTONUP, 1);
        dispatch(WM_XBUTTONDOWN, 2);
        dispatch(WM_XBUTTONUP, 2);
        assert_eq!(
            EVENTS.with(|events| mem::take(&mut *events.borrow_mut())),
            vec![
                Input::Scroll(0, 1),
                Input::Scroll(-1, 0),
                Input::Scroll(0, -2),
                Input::Button(MOUSE_BUTTON_BACK, true),
                Input::Button(MOUSE_BUTTON_BACK, false),
                Input::Button(MOUSE_BUTTON_FORWARD, true),
                Input::Button(MOUSE_BUTTON_FORWARD, false),
            ]
        );
    }
}
