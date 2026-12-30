//! In-process desktop transport. Only mobile uses the generated Dart bridge.
use crate::flutter_ffi::EventToUI;
use std::sync::{Arc, Mutex};

pub struct SyncReturn<T>(pub T);

pub struct StreamSink<T> {
    notify: Arc<dyn Fn(T) -> bool + Send + Sync>,
    video: Option<VideoOutput>,
}

impl<T> StreamSink<T> {
    pub fn new(notify: impl Fn(T) -> bool + Send + Sync + 'static) -> Self {
        Self {
            notify: Arc::new(notify),
            video: None,
        }
    }

    pub(crate) fn close(self) {
        drop(self);
    }

    pub fn add(&self, event: T) -> bool {
        (self.notify)(event)
    }
}

impl StreamSink<EventToUI> {
    pub fn with_video(mut self, output: VideoOutput) -> Self {
        self.video = Some(output);
        self
    }

    pub(crate) fn frame(&self, display: usize, frame: &mut scrap::ImageRgb) {
        if let Some(output) = &self.video {
            output.publish(display, frame.w, frame.h, &mut frame.raw);
        }
    }
}

#[derive(Default)]
pub struct Frame {
    pub display: usize,
    pub width: usize,
    pub height: usize,
    pub rgba: Vec<u8>,
}

#[derive(Default)]
struct Slot {
    frame: Frame,
    ready: bool,
}

#[derive(Clone)]
pub struct VideoOutput {
    slot: Arc<Mutex<Slot>>,
    repaint: Arc<dyn Fn() + Send + Sync>,
}

impl VideoOutput {
    pub fn new(repaint: impl Fn() + Send + Sync + 'static) -> Self {
        Self {
            slot: Arc::default(),
            repaint: Arc::new(repaint),
        }
    }

    // Swap the newest frame directly into the slot. The decoder reuses the
    // retired buffer even when the window is hidden or the UI falls behind.
    fn publish(&self, display: usize, width: usize, height: usize, pixels: &mut Vec<u8>) {
        if pixels.is_empty()
            || width.checked_mul(height).and_then(|n| n.checked_mul(4)) != Some(pixels.len())
        {
            return;
        }
        let mut slot = self.slot.lock().unwrap();
        slot.frame.display = display;
        slot.frame.width = width;
        slot.frame.height = height;
        std::mem::swap(&mut slot.frame.rgba, pixels);
        let notify = !std::mem::replace(&mut slot.ready, true);
        drop(slot);
        if notify {
            (self.repaint)();
        }
    }

    pub fn read_latest(&self, previous: &mut Frame) -> bool {
        let mut slot = self.slot.lock().unwrap();
        if !std::mem::take(&mut slot.ready) {
            return false;
        }
        std::mem::swap(previous, &mut slot.frame);
        true
    }
}

pub fn drop_position(width: i32, height: i32) -> Option<(i32, i32)> {
    crate::directlink::cross_screen::drop_position(width, height)
}

#[cfg(target_os = "linux")]
pub fn refresh_drag_target() {
    use screen_x11::{protocol::xproto::ConnectionExt, NONE};
    // A stationary Xdnd source only notices the new target on pointer motion.
    // Use a relative zero-distance motion so the physical pointer stays put.
    if let Ok((connection, _)) = screen_x11::connect(None) {
        if let Ok(cookie) = connection.warp_pointer(NONE, NONE, 0, 0, 0, 0, 0, 0) {
            // Wait for server acknowledgement before closing the short-lived
            // connection. A flush alone can race with closing the socket.
            let _ = cookie.check();
        }
    }
}

/// Send the user's route choice to the same desktop that displayed the notice.
pub fn restore_automatic_route(id: uuid::Uuid) -> bool {
    use crate::{client::Data, flutter::sessions::get_session_by_session_id};
    let Some(session) = get_session_by_session_id(&id) else {
        return false;
    };
    let sender = session.sender.read().unwrap();
    sender
        .as_ref()
        .is_some_and(|tx| tx.send(Data::DirectDeskAutomaticRoute).is_ok())
}

pub fn shutdown() {
    crate::directlink::worker_shutdown();
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::sync::atomic::{AtomicUsize, Ordering};

    #[test]
    fn slow_view_keeps_only_the_latest_frame_and_reuses_buffers() {
        let paints = Arc::new(AtomicUsize::new(0));
        let counter = paints.clone();
        let output = VideoOutput::new(move || {
            counter.fetch_add(1, Ordering::Relaxed);
        });
        let mut frame = Frame::default();
        let mut pixels = vec![10; 4];
        output.publish(0, 1, 1, &mut pixels);
        assert!(pixels.is_empty());
        pixels.resize(8, 20);
        output.publish(1, 1, 2, &mut pixels);
        assert_eq!(pixels, [10; 4]);
        assert_eq!(paints.load(Ordering::Relaxed), 1);
        assert!(output.read_latest(&mut frame));
        assert_eq!(frame.display, 1);
        assert_eq!(frame.rgba, [20; 8]);
        assert!(!output.read_latest(&mut frame));
        output.publish(0, usize::MAX, 2, &mut pixels);
        assert!(!output.read_latest(&mut frame));
        output.publish(0, 1, 1, &mut pixels);
        assert_eq!(paints.load(Ordering::Relaxed), 2);
        assert!(output.read_latest(&mut frame));
        assert_eq!(frame.rgba, [10; 4]);
    }
}
