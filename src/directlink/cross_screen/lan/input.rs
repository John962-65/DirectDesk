use super::{wire::Frame, Edge, Rect};
use crate::common::input::*;
use crate::directlink::cross_screen::{
    self as screen, keyboard, native, HeldButtons, PointerLease, State, Status, Target,
};
use hbb_common::{
    anyhow::{anyhow, ensure},
    tokio::sync::mpsc,
    ResultType,
};
use std::{
    sync::{
        atomic::{AtomicBool, Ordering},
        Arc, Mutex,
    },
    thread,
    time::{Duration, Instant},
};

pub const SILENCE: Duration = Duration::from_millis(2400);

struct PointerSender {
    tx: mpsc::Sender<Frame>,
    failed: AtomicBool,
    keyboard: bool,
}

impl PointerSender {
    fn enqueue(&self, frame: Frame) {
        // Never block a native hook. A lost button-up would leave the other
        // desktop dragging, so terminate the entire lease on backpressure.
        if self.tx.try_send(frame).is_err() {
            self.failed.store(true, Ordering::Release);
        }
    }
}

impl Target for PointerSender {
    fn alive(&self, state: &Mutex<State>) -> bool {
        !self.failed.load(Ordering::Acquire)
            && state
                .lock()
                .unwrap()
                .last_poll
                .is_some_and(|last| last.elapsed() < SILENCE)
    }
    fn send(&self, mask: i32, x: i32, y: i32) {
        self.enqueue(Frame::Mouse { mask, x, y });
    }
    fn keyboard(&self) -> bool {
        self.keyboard
    }
    fn key(&self, usage: u8, down: bool) {
        if self.keyboard {
            self.enqueue(Frame::Key { usage, down });
        }
    }
    fn leave(&self) {
        self.enqueue(Frame::Leave);
    }
    fn files(&self) -> bool {
        super::files::allowed()
    }
}

pub struct Source {
    state: Arc<Mutex<State>>,
    thread: Option<thread::JoinHandle<ResultType<()>>>,
    pub rx: mpsc::Receiver<Frame>,
}

impl Source {
    pub fn start(edge: Edge, remote: Rect, keyboard: bool) -> ResultType<Self> {
        ensure!(remote.valid(), "invalid desktop");
        let lease = PointerLease::acquire()?;
        let (tx, rx) = mpsc::channel(96);
        let target = PointerSender {
            tx,
            failed: AtomicBool::new(false),
            keyboard,
        };
        let state = Arc::new(Mutex::new(State {
            round: 0,
            last_poll: Some(Instant::now()),
            status: Status::Local,
        }));
        let control = state.clone();
        let thread = thread::Builder::new()
            .name("lan-edge".into())
            .spawn(move || {
                let _lease = lease;
                #[cfg(target_os = "linux")]
                if wayland() {
                    control.lock().unwrap().status = Status::Authorizing;
                    return screen::wayland::run(&control, &target, remote, edge);
                }
                let mut pointer = native::Pointer::open()?;
                screen::run(&mut pointer, &control, &target, remote, edge)
            })?;
        Ok(Self {
            state,
            thread: Some(thread),
            rx,
        })
    }

    pub fn tick(&self, last: Instant) -> Status {
        let mut state = self.state.lock().unwrap();
        state.last_poll = Some(last);
        let status = state.status;
        if status == Status::Files {
            state.status = Status::Local;
        }
        status
    }

    // The capture loop returns Ok when its network lease expires. It may
    // finish before the select loop next checks the last heartbeat.
    pub fn capture_error(&mut self) -> bool {
        self.thread
            .take()
            .is_some_and(|t| !matches!(t.join(), Ok(Ok(()))))
    }
}

impl Drop for Source {
    fn drop(&mut self) {
        self.state.lock().unwrap().last_poll = None;
        if let Some(handle) = self.thread.take() {
            handle.thread().unpark();
            let _ = handle.join();
        }
    }
}

#[cfg(target_os = "linux")]
pub(super) fn wayland() -> bool {
    crate::platform::linux::current_is_wayland() || !crate::platform::linux::is_x11()
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(super) enum Action {
    Move(i32, i32),
    Button(i32, bool),
    Wheel(i32, i32),
    Key(u8, bool),
}

#[derive(Default)]
struct Buttons {
    held: HeldButtons,
    keys: keyboard::Held,
    entered: bool,
    // A captured gesture interrupted for a local prompt must end at the
    // origin before any of its button-up or movement records can be used.
    suppressed: bool,
}

impl Buttons {
    fn validate(&mut self, area: Rect, mask: i32, x: i32, y: i32) -> ResultType<Action> {
        if mask == MOUSE_TYPE_MOVE {
            ensure!(area.clamp((x, y)) == (x, y), "pointer outside display");
            self.entered = true;
            return Ok(Action::Move(x, y));
        }
        ensure!(self.entered, "no pointer");
        if mask == MOUSE_TYPE_WHEEL {
            ensure!(
                x.unsigned_abs() <= 120 && y.unsigned_abs() <= 120,
                "invalid wheel"
            );
            return Ok(Action::Wheel(x.clamp(-12, 12), y.clamp(-12, 12)));
        }
        ensure!(self.held.update(mask), "invalid button transition");
        Ok(Action::Button(
            mask >> 3,
            mask & MOUSE_TYPE_MASK == MOUSE_TYPE_DOWN,
        ))
    }

    fn key(&mut self, granted: bool, usage: u8, down: bool) -> ResultType<Action> {
        ensure!(
            granted && self.entered && !self.suppressed,
            "keyboard inactive"
        );
        ensure!(self.keys.update(usage, down), "invalid key transition");
        Ok(Action::Key(usage, down))
    }

    fn pause(&mut self) -> Vec<Action> {
        self.suppressed |= self.entered;
        self.release()
    }

    fn release(&mut self) -> Vec<Action> {
        self.entered = false;
        self.held
            .releases()
            .map(|mask| Action::Button(mask >> 3, false))
            .chain(self.keys.releases().map(|usage| Action::Key(usage, false)))
            .collect()
    }
}

pub struct PointerReceiver {
    _lease: PointerLease,
    buttons: Buttons,
    output: Output,
    pub area: Rect,
}

impl PointerReceiver {
    pub async fn open(keyboard: bool) -> ResultType<Self> {
        let lease = PointerLease::acquire()?;
        let output = Output::open(keyboard).await?;
        let area = output.area()?;
        ensure!(area.valid(), "invalid monitor");
        Ok(Self {
            _lease: lease,
            output,
            area,
            buttons: Buttons::default(),
        })
    }

    pub fn check(&self) -> ResultType<()> {
        ensure!(self.output.area()? == self.area, "display changed");
        Ok(())
    }

    pub async fn pause(&mut self) -> ResultType<()> {
        let mut result = Ok(());
        for action in self.buttons.pause() {
            // Try every release even if one key could not be delivered.
            result = result.and(self.output.apply(action).await);
        }
        self.output.leave();
        result
    }

    pub async fn event(&mut self, frame: Frame, blocked: bool, keyboard: bool) -> ResultType<bool> {
        match frame {
            Frame::Mouse { .. } | Frame::Key { .. } if blocked || self.buttons.suppressed => {
                self.pause().await?;
                self.buttons.suppressed = true;
            }
            Frame::Mouse { mask, x, y } => {
                let action = self.buttons.validate(self.area, mask, x, y)?;
                self.output.apply(action).await?;
            }
            // Old downs/ups may be in flight after either user disables sharing.
            Frame::Key { .. } if !keyboard => {}
            Frame::Key { usage, down } => {
                let action = self.buttons.key(keyboard, usage, down)?;
                self.output.apply(action).await?;
            }
            Frame::Leave => {
                self.pause().await?;
                self.buttons.suppressed = false;
            }
            _ => return Err(anyhow!("unexpected event")),
        }
        Ok(self.buttons.entered)
    }
}

impl Drop for PointerReceiver {
    fn drop(&mut self) {
        self.output.close(self.buttons.release());
    }
}

#[cfg(not(target_os = "linux"))]
struct Output {
    pointer: native::Pointer,
    mouse: enigo::Enigo,
    #[cfg(target_os = "macos")]
    keys: native::Keyboard,
}

#[cfg(not(target_os = "linux"))]
impl Output {
    async fn open(_keyboard: bool) -> ResultType<Self> {
        Ok(Self {
            pointer: native::Pointer::open()?,
            mouse: enigo::Enigo::new(),
            #[cfg(target_os = "macos")]
            keys: native::Keyboard::default(),
        })
    }
    fn area(&self) -> ResultType<Rect> {
        Ok(self.pointer.sample()?.local)
    }
    async fn apply(&mut self, action: Action) -> ResultType<()> {
        self.inject(action)
    }
    fn inject(&mut self, action: Action) -> ResultType<()> {
        use enigo::{MouseButton, MouseControllable};
        match action {
            Action::Move(x, y) => self.mouse.mouse_move_to(x, y),
            #[cfg(windows)]
            Action::Key(usage, down) => {
                if let Some(scan) = keyboard::key(usage)
                    .and_then(rdev::win_scancode_from_key)
                    .filter(|n| *n != 0)
                {
                    rdev::simulate_code(None, Some(scan), down)
                        .map_err(|_| anyhow!("keyboard unavailable"))?;
                }
            }
            #[cfg(target_os = "macos")]
            Action::Key(usage, down) => self.keys.apply(usage, down)?,
            Action::Button(button, down) => {
                let button = match button {
                    MOUSE_BUTTON_LEFT => MouseButton::Left,
                    MOUSE_BUTTON_RIGHT => MouseButton::Right,
                    MOUSE_BUTTON_WHEEL => MouseButton::Middle,
                    MOUSE_BUTTON_BACK => MouseButton::Back,
                    MOUSE_BUTTON_FORWARD => MouseButton::Forward,
                    _ => return Err(anyhow!("unexpected button")),
                };
                if down {
                    self.mouse
                        .mouse_down(button)
                        .map_err(|_| anyhow!("mouse unavailable"))?
                } else {
                    self.mouse.mouse_up(button)
                }
            }
            Action::Wheel(x, y) => {
                if x != 0 {
                    MouseControllable::mouse_scroll_x(&mut self.mouse, -x)
                }
                if y != 0 {
                    MouseControllable::mouse_scroll_y(
                        &mut self.mouse,
                        if cfg!(windows) { y } else { -y },
                    )
                }
            }
        }
        Ok(())
    }
    fn leave(&mut self) {}
    fn close(&mut self, releases: Vec<Action>) {
        for action in releases {
            let _ = self.inject(action);
        }
    }
}

#[cfg(target_os = "linux")]
enum Output {
    X11 {
        conn: Box<screen_x11::rust_connection::RustConnection>,
        root: u32,
    },
    Wayland(Box<super::portal::Pointer>),
}

#[cfg(target_os = "linux")]
impl Output {
    async fn open(keyboard: bool) -> ResultType<Self> {
        use screen_x11::{connection::Connection, protocol::xtest::ConnectionExt};
        if wayland() {
            return Ok(Self::Wayland(Box::new(
                super::portal::Pointer::open(keyboard).await?,
            )));
        }
        let (conn, screen) = screen_x11::connect(None)?;
        let root = conn.setup().roots[screen].root;
        conn.xtest_get_version(2, 2)?.reply()?;
        Ok(Self::X11 {
            conn: Box::new(conn),
            root,
        })
    }
    fn area(&self) -> ResultType<Rect> {
        use screen_x11::protocol::xproto::ConnectionExt;
        match self {
            Self::Wayland(portal) => portal.area(),
            Self::X11 { conn, root } => {
                let size = conn.get_geometry(*root)?.reply()?;
                Ok(Rect {
                    x: 0,
                    y: 0,
                    width: size.width.into(),
                    height: size.height.into(),
                })
            }
        }
    }
    fn x11(&self, action: Action) -> ResultType<()> {
        use screen_x11::{
            connection::Connection,
            protocol::{xproto::*, xtest::ConnectionExt as XTest},
        };
        let Self::X11 { conn, root } = self else {
            return Err(anyhow!("X11 required"));
        };
        let button = |detail, down| -> ResultType<()> {
            let kind = if down {
                BUTTON_PRESS_EVENT
            } else {
                BUTTON_RELEASE_EVENT
            };
            conn.xtest_fake_input(kind, detail, 0, *root, 0, 0, 0)?
                .check()?;
            Ok(())
        };
        match action {
            Action::Key(usage, down) => {
                if let Some(code) = keyboard::x11_code(usage) {
                    let kind = if down {
                        KEY_PRESS_EVENT
                    } else {
                        KEY_RELEASE_EVENT
                    };
                    conn.xtest_fake_input(kind, code, 0, *root, 0, 0, 0)?
                        .check()?;
                }
            }
            Action::Move(x, y) => {
                conn.warp_pointer(
                    screen_x11::NONE,
                    *root,
                    0,
                    0,
                    0,
                    0,
                    x.try_into()?,
                    y.try_into()?,
                )?;
            }
            Action::Button(kind, down) => {
                let number = match kind {
                    MOUSE_BUTTON_LEFT => 1,
                    MOUSE_BUTTON_WHEEL => 2,
                    MOUSE_BUTTON_RIGHT => 3,
                    MOUSE_BUTTON_BACK => 8,
                    MOUSE_BUTTON_FORWARD => 9,
                    _ => return Err(anyhow!("unexpected button")),
                };
                button(number, down)?;
            }
            Action::Wheel(x, y) => {
                for (count, number) in [
                    (x, if x > 0 { 6 } else { 7 }),
                    (y, if y > 0 { 4 } else { 5 }),
                ] {
                    for _ in 0..count.unsigned_abs() {
                        button(number, true)?;
                        button(number, false)?;
                    }
                }
            }
        }
        conn.flush()?;
        Ok(())
    }
    async fn apply(&mut self, action: Action) -> ResultType<()> {
        if let Self::Wayland(portal) = self {
            return portal.apply(action).await;
        }
        self.x11(action)
    }
    fn leave(&mut self) {
        if let Self::Wayland(portal) = self {
            portal.leave()
        }
    }
    fn close(&mut self, releases: Vec<Action>) {
        if let Self::Wayland(portal) = self {
            portal.close(releases);
            return;
        }
        for action in releases {
            let _ = self.x11(action);
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn silent_link_finishes_cleanly_and_does_not_require_new_os_permission() {
        let state = Arc::new(Mutex::new(State {
            round: 0,
            last_poll: Some(Instant::now() - SILENCE),
            status: Status::Local,
        }));
        let (tx, rx) = mpsc::channel(1);
        let target = PointerSender {
            tx,
            failed: AtomicBool::new(false),
            keyboard: false,
        };
        assert!(!target.alive(&state));
        let mut source = Source {
            state,
            thread: Some(thread::spawn(|| Ok(()))),
            rx,
        };
        assert!(!source.capture_error());
        source.thread = Some(thread::spawn(|| Err(anyhow!("pointer denied"))));
        assert!(source.capture_error());
    }

    #[test]
    fn keys_require_both_grants_an_active_pointer_and_local_consent() {
        let mut state = Buttons::default();
        assert!(state.key(true, 4, true).is_err());
        state.entered = true;
        assert!(state.key(false, 4, true).is_err());
        assert!(state.key(true, 4, false).is_err());
        assert!(state.key(true, 0x29, true).is_err());
        assert_eq!(
            state.key(true, 0xe0, true).unwrap(),
            Action::Key(0xe0, true)
        );
        assert_eq!(state.key(true, 6, true).unwrap(), Action::Key(6, true));
        assert_eq!(
            state.pause(),
            [Action::Key(6, false), Action::Key(0xe0, false)]
        );
        assert!(state.key(true, 6, true).is_err());
        assert!(state.pause().is_empty());
        assert!(state.release().is_empty());
    }

    #[test]
    fn invalid_motion_and_unbalanced_clicks_are_rejected() {
        let mut state = Buttons::default();
        let area = Rect {
            x: 0,
            y: 0,
            width: 640,
            height: 480,
        };
        let press = (MOUSE_BUTTON_LEFT << 3) | MOUSE_TYPE_DOWN;
        assert!(state.validate(area, press, 0, 0).is_err());
        assert!(state.validate(area, MOUSE_TYPE_MOVE, 640, 20).is_err());
        assert_eq!(
            state.validate(area, MOUSE_TYPE_MOVE, 639, 20).unwrap(),
            Action::Move(639, 20)
        );
        assert!(state
            .validate(area, MOUSE_TYPE_MOVE_RELATIVE, 0, 0)
            .is_err());
        assert!(state.validate(area, MOUSE_TYPE_WHEEL, 0, i32::MIN).is_err());
        assert!(state.validate(area, press, 0, 0).is_ok());
        assert!(state.validate(area, press, 0, 0).is_err());
        assert_eq!(state.release(), [Action::Button(MOUSE_BUTTON_LEFT, false)]);
        assert!(state.release().is_empty());
        assert!(state.validate(area, press, 0, 0).is_err());
    }

    #[test]
    fn local_file_prompt_interrupts_a_gesture_until_the_next_crossing() {
        let mut buttons = Buttons::default();
        assert!(buttons.pause().is_empty());
        assert!(!buttons.suppressed);
        buttons.entered = true;
        assert!(buttons
            .held
            .update((MOUSE_BUTTON_LEFT << 3) | MOUSE_TYPE_DOWN));
        assert_eq!(buttons.pause(), [Action::Button(MOUSE_BUTTON_LEFT, false)]);
        assert!(buttons.suppressed && !buttons.entered);
        assert!(buttons.pause().is_empty());
        assert!(buttons.suppressed);
    }

    #[test]
    fn full_network_queue_releases_capture_instead_of_blocking_the_mouse_hook() {
        let (tx, _rx) = mpsc::channel(1);
        let output = PointerSender {
            tx,
            failed: AtomicBool::new(false),
            keyboard: false,
        };
        let state = Mutex::new(State {
            round: 0,
            last_poll: Some(Instant::now()),
            status: Status::Local,
        });
        output.send(0, 1, 1);
        assert!(output.alive(&state));
        output.send(0, 2, 2);
        assert!(!output.alive(&state));
    }
}
