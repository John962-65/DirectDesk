//! Only bounded UTF-8 and compressed RGBA cross the wire. File references
//! are handled by the existing approval and streaming protocol.
use super::{super::wire::Frame, Message};
use hbb_common::base64::{engine::general_purpose::STANDARD, Engine};
use serde::{Deserialize, Serialize};
use std::time::{Duration, Instant};
use uuid::Uuid;
use zeroize::Zeroizing;

const MAX_TEXT: usize = 1024 * 1024;
const MAX_IMAGE: usize = 64 * 1024 * 1024;
const CHUNK: usize = 12 * 1024;
const WINDOW: usize = 4 * CHUNK;
const STALE: Duration = Duration::from_secs(30);

#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub enum Format {
    Text,
    Image { width: u32, height: u32 },
}

impl Format {
    pub(super) fn pixels(self) -> Option<usize> {
        let Self::Image { width, height } = self else {
            return None;
        };
        if !(1..=8192).contains(&width) || !(1..=8192).contains(&height) {
            return None;
        }
        let bytes = width as usize * height as usize * 4;
        (bytes <= MAX_IMAGE).then_some(bytes)
    }

    fn accepts(self, size: usize) -> bool {
        match self {
            Self::Text => (1..=MAX_TEXT).contains(&size),
            Self::Image { .. } => self
                .pixels()
                .is_some_and(|n| (1..=zstd::zstd_safe::compress_bound(n)).contains(&size)),
        }
    }
}

pub(super) struct Content {
    pub format: Format,
    pub bytes: Zeroizing<Vec<u8>>,
}

impl Content {
    pub fn new(format: Format, bytes: Vec<u8>) -> Option<Self> {
        let bytes = Zeroizing::new(bytes);
        format
            .accepts(bytes.len())
            .then_some(Self { format, bytes })
    }
}

struct Sending {
    id: Uuid,
    content: Content,
    sent: usize,
    acknowledged: usize,
    last: Instant,
}

impl Sending {
    fn ready(&self) -> bool {
        self.sent < self.content.bytes.len() && self.sent - self.acknowledged < WINDOW
    }
}

struct Receiving {
    id: Uuid,
    content: Content,
    size: usize,
    last: Instant,
}

#[derive(Default)]
pub(super) struct Transport {
    sending: Option<Sending>,
    receiving: Option<Receiving>,
    ack: Option<Message>,
}

impl Transport {
    pub fn send(&mut self, content: Content) {
        // A fresh local copy supersedes a partially received selection.
        self.receiving = None;
        self.ack = None;
        self.sending = Some(Sending {
            id: Uuid::new_v4(),
            content,
            sent: 0,
            acknowledged: 0,
            last: Instant::now(),
        });
    }

    pub fn maintain(&mut self) {
        if self
            .sending
            .as_ref()
            .is_some_and(|s| s.last.elapsed() >= STALE)
        {
            self.sending = None;
        }
        if self
            .receiving
            .as_ref()
            .is_some_and(|r| r.last.elapsed() >= STALE)
        {
            self.receiving = None;
            self.ack = None;
        }
    }

    pub fn pending(&self) -> bool {
        self.ack.is_some() || self.sending.as_ref().is_some_and(Sending::ready)
    }

    pub fn outbound(&mut self) -> Option<Frame> {
        if let Some(message) = self.ack.take() {
            return Some(Frame::Clipboard(message));
        }
        let s = self.sending.as_mut().filter(|s| s.ready())?;
        let offset = s.sent;
        let size = s.content.bytes.len();
        s.sent = (offset + CHUNK).min(size).min(s.acknowledged + WINDOW);
        Some(Frame::Clipboard(Message::Chunk {
            id: s.id,
            format: s.content.format,
            size,
            offset,
            data: STANDARD.encode(&s.content.bytes[offset..s.sent]),
        }))
    }

    // Superseded chunks and late acknowledgements never affect the mouse lease.
    pub fn inbound(&mut self, message: Message) -> Option<Content> {
        match message {
            Message::Ack { id, received } => {
                let s = self.sending.as_mut().filter(|s| s.id == id)?;
                if received > s.acknowledged && received <= s.sent {
                    s.acknowledged = received;
                    s.last = Instant::now();
                    if received == s.content.bytes.len() {
                        self.sending = None;
                    }
                }
                None
            }
            Message::Chunk {
                id,
                format,
                size,
                offset,
                data,
            } => {
                if id.is_nil()
                    || !format.accepts(size)
                    || data.is_empty()
                    || data.len() > CHUNK * 4 / 3
                {
                    return None;
                }
                let bytes = Zeroizing::new(STANDARD.decode(data).ok()?);
                if bytes.len() > CHUNK || offset.checked_add(bytes.len())? > size {
                    return None;
                }
                if offset == 0 {
                    self.receiving = Some(Receiving {
                        id,
                        size,
                        content: Content {
                            format,
                            bytes: Zeroizing::default(),
                        },
                        last: Instant::now(),
                    });
                }
                let r = self.receiving.as_mut()?;
                if r.id != id
                    || r.content.format != format
                    || r.size != size
                    || r.content.bytes.len() != offset
                {
                    return None;
                }
                r.content.bytes.extend_from_slice(&bytes);
                r.last = Instant::now();
                let received = r.content.bytes.len();
                self.ack = Some(Message::Ack { id, received });
                if received == size {
                    return self.receiving.take().map(|r| r.content);
                }
                None
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn large_selections_cross_multiple_windows_with_bounded_backpressure() {
        let bytes = vec![0x61; MAX_TEXT];
        let mut a = Transport::default();
        let mut b = Transport::default();
        a.send(Content::new(Format::Text, bytes.clone()).unwrap());
        let mut windows = 0;
        loop {
            let mut count = 0;
            while let Some(Frame::Clipboard(packet)) = a.outbound() {
                count += 1;
                assert!(count <= WINDOW / CHUNK);
                if let Some(result) = b.inbound(packet) {
                    assert!(windows > 1);
                    assert_eq!(result.bytes.as_slice(), bytes);
                    let Some(Frame::Clipboard(ack)) = b.outbound() else {
                        panic!()
                    };
                    a.inbound(ack);
                    assert!(a.sending.is_none());
                    return;
                }
            }
            assert!(count > 0);
            windows += 1;
            let Some(Frame::Clipboard(ack)) = b.outbound() else {
                panic!()
            };
            a.inbound(ack);
        }
    }

    #[test]
    fn malformed_or_stale_parts_and_oversized_images_are_ignored() {
        let id = Uuid::new_v4();
        let mut rx = Transport::default();
        let part = |size, offset, data: &str| Message::Chunk {
            id,
            size,
            offset,
            format: Format::Text,
            data: data.into(),
        };
        for invalid in [
            part(0, 0, "YQ=="),
            part(MAX_TEXT + 1, 0, "YQ=="),
            part(2, usize::MAX, "YQ=="),
            part(2, 1, "YQ=="),
            part(2, 0, "???"),
        ] {
            assert!(rx.inbound(invalid).is_none());
            assert!(!rx.pending());
        }
        assert!(rx.inbound(part(2, 0, "YQ==")).is_none());
        rx.receiving.as_mut().unwrap().last -= STALE;
        rx.maintain();
        assert!(rx.inbound(part(2, 1, "Yg==")).is_none());
        assert!(!rx.pending());
        for (width, height) in [(0, 1), (1, u32::MAX), (8192, 8192)] {
            assert!(Format::Image { width, height }.pixels().is_none());
        }
    }
}
