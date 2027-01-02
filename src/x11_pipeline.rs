//! One outstanding X11 capture, scheduled just before the next hardware frame.
//! XCB state stays on the thread that opens it. The session thread retains
//! the original capturer for screenshots, access checks and fallback.
use super::{CapturerInfo, EncoderCfg, INVALID_PRIVACY_MODE_CONN_ID};
use scrap::{
    nv12::x11::Damage, Capturer, Display, EncodeYuvFormat, Frame, Pixfmt, TraitCapturer,
    TraitPixelBuffer,
};
use std::{
    io,
    sync::mpsc::{sync_channel, Receiver, SyncSender},
    thread,
    time::{Duration, Instant},
};

enum Request {
    Frame { at: Instant, buffer: Vec<u8> },
    Wait(Instant),
    Stop,
}

enum Reply {
    Frame {
        data: Vec<u8>,
        started: Instant,
        stages: (Duration, Duration),
    },
    Idle(Vec<u8>),
    Wake(bool),
}

pub(super) struct Pipeline {
    requests: SyncSender<Request>,
    replies: Receiver<Reply>,
    worker: Option<thread::JoinHandle<()>>,
    spare: Vec<u8>,
    pending: bool,
    lead: Duration,
    pub stages: (Duration, Duration),
}

impl Pipeline {
    pub fn open(
        info: &CapturerInfo,
        encoder: &EncoderCfg,
        format: EncodeYuvFormat,
    ) -> Option<Self> {
        let EncoderCfg::HWRAM(hw) = encoder else {
            return None;
        };
        // At 120 Hz a 1440p grab + conversion + NVENC can exceed 8.33 ms
        // even when each stage fits comfortably on its own.
        let overlap =
            info.width >= 1920 && (hw.name.ends_with("_vaapi") || hw.name.ends_with("_nvenc"));
        if !overlap
            || format.pixfmt != Pixfmt::NV12
            || info.privacy_mode_id != INVALID_PRIVACY_MODE_CONN_ID
            || !super::is_x11()
        {
            return None;
        }
        let nvidia = hw.name.ends_with("_nvenc");
        let (index, count) = (info.current, info.ndisplay);
        let expected = (info.origin, info.width, info.height);
        let (requests, jobs) = sync_channel(1);
        let (out, replies) = sync_channel(1);
        let worker = thread::Builder::new()
            .name("x11-video".into())
            .spawn(move || {
                #[cfg(target_os = "linux")]
                let _locality = nvidia.then(scrap::video_locality::near_nvidia);
                let Ok(displays) = Display::all() else { return };
                if displays.len() != count {
                    return;
                }
                let Some(display @ Display::X11(_)) = displays.into_iter().nth(index) else {
                    return;
                };
                if (display.origin(), display.width(), display.height()) != expected {
                    return;
                }
                let Ok(Capturer::X11(mut capture)) = Capturer::new(display) else {
                    return;
                };
                let mut scratch = Vec::new();
                let mut previous = None;
                while let Ok(job) = jobs.recv() {
                    let result = match job {
                        Request::Stop => return,
                        Request::Wait(until) => Reply::Wake(
                            capture
                                .wait_for_damage(until.saturating_duration_since(Instant::now())),
                        ),
                        Request::Frame { at, mut buffer } => {
                            thread::sleep(at.saturating_duration_since(Instant::now()));
                            let started = Instant::now();
                            // The worker schedules the next grab. Suppress the
                            // capturer's own speculative 4K request.
                            match capture.frame_with_region(Duration::from_millis(30)) {
                                Ok((frame, rect)) if frame.valid() => {
                                    let read = started.elapsed();
                                    let current = Damage::local(expected.0, rect, &format);
                                    let partial = match (&frame, current.zip(previous)) {
                                        (Frame::PixelBuffer(pixels), Some((new, old)))
                                            if pixels.pixfmt() == Pixfmt::BGRA
                                                && pixels.width() == format.w
                                                && pixels.height() == format.h =>
                                        {
                                            new.union(old).update(
                                                pixels.data(),
                                                &format,
                                                &mut buffer,
                                            )
                                        }
                                        _ => false,
                                    };
                                    if !partial
                                        && frame
                                            .to(format.clone(), &mut buffer, &mut scratch)
                                            .is_err()
                                    {
                                        return;
                                    }
                                    previous = current;
                                    Reply::Frame {
                                        data: buffer,
                                        started,
                                        stages: (read, started.elapsed() - read),
                                    }
                                }
                                Err(err) if err.kind() == io::ErrorKind::WouldBlock => {
                                    Reply::Idle(buffer)
                                }
                                _ => return,
                            }
                        }
                    };
                    if out.send(result).is_err() {
                        return;
                    }
                }
            })
            .ok()?;
        Some(Self {
            requests,
            replies,
            worker: Some(worker),
            spare: Vec::new(),
            pending: false,
            stages: Default::default(),
            lead: Duration::from_millis(if info.width >= 2560 { 6 } else { 4 }),
        })
    }

    fn request(&mut self, at: Instant) {
        if !self.pending {
            let frame = Request::Frame {
                at,
                buffer: std::mem::take(&mut self.spare),
            };
            self.pending = self.requests.try_send(frame).is_ok();
        }
    }

    pub fn overlap(&mut self, deadline: Instant, interval: Duration) {
        // One job only. Leave room for jitter without capturing a whole
        // frame early on a fast desktop or building a queue on a slow one.
        if interval <= Duration::from_millis(34) {
            self.request(deadline + interval.saturating_sub(self.lead));
        }
    }

    pub fn wait(&mut self, until: Instant) -> bool {
        !self.pending
            && self.requests.try_send(Request::Wait(until)).is_ok()
            && matches!(self.replies.recv(), Ok(Reply::Wake(true)))
    }

    fn receive(&mut self) -> Option<Reply> {
        self.request(Instant::now());
        if !std::mem::take(&mut self.pending) {
            return None;
        }
        self.replies.recv().ok()
    }

    pub fn take(&mut self, yuv: &mut Vec<u8>) -> Option<io::Result<()>> {
        let reply = match self.receive()? {
            Reply::Frame {
                data,
                started,
                stages,
            } if started.elapsed() > Duration::from_millis(40) => {
                // An ACK stall can leave a speculative grab out of date.
                // Refresh once, reusing that buffer to keep the final image
                // when the screen went idle during the stall.
                self.spare = data;
                match self.receive()? {
                    Reply::Idle(data) => Reply::Frame {
                        data,
                        started: Instant::now(),
                        stages,
                    },
                    next => next,
                }
            }
            reply => reply,
        };
        match reply {
            Reply::Frame {
                data,
                started,
                stages,
            } if started.elapsed() <= Duration::from_millis(40) => {
                self.stages = stages;
                let cost = stages.0 + stages.1;
                // Smooth variations in X11 capture time. Bound the lookahead
                // even if the compositor stalled for an entire frame.
                self.lead = ((self.lead * 3 + cost + Duration::from_millis(1)) / 4)
                    .clamp(Duration::from_millis(2), Duration::from_millis(16));
                self.spare = std::mem::replace(yuv, data);
                Some(Ok(()))
            }
            Reply::Idle(buffer) => {
                self.spare = buffer;
                Some(Err(io::ErrorKind::WouldBlock.into()))
            }
            _ => None,
        }
    }
}

impl Drop for Pipeline {
    fn drop(&mut self) {
        // At most one request and one corresponding buffered reply exist.
        let _ = self.requests.send(Request::Stop);
        if let Some(worker) = self.worker.take() {
            let _ = worker.join();
        }
    }
}
