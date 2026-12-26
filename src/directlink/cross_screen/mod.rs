//! Mouse handoff runs in the interactive GUI, never in the service or on a peer request.
mod files;
mod geometry;
#[cfg(target_os = "linux")]
#[path = "linux.rs"]
mod native;
#[cfg(target_os = "macos")]
#[path = "macos.rs"]
mod native;
#[cfg(windows)]
#[path = "windows.rs"]
mod native;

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

struct Owner {
    session: SessionID,
    remote: Rect,
    state: Arc<Mutex<State>>,
    thread: thread::JoinHandle<ResultType<()>>,
}

struct State {
    last_poll: Option<Instant>,
    status: Status,
}

#[derive(Clone, Copy, PartialEq, Eq)]
enum Status {
    Local,
    Remote,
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
    Escape,
}

static OWNER: Mutex<Option<Owner>> = Mutex::new(None);

fn allowed(session: &FlutterSession, id: SessionID) -> bool {
    if flutter::get_cur_session_id() != id
        || !session
            .connection_round_state
            .lock()
            .unwrap()
            .is_connected()
        || !*session.server_keyboard_enabled.read().unwrap()
        || !flutter::sessions::get_session_by_session_id(&id)
            .is_some_and(|current| Arc::ptr_eq(&current, session))
    {
        return false;
    }
    let config = session.lc.read().unwrap();
    config.conn_type == ConnType::DEFAULT_CONN
        && config.peer_info.is_some()
        && !config.get_toggle_option("view-only")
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
    if let Some(owner) = OWNER.lock().unwrap().take() {
        if owner.stop().is_err() {
            hbb_common::log::warn!("Cross-screen pointer closed unexpectedly");
        }
    }
}

pub(super) fn handle(request: Request) -> ResultType<String> {
    let mut result = "off";
    match request {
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
            ensure!(allowed(&session, id), "desktop input unavailable");
            if let Some(previous) = owner.take() {
                previous.stop()?;
            }
            let state = Arc::new(Mutex::new(State {
                last_poll: Some(Instant::now()),
                status: Status::Local,
            }));
            let control = state.clone();
            let (ready, started) = mpsc::sync_channel(1);
            let thread = thread::Builder::new()
                .name("screen-edge".into())
                .spawn(move || {
                    let mut pointer = native::Pointer::open()?;
                    ready.send(())?;
                    run(&mut pointer, &control, &session, id, remote, edge)
                })?;
            let next = Owner {
                session: id,
                remote,
                state,
                thread,
            };
            if started.recv_timeout(Duration::from_secs(3)).is_err() {
                next.stop()?;
                return Err(anyhow!("pointer unavailable"));
            }
            *owner = Some(next);
            result = "local";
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
            if let Some(o) = owner.as_ref().filter(|o| o.session == session) {
                let mut state = o.state.lock().unwrap();
                state.last_poll = Some(Instant::now());
                result = match state.status {
                    _ if o.thread.is_finished() || o.remote != remote => "off",
                    Status::Files => {
                        state.status = Status::Local;
                        "files"
                    }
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

fn run(
    pointer: &mut native::Pointer,
    state: &Mutex<State>,
    session: &FlutterSession,
    id: SessionID,
    remote: Rect,
    edge: Edge,
) -> ResultType<()> {
    let mut dwell = Dwell::default();
    let mut capture: Option<Capture> = None;
    loop {
        {
            let state = state.lock().unwrap();
            if state
                .last_poll
                .is_none_or(|poll| poll.elapsed() > Duration::from_secs(4))
            {
                break;
            }
        }
        if !allowed(session, id) {
            break;
        }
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
            if dwell.ready(
                edge,
                local,
                sample.pos,
                sample.dragging && !sample.shift,
                Instant::now(),
            ) {
                if sample.shift {
                    if *session.server_file_transfer_enabled.read().unwrap() {
                        state.lock().unwrap().status = Status::Files;
                    }
                } else {
                    pointer.grab(local)?;
                    let pos = edge.crossing(local, remote, sample.pos);
                    let active = Capture {
                        session,
                        edge,
                        local,
                        remote,
                        pos,
                        buttons: 0,
                    };
                    active.send(MOUSE_TYPE_MOVE, pos);
                    capture = Some(active);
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
    session: &'a FlutterSession,
    edge: Edge,
    local: Rect,
    remote: Rect,
    pos: Point,
    buttons: i32,
}

impl Capture<'_> {
    fn send(&self, mask: i32, (x, y): Point) {
        self.session
            .send_mouse(mask, x, y, false, false, false, false);
    }

    fn process(&mut self, event: Input) -> bool {
        match event {
            Input::Move(dx, dy) => {
                let next = (
                    self.pos.0 + dx.clamp(-131072, 131072),
                    self.pos.1 + dy.clamp(-131072, 131072),
                );
                if self.buttons == 0 && self.edge.returning(self.remote, next) {
                    return true;
                }
                self.pos = self.remote.clamp(next);
                self.send(MOUSE_TYPE_MOVE, self.pos);
            }
            Input::Button(button, down) => {
                if (self.buttons & button != 0) != down {
                    self.buttons ^= button;
                    let kind = if down { MOUSE_TYPE_DOWN } else { MOUSE_TYPE_UP };
                    self.send((button << 3) | kind, self.pos);
                }
            }
            Input::Scroll(x, y) => self.send(MOUSE_TYPE_WHEEL, (x, y)),
            Input::Escape => return true,
        }
        false
    }
}

impl Drop for Capture<'_> {
    fn drop(&mut self) {
        for button in [
            MOUSE_BUTTON_LEFT,
            MOUSE_BUTTON_RIGHT,
            MOUSE_BUTTON_WHEEL,
            MOUSE_BUTTON_BACK,
            MOUSE_BUTTON_FORWARD,
        ] {
            if self.buttons & button != 0 {
                self.send((button << 3) | MOUSE_TYPE_UP, self.pos);
            }
        }
    }
}
