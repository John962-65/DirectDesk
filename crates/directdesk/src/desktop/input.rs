use eframe::egui::{self, Event, Key, Modifiers, PointerButton, Pos2, Rect};
use engine::common::input::{
    MOUSE_BUTTON_BACK, MOUSE_BUTTON_FORWARD, MOUSE_BUTTON_LEFT, MOUSE_BUTTON_RIGHT,
    MOUSE_BUTTON_WHEEL, MOUSE_TYPE_DOWN, MOUSE_TYPE_MOVE, MOUSE_TYPE_TRACKPAD, MOUSE_TYPE_UP,
    MOUSE_TYPE_WHEEL,
};
use engine::flutter_ffi as api;
use uuid::Uuid;

#[derive(Default)]
pub(super) struct Input {
    buttons: Vec<PointerButton>,
    keys: Vec<String>,
    pub mac: bool,
    paste: PasteGesture,
    last: Option<(i32, i32)>,
}

/// winit consumes the paste key-down even for a file-only selection.
/// Remember the shortcut until key-up, which can arrive after Ctrl/Cmd-up.
#[derive(Default)]
struct PasteGesture {
    command: Option<std::time::Instant>,
    handled: bool,
    pending: Option<std::time::Instant>,
}

impl PasteGesture {
    fn observe(&mut self, command: bool) {
        if command {
            self.command = Some(std::time::Instant::now());
        }
    }

    fn release(&mut self, command: bool) -> bool {
        let recent = self
            .command
            .take()
            .is_some_and(|at| at.elapsed() < std::time::Duration::from_millis(350));
        !std::mem::take(&mut self.handled) && (command || recent)
    }

    fn published(&mut self, state: engine::native::ClipboardState) -> bool {
        // Use a single snapshot. The worker can publish the files between
        // checking for completion and deciding whether to discard the gesture.
        if state.busy() {
            return false;
        }
        let pending = self.pending.take();
        state == engine::native::ClipboardState::Pasted
            && pending.is_some_and(|at| at.elapsed() < std::time::Duration::from_secs(8))
    }

    fn send(&mut self, clipboard: &engine::native::FileClipboard, id: Uuid) -> bool {
        if clipboard.paste(id) {
            if self.pending.is_none()
                && matches!(
                    clipboard.state(),
                    engine::native::ClipboardState::Sending(_)
                        | engine::native::ClipboardState::Pasted
                )
            {
                self.pending = Some(std::time::Instant::now());
            }
            true
        } else {
            false
        }
    }
}

#[derive(Clone, Copy, Debug, serde::Deserialize, serde::Serialize)]
pub(super) struct Display {
    pub x: i32,
    pub y: i32,
    pub width: i32,
    pub height: i32,
}

impl Display {
    pub fn point(self, viewport: Rect, position: Pos2) -> (i32, i32) {
        let local = position - viewport.min;
        let normalized = local / viewport.size();
        let x = ((normalized.x * self.width as f32) as i32)
            .clamp(0, self.width.saturating_sub(1).max(0));
        let y = ((normalized.y * self.height as f32) as i32)
            .clamp(0, self.height.saturating_sub(1).max(0));
        (self.x.saturating_add(x), self.y.saturating_add(y))
    }
}

fn button_mask(button: PointerButton, pressed: bool) -> i32 {
    let key = match button {
        PointerButton::Primary => MOUSE_BUTTON_LEFT,
        PointerButton::Secondary => MOUSE_BUTTON_RIGHT,
        PointerButton::Middle => MOUSE_BUTTON_WHEEL,
        PointerButton::Extra1 => MOUSE_BUTTON_BACK,
        PointerButton::Extra2 => MOUSE_BUTTON_FORWARD,
    };
    let action = if pressed {
        MOUSE_TYPE_DOWN
    } else {
        MOUSE_TYPE_UP
    };
    (key << 3) | action
}

fn key_name(key: Key, modifiers: Modifiers) -> Option<String> {
    let name = match key {
        Key::Enter => "RETURN",
        Key::Escape => "ESCAPE",
        Key::Backspace => "BACK",
        Key::Tab => "TAB",
        Key::ArrowLeft => "LEFT",
        Key::ArrowRight => "RIGHT",
        Key::ArrowUp => "UP",
        Key::ArrowDown => "DOWN",
        Key::PageDown => "NEXT",
        Key::PageUp => "PRIOR",
        Key::Home => "HOME",
        Key::End => "END",
        Key::Delete => "DELETE",
        Key::Insert => "INSERT",
        Key::F1
        | Key::F2
        | Key::F3
        | Key::F4
        | Key::F5
        | Key::F6
        | Key::F7
        | Key::F8
        | Key::F9
        | Key::F10
        | Key::F11
        | Key::F12 => key.name(),
        _ if modifiers.ctrl || modifiers.alt || modifiers.mac_cmd => match key {
            Key::Space => "SPACE",
            Key::Comma => "COMMA",
            Key::Minus => "MINUS",
            Key::Plus => "PLUS",
            _ if key.name().len() == 1 => key.name(),
            _ => return None,
        },
        _ => return None,
    };
    Some(format!("VK_{name}"))
}

pub(super) fn key(id: Uuid, name: &str, down: bool, modifiers: Modifiers) {
    api::session_input_key(
        id,
        name.into(),
        down,
        false,
        modifiers.alt,
        modifiers.ctrl,
        modifiers.shift,
        modifiers.mac_cmd,
    );
}

// Use the same session handler as the mobile bridge without serializing
// and reparsing JSON for every sample of a high-rate drag.
fn mouse(id: Uuid, mask: i32, point: (i32, i32), modifiers: Modifiers) {
    if let Some(session) = engine::flutter::sessions::get_session_by_session_id(&id) {
        session.send_mouse(
            mask,
            point.0,
            point.1,
            modifiers.alt,
            modifiers.ctrl,
            modifiers.shift,
            modifiers.mac_cmd,
        );
    }
}

// A high polling-rate mouse can produce many positions in one UI pass.
// Keep just the last hover position between actions, but preserve every
// sample of a drag (including drawing with a button held down).
fn desktop_events(events: &[Event], mut dragging: bool) -> Vec<Event> {
    let mut result = Vec::with_capacity(events.len());
    for event in events {
        match event {
            Event::MouseMoved(_) => continue, // unused relative motion
            Event::PointerButton { pressed: true, .. } => dragging = true,
            Event::PointerMoved(_)
                if !dragging && matches!(result.last(), Some(Event::PointerMoved(_))) =>
            {
                result.pop();
            }
            _ => {}
        }
        result.push(event.clone());
    }
    result
}

impl Input {
    pub fn release(&mut self, id: Uuid) {
        for button in self.buttons.drain(..) {
            mouse(
                id,
                button_mask(button, false),
                self.last.unwrap_or_default(),
                Modifiers::NONE,
            );
        }
        for name in self.keys.drain(..) {
            key(id, &name, false, Modifiers::NONE);
        }
        self.last = None;
        self.paste = PasteGesture::default();
    }

    fn shortcut(&self, id: Uuid, name: &str) {
        let modifier = if self.mac {
            Modifiers {
                mac_cmd: true,
                command: true,
                ..Default::default()
            }
        } else {
            Modifiers::CTRL
        };
        key(id, name, true, modifier);
        key(id, name, false, Modifiers::NONE);
    }

    pub fn send(
        &mut self,
        id: Uuid,
        response: &egui::Response,
        display: Display,
        clipboard: &engine::native::FileClipboard,
    ) {
        let ctx = &response.ctx;
        let (focus, hover, events, modifiers) = ctx.input(|i| {
            (
                i.focused,
                i.pointer.hover_pos(),
                desktop_events(&i.events, !self.buttons.is_empty()),
                i.modifiers,
            )
        });
        if !focus || !response.has_focus() {
            self.paste = Default::default();
        } else {
            self.paste.observe(modifiers.command);
        }
        // A slow transfer or a focus change should only publish the files.
        // Never inject a late paste into a different application.
        if events.iter().any(|event| {
            matches!(
                event,
                Event::PointerButton { pressed: true, .. } | Event::Key { pressed: true, .. }
            )
        }) {
            self.paste.pending = None;
        }
        if self.paste.published(clipboard.state()) && clipboard.take_paste() {
            self.shortcut(id, "VK_V");
        }
        if !focus {
            self.release(id);
            return;
        }
        if response.has_focus() {
            // The focused remote desktop owns navigation until the user clicks
            // a local control or the window loses focus.
            ctx.memory_mut(|memory| {
                memory.set_focus_lock_filter(
                    response.id,
                    egui::EventFilter {
                        tab: true,
                        horizontal_arrows: true,
                        vertical_arrows: true,
                        escape: true,
                    },
                );
            });
        }
        let active = response.hovered() || response.dragged() || !self.buttons.is_empty();
        for event in events {
            match event {
                Event::PointerMoved(pos) if active => {
                    let point = display.point(response.rect, pos);
                    if self.last != Some(point) {
                        mouse(id, MOUSE_TYPE_MOVE, point, modifiers);
                        self.last = Some(point);
                    }
                }
                Event::PointerButton {
                    button,
                    pressed,
                    pos,
                    modifiers,
                } => {
                    if pressed {
                        if !response.rect.contains(pos) || !active {
                            continue;
                        }
                        response.request_focus();
                        if !self.buttons.contains(&button) {
                            self.buttons.push(button);
                        }
                    } else if let Some(index) = self.buttons.iter().position(|b| b == &button) {
                        self.buttons.swap_remove(index);
                    } else {
                        continue;
                    }
                    let point = display.point(response.rect, pos);
                    if self.last != Some(point) {
                        mouse(id, MOUSE_TYPE_MOVE, point, modifiers);
                    }
                    mouse(id, button_mask(button, pressed), point, modifiers);
                    self.last = Some(point);
                }
                Event::MouseWheel {
                    delta,
                    unit,
                    modifiers,
                } if active && hover.is_some() => {
                    let (kind, offset) = if unit == egui::MouseWheelUnit::Point {
                        (
                            MOUSE_TYPE_TRACKPAD,
                            (delta.x.round() as i32, delta.y.round() as i32),
                        )
                    } else {
                        (
                            MOUSE_TYPE_WHEEL,
                            (
                                delta.x.signum() as i32 * i32::from(delta.x != 0.),
                                delta.y.signum() as i32 * i32::from(delta.y != 0.),
                            ),
                        )
                    };
                    if offset != (0, 0) {
                        mouse(id, kind, offset, modifiers);
                    }
                }
                // egui-winit consumes the paste key-down even when a native
                // file list has no text. Its key-up is still delivered.
                Event::Key {
                    key: Key::V,
                    pressed: false,
                    modifiers,
                    ..
                } if response.has_focus() && !self.keys.iter().any(|k| k == "VK_V") => {
                    // Screenshots and rich selections may have no text event.
                    if self.paste.release(modifiers.command) && !self.paste.send(clipboard, id) {
                        self.shortcut(id, "VK_V");
                    }
                }
                Event::Key {
                    key: k,
                    pressed,
                    modifiers,
                    ..
                } => {
                    if k == Key::V {
                        self.paste.handled = pressed;
                    }
                    let released = self
                        .keys
                        .iter()
                        .position(|n| n == &format!("VK_{}", k.name()));
                    let name = if !pressed && released.is_some() {
                        Some(format!("VK_{}", k.name()))
                    } else {
                        key_name(k, modifiers)
                    };
                    let Some(name) = name else {
                        continue;
                    };
                    if pressed {
                        if !response.has_focus() {
                            continue;
                        }
                        if !self.keys.contains(&name) {
                            self.keys.push(name.clone());
                        }
                    } else if let Some(index) = self.keys.iter().position(|n| *n == name) {
                        self.keys.swap_remove(index);
                    } else {
                        continue;
                    }
                    key(id, &name, pressed, modifiers);
                }
                Event::Copy | Event::Cut if response.has_focus() => {
                    let name = if matches!(event, Event::Copy) {
                        "VK_C"
                    } else {
                        "VK_X"
                    };
                    if matches!(event, Event::Copy) {
                        clipboard.copy(id);
                    }
                    self.shortcut(id, name);
                }
                Event::Paste(_) if response.has_focus() => {
                    // Let the remote application choose its native format.
                    // Typing egui's fallback text would also disclose local
                    // paths or clipboard contents after sharing was disabled.
                    self.paste.handled = true;
                    if !self.paste.send(clipboard, id) {
                        self.shortcut(id, "VK_V");
                    }
                }
                Event::Text(value) | Event::Ime(egui::ImeEvent::Commit(value))
                    if response.has_focus() && !value.is_empty() =>
                {
                    api::session_input_string(id, value)
                }
                _ => {}
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn native_mouse_buttons_keep_the_rustdesk_wire_masks() {
        for (button, down, up) in [
            (PointerButton::Primary, 9, 10),
            (PointerButton::Secondary, 17, 18),
            (PointerButton::Middle, 33, 34),
            (PointerButton::Extra1, 65, 66),
            (PointerButton::Extra2, 129, 130),
        ] {
            assert_eq!(button_mask(button, true), down);
            assert_eq!(button_mask(button, false), up);
        }
    }

    #[test]
    fn file_paste_accepts_either_release_order_and_suppresses_duplicates() {
        let mut gesture = PasteGesture::default();
        assert!(!gesture.release(false));
        assert!(gesture.release(true));
        gesture.observe(true);
        gesture.observe(false);
        assert!(gesture.release(false));
        assert!(!gesture.release(false));
        gesture.observe(true);
        gesture.handled = true;
        assert!(!gesture.release(true));
        gesture.command = Some(std::time::Instant::now() - std::time::Duration::from_secs(1));
        assert!(!gesture.release(false));
    }

    #[test]
    fn only_a_fresh_completed_file_transfer_consumes_the_pending_shortcut() {
        use engine::native::ClipboardState::*;
        let now = std::time::Instant::now();
        let mut gesture = PasteGesture {
            pending: Some(now),
            ..Default::default()
        };
        assert!(!gesture.published(Sending(100)));
        assert!(gesture.published(Pasted));
        assert!(!gesture.published(Pasted));
        for state in [Failed, Off, Unavailable, Ready, Copied] {
            gesture.pending = Some(now);
            assert!(!gesture.published(state));
            assert!(!gesture.published(Pasted));
        }
        gesture.pending = Some(now - std::time::Duration::from_secs(9));
        assert!(!gesture.published(Pasted));
    }

    #[test]
    fn hover_bursts_preserve_action_boundaries_and_drag_paths() {
        let first = Event::PointerMoved(Pos2::ZERO);
        let last = Event::PointerMoved(egui::pos2(3., 7.));
        let press = Event::PointerButton {
            pos: Pos2::ZERO,
            button: PointerButton::Primary,
            pressed: true,
            modifiers: Modifiers::NONE,
        };
        let events = [
            first.clone(),
            Event::MouseMoved(egui::vec2(2., 3.)),
            last.clone(),
            Event::Copy,
            first.clone(),
            press.clone(),
            first.clone(),
            last.clone(),
        ];
        assert_eq!(
            desktop_events(&events, false),
            [
                last.clone(),
                Event::Copy,
                first.clone(),
                press,
                first.clone(),
                last.clone()
            ]
        );
        assert_eq!(desktop_events(&events[..3], true), [first, last]);
    }

    #[test]
    fn scaled_pointer_coordinates_stay_on_negative_origin_monitor() {
        let display = Display {
            x: -1920,
            y: 120,
            width: 1920,
            height: 1080,
        };
        let screen = Rect::from_min_size(egui::pos2(20., 90.), egui::vec2(960., 540.));
        assert_eq!(display.point(screen, screen.center()), (-960, 660));
        assert_eq!(display.point(screen, screen.max), (-1, 1199));
        assert_eq!(display.point(screen, Pos2::ZERO), (-1920, 120));
    }
}
