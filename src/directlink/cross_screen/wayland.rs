//! The compositor authorizes the exact input devices for this crossing.
//! Keep the compositor's own emergency escape shortcut available.
use super::{Capture, Edge, Input, Point, Rect, State, Status, Target};
use crate::common::input::*;
use ashpd::desktop::{
    input_capture::{Barrier, Capabilities, InputCapture},
    Session,
};
use hbb_common::{
    anyhow::{anyhow, ensure},
    futures::StreamExt,
    tokio::{self, runtime, time},
    ResultType,
};
use reis::{
    ei::{self, button::ButtonState},
    event::{DeviceCapability, EiEvent},
};
use std::{
    os::unix::net::UnixStream,
    sync::{Mutex, OnceLock},
    time::{Duration, Instant},
};

pub(super) fn run(
    state: &Mutex<State>,
    session: &dyn Target,
    remote: Rect,
    edge: Edge,
) -> ResultType<()> {
    // ashpd retains a process-wide D-Bus connection across permission prompts.
    // Drive it from the same executor each time, on the dedicated pointer thread.
    static RUNTIME: OnceLock<std::io::Result<runtime::Runtime>> = OnceLock::new();
    let rt = RUNTIME
        .get_or_init(|| runtime::Builder::new_current_thread().enable_all().build())
        .as_ref()
        .map_err(|_| anyhow!("input portal runtime unavailable"))?;
    rt.block_on(async {
        let portal = tokio::select! {
            p = InputCapture::new() => p?,
            _ = expired(state, session) => return Ok(()),
        };
        let parent = ashpd::WindowIdentifier::default();
        let requested = if session.keyboard() {
            Capabilities::Pointer | Capabilities::Keyboard
        } else {
            Capabilities::Pointer.into()
        };
        let (grant, capabilities) = tokio::select! {
            r = portal.create_session(&parent, requested) => r?,
            _ = expired(state, session) => return Ok(()),
        };
        let result = if capabilities.contains(requested) {
            tokio::select! {
                r = capture(&portal, &grant, state, session, remote, edge) => r,
                _ = expired(state, session) => Ok(()),
            }
        } else {
            Err(anyhow!("pointer permission denied"))
        };
        time::timeout(Duration::from_millis(800), grant.close()).await??;
        result
    })
}

async fn expired(state: &Mutex<State>, session: &dyn Target) {
    while session.alive(state) {
        time::sleep(Duration::from_millis(25)).await;
    }
}

fn line(edge: Edge, rect: Rect) -> (i32, i32, i32, i32) {
    let (x, y) = (rect.x, rect.y);
    let (right, bottom) = (x + rect.width, y + rect.height);
    // The portal uses inclusive endpoints and the pixel beyond right/bottom.
    match edge {
        Edge::Left => (x, y + 24, x, bottom - 25),
        Edge::Right => (right, y + 24, right, bottom - 25),
        Edge::Top => (x + 24, y, right - 25, y),
        Edge::Bottom => (x + 24, bottom, right - 25, bottom),
    }
}

fn outer_zones(edge: Edge, zones: &[Rect]) -> Vec<Rect> {
    let boundary = |r: &Rect| match edge {
        Edge::Left => -r.x,
        Edge::Right => r.x + r.width,
        Edge::Top => -r.y,
        Edge::Bottom => r.y + r.height,
    };
    let limit = zones.iter().map(boundary).max();
    zones
        .iter()
        .copied()
        .filter(|r| Some(boundary(r)) == limit)
        .collect()
}

#[derive(Default)]
struct Delta(f32, f32);

impl Delta {
    fn take(&mut self, x: f32, y: f32) -> Point {
        self.0 += x;
        self.1 += y;
        let whole = (self.0.trunc() as i32, self.1.trunc() as i32);
        self.0 -= whole.0 as f32;
        self.1 -= whole.1 as f32;
        whole
    }
}

fn button(code: u32) -> Option<i32> {
    Some(match code {
        0x110 => MOUSE_BUTTON_LEFT,
        0x111 => MOUSE_BUTTON_RIGHT,
        0x112 => MOUSE_BUTTON_WHEEL,
        0x113 | 0x116 => MOUSE_BUTTON_BACK,
        0x114 | 0x115 => MOUSE_BUTTON_FORWARD,
        _ => return None,
    })
}

struct Crossing<'a> {
    local: Rect,
    start: Point,
    activation: Option<u32>,
    last: Instant,
    pointer: Option<Capture<'a>>,
    motion: Delta,
    scroll: Delta,
}

impl Crossing<'_> {
    fn process(&mut self, event: EiEvent, edge: Edge) -> bool {
        let input = match event {
            EiEvent::PointerMotion(m) => {
                let (x, y) = self.motion.take(m.dx, m.dy);
                if (x, y) == (0, 0) {
                    return false;
                }
                Input::Move(x, y)
            }
            EiEvent::KeyboardKey(k) => {
                let Some(code) = k.key.checked_add(8).filter(|n| *n <= 255) else {
                    return false;
                };
                let Some(key) = super::keyboard::input(
                    rdev::linux_key_from_code(code),
                    k.state == ei::keyboard::KeyState::Press,
                ) else {
                    return false;
                };
                key
            }
            EiEvent::Button(b) => {
                let Some(code) = button(b.button) else {
                    return false;
                };
                Input::Button(code, b.state == ButtonState::Press)
            }
            EiEvent::ScrollDelta(d) => {
                let (x, y) = self.scroll.take(-d.dx / 10.0, -d.dy / 10.0);
                if (x, y) == (0, 0) {
                    return false;
                }
                Input::Scroll(x, y)
            }
            EiEvent::ScrollDiscrete(d) => {
                let (x, y) = self.scroll.take(
                    -(d.discrete_dx as f32) / 120.0,
                    -(d.discrete_dy as f32) / 120.0,
                );
                if (x, y) == (0, 0) {
                    return false;
                }
                Input::Scroll(x, y)
            }
            EiEvent::DeviceRemoved(_) | EiEvent::DeviceStopEmulating(_) => Input::Escape,
            _ => return false,
        };
        if let Some(pointer) = self.pointer.as_mut() {
            self.last = Instant::now();
            return pointer.process(input);
        }
        // Return to the local desktop if the user backs away during the dwell.
        match (edge, input) {
            (Edge::Left, Input::Move(x, _)) => x > 0,
            (Edge::Right, Input::Move(x, _)) => x < 0,
            (Edge::Top, Input::Move(_, y)) => y > 0,
            (Edge::Bottom, Input::Move(_, y)) => y < 0,
            _ => true,
        }
    }
}

async fn capture(
    portal: &InputCapture<'_>,
    grant: &Session<'_, InputCapture<'_>>,
    state: &Mutex<State>,
    session: &dyn Target,
    remote: Rect,
    edge: Edge,
) -> ResultType<()> {
    let path = serde_json::to_value(grant)?;
    let path = path
        .as_str()
        .ok_or_else(|| anyhow!("invalid portal session"))?;
    let mut closed = grant.receive_closed().await?;
    let mut disabled = portal.receive_disabled().await?;
    let mut changed = portal.receive_zones_changed().await?;
    let mut activated = portal.receive_activated().await?;
    let mut deactivated = portal.receive_deactivated().await?;
    let socket = UnixStream::from(portal.connect_to_eis(grant).await?);
    socket.set_nonblocking(true)?;
    let context = ei::Context::new(socket)?;
    let (_, mut events) = time::timeout(
        Duration::from_secs(4),
        context.handshake_tokio("DirectDesk", ei::handshake::ContextType::Receiver),
    )
    .await??;
    let zones = portal.zones(grant).await?.response()?;
    let screens: Vec<_> = zones
        .regions()
        .iter()
        .map(|zone| Rect {
            x: zone.x_offset(),
            y: zone.y_offset(),
            width: zone.width() as i32,
            height: zone.height() as i32,
        })
        .filter(|area| area.valid())
        .collect();
    let screens = outer_zones(edge, &screens);
    ensure!(!screens.is_empty(), "no output");
    let lines: Vec<_> = screens
        .iter()
        .enumerate()
        .map(|(i, rect)| Barrier::new(i as u32 + 1, line(edge, *rect)))
        .collect();
    let response = portal
        .set_pointer_barriers(grant, &lines, zones.zone_set())
        .await?
        .response()?;
    ensure!(
        response.failed_barriers().len() < lines.len(),
        "no usable edge"
    );
    portal.enable(grant).await?;
    state.lock().unwrap().status = Status::Local;
    let mut crossing: Option<Crossing<'_>> = None;
    let mut tick = time::interval(Duration::from_millis(20));
    tick.set_missed_tick_behavior(time::MissedTickBehavior::Skip);
    loop {
        let release = tokio::select! {
            _ = closed.next() => break,
            event = changed.next() => {
                if event.is_none_or(|e| e.session_handle().as_str() == path) {
                    break;
                }
                continue;
            }
            event = disabled.next() => {
                if event.is_none_or(|e| e.session_handle().as_str() == path) {
                    break;
                }
                continue;
            }
            event = activated.next() => {
                let Some(event) = event else { break };
                if event.session_handle().as_str() != path {
                    continue;
                }
                let index = event.barrier_id().and_then(|id| id.checked_sub(1));
                let Some(local) = index.and_then(|i| screens.get(i as usize)).copied() else {
                    break;
                };
                let Some((x, y)) = event.cursor_position() else { break };
                crossing = Some(Crossing {
                    local,
                    activation: event.activation_id(),
                    start: local.clamp((x as i32, y as i32)),
                    last: Instant::now(),
                    pointer: None,
                    motion: Delta::default(),
                    scroll: Delta::default(),
                });
                continue;
            }
            event = deactivated.next() => {
                let Some(event) = event else { break };
                if event.session_handle().as_str() == path
                    && crossing.as_ref().is_some_and(|c| c.activation == event.activation_id())
                {
                    crossing = None;
                    state.lock().unwrap().status = Status::Local;
                }
                continue;
            }
            event = events.next() => {
                match event {
                    Some(Ok(EiEvent::SeatAdded(seat))) => {
                        let mut devices = vec![
                            DeviceCapability::Pointer,
                            DeviceCapability::Scroll,
                            DeviceCapability::Button,
                        ];
                        if session.keyboard() {
                            devices.push(DeviceCapability::Keyboard);
                        }
                        seat.seat.bind_capabilities(&devices);
                        context.flush()?;
                        continue;
                    }
                    Some(Ok(EiEvent::Disconnected(_))) | None => break,
                    Some(Err(_)) => return Err(anyhow!("input channel failed")),
                    Some(Ok(input)) => crossing.as_mut().is_some_and(|c| c.process(input, edge)),
                }
            }
            _ = tick.tick() => {
                let Some(c) = &mut crossing else { continue };
                if c.pointer.is_none() && c.last.elapsed() >= super::geometry::DWELL {
                    c.pointer = Some(Capture::enter(session, edge, c.local, remote, c.start));
                    state.lock().unwrap().status = Status::Remote;
                }
                c.last.elapsed() >= Duration::from_secs(30)
            }
        };
        if !release {
            continue;
        }
        let Some(c) = crossing.take() else { continue };
        let at = c
            .pointer
            .as_ref()
            .map(|p| p.pos)
            .unwrap_or_else(|| edge.crossing(c.local, remote, c.start));
        let (x, y) = edge.home(remote, c.local, at);
        let activation = c.activation;
        drop(c);
        state.lock().unwrap().status = Status::Local;
        time::timeout(
            Duration::from_secs(1),
            portal.release(grant, activation, Some((x as f64, y as f64))),
        )
        .await??;
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn only_outside_edges_get_portal_barriers_with_corner_gaps() {
        let left = Rect {
            x: -1080,
            y: -60,
            width: 1080,
            height: 1920,
        };
        let right = Rect {
            x: 0,
            y: 0,
            width: 1920,
            height: 1080,
        };
        assert_eq!(outer_zones(Edge::Right, &[left, right]), vec![right]);
        assert_eq!(outer_zones(Edge::Left, &[left, right]), vec![left]);
        assert_eq!(line(Edge::Left, left), (-1080, -36, -1080, 1835));
        assert_eq!(line(Edge::Right, right), (1920, 24, 1920, 1055));
        assert_eq!(line(Edge::Top, left), (-1056, -60, -25, -60));
        assert_eq!(line(Edge::Bottom, right), (24, 1080, 1895, 1080));
    }

    #[test]
    fn high_precision_deltas_accumulate_without_rounding_drift() {
        let mut movement = Delta::default();
        assert_eq!(movement.take(0.25, -0.5), (0, 0));
        assert_eq!(movement.take(0.75, -0.75), (1, -1));
        assert_eq!(movement.take(-1.75, -0.75), (-1, -1));
        assert_eq!(button(0x110), Some(MOUSE_BUTTON_LEFT));
        assert_eq!(button(0x113), Some(MOUSE_BUTTON_BACK));
        assert_eq!(button(0x115), Some(MOUSE_BUTTON_FORWARD));
        assert_eq!(button(1), None);
    }
}
