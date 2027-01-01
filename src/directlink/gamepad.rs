//! Fixed-size gamepad snapshots on the authenticated desktop stream.
//! A stalled or closed viewer cannot leave a held button on the receiver.
use hbb_common::tokio::time::{sleep_until, Instant};
use std::time::Duration;

#[cfg(target_os = "linux")]
mod linux;
#[cfg(target_os = "linux")]
use linux as driver;
#[cfg(windows)]
mod windows;
#[cfg(windows)]
use windows as driver;

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct Report {
    /// SDL order through D-pad right. Guide is deliberately omitted.
    pub buttons: u16,
    /// Left X/Y, right X/Y. Positive Y is down.
    pub sticks: [i16; 4],
    pub triggers: [u8; 2],
}

impl Report {
    const MASK: u16 = 0x7fdf;
    // Wire order follows SDL. XInput uses a different order for face
    // buttons and the D-pad. Never forward the system guide button.
    const XINPUT: [u16; 15] = [
        0x1000, 0x2000, 0x4000, 0x8000, 0x20, 0, 0x10, 0x40, 0x80, 0x100, 0x200, 1, 2, 4, 8,
    ];

    pub fn from_xinput_buttons(buttons: u16) -> u16 {
        Self::XINPUT.iter().enumerate().fold(0, |mask, (i, bit)| {
            mask | (u16::from(buttons & bit != 0) << i)
        })
    }

    pub fn xinput_buttons(self) -> u16 {
        Self::XINPUT.iter().enumerate().fold(0, |mask, (i, bit)| {
            if self.buttons & (1 << i) != 0 {
                mask | bit
            } else {
                mask
            }
        })
    }

    pub fn pack(self) -> [u8; 13] {
        let mut data = [0; 13];
        data[0] = 1;
        data[1..3].copy_from_slice(&(self.buttons & Self::MASK).to_le_bytes());
        for (pair, value) in data[3..11].chunks_exact_mut(2).zip(self.sticks) {
            pair.copy_from_slice(&value.to_le_bytes());
        }
        data[11..].copy_from_slice(&self.triggers);
        data
    }

    fn unpack(data: &[u8]) -> Option<Self> {
        let [1, lo, hi, axes @ .., left, right] = data else {
            return None;
        };
        let buttons = u16::from_le_bytes([*lo, *hi]);
        if axes.len() != 8 || buttons & !Self::MASK != 0 {
            return None;
        }
        Some(Self {
            buttons,
            sticks: std::array::from_fn(|i| i16::from_le_bytes([axes[i * 2], axes[i * 2 + 1]])),
            triggers: [*left, *right],
        })
    }
}

pub fn send(id: uuid::Uuid, report: Option<Report>) -> bool {
    use crate::{client::Data, flutter::sessions::get_session_by_session_id};
    use base::message_proto::Message;
    let Some(session) = get_session_by_session_id(&id) else {
        return false;
    };
    let mut message = Message::new();
    message.set_directdesk_gamepad(report.map(|r| r.pack().to_vec()).unwrap_or_default().into());
    let sender = session.sender.read().unwrap();
    sender
        .as_ref()
        .is_some_and(|tx| tx.send(Data::Message(message)).is_ok())
}

pub fn available() -> bool {
    #[cfg(any(target_os = "linux", windows))]
    {
        driver::available()
    }
    #[cfg(not(any(target_os = "linux", windows)))]
    false
}

#[derive(Default)]
pub(crate) struct Receiver {
    #[cfg(any(target_os = "linux", windows))]
    device: Option<driver::Pad>,
    deadline: Option<Instant>,
    retry: Option<Instant>,
}

impl Receiver {
    pub fn release(&mut self) {
        #[cfg(any(target_os = "linux", windows))]
        {
            self.device = None;
        }
        self.deadline = None;
    }

    pub fn receive(&mut self, data: &[u8], allowed: bool) {
        let Some(_report) = Report::unpack(data).filter(|_| allowed) else {
            self.release();
            return;
        };
        let now = Instant::now();
        if self.retry.is_some_and(|until| now < until) {
            return;
        }
        #[cfg(any(target_os = "linux", windows))]
        {
            if self.device.is_none() {
                self.device = driver::Pad::new().ok();
            }
            if self
                .device
                .as_mut()
                .is_some_and(|pad| pad.emit(_report).is_ok())
            {
                self.deadline = Some(now + Duration::from_millis(700));
                return;
            }
        }
        self.release();
        self.retry = Some(now + Duration::from_secs(5));
    }

    pub async fn expiry(&self) {
        match self.deadline {
            Some(until) => sleep_until(until).await,
            None => std::future::pending().await,
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use hbb_common::tokio;

    #[test]
    fn distinct_xinput_buttons_round_trip_without_the_system_button() {
        for buttons in 0..=u16::MAX {
            let report = Report {
                buttons: Report::from_xinput_buttons(buttons),
                ..Report::default()
            };
            assert_eq!(report.xinput_buttons(), buttons & 0xf3ff);
        }
    }

    #[test]
    fn codec_is_bounded_and_rejects_unrecognized_buttons_and_versions() {
        let full = Report {
            buttons: Report::MASK,
            sticks: [i16::MIN, -1, 0, i16::MAX],
            triggers: [0, 255],
        };
        let mut bytes = full.pack();
        assert_eq!(Report::unpack(&bytes), Some(full));
        for length in 0..bytes.len() {
            assert_eq!(Report::unpack(&bytes[..length]), None);
        }
        bytes[1] |= 0x20;
        assert_eq!(Report::unpack(&bytes), None);
        bytes[0] = 2;
        assert_eq!(Report::unpack(&bytes), None);
        assert_eq!(Report::unpack(&[1; 1024]), None);
    }

    #[tokio::test]
    async fn permission_loss_or_timeout_releases_the_controller() {
        let mut receiver = Receiver {
            deadline: Some(Instant::now() + Duration::from_millis(1)),
            ..Default::default()
        };
        receiver.expiry().await;
        receiver.release();
        assert!(receiver.deadline.is_none());
        receiver.deadline = Some(Instant::now());
        receiver.receive(&Report::default().pack(), false);
        assert!(receiver.deadline.is_none());
    }
}
