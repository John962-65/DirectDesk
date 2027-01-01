use super::Report;
use std::{
    io,
    sync::{
        atomic::{AtomicBool, Ordering},
        mpsc, Arc,
    },
    thread,
    time::{Duration, Instant},
};
use vigem_client::{Client, TargetId, XButtons, XGamepad, Xbox360Wired};

pub(super) fn available() -> bool {
    Client::connect().is_ok()
}

fn gamepad(report: Report) -> XGamepad {
    let [lx, ly, rx, ry] = report.sticks;
    XGamepad {
        buttons: XButtons(report.xinput_buttons()),
        left_trigger: report.triggers[0],
        right_trigger: report.triggers[1],
        thumb_lx: lx,
        thumb_ly: ly.saturating_neg(),
        thumb_rx: rx,
        thumb_ry: ry.saturating_neg(),
    }
}

// Driver discovery and PnP can take time. A stalled driver must never
// block desktop input or the stream's close/permission handling.
pub(super) struct Pad {
    sender: mpsc::SyncSender<(Instant, Report)>,
    cancelled: Arc<AtomicBool>,
}

impl Drop for Pad {
    fn drop(&mut self) {
        self.cancelled.store(true, Ordering::Release);
    }
}

impl Pad {
    pub(super) fn new() -> io::Result<Self> {
        let (tx, rx) = mpsc::sync_channel::<(Instant, Report)>(4);
        let cancelled = Arc::new(AtomicBool::new(false));
        let stop = cancelled.clone();
        thread::Builder::new()
            .name("dd-controller".into())
            .spawn(move || {
                let Ok(client) = Client::connect() else {
                    return;
                };
                let mut pad = Xbox360Wired::new(client, TargetId::XBOX360_WIRED);
                if pad.plugin().is_err() || pad.wait_ready().is_err() {
                    return;
                }
                while let Ok((at, report)) = rx.recv_timeout(Duration::from_millis(700)) {
                    if stop.load(Ordering::Acquire) {
                        break;
                    }
                    if at.elapsed() > Duration::from_millis(200) {
                        continue;
                    }
                    if pad.update(&gamepad(report)).is_err() {
                        break;
                    }
                }
                let _ = pad.update(&XGamepad::default());
                // Dropping our target unplugs just this virtual controller.
            })?;
        Ok(Self {
            sender: tx,
            cancelled,
        })
    }

    pub(super) fn emit(&mut self, report: Report) -> io::Result<()> {
        match self.sender.try_send((Instant::now(), report)) {
            Ok(()) | Err(mpsc::TrySendError::Full(_)) => Ok(()),
            Err(mpsc::TrySendError::Disconnected(_)) => Err(io::ErrorKind::BrokenPipe.into()),
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn axis_extremes_and_guide_mask() {
        let raw = gamepad(Report {
            buttons: 1 | (1 << 5) | (1 << 10),
            sticks: [0, i16::MIN, 7, 10],
            triggers: [4, 255],
        });
        assert_eq!(raw.buttons.raw, XButtons::A | XButtons::RB);
        assert_eq!(raw.thumb_ly, i16::MAX);
        assert_eq!(raw.thumb_ry, -10);
        assert_eq!(raw.right_trigger, 255);
    }
}
