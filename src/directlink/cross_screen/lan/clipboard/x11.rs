//! Some X11 owners answer requests for *every* MIME type with whatever
//! was copied. Ask for TARGETS before reading, including private markers.
use super::{
    incr::{property_limit, LargePng},
    worker::{DESKTOP_OWNER, OWNER},
};
use arboard::{ClipboardData, ImageData};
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
use zeroize::Zeroizing;

// A persistent subscription avoids the re-registration gap in the general
// clipboard listener. Do not sample the owner that predates our subscription.
pub(super) struct Changes {
    conn: screen_x11::rust_connection::RustConnection,
    generation: usize,
    window: u32,
    clipboard: u32,
    image: Option<LargePng>,
}

impl Changes {
    pub(super) fn new() -> Result<Self> {
        use screen_x11::protocol::xfixes::{ConnectionExt, SelectionEventMask};
        let (conn, screen) = screen_x11::connect(None)?;
        let root = conn.setup().roots[screen].root;
        let clipboard = conn.intern_atom(false, b"CLIPBOARD")?.reply()?.atom;
        let window = selection_window(&conn, root)?;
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
            window,
            clipboard,
            image: None,
        })
    }

    pub(super) fn generation(&mut self) -> Result<usize> {
        while let Some(event) = self.conn.poll_for_event()? {
            match event {
                Event::XfixesSelectionNotify(change) => {
                    if change.owner != self.window {
                        self.generation = self.generation.wrapping_add(1);
                    }
                }
                Event::SelectionClear(_) => self.close_image(),
                Event::SelectionRequest(req)
                    if req.owner != self.window || req.selection != self.clipboard => {}
                other => {
                    if let Some(image) = &mut self.image {
                        image.handle(&self.conn, other)?;
                    }
                }
            }
        }
        if let Some(image) = &mut self.image {
            image.expire(&self.conn);
        }
        self.conn.flush()?;
        Ok(self.generation)
    }

    pub(super) fn busy(&self) -> bool {
        self.image.as_ref().is_some_and(LargePng::busy)
    }

    fn close_image(&mut self) {
        if let Some(image) = self.image.take() {
            image.close(&self.conn);
        }
    }

    // arboard sends PNG in a single ChangeProperty. Encode once and switch to
    // INCR only when the PNG does not fit in this server's maximum request.
    pub(super) fn prepare(
        &mut self,
        data: ClipboardData,
        current: impl Fn() -> bool,
    ) -> Result<Option<ClipboardData>> {
        use image::{codecs::png::PngEncoder, ColorType, ImageEncoder};
        let generation = self.generation;
        let mut png = match data {
            ClipboardData::Image(ImageData::Png(bytes)) => Zeroizing::new(bytes.into_owned()),
            ClipboardData::Image(ImageData::Rgba(image)) => {
                let mut png = Zeroizing::new(Vec::new());
                PngEncoder::new(&mut *png).write_image(
                    &image.bytes,
                    image.width as u32,
                    image.height as u32,
                    ColorType::Rgba8,
                )?;
                png
            }
            _ => return Ok(Some(data)),
        };
        ensure!(self.generation()? == generation && current(), "superseded");
        if png.len() <= property_limit(&self.conn) {
            return Ok(Some(ClipboardData::Image(ImageData::png(
                std::mem::take(&mut *png).into(),
            ))));
        }
        let image = LargePng::new(&self.conn, png)?;
        self.conn
            .set_selection_owner(self.window, self.clipboard, CURRENT_TIME)?
            .check()?;
        ensure!(
            self.conn
                .get_selection_owner(self.clipboard)?
                .reply()?
                .owner
                == self.window,
            "selection changed"
        );
        self.close_image();
        self.image = Some(image);
        Ok(None)
    }

    /// A remote clipboard update already runs on a worker. When the server
    /// requires INCR, keep that worker alive until a new copy takes ownership.
    #[cfg(feature = "native")]
    pub(super) fn serve(mut self) -> Result<()> {
        while self.image.is_some() {
            self.generation()?;
            thread::sleep(Duration::from_millis(if self.busy() { 1 } else { 16 }));
        }
        Ok(())
    }
}

impl Drop for Changes {
    fn drop(&mut self) {
        self.close_image();
        let _ = self.conn.flush();
    }
}

pub(super) enum Target {
    Own,
    Private,
    Files,
    Png,
    Text,
}

fn selection_window(conn: &screen_x11::rust_connection::RustConnection, root: u32) -> Result<u32> {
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
    Ok(window)
}

pub(super) fn target() -> Result<Target> {
    let (conn, screen) = screen_x11::connect(None)?;
    let window = selection_window(&conn, conn.setup().roots[screen].root)?;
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
