//! In-process desktop transport. Only mobile uses the generated Dart bridge.
use crate::client::{MediaData, MediaSender};
pub use crate::directlink::directory::Directory;
pub use crate::directlink::file_clipboard::{ClipboardState, FileClipboard};
pub use crate::directlink::gamepad;
use crate::flutter_ffi::EventToUI;
#[cfg(feature = "hwcodec")]
pub use scrap::hwcodec::gpu_surface;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Mutex, Weak};
use std::time::{Duration, Instant};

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

    pub(crate) fn frame(&self, frame: Decoded<'_>) {
        if let Some(output) = &self.video {
            output.publish(frame);
        }
    }
}

pub struct Decoded<'a> {
    pub(crate) display: usize,
    pub(crate) rgb: &'a mut scrap::ImageRgb,
    pub(crate) nv12: Option<&'a mut Vec<u8>>,
    #[cfg(feature = "hwcodec")]
    pub(crate) surface: Option<gpu_surface::Surface>,
    pub(crate) received: Instant,
    pub(crate) started: Instant,
}

#[derive(Default)]
pub struct Frame {
    pub display: usize,
    pub width: usize,
    pub height: usize,
    pub pixels: Vec<u8>,
    pub nv12: bool,
    #[cfg(feature = "hwcodec")]
    pub surface: Option<gpu_surface::Surface>,
    pub queued: Duration,
    pub decode: Duration,
    pub decoded_at: Option<Instant>,
}

impl Frame {
    #[cfg(feature = "hwcodec")]
    pub fn ensure_cpu_pixels(&mut self) -> bool {
        let Some(surface) = self.surface.take() else {
            return !self.pixels.is_empty();
        };
        gpu_surface::enable_interop(false);
        surface.download(&mut self.pixels)
    }

    pub fn convert_to_rgba(&self, output: &mut Vec<u8>) -> bool {
        self.nv12 && scrap::nv12::to_rgba(&self.pixels, self.width, self.height, output)
    }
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
    fn publish(&self, frame: Decoded<'_>) {
        let Decoded {
            display,
            rgb,
            nv12,
            #[cfg(feature = "hwcodec")]
            surface,
            received,
            started,
        } = frame;
        let (width, height) = (rgb.w, rgb.h);
        let Some(area) = width.checked_mul(height) else {
            return;
        };
        let planes = nv12.filter(|packed| !packed.is_empty());
        #[cfg(feature = "hwcodec")]
        let resident = surface.is_some();
        #[cfg(not(feature = "hwcodec"))]
        let resident = false;
        let packed = resident || planes.is_some();
        let expected = if packed {
            if width % 2 != 0 || height % 2 != 0 {
                return;
            }
            area.checked_add(area / 2)
        } else {
            area.checked_mul(4)
        };
        let pixels = planes.unwrap_or(&mut rgb.raw);
        if !resident && (pixels.is_empty() || expected != Some(pixels.len())) {
            return;
        }
        let decoded = Instant::now();
        let mut slot = self.slot.lock().unwrap();
        slot.frame.display = display;
        slot.frame.width = width;
        slot.frame.height = height;
        slot.frame.nv12 = packed;
        slot.frame.queued = started.saturating_duration_since(received);
        slot.frame.decode = decoded.saturating_duration_since(started);
        slot.frame.decoded_at = Some(decoded);
        #[cfg(feature = "hwcodec")]
        {
            slot.frame.surface = surface;
        }
        if resident {
            slot.frame.pixels.clear();
        } else {
            std::mem::swap(&mut slot.frame.pixels, pixels);
        }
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

// A clipboard read can span a tab switch, particularly for a large image.
// Pin the destination before reading. Ignore queued pre-activation events.
type Login = std::sync::RwLock<crate::client::LoginConfigHandler>;
struct ClipboardOwner {
    login: std::sync::Weak<Login>,
    initial_generation: usize,
}

static CLIPBOARD_OWNER: Mutex<ClipboardOwner> = Mutex::new(ClipboardOwner {
    login: std::sync::Weak::new(),
    initial_generation: 0,
});

pub fn set_clipboard_session(id: Option<uuid::Uuid>) {
    let session = id.and_then(|id| crate::flutter::sessions::get_session_by_session_id(&id));
    bind_clipboard(session.as_ref().filter(|s| s.is_default()).map(|s| &s.lc));
    crate::flutter::update_text_clipboard_required();
}

pub(crate) fn bind_clipboard(login: Option<&Arc<Login>>) {
    let mut owner = CLIPBOARD_OWNER.lock().unwrap();
    let next = login.map(Arc::downgrade).unwrap_or_default();
    if !owner.login.ptr_eq(&next) {
        CLIPBOARD_DELIVERY.fetch_add(1, std::sync::atomic::Ordering::AcqRel);
        owner.login = next;
        owner.initial_generation = crate::clipboard::clipboard_listener::current_generation();
    }
}

pub(crate) fn clipboard_active(login: &Arc<Login>) -> bool {
    CLIPBOARD_OWNER
        .lock()
        .unwrap()
        .login
        .ptr_eq(&Arc::downgrade(login))
}

pub(crate) fn clipboard_copy_target() -> Option<crate::flutter::FlutterSession> {
    use crate::flutter::{get_cur_session_id, sessions::get_session_by_session_id};
    let session = get_session_by_session_id(&get_cur_session_id())?;
    let owner = CLIPBOARD_OWNER.lock().unwrap();
    (owner.login.ptr_eq(&Arc::downgrade(&session.lc))
        && owner.initial_generation != crate::clipboard::clipboard_listener::current_generation())
    .then_some(session)
}

// Decoding can finish out of order. Only the latest incoming selection may
// replace the clipboard. Pin the source before the read leaves the IO loop.
static CLIPBOARD_DELIVERY: std::sync::atomic::AtomicUsize = std::sync::atomic::AtomicUsize::new(0);

pub(crate) fn clipboard_delivery(source: Option<&Arc<Login>>) -> impl Fn() -> bool + 'static {
    use crate::flutter::{get_cur_session_id, sessions::get_session_by_session_id};
    use std::sync::atomic::Ordering;
    let sequence = CLIPBOARD_DELIVERY
        .fetch_add(1, Ordering::AcqRel)
        .wrapping_add(1);
    let viewer = source.map(|login| {
        get_session_by_session_id(&get_cur_session_id())
            .filter(|s| Arc::ptr_eq(&s.lc, login))
            .map(|s| Arc::downgrade(&s))
            .unwrap_or_default()
    });
    move || {
        CLIPBOARD_DELIVERY.load(Ordering::Acquire) == sequence
            && viewer.as_ref().is_none_or(|session| {
                session
                    .upgrade()
                    .is_some_and(|s| s.is_text_clipboard_required())
            })
    }
}

pub(crate) fn receive_clipboard(items: Vec<base::message_proto::Clipboard>, login: &Arc<Login>) {
    use crate::clipboard::{update_clipboard_, ClipboardSide};
    let current = clipboard_delivery(Some(login));
    std::thread::spawn(move || update_clipboard_(items, ClipboardSide::Client, current));
}

/// An explicit click may send a selection made before the session started.
/// The connection loop reads it off-thread and checks permissions again.
pub fn send_clipboard(id: uuid::Uuid) -> bool {
    use crate::{client::Data, flutter::sessions::get_session_by_session_id};
    get_session_by_session_id(&id).is_some_and(|session| {
        session.is_text_clipboard_required()
            && session
                .sender
                .read()
                .unwrap()
                .as_ref()
                .is_some_and(|tx| tx.send(Data::DirectDeskClipboard).is_ok())
    })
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

// Older peers have "custom-fps" even when nobody picked a limit. In
// particular its default (30) cannot distinguish automatic from manual.
pub fn fps_preference(choice: &str, legacy: &str) -> Option<i32> {
    let value = if choice.is_empty() && legacy != "30" {
        legacy
    } else {
        choice
    };
    value.parse().ok().filter(|fps| (5..=120).contains(fps))
}

static FAST_DISPLAY: AtomicBool = AtomicBool::new(false);

pub fn configure_display(accelerated: bool, immediate: bool) {
    FAST_DISPLAY.store(accelerated && immediate, Ordering::Relaxed);
}

fn display_rate(fast: bool, pixels: i64) -> i32 {
    if fast && (1..=2560 * 1440).contains(&pixels) {
        120
    } else {
        60
    }
}

fn target_fps(preference: Option<i32>, quality: &str, direct: bool, public: bool) -> i32 {
    let automatic = if direct && matches!(quality, "" | "low" | "balanced" | "best") {
        60
    } else {
        30
    };
    let target = preference.unwrap_or(automatic);
    if public && !direct {
        target.min(30)
    } else {
        target
    }
}

impl crate::client::LoginConfigHandler {
    // Share the same ceiling at login, on a quality change and after a live
    // transport handoff. The decoder can still lower it without persisting it.
    pub(crate) fn native_fps(&self, quality: &str) -> i32 {
        let choice = self.get_option("directdesk-fps");
        let legacy = self.get_option("custom-fps");
        let explicit = fps_preference(&choice, &legacy);
        let mut fps = target_fps(
            explicit,
            quality,
            self.direct == Some(true),
            crate::using_public_server(),
        );
        if fps == 60 && explicit.is_none() {
            if let Some(display) = self
                .peer_info
                .as_ref()
                .and_then(|info| info.displays.get(info.current_display as usize))
            {
                let pixels = i64::from(display.width) * i64::from(display.height);
                fps = display_rate(FAST_DISPLAY.load(Ordering::Relaxed), pixels);
            }
        }
        *self.custom_fps.lock().unwrap() = Some(fps as usize);
        fps
    }
}

struct Decoder {
    // Only the owning display keeps the channel alive. Closing a tab still
    // disconnects an idle decoder immediately, even while other tabs run.
    wake: Weak<MediaSender>,
    thread: std::thread::JoinHandle<()>,
}

pub(crate) struct DecoderThreads {
    threads: Mutex<Vec<Decoder>>,
    stopping: AtomicBool,
}

pub(crate) static DECODERS: DecoderThreads = DecoderThreads::new();

impl DecoderThreads {
    const fn new() -> Self {
        Self {
            threads: Mutex::new(Vec::new()),
            stopping: AtomicBool::new(false),
        }
    }

    pub(crate) fn stopping(&self) -> bool {
        self.stopping.load(Ordering::Acquire)
    }

    pub(crate) fn spawn(&self, sender: &Arc<MediaSender>, decode: impl FnOnce() + Send + 'static) {
        // Registration and the final drain must agree on ownership even when
        // the first frame arrives during window teardown.
        let mut threads = self.threads.lock().unwrap();
        if self.stopping() {
            return;
        }
        for finished in threads.extract_if(.., |decoder| decoder.thread.is_finished()) {
            let _ = finished.thread.join();
        }
        threads.push(Decoder {
            wake: Arc::downgrade(sender),
            thread: std::thread::spawn(decode),
        });
    }

    fn shutdown(&self) {
        let decoders = {
            let mut threads = self.threads.lock().unwrap();
            self.stopping.store(true, Ordering::Release);
            std::mem::take(&mut *threads)
        };
        // Network shutdown can still be waiting for the peer. Wake every
        // receiver before joining any of them. The worker owns the codec and
        // must free its GPU context before the driver's process exit handlers.
        for decoder in &decoders {
            if let Some(sender) = decoder.wake.upgrade() {
                let _ = sender.send(MediaData::StopVideo);
            }
        }
        for decoder in decoders {
            let _ = decoder.thread.join();
        }
    }
}

#[cfg(target_os = "linux")]
pub fn virtual_seat_available() -> bool {
    use std::{io::ErrorKind, os::unix::net::UnixStream};
    let path = hbb_common::config::Config::ipc_path("");
    matches!(UnixStream::connect(path), Err(e) if matches!(e.kind(), ErrorKind::NotFound | ErrorKind::ConnectionRefused))
}

pub fn shutdown() {
    DECODERS.shutdown();
    crate::directlink::worker_shutdown();
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::sync::atomic::{AtomicUsize, Ordering};

    #[test]
    fn closing_one_display_releases_its_decoder_before_app_exit() {
        let workers = DecoderThreads::new();
        let (tx, rx) = std::sync::mpsc::channel();
        let tx = Arc::new(tx);
        let (done, finished) = std::sync::mpsc::channel();
        workers.spawn(&tx, move || {
            done.send(rx.recv().is_err()).unwrap();
        });
        drop(tx);
        assert!(finished.recv_timeout(Duration::from_secs(3)).unwrap());
        workers.shutdown();
    }

    #[test]
    fn shutdown_wakes_all_displays_joins_destructors_and_rejects_late_frames() {
        struct Codec(Arc<AtomicUsize>);
        impl Drop for Codec {
            fn drop(&mut self) {
                self.0.fetch_add(1, Ordering::Release);
            }
        }
        let workers = DecoderThreads::new();
        let released = Arc::new(AtomicUsize::new(0));
        let (woke, receipts) = std::sync::mpsc::channel();
        let mut senders = Vec::new();
        for _ in 0..3 {
            let (tx, rx) = std::sync::mpsc::channel();
            let tx = Arc::new(tx);
            let codec = Codec(released.clone());
            let woke = woke.clone();
            workers.spawn(&tx, move || {
                let _codec = codec;
                if let Ok(MediaData::StopVideo) = rx.recv_timeout(Duration::from_secs(3)) {
                    woke.send(()).unwrap();
                }
            });
            senders.push(tx);
        }
        workers.shutdown();
        assert!(workers.stopping());
        assert_eq!(receipts.try_iter().count(), senders.len());
        assert_eq!(released.load(Ordering::Acquire), senders.len());
        for tx in &senders {
            assert!(tx.send(MediaData::Reset).is_err());
        }
        let (tx, rx) = std::sync::mpsc::channel();
        let tx = Arc::new(tx);
        workers.spawn(&tx, move || drop(rx));
        assert!(workers.threads.lock().unwrap().is_empty());
        workers.shutdown();
    }

    #[test]
    fn adaptive_display_keeps_large_or_software_views_within_budget() {
        for pixels in [1920 * 1080, 2560 * 1440, 1440 * 2560] {
            assert_eq!(display_rate(true, pixels), 120);
            assert_eq!(display_rate(false, pixels), 60);
        }
        assert_eq!(display_rate(true, 3840 * 2160), 60);
        assert_eq!(display_rate(true, 0), 60);
    }

    #[test]
    fn automatic_fps_follows_transport_and_quality() {
        for quality in ["", "low", "balanced", "best"] {
            assert_eq!(target_fps(None, quality, false, false), 30);
            assert_eq!(target_fps(None, quality, true, true), 60);
        }
        assert_eq!(target_fps(None, "custom", true, false), 30);
    }

    #[test]
    fn explicit_choice_survives_handoffs_and_old_defaults_stay_automatic() {
        assert_eq!(fps_preference("", "30"), None);
        assert_eq!(fps_preference("", "15"), Some(15));
        assert_eq!(fps_preference("auto", "60"), None);
        assert_eq!(fps_preference("121", "60"), None);
        assert_eq!(fps_preference("999", "60"), None);
        for limit in [15, 30, 60, 90, 120] {
            let saved = fps_preference(&limit.to_string(), "30");
            for direct in [false, true, false] {
                assert_eq!(target_fps(saved, "best", direct, false), limit);
            }
        }
        assert_eq!(target_fps(Some(60), "best", false, true), 30);
        assert_eq!(target_fps(Some(60), "best", true, true), 60);
    }

    #[test]
    fn native_planes_keep_color_and_can_fall_back_on_the_same_frame() {
        let output = VideoOutput::new(|| {});
        let mut rgb = scrap::ImageRgb::new(scrap::ImageFormat::ABGR, 1);
        rgb.w = 2;
        rgb.h = 2;
        let mut frame = Frame::default();
        let mut packed = vec![81, 81, 81, 81, 90, 240];
        let now = Instant::now();
        output.publish(Decoded {
            display: 0,
            rgb: &mut rgb,
            nv12: Some(&mut packed),
            #[cfg(feature = "hwcodec")]
            surface: None,
            received: now,
            started: now,
        });
        assert!(packed.is_empty());
        assert!(output.read_latest(&mut frame));
        assert!(frame.nv12);
        let mut pixels = Vec::new();
        assert!(frame.convert_to_rgba(&mut pixels));
        assert!(pixels[0] >= 250 && pixels[1] < 3 && pixels[2] < 3);
        packed.resize(5, 0);
        output.publish(Decoded {
            display: 0,
            rgb: &mut rgb,
            nv12: Some(&mut packed),
            #[cfg(feature = "hwcodec")]
            surface: None,
            received: now,
            started: now,
        });
        assert!(!output.read_latest(&mut frame));
    }

    #[test]
    fn slow_view_keeps_only_the_latest_frame_and_reuses_buffers() {
        let paints = Arc::new(AtomicUsize::new(0));
        let counter = paints.clone();
        let output = VideoOutput::new(move || {
            counter.fetch_add(1, Ordering::Relaxed);
        });
        let mut frame = Frame::default();
        let mut pixels = vec![10; 4];
        let publish = |display, w, h, data: &mut Vec<u8>| {
            let mut rgb = scrap::ImageRgb::new(scrap::ImageFormat::ABGR, 1);
            rgb.w = w;
            rgb.h = h;
            std::mem::swap(&mut rgb.raw, data);
            let started = Instant::now();
            output.publish(Decoded {
                display,
                rgb: &mut rgb,
                nv12: None,
                #[cfg(feature = "hwcodec")]
                surface: None,
                received: started - Duration::from_millis(3),
                started,
            });
            std::mem::swap(&mut rgb.raw, data);
        };
        publish(0, 1, 1, &mut pixels);
        assert!(pixels.is_empty());
        pixels.resize(8, 20);
        publish(1, 1, 2, &mut pixels);
        assert_eq!(pixels, [10; 4]);
        assert_eq!(paints.load(Ordering::Relaxed), 1);
        assert!(output.read_latest(&mut frame));
        assert_eq!(frame.display, 1);
        assert_eq!(frame.queued, Duration::from_millis(3));
        assert!(!frame.nv12);
        assert_eq!(frame.pixels, [20; 8]);
        assert!(!output.read_latest(&mut frame));
        publish(0, usize::MAX, 2, &mut pixels);
        assert!(!output.read_latest(&mut frame));
        publish(0, 1, 1, &mut pixels);
        assert_eq!(paints.load(Ordering::Relaxed), 2);
        assert!(output.read_latest(&mut frame));
        assert_eq!(frame.pixels, [10; 4]);
    }
}
