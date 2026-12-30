//! Some X11 owners answer requests for *every* MIME type with whatever
//! was copied. Ask for TARGETS before reading, including private markers.
use super::worker::{DESKTOP_OWNER, OWNER};
use hbb_common::anyhow::{anyhow, ensure, Result};
use screen_x11::{
    connection::Connection,
    protocol::{
        xproto::{AtomEnum, ConnectionExt, CreateWindowAux, WindowClass},
        Event,
    },
    CURRENT_TIME, NONE,
};
use std::{
    thread,
    time::{Duration, Instant},
};

// A persistent subscription avoids the re-registration gap in the general
// clipboard listener. Do not sample the owner that predates our subscription.
pub(super) struct Changes {
    conn: screen_x11::rust_connection::RustConnection,
    generation: usize,
}

impl Changes {
    pub(super) fn new() -> Result<Self> {
        use screen_x11::protocol::xfixes::{ConnectionExt, SelectionEventMask};
        let (conn, screen) = screen_x11::connect(None)?;
        let root = conn.setup().roots[screen].root;
        let clipboard = conn.intern_atom(false, b"CLIPBOARD")?.reply()?.atom;
        conn.xfixes_query_version(5, 0)?.reply()?;
        conn.xfixes_select_selection_input(
            root,
            clipboard,
            SelectionEventMask::SET_SELECTION_OWNER
                | SelectionEventMask::SELECTION_CLIENT_CLOSE
                | SelectionEventMask::SELECTION_WINDOW_DESTROY,
        )?
        .check()?;
        Ok(Self {
            conn,
            generation: 0,
        })
    }

    pub(super) fn generation(&mut self) -> Result<usize> {
        while let Some(event) = self.conn.poll_for_event()? {
            if matches!(event, Event::XfixesSelectionNotify(_)) {
                self.generation = self.generation.wrapping_add(1);
            }
        }
        Ok(self.generation)
    }
}

pub(super) enum Target {
    Own,
    Private,
    Files,
    Png,
    Text,
}

pub(super) fn target() -> Result<Target> {
    let (conn, screen) = screen_x11::connect(None)?;
    let root = conn.setup().roots[screen].root;
    let window = conn.generate_id()?;
    conn.create_window(
        screen_x11::COPY_DEPTH_FROM_PARENT,
        window,
        root,
        0,
        0,
        1,
        1,
        0,
        WindowClass::INPUT_ONLY,
        screen_x11::COPY_FROM_PARENT,
        &CreateWindowAux::new(),
    )?;
    let atom =
        |name: &str| -> Result<u32> { Ok(conn.intern_atom(false, name.as_bytes())?.reply()?.atom) };
    let clipboard = atom("CLIPBOARD")?;
    let targets = atom("TARGETS")?;
    let owner = conn.get_selection_owner(clipboard)?.reply()?.owner;
    if owner == NONE {
        return Ok(Target::Private);
    }
    conn.convert_selection(window, clipboard, targets, targets, CURRENT_TIME)?;
    conn.flush()?;
    let start = Instant::now();
    loop {
        ensure!(start.elapsed() < Duration::from_millis(350), "busy owner");
        match conn.poll_for_event()? {
            Some(Event::SelectionNotify(event)) if event.requestor == window => {
                ensure!(
                    event.property == targets
                        && event.target == targets
                        && event.selection == clipboard,
                    "no targets"
                );
                break;
            }
            None => thread::sleep(Duration::from_millis(3)),
            _ => (),
        }
    }
    let list = conn
        .get_property(true, window, targets, AtomEnum::ATOM, 0, 512)?
        .reply()?;
    ensure!(
        list.bytes_after == 0 && list.type_ == u32::from(AtomEnum::ATOM),
        "invalid targets"
    );
    let formats = list
        .value32()
        .ok_or_else(|| anyhow!("invalid format list"))?
        .collect::<Vec<_>>();
    let has = |name| -> Result<bool> { Ok(formats.contains(&atom(name)?)) };
    let kind = if has(OWNER)? {
        Target::Own
    } else if has(DESKTOP_OWNER)? || has("x-kde-passwordManagerHint")? {
        Target::Private
    } else if has("text/uri-list")?
        || has("x-special/gnome-copied-files")?
        || has("x-special/nautilus-clipboard")?
    {
        Target::Files
    } else if has("image/png")? {
        Target::Png
    } else if has("UTF8_STRING")? || has("text/plain;charset=utf-8")? || has("STRING")? {
        Target::Text
    } else {
        Target::Private
    };
    ensure!(
        conn.get_selection_owner(clipboard)?.reply()?.owner == owner,
        "selection changed"
    );
    Ok(kind)
}
