//! Limit large X11 grabs to regions damaged since the last read. The
//! private connection owns both X resources, including on early return.
use crate::x11::Rect;
use std::time::{Duration, Instant};
use x11rb::{
    connection::Connection,
    protocol::{damage, xfixes, xproto::Rectangle},
    rust_connection::RustConnection,
};

pub(super) struct Changes {
    conn: RustConnection,
    damage: damage::Damage,
    region: xfixes::Region,
    last_full: Instant,
}

impl Changes {
    pub(super) fn new(root: u32) -> Option<Self> {
        let (conn, _) = x11rb::connect(None).ok()?;
        if !conn.setup().roots.iter().any(|screen| screen.root == root) {
            return None;
        }
        let fixes = xfixes::query_version(&conn, 5, 0).ok()?.reply().ok()?;
        if fixes.major_version < 2 {
            return None;
        }
        damage::query_version(&conn, 1, 1).ok()?.reply().ok()?;
        let region = conn.generate_id().ok()?;
        xfixes::create_region(&conn, region, &[])
            .ok()?
            .check()
            .ok()?;
        let damage = conn.generate_id().ok()?;
        damage::create(&conn, damage, root, damage::ReportLevel::NON_EMPTY)
            .ok()?
            .check()
            .ok()?;
        Some(Self {
            conn,
            damage,
            region,
            last_full: Instant::now(),
        })
    }

    // Only the capture thread reads this connection. A queued event can
    // already be in x11rb even if the socket itself is no longer readable.
    pub(super) fn wait(&self, timeout: Duration) -> bool {
        match self.conn.poll_for_event() {
            Ok(Some(_)) => true,
            Ok(None) => readable(self.conn.stream(), timeout),
            Err(_) => false,
        }
    }

    pub(super) fn next(&mut self, full: Rect) -> Result<Option<Rect>, x11rb::errors::ReplyError> {
        while self.conn.poll_for_event()?.is_some() {}
        // Subtract before capture. Writes racing with the read are also
        // included in the next grab, so no update can fall between frames.
        let subtract = damage::subtract(&self.conn, self.damage, x11rb::NONE, self.region)?;
        let update = xfixes::fetch_region(&self.conn, self.region)?.reply()?;
        subtract.check()?;
        let rect = clip(full, update.extents);
        // Periodic full reads also pick up unreported drawing on older servers.
        if self.last_full.elapsed() >= Duration::from_millis(250)
            || rect.is_some_and(|r| area(r) >= area(full) / 2)
        {
            self.last_full = Instant::now();
            return Ok(Some(full));
        }
        Ok(rect)
    }
}

fn readable(socket: &impl std::os::fd::AsRawFd, timeout: Duration) -> bool {
    use crate::libc;
    let mut fd = libc::pollfd {
        fd: socket.as_raw_fd(),
        events: libc::POLLIN,
        revents: 0,
    };
    let millis = timeout.as_nanos().div_ceil(1_000_000).min(i32::MAX as u128);
    // SAFETY: fd is a single valid pollfd, and socket stays borrowed for the call.
    let ready = unsafe { libc::poll(&mut fd, 1, millis as i32) };
    ready == 1 && fd.revents & libc::POLLIN != 0
}

fn area(r: Rect) -> u32 {
    u32::from(r.w) * u32::from(r.h)
}

fn clip(full: Rect, dirty: Rectangle) -> Option<Rect> {
    let x = dirty.x.max(full.x);
    let y = dirty.y.max(full.y);
    let right =
        (i32::from(dirty.x) + i32::from(dirty.width)).min(i32::from(full.x) + i32::from(full.w));
    let bottom =
        (i32::from(dirty.y) + i32::from(dirty.height)).min(i32::from(full.y) + i32::from(full.h));
    let w = right - i32::from(x);
    let h = bottom - i32::from(y);
    (w > 0 && h > 0).then_some(Rect {
        x,
        y,
        w: w as u16,
        h: h as u16,
    })
}

// Partial grabs are enabled only for 32-bit pixels. Both the server's
// response size and the monitor bounds are checked before the copy.
pub(super) fn merge(full: Rect, part: Rect, image: &mut [u8], patch: &[u8]) -> bool {
    let x = (i32::from(part.x) - i32::from(full.x)) as usize * 4;
    let y = (i32::from(part.y) - i32::from(full.y)) as usize;
    let pitch = usize::from(full.w) * 4;
    let width = usize::from(part.w) * 4;
    let mut changed = false;
    for (row, src) in image
        .chunks_exact_mut(pitch)
        .skip(y)
        .zip(patch.chunks_exact(width))
    {
        let dst = &mut row[x..x + width];
        if changed || dst != src {
            changed = true;
            dst.copy_from_slice(src);
        }
    }
    changed
}

#[cfg(test)]
mod tests {
    use super::*;

    const SCREEN: Rect = Rect {
        x: -2,
        y: 10,
        w: 4,
        h: 3,
    };

    #[test]
    fn idle_capture_wakes_on_damage_without_consuming_the_event() {
        use std::{io::Write, os::unix::net::UnixStream};
        let (reader, mut writer) = UnixStream::pair().unwrap();
        assert!(!readable(&reader, Duration::ZERO));
        writer.write_all(b"change").unwrap();
        assert!(readable(&reader, Duration::from_millis(20)));
        assert!(readable(&reader, Duration::ZERO));
    }

    #[test]
    fn clips_damage_to_a_single_offset_monitor() {
        let rect = Rectangle {
            x: -5,
            y: 11,
            width: 5,
            height: 40,
        };
        assert_eq!(
            clip(SCREEN, rect),
            Some(Rect {
                x: -2,
                y: 11,
                w: 2,
                h: 2
            })
        );
        assert_eq!(clip(SCREEN, Rectangle { x: 2, ..rect }), None);
        assert_eq!(clip(SCREEN, Rectangle { height: 0, ..rect }), None);
        assert_eq!(
            clip(
                SCREEN,
                Rectangle {
                    x: 32760,
                    width: 60000,
                    ..rect
                }
            ),
            None
        );
    }

    #[test]
    fn partial_frame_preserves_adjacent_pixels_and_suppresses_duplicates() {
        let part = Rect {
            x: 0,
            y: 11,
            w: 2,
            h: 2,
        };
        let mut screen = [0; 48];
        let patch = [91; 16];
        assert!(merge(SCREEN, part, &mut screen, &patch));
        assert!(!merge(SCREEN, part, &mut screen, &patch));
        for (i, pixel) in screen.iter().enumerate() {
            let expected = if (24..32).contains(&i) || i >= 40 {
                91
            } else {
                0
            };
            assert_eq!(*pixel, expected);
        }
    }
}
