//! Input handoff runs in the interactive GUI, never in the service or on a peer request.
mod files;
mod geometry;
mod keyboard;
// Flutter talks to this actor exclusively through the existing JSON bridge.
// Its private channel types must not enter cbindgen's flat C namespace.
/// cbindgen:ignore
pub(super) mod lan;
#[cfg(target_os = "linux")]
#[path = "linux.rs"]
mod native;
#[cfg(target_os = "macos")]
#[path = "macos.rs"]
mod native;
#[cfg(windows)]
#[path = "windows.rs"]
mod native;
#[cfg(target_os = "linux")]
mod wayland;

use crate::{
    common::input::*,
    flutter::{self, FlutterSession},
};
use geometry::{Dwell, Edge, Point, Rect};
use hbb_common::{
    anyhow::{anyhow, ensure},
    rendezvous_proto::ConnType,
    ResultType, SessionID,
};
use serde::Deserialize;
use std::{
    sync::{mpsc, Arc, Mutex},
    thread,
    time::{Duration, Instant},
};

#[derive(Deserialize)]
#[serde(tag = "action", rename_all = "snake_case", deny_unknown_fields)]
pub(super) enum Request {
    OfferFiles {
        session: SessionID,
        paths: Vec<String>,
    },
    DroppedFiles {
        session: SessionID,
    },
    CheckFiles {
        session: SessionID,
        sharing: Option<SessionID>,
    },
    CopiedFiles {
        session: SessionID,
    },
    Start {
        session: SessionID,
        edge: Edge,
        remote: Rect,
    },
    Poll {
        session: SessionID,
        remote: Rect,
    },
    Stop {
        session: SessionID,
    },
}

/// Physical position of the drag on the active virtual desktop. Query only
/// when the local pointer actor has armed an edge drop.
#[cfg(feature = "native")]
pub(crate) fn drop_position(width: i32, height: i32) -> Option<(i32, i32)> {
    let sample = native::Pointer::open().ok()?.sample().ok()?;
    if !sample.dragging || !sample.local.valid() {
        return None;
    }
    let area = sample.local;
    let origin = |pos: i32, start: i32, size: i32, span: i32| {
        (pos - span / 2).clamp(start, start + (size - span).max(0))
    };
    Some((
        origin(sample.pos.0, area.x, area.width, width),
        origin(sample.pos.1, area.y, area.height, height),
    ))
}

struct Owner {
    // A desktop can restart sharing with the same session ID. Never let a
    // confirmation from the previous activation authorize a new one.
    sharing: SessionID,
    offer: Option<files::Offer>,
    session: SessionID,
    remote: Rect,
    state: Arc<Mutex<State>>,
    thread: thread::JoinHandle<ResultType<()>>,
}

struct State {
    round: u32,
    last_poll: Option<Instant>,
    status: Status,
}

#[derive(Clone, Copy, PartialEq, Eq)]
enum Status {
    #[cfg(target_os = "linux")]
    Authorizing,
    Local,
    Remote,
    DropZone,
    Files,
}

struct Sample {
    local: Rect,
    pos: Point,
    shift: bool,
    dragging: bool,
}

#[derive(Debug, PartialEq, Eq)]
enum Input {
    Move(i32, i32),
    Button(i32, bool),
    Scroll(i32, i32),
    Key(u8, bool),
    Escape,
}

// The interactive desktop has one physical pointer. Never run two captures
// or capture the motions injected by an independent LAN receiver.
struct PointerLease;
static BUSY: std::sync::atomic::AtomicBool = std::sync::atomic::AtomicBool::new(false);

impl PointerLease {
    fn acquire() -> ResultType<Self> {
        use std::sync::atomic::Ordering;
        BUSY.compare_exchange(false, true, Ordering::AcqRel, Ordering::Acquire)
            .map_err(|_| anyhow!("pointer busy"))?;
        Ok(Self)
    }
}

impl Drop for PointerLease {
    fn drop(&mut self) {
        BUSY.store(false, std::sync::atomic::Ordering::Release);
    }
}
static OWNER: Mutex<Option<Owner>> = Mutex::new(None);

// A healthy authenticated desktop exchanges delay probes every second, even
// on an idle screen. Return the physical pointer before ICE or KCP times out.
// Sampling the receive clock also catches a blocked network writer.
fn live_round(state: &crate::ui_session_interface::ConnectionRoundState) -> Option<u32> {
    let (round, last_rx) = state.peer_activity()?;
    (last_rx.elapsed() < Duration::from_secs(3)).then_some(round)
}

fn allowed_round(session: &FlutterSession, id: SessionID) -> Option<u32> {
    if flutter::get_cur_session_id() != id
        || !*session.server_keyboard_enabled.read().unwrap()
        || !flutter::sessions::get_session_by_session_id(&id)
            .is_some_and(|current| Arc::ptr_eq(&current, session))
    {
        return None;
    }
    let round = live_round(&session.connection_round_state.lock().unwrap())?;
    let config = session.lc.read().unwrap();
    (config.conn_type == ConnType::DEFAULT_CONN
        && config.peer_info.is_some()
        && !config.get_toggle_option("view-only"))
    .then_some(round)
}

impl Owner {
    fn stop(self) -> ResultType<()> {
        self.state.lock().unwrap().last_poll = None;
        self.thread.thread().unpark();
        self.thread
            .join()
            .map_err(|_| anyhow!("pointer worker stopped"))?
    }
}

pub(super) fn shutdown() {
    lan::shutdown();
    if let Some(owner) = OWNER.lock().unwrap().take() {
        if owner.stop().is_err() {
            hbb_common::log::warn!("Cross-screen pointer closed unexpectedly");
        }
    }
}

pub(super) fn handle(request: Request) -> ResultType<String> {
    let mut result = "off";
    match request {
        Request::OfferFiles { session, paths } => {
            let mut owner = OWNER.lock().unwrap();
            let o = owner
                .as_mut()
                .filter(|o| o.session == session && !o.thread.is_finished())
                .ok_or_else(|| anyhow!("screen sharing ended"))?;
            o.offer = Some(files::Offer::new(o, paths)?);
            return Ok("true".to_owned());
        }
        Request::CheckFiles { session, sharing } => {
            return files::offered(OWNER.lock().unwrap().as_mut(), session, false, sharing);
        }
        Request::DroppedFiles { session } => {
            return files::offered(OWNER.lock().unwrap().as_mut(), session, true, None);
        }
        Request::CopiedFiles { session } => return files::read(session),
        Request::Start {
            session: id,
            remote,
            edge,
        } => {
            let mut owner = OWNER.lock().unwrap();
            ensure!(remote.valid(), "invalid screen");
            let session = flutter::sessions::get_session_by_session_id(&id)
                .ok_or_else(|| anyhow!("desktop closed"))?;
            let round =
                allowed_round(&session, id).ok_or_else(|| anyhow!("desktop input unavailable"))?;
            if let Some(previous) = owner.take() {
                previous.stop()?;
            }
            let state = Arc::new(Mutex::new(State {
                round,
                last_poll: Some(Instant::now()),
                status: Status::Local,
            }));
            let control = state.clone();
            let (ready, started) = mpsc::sync_channel(1);
            let thread = thread::Builder::new()
                .name("screen-edge".into())
                .spawn(move || {
                    let _lease = PointerLease::acquire()?;
                    let target = Desktop { session, id };
                    #[cfg(target_os = "linux")]
                    if crate::platform::linux::current_is_wayland()
                        || !crate::platform::linux::is_x11()
                    {
                        control.lock().unwrap().status = Status::Authorizing;
                        ready.send("authorizing")?;
                        return wayland::run(&control, &target, remote, edge);
                    }
                    let mut pointer = native::Pointer::open()?;
                    ready.send("local")?;
                    run(&mut pointer, &control, &target, remote, edge)
                })?;
            let next = Owner {
                sharing: SessionID::new_v4(),
                offer: None,
                session: id,
                remote,
                state,
                thread,
            };
            let Ok(status) = started.recv_timeout(Duration::from_secs(3)) else {
                next.stop()?;
                return Err(anyhow!("pointer unavailable"));
            };
            *owner = Some(next);
            result = status;
        }
        Request::Stop { session } => {
            let mut owner = OWNER.lock().unwrap();
            if owner.as_ref().is_some_and(|o| o.session == session) {
                if let Some(prev) = owner.take() {
                    prev.stop()?;
                }
            }
        }
        Request::Poll { session, remote } => {
            let mut owner = OWNER.lock().unwrap();
            if let Some(o) = owner.as_mut().filter(|o| o.session == session) {
                if o.offer.as_ref().is_some_and(files::Offer::expired) {
                    o.offer = None;
                }
                let mut state = o.state.lock().unwrap();
                state.last_poll = Some(Instant::now());
                result = match state.status {
                    _ if o.thread.is_finished() || o.remote != remote => "off",
                    #[cfg(target_os = "linux")]
                    Status::Authorizing => "authorizing",
                    Status::Files => {
                        state.status = Status::Local;
                        "files"
                    }
                    Status::DropZone => "drop_zone",
                    Status::Remote => "remote",
                    _ => "local",
                };
                drop(state);
                if result == "off" {
                    if let Some(prev) = owner.take() {
                        prev.stop()?;
                    }
                }
            }
        }
    }
    Ok(serde_json::to_string(result)?)
}

trait Target {
    fn alive(&self, state: &Mutex<State>) -> bool;
    fn send(&self, mask: i32, x: i32, y: i32);
    fn files(&self) -> bool;
    fn leave(&self) {}
    fn keyboard(&self) -> bool {
        false
    }
    fn key(&self, _usage: u8, _down: bool) {}
}

struct Desktop {
    session: FlutterSession,
    id: SessionID,
}

impl Target for Desktop {
    fn alive(&self, state: &Mutex<State>) -> bool {
        let (last, round) = {
            let state = state.lock().unwrap();
            (state.last_poll, state.round)
        };
        last.is_some_and(|poll| poll.elapsed() <= Duration::from_secs(4))
            && allowed_round(&self.session, self.id) == Some(round)
    }

    fn send(&self, mask: i32, x: i32, y: i32) {
        self.session
            .send_mouse(mask, x, y, false, false, false, false);
    }

    fn files(&self) -> bool {
        *self.session.server_file_transfer_enabled.read().unwrap()
    }
}

fn run(
    pointer: &mut native::Pointer,
    state: &Mutex<State>,
    session: &dyn Target,
    remote: Rect,
    edge: Edge,
) -> ResultType<()> {
    let mut dwell = Dwell::default();
    let mut drag = Dwell::default();
    let mut capture: Option<Capture> = None;
    while session.alive(state) {
        if let Some(active) = &mut capture {
            for event in pointer.events()? {
                if active.process(event) {
                    pointer.release(edge.home(remote, active.local, active.pos))?;
                    capture = None;
                    state.lock().unwrap().status = Status::Local;
                    break;
                }
            }
        } else {
            let sample = pointer.sample()?;
            let local = sample.local;
            ensure!(local.valid(), "invalid display");
            // Keep native drag ownership in the source application. A drag
            // must approach from inside the display before we offer a target.
            let now = Instant::now();
            let can_drop = sample.dragging && session.files();
            if drag.ready(
                edge,
                local,
                sample.pos,
                !can_drop,
                now,
                Duration::from_millis(420),
            ) {
                state.lock().unwrap().status = Status::DropZone;
            } else if !can_drop {
                let mut state = state.lock().unwrap();
                if state.status == Status::DropZone {
                    state.status = Status::Local;
                }
            }
            if dwell.ready(
                edge,
                local,
                sample.pos,
                sample.dragging,
                now,
                geometry::DWELL,
            ) {
                if sample.shift {
                    if session.files() {
                        state.lock().unwrap().status = Status::Files;
                    }
                } else {
                    if !pointer.grab(local, session.keyboard())? {
                        // A chord already held on the local screen belongs there.
                        continue;
                    }
                    capture = Some(Capture::enter(session, edge, local, remote, sample.pos));
                    state.lock().unwrap().status = Status::Remote;
                }
            }
        }
        thread::park_timeout(Duration::from_millis(if capture.is_some() {
            4
        } else {
            24
        }));
    }
    if let Some(active) = capture {
        pointer.release(edge.home(remote, active.local, active.pos))?;
    }
    Ok(())
}

struct Capture<'a> {
    session: &'a dyn Target,
    edge: Edge,
    local: Rect,
    remote: Rect,
    pos: Point,
    buttons: HeldButtons,
    keys: keyboard::Held,
}

impl<'a> Capture<'a> {
    fn enter(session: &'a dyn Target, edge: Edge, local: Rect, remote: Rect, at: Point) -> Self {
        let pos = edge.crossing(local, remote, at);
        let active = Self {
            session,
            edge,
            local,
            remote,
            pos,
            buttons: HeldButtons::default(),
            keys: keyboard::Held::default(),
        };
        active.send(MOUSE_TYPE_MOVE, pos);
        active
    }

    fn send(&self, mask: i32, (x, y): Point) {
        self.session.send(mask, x, y);
    }

    fn process(&mut self, event: Input) -> bool {
        match event {
            Input::Move(dx, dy) => {
                let next = (
                    self.pos.0 + dx.clamp(-131072, 131072),
                    self.pos.1 + dy.clamp(-131072, 131072),
                );
                if self.buttons.0 == 0 && self.edge.returning(self.remote, next) {
                    return true;
                }
                self.pos = self.remote.clamp(next);
                self.send(MOUSE_TYPE_MOVE, self.pos);
            }
            Input::Button(button, down) => {
                let kind = if down { MOUSE_TYPE_DOWN } else { MOUSE_TYPE_UP };
                let mask = (button << 3) | kind;
                if self.buttons.update(mask) {
                    self.send(mask, self.pos);
                }
            }
            Input::Scroll(x, y) => self.send(MOUSE_TYPE_WHEEL, (x, y)),
            Input::Key(usage, down) => {
                if self.session.keyboard() && self.keys.update(usage, down) {
                    self.session.key(usage, down);
                }
            }
            Input::Escape => return true,
        }
        false
    }
}

impl Drop for Capture<'_> {
    fn drop(&mut self) {
        for mask in self.buttons.releases() {
            self.send(mask, self.pos);
        }
        for usage in self.keys.releases() {
            self.session.key(usage, false);
        }
        self.session.leave();
    }
}

// Track only buttons pressed by this session. After revocation the receiver
// can no longer accept a final mouse-up from the sender.
#[derive(Default)]
pub(crate) struct HeldButtons(i32);

const BUTTONS: [i32; 5] = [
    MOUSE_BUTTON_LEFT,
    MOUSE_BUTTON_RIGHT,
    MOUSE_BUTTON_WHEEL,
    MOUSE_BUTTON_BACK,
    MOUSE_BUTTON_FORWARD,
];

impl HeldButtons {
    pub(crate) fn update(&mut self, mask: i32) -> bool {
        let button = mask >> 3;
        let before = self.0;
        if BUTTONS.contains(&button) {
            match mask & MOUSE_TYPE_MASK {
                MOUSE_TYPE_DOWN => self.0 |= button,
                MOUSE_TYPE_UP => self.0 &= !button,
                _ => {}
            }
        }
        before != self.0
    }

    pub(crate) fn releases(&mut self) -> impl Iterator<Item = i32> {
        let held = std::mem::take(&mut self.0);
        BUTTONS
            .into_iter()
            .filter(move |button| held & button != 0)
            .map(|button| (button << 3) | MOUSE_TYPE_UP)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn silent_peers_and_old_connection_rounds_cannot_keep_a_pointer() {
        use hbb_common::tokio::time::Instant;
        let mut state = crate::ui_session_interface::ConnectionRoundState::default();
        let first = state.new_round();
        state.set_connected();
        assert_eq!(state.connected_round(), Some(first));
        assert_eq!(live_round(&state), None);
        state.note_peer_rx(first, Instant::now());
        assert_eq!(live_round(&state), Some(first));
        state.note_peer_rx(first, Instant::now() - Duration::from_secs(3));
        assert_eq!(live_round(&state), None);
        let second = state.new_round();
        assert_eq!(state.connected_round(), None);
        state.set_connected();
        assert_ne!(state.connected_round(), Some(first));
        state.note_peer_rx(first, Instant::now());
        assert_eq!(live_round(&state), None);
        state.note_peer_rx(second, Instant::now());
        assert_eq!(live_round(&state), Some(second));
        state.set_disconnected(second);
        assert_eq!(live_round(&state), None);
    }

    #[test]
    fn release_only_buttons_still_held_by_this_session_once() {
        let mut first = HeldButtons::default();
        let mut second = HeldButtons::default();
        for button in BUTTONS {
            let mask = (button << 3) | MOUSE_TYPE_DOWN;
            assert!(first.update(mask));
            assert!(!first.update(mask));
        }
        assert!(first.update((MOUSE_BUTTON_LEFT << 3) | MOUSE_TYPE_UP));
        assert!(!first.update((MOUSE_BUTTON_LEFT << 3) | MOUSE_TYPE_WHEEL));
        assert!(!first.update((3 << 3) | MOUSE_TYPE_DOWN));
        assert!(second.update((MOUSE_BUTTON_LEFT << 3) | MOUSE_TYPE_DOWN));
        let remaining = first.releases().collect::<Vec<_>>();
        assert_eq!(remaining.len(), 4);
        assert!(remaining
            .iter()
            .all(|mask| mask & MOUSE_TYPE_MASK == MOUSE_TYPE_UP));
        assert!(first.releases().next().is_none());
        assert_eq!(
            second.releases().collect::<Vec<_>>(),
            vec![(MOUSE_BUTTON_LEFT << 3) | MOUSE_TYPE_UP]
        );
    }
}
