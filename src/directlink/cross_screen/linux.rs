use super::{Input, Point, Rect, Sample};
use crate::common::input::*;
use hbb_common::{anyhow::ensure, ResultType};
use screen_x11::{
    connection::Connection,
    protocol::{
        xproto::{
            ConnectionExt, CreateGCAux, EventMask, GrabMode, GrabStatus, KeyButMask, Rectangle,
        },
        Event,
    },
    rust_connection::RustConnection,
    CURRENT_TIME, NONE,
};

pub(super) struct Pointer {
    conn: RustConnection,
    root: u32,
    cursor: u32,
    escape: u8,
    center: Point,
    keyboard: bool,
}

impl Pointer {
    pub fn open() -> ResultType<Self> {
        ensure!(crate::platform::linux::is_x11(), "X11 required");
        let (conn, screen) = screen_x11::connect(None)?;
        let setup = conn.setup();
        let root = setup.roots[screen].root;
        let keys = conn
            .get_keyboard_mapping(setup.min_keycode, setup.max_keycode - setup.min_keycode + 1)?
            .reply()?;
        let escape = keys
            .keysyms
            .chunks(usize::from(keys.keysyms_per_keycode))
            .position(|syms| syms.contains(&0xff1b))
            .map(|index| index as u8 + setup.min_keycode)
            .ok_or_else(|| hbb_common::anyhow::anyhow!("escape key unavailable"))?;
        let mask = conn.generate_id()?;
        let gc = conn.generate_id()?;
        let cursor = conn.generate_id()?;
        conn.create_pixmap(1, mask, root, 1, 1)?.check()?;
        conn.create_gc(gc, mask, &CreateGCAux::new().foreground(0))?
            .check()?;
        conn.poly_fill_rectangle(
            mask,
            gc,
            &[Rectangle {
                x: 0,
                y: 0,
                width: 1,
                height: 1,
            }],
        )?
        .check()?;
        conn.create_cursor(cursor, mask, mask, 0, 0, 0, 0, 0, 0, 0, 0)?
            .check()?;
        conn.free_gc(gc)?.check()?;
        conn.free_pixmap(mask)?.check()?;
        Ok(Self {
            conn,
            root,
            cursor,
            escape,
            center: (0, 0),
            keyboard: false,
        })
    }

    pub fn sample(&self) -> ResultType<Sample> {
        let geometry = self.conn.get_geometry(self.root)?;
        let pos = self.conn.query_pointer(self.root)?.reply()?;
        let size = geometry.reply()?;
        ensure!(pos.same_screen, "screen changed");
        Ok(Sample {
            local: Rect {
                x: 0,
                y: 0,
                width: size.width.into(),
                height: size.height.into(),
            },
            pos: (pos.root_x.into(), pos.root_y.into()),
            shift: pos.mask.contains(KeyButMask::SHIFT),
            dragging: pos
                .mask
                .intersects(KeyButMask::BUTTON1 | KeyButMask::BUTTON2 | KeyButMask::BUTTON3),
        })
    }

    fn warp(&self, (x, y): Point) -> ResultType<()> {
        self.conn
            .warp_pointer(NONE, self.root, 0, 0, 0, 0, x.try_into()?, y.try_into()?)?;
        self.conn.flush()?;
        Ok(())
    }

    pub fn grab(&mut self, local: Rect, keyboard: bool) -> ResultType<bool> {
        if keyboard && self.conn.query_keymap()?.reply()?.keys != [0; 32] {
            return Ok(false);
        }
        // This private X connection owns the grab. Closing it also releases on errors.
        let status = self
            .conn
            .grab_pointer(
                false,
                self.root,
                EventMask::BUTTON_PRESS | EventMask::BUTTON_RELEASE,
                GrabMode::ASYNC,
                GrabMode::ASYNC,
                NONE,
                self.cursor,
                CURRENT_TIME,
            )?
            .reply()?
            .status;
        ensure!(status == GrabStatus::SUCCESS, "pointer busy");
        if keyboard {
            let grab = self
                .conn
                .grab_keyboard(
                    false,
                    self.root,
                    CURRENT_TIME,
                    GrabMode::ASYNC,
                    GrabMode::ASYNC,
                )?
                .reply()?;
            ensure!(grab.status == GrabStatus::SUCCESS, "keyboard busy");
        }
        self.keyboard = keyboard;
        self.center = (local.width / 2, local.height / 2);
        self.warp(self.center)?;
        Ok(true)
    }

    pub fn events(&self) -> ResultType<Vec<Input>> {
        let keys = self.conn.query_keymap()?;
        let pos = self.conn.query_pointer(self.root)?.reply()?;
        let keys = keys.reply()?.keys;
        if keys[usize::from(self.escape / 8)] & (1 << (self.escape % 8)) != 0 || !pos.same_screen {
            return Ok(vec![Input::Escape]);
        }
        let mut events = Vec::new();
        let next = (i32::from(pos.root_x), i32::from(pos.root_y));
        if next != self.center {
            events.push(Input::Move(next.0 - self.center.0, next.1 - self.center.1));
            self.warp(self.center)?;
        }
        while let Some(event) = self.conn.poll_for_event()? {
            if self.keyboard {
                let key = match &event {
                    Event::KeyPress(k) => Some((k.detail, true)),
                    Event::KeyRelease(k) => Some((k.detail, false)),
                    _ => None,
                };
                if let Some((code, down)) = key {
                    if code == self.escape && down {
                        return Ok(vec![Input::Escape]);
                    }
                    events.extend(super::keyboard::input(
                        rdev::linux_key_from_code(code.into()),
                        down,
                    ));
                    continue;
                }
            }
            let (button, down) = match event {
                Event::ButtonPress(event) => (event.detail, true),
                Event::ButtonRelease(event) => (event.detail, false),
                _ => continue,
            };
            events.push(match button {
                1 => Input::Button(MOUSE_BUTTON_LEFT, down),
                2 => Input::Button(MOUSE_BUTTON_WHEEL, down),
                3 => Input::Button(MOUSE_BUTTON_RIGHT, down),
                4 if down => Input::Scroll(0, 1),
                5 if down => Input::Scroll(0, -1),
                6 if down => Input::Scroll(1, 0),
                7 if down => Input::Scroll(-1, 0),
                8 => Input::Button(MOUSE_BUTTON_BACK, down),
                9 => Input::Button(MOUSE_BUTTON_FORWARD, down),
                _ => continue,
            });
        }
        Ok(events)
    }

    pub fn release(&mut self, at: Point) -> ResultType<()> {
        if self.keyboard {
            self.conn.ungrab_keyboard(CURRENT_TIME)?.check()?;
            self.keyboard = false;
        }
        self.warp(at)?;
        self.conn.ungrab_pointer(CURRENT_TIME)?.check()?;
        while self.conn.poll_for_event()?.is_some() {}
        Ok(())
    }
}
