use super::{Input, Point, Rect, Sample};
use crate::{common::input::*, platform};
use core_foundation::{
    base::TCFType,
    mach_port::CFMachPortInvalidate,
    runloop::{kCFRunLoopDefaultMode, CFRunLoop, CFRunLoopSource},
};
use core_graphics::{
    display::CGDisplay,
    event::{
        CGEvent, CGEventTap, CGEventTapLocation, CGEventTapOptions, CGEventTapPlacement,
        CGEventType, EventField,
    },
};
use hbb_common::{
    anyhow::{anyhow, ensure},
    ResultType,
};
use std::{cell::RefCell, mem, rc::Rc, time::Duration};

#[link(name = "CoreGraphics", kind = "framework")]
extern "C" {
    fn CGEventSourceButtonState(state: i32, button: u32) -> bool;
    fn CGEventSourceKeyState(state: i32, key: u16) -> bool;
}

pub(super) struct Pointer {
    tap: Option<(CGEventTap<'static>, CFRunLoopSource)>,
    queue: Rc<RefCell<Vec<Input>>>,
}

fn translate(kind: CGEventType, event: &CGEvent) -> Option<Input> {
    use CGEventType::*;
    let field = |key| event.get_integer_value_field(key) as i32;
    Some(match kind {
        MouseMoved | LeftMouseDragged | RightMouseDragged | OtherMouseDragged => Input::Move(
            field(EventField::MOUSE_EVENT_DELTA_X),
            field(EventField::MOUSE_EVENT_DELTA_Y),
        ),
        LeftMouseDown | LeftMouseUp => {
            Input::Button(MOUSE_BUTTON_LEFT, matches!(kind, LeftMouseDown))
        }
        RightMouseDown | RightMouseUp => {
            Input::Button(MOUSE_BUTTON_RIGHT, matches!(kind, RightMouseDown))
        }
        OtherMouseDown | OtherMouseUp => {
            let button = match field(EventField::MOUSE_EVENT_BUTTON_NUMBER) {
                2 => MOUSE_BUTTON_WHEEL,
                3 => MOUSE_BUTTON_BACK,
                4 => MOUSE_BUTTON_FORWARD,
                _ => return None,
            };
            Input::Button(button, matches!(kind, OtherMouseDown))
        }
        ScrollWheel => Input::Scroll(
            field(EventField::SCROLL_WHEEL_EVENT_DELTA_AXIS_2),
            field(EventField::SCROLL_WHEEL_EVENT_DELTA_AXIS_1),
        ),
        KeyDown | KeyUp | FlagsChanged => {
            let code = u16::try_from(field(EventField::KEYBOARD_EVENT_KEYCODE)).ok()?;
            let down = match kind {
                FlagsChanged => unsafe { CGEventSourceKeyState(1, code) },
                KeyDown => true,
                _ => false,
            };
            return super::keyboard::input(rdev::macos_key_from_code(code.into()), down);
        }
        TapDisabledByTimeout | TapDisabledByUserInput => Input::Escape,
        _ => return None,
    })
}

impl Pointer {
    pub fn open() -> ResultType<Self> {
        ensure!(
            platform::is_process_trusted(false),
            "accessibility permission required"
        );
        Ok(Self {
            tap: None,
            queue: Rc::default(),
        })
    }

    pub fn sample(&self) -> ResultType<Sample> {
        let pos = platform::get_cursor_pos().ok_or_else(|| anyhow!("pointer unavailable"))?;
        let bounds = CGDisplay::active_displays()
            .map_err(|_| anyhow!("displays unavailable"))?
            .into_iter()
            .map(|id| CGDisplay::new(id).bounds())
            .reduce(|a, b| {
                let mut rect = a;
                rect.origin.x = a.origin.x.min(b.origin.x);
                rect.origin.y = a.origin.y.min(b.origin.y);
                rect.size.width =
                    (a.origin.x + a.size.width).max(b.origin.x + b.size.width) - rect.origin.x;
                rect.size.height =
                    (a.origin.y + a.size.height).max(b.origin.y + b.size.height) - rect.origin.y;
                rect
            })
            .ok_or_else(|| anyhow!("display unavailable"))?;
        Ok(Sample {
            local: Rect {
                x: bounds.origin.x as i32,
                y: bounds.origin.y as i32,
                width: bounds.size.width as i32,
                height: bounds.size.height as i32,
            },
            pos,
            shift: unsafe { CGEventSourceKeyState(0, 56) || CGEventSourceKeyState(0, 60) },
            dragging: (0..5).any(|button| unsafe { CGEventSourceButtonState(0, button) }),
        })
    }

    pub fn grab(&mut self, _local: Rect, keyboard: bool) -> ResultType<bool> {
        use CGEventType::*;
        let queue = self.queue.clone();
        queue.borrow_mut().clear();
        let mut events = vec![
            MouseMoved,
            LeftMouseDragged,
            RightMouseDragged,
            OtherMouseDragged,
            LeftMouseDown,
            LeftMouseUp,
            RightMouseDown,
            RightMouseUp,
            OtherMouseDown,
            OtherMouseUp,
            ScrollWheel,
        ];
        if keyboard {
            if [53, 54, 55, 56, 58, 59, 60, 61, 62]
                .into_iter()
                .any(|k| unsafe { CGEventSourceKeyState(1, k) })
            {
                return Ok(false);
            }
            events.extend([KeyDown, KeyUp, FlagsChanged]);
        }
        let tap = CGEventTap::new(
            CGEventTapLocation::Session,
            CGEventTapPlacement::HeadInsertEventTap,
            CGEventTapOptions::Default,
            events,
            move |_, kind, event| {
                if let Some(input) = translate(kind, event) {
                    queue.borrow_mut().push(input);
                    // core-graphics 0.22 passes the original event through on None.
                    event.set_type(Null);
                }
                None
            },
        )
        .map_err(|_| anyhow!("pointer tap unavailable"))?;
        let source = tap
            .mach_port
            .create_runloop_source(0)
            .map_err(|_| anyhow!("pointer source unavailable"))?;
        CGDisplay::main()
            .hide_cursor()
            .map_err(|_| anyhow!("cursor unavailable"))?;
        CFRunLoop::get_current().add_source(&source, unsafe { kCFRunLoopDefaultMode });
        tap.enable();
        self.tap = Some((tap, source));
        Ok(true)
    }

    pub fn events(&self) -> ResultType<Vec<Input>> {
        CFRunLoop::run_in_mode(
            unsafe { kCFRunLoopDefaultMode },
            Duration::from_millis(1),
            false,
        );
        if unsafe { CGEventSourceKeyState(0, 53) } {
            return Ok(vec![Input::Escape]);
        }
        Ok(mem::take(&mut *self.queue.borrow_mut()))
    }

    fn detach(&mut self) {
        if let Some((tap, source)) = self.tap.take() {
            CFRunLoop::get_current().remove_source(&source, unsafe { kCFRunLoopDefaultMode });
            unsafe { CFMachPortInvalidate(tap.mach_port.as_concrete_TypeRef()) };
            self.queue.borrow_mut().clear();
            if CGDisplay::main().show_cursor().is_err() {
                hbb_common::log::warn!("Could not restore cursor visibility");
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

// Maintain left and right modifiers separately, including for synthetic
// events posted back-to-back before the window server updates its state.
#[derive(Default)]
pub(super) struct Keyboard {
    held: u8,
}

impl Keyboard {
    pub fn apply(&mut self, usage: u8, down: bool) -> ResultType<()> {
        use core_graphics::{
            event::CGEventFlags as Flags,
            event_source::{CGEventSource, CGEventSourceStateID},
        };
        let Some(code) = super::keyboard::key(usage).and_then(rdev::macos_keycode_from_key) else {
            return Ok(());
        };
        let source = CGEventSource::new(CGEventSourceStateID::CombinedSessionState)
            .map_err(|_| anyhow!("keyboard source unavailable"))?;
        let event = CGEvent::new_keyboard_event(source, code as _, down)
            .map_err(|_| anyhow!("keyboard unavailable"))?;
        if (0xe0..=0xe7).contains(&usage) {
            let bit = 1 << (usage - 0xe0);
            if down {
                self.held |= bit;
            } else {
                self.held &= !bit;
            }
        }
        let mut flags = event.get_flags();
        for (mask, flag) in [
            (0x11, Flags::CGEventFlagControl),
            (0x22, Flags::CGEventFlagShift),
            (0x44, Flags::CGEventFlagAlternate),
            (0x88, Flags::CGEventFlagCommand),
        ] {
            flags.set(flag, self.held & mask != 0);
        }
        event.set_flags(flags);
        event.post(CGEventTapLocation::HID);
        Ok(())
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use core_graphics::{
        event::{CGEventType::*, CGMouseButton},
        event_source::{CGEventSource, CGEventSourceStateID},
        geometry::CGPoint,
    };

    #[test]
    fn private_core_graphics_events_translate_without_posting_to_the_desktop() {
        let source = CGEventSource::new(CGEventSourceStateID::Private).unwrap();
        let event = CGEvent::new_mouse_event(
            source,
            MouseMoved,
            CGPoint::new(30., 80.),
            CGMouseButton::Left,
        )
        .unwrap();
        event.set_integer_value_field(EventField::MOUSE_EVENT_DELTA_X, -22);
        event.set_integer_value_field(EventField::MOUSE_EVENT_DELTA_Y, 15);
        assert_eq!(translate(MouseMoved, &event), Some(Input::Move(-22, 15)));
        assert_eq!(
            translate(LeftMouseDragged, &event),
            Some(Input::Move(-22, 15))
        );
        assert_eq!(
            translate(LeftMouseUp, &event),
            Some(Input::Button(MOUSE_BUTTON_LEFT, false))
        );
        assert_eq!(
            translate(RightMouseDown, &event),
            Some(Input::Button(MOUSE_BUTTON_RIGHT, true))
        );
        assert_eq!(translate(TapDisabledByTimeout, &event), Some(Input::Escape));
        let keys = CGEventSource::new(CGEventSourceStateID::Private).unwrap();
        let c = CGEvent::new_keyboard_event(keys.clone(), 8, true).unwrap();
        let escape = CGEvent::new_keyboard_event(keys, 53, true).unwrap();
        assert_eq!(translate(KeyDown, &c), Some(Input::Key(6, true)));
        assert_eq!(translate(KeyUp, &c), Some(Input::Key(6, false)));
        assert_eq!(translate(KeyDown, &escape), Some(Input::Escape));
    }
}
