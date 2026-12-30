//! Serve a PNG larger than X11's ChangeProperty limit using ICCCM INCR.
//! The clipboard worker pumps this state on its existing XFixes connection.
use super::worker::{DESKTOP_OWNER, OWNER};
use hbb_common::anyhow::{ensure, Result};
use screen_x11::{
    connection::RequestConnection,
    protocol::{
        xproto::{
            Atom, AtomEnum, ChangeWindowAttributesAux, ConnectionExt, EventMask, PropMode,
            Property, SelectionNotifyEvent, SelectionRequestEvent, Window, SELECTION_NOTIFY_EVENT,
        },
        Event,
    },
    rust_connection::RustConnection,
    wrapper::ConnectionExt as _,
    NONE,
};
use std::{
    collections::HashMap,
    time::{Duration, Instant},
};
use zeroize::Zeroizing;

const MAX_READERS: usize = 8;
const READER_TIMEOUT: Duration = Duration::from_secs(10);

// Allow space for the request header, BIG-REQUESTS length and padding.
pub(super) fn property_limit(conn: &RustConnection) -> usize {
    conn.maximum_request_bytes().saturating_sub(32)
}

struct Reader {
    offset: usize,
    last: Instant,
}

pub(super) struct LargePng {
    png: Zeroizing<Vec<u8>>,
    targets: Atom,
    mime: Atom,
    incr: Atom,
    owner: Atom,
    desktop_owner: Atom,
    readers: HashMap<(Window, Atom), Reader>,
}

impl LargePng {
    pub(super) fn new(conn: &RustConnection, png: Zeroizing<Vec<u8>>) -> Result<Self> {
        let atom = |name: &str| -> Result<Atom> {
            Ok(conn.intern_atom(false, name.as_bytes())?.reply()?.atom)
        };
        Ok(Self {
            png,
            targets: atom("TARGETS")?,
            mime: atom("image/png")?,
            incr: atom("INCR")?,
            owner: atom(OWNER)?,
            desktop_owner: atom(DESKTOP_OWNER)?,
            readers: HashMap::new(),
        })
    }

    pub(super) fn busy(&self) -> bool {
        !self.readers.is_empty()
    }

    fn watch(conn: &RustConnection, window: Window, mask: EventMask) -> Result<()> {
        conn.change_window_attributes(window, &ChangeWindowAttributesAux::new().event_mask(mask))?;
        Ok(())
    }

    fn forget(&mut self, conn: &RustConnection, key: (Window, Atom)) {
        self.readers.remove(&key);
        if !self.readers.keys().any(|&(win, _)| win == key.0) {
            let _ = Self::watch(conn, key.0, EventMask::NO_EVENT);
        }
    }

    pub(super) fn expire(&mut self, conn: &RustConnection) {
        while let Some((&key, _)) = self
            .readers
            .iter()
            .find(|(_, r)| r.last.elapsed() > READER_TIMEOUT)
        {
            self.forget(conn, key);
        }
    }

    pub(super) fn close(mut self, conn: &RustConnection) {
        for ((win, prop), _) in self.readers.drain() {
            // Let clients already waiting on a replaced selection finish.
            let _ = conn.change_property8(PropMode::REPLACE, win, prop, self.mime, &[]);
            let _ = Self::watch(conn, win, EventMask::NO_EVENT);
        }
    }

    pub(super) fn handle(&mut self, conn: &RustConnection, event: Event) -> Result<()> {
        match event {
            Event::SelectionRequest(request) => {
                let property = if request.property == NONE {
                    request.target
                } else {
                    request.property
                };
                let success = self.convert(conn, request, property).is_ok();
                conn.send_event(
                    false,
                    request.requestor,
                    EventMask::NO_EVENT,
                    SelectionNotifyEvent {
                        response_type: SELECTION_NOTIFY_EVENT,
                        sequence: request.sequence,
                        time: request.time,
                        requestor: request.requestor,
                        selection: request.selection,
                        target: request.target,
                        property: if success { property } else { NONE },
                    },
                )?;
            }
            Event::PropertyNotify(event) if event.state == Property::DELETE => {
                let key = (event.window, event.atom);
                let Some(reader) = self.readers.get_mut(&key) else {
                    return Ok(());
                };
                let chunk = property_limit(conn).min(1024 * 1024);
                let end = (reader.offset + chunk).min(self.png.len());
                let bytes = &self.png[reader.offset..end];
                conn.change_property8(PropMode::REPLACE, key.0, key.1, self.mime, bytes)?;
                // A final empty property, after the last delete, terminates INCR.
                if bytes.is_empty() {
                    self.forget(conn, key);
                } else {
                    reader.offset = end;
                    reader.last = Instant::now();
                }
            }
            _ => (),
        }
        Ok(())
    }

    fn convert(
        &mut self,
        conn: &RustConnection,
        req: SelectionRequestEvent,
        property: Atom,
    ) -> Result<()> {
        let win = req.requestor;
        let target = req.target;
        let key = (win, property);
        ensure!(!self.readers.contains_key(&key), "property in use");
        if target == self.targets {
            conn.change_property32(
                PropMode::REPLACE,
                win,
                property,
                AtomEnum::ATOM,
                &[self.targets, self.mime, self.owner, self.desktop_owner],
            )?;
        } else if target == self.owner || target == self.desktop_owner {
            let marker = if target == self.owner { 1 } else { 3 };
            conn.change_property8(PropMode::REPLACE, win, property, target, &[marker])?;
        } else {
            ensure!(
                target == self.mime && self.readers.len() < MAX_READERS,
                "unsupported selection"
            );
            Self::watch(conn, win, EventMask::PROPERTY_CHANGE)?;
            conn.change_property32(
                PropMode::REPLACE,
                win,
                property,
                self.incr,
                &[self.png.len() as u32],
            )?;
            self.readers.insert(
                key,
                Reader {
                    offset: 0,
                    last: Instant::now(),
                },
            );
        }
        Ok(())
    }
}
