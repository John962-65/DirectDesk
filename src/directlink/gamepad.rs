//! Fixed-size gamepad snapshots on the authenticated desktop stream.
//! A stalled or closed viewer cannot leave a held button on the receiver.
use base::message_proto::{KeyEvent, KeyboardMode};
use hbb_common::tokio::time::{sleep_until, Instant};
use rdev::Key;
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

/// Bit order is part of the v2 mapping format. Never accept raw OS scan
/// codes or control actions from the controller stream.
pub const KEYS: [(&str, Key); 19] = [
    ("SPACE", Key::Space),
    ("ENTER", Key::Return),
    ("ESCAPE", Key::Escape),
    ("TAB", Key::Tab),
    ("LEFT", Key::LeftArrow),
    ("RIGHT", Key::RightArrow),
    ("UP", Key::UpArrow),
    ("DOWN", Key::DownArrow),
    ("A", Key::KeyA),
    ("D", Key::KeyD),
    ("W", Key::KeyW),
    ("S", Key::KeyS),
    ("J", Key::KeyJ),
    ("K", Key::KeyK),
    ("L", Key::KeyL),
    ("E", Key::KeyE),
    ("Q", Key::KeyQ),
    ("F", Key::KeyF),
    ("R", Key::KeyR),
];

fn mapped_event(key: Key, down: bool) -> Option<KeyEvent> {
    #[cfg(target_os = "linux")]
    let code = rdev::linux_keycode_from_key(key)?;
    #[cfg(windows)]
    let code = rdev::win_scancode_from_key(key)?;
    #[cfg(target_os = "macos")]
    let code = u32::from(rdev::macos_keycode_from_key(key)?);
    let mut event = KeyEvent::new();
    event.mode = KeyboardMode::Map.into();
    event.down = down;
    event.set_chr(code);
    Some(event)
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Snapshot {
    Native(Report),
    Keys(u32),
}

impl Snapshot {
    fn pack(self) -> Vec<u8> {
        match self {
            Self::Native(report) => report.pack().to_vec(),
            Self::Keys(mask) => {
                let [a, b, c, d] = mask.to_le_bytes();
                vec![2, a, b, c, d]
            }
        }
    }

    fn unpack(data: &[u8]) -> Option<Self> {
        if let [2, a, b, c, d] = *data {
            let mask = u32::from_le_bytes([a, b, c, d]);
            return (mask < 1 << KEYS.len()).then_some(Self::Keys(mask));
        }
        Report::unpack(data).map(Self::Native)
    }
}

pub fn send(id: uuid::Uuid, snapshot: Option<Snapshot>) -> bool {
    use crate::{client::Data, flutter::sessions::get_session_by_session_id};
    use base::message_proto::Message;
    let Some(session) = get_session_by_session_id(&id) else {
        return false;
    };
    let mut message = Message::new();
    message.set_directdesk_gamepad(snapshot.map(Snapshot::pack).unwrap_or_default().into());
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

pub(crate) struct Receiver<F: Fn(KeyEvent)> {
    enqueue: F,
    held: u32,
    #[cfg(any(target_os = "linux", windows))]
    device: Option<driver::Pad>,
    deadline: Option<Instant>,
    retry: Option<Instant>,
}

const LEASE: Duration = Duration::from_millis(700);

impl<F: Fn(KeyEvent)> Receiver<F> {
    pub fn new(enqueue: F) -> Self {
        Self {
            enqueue,
            held: 0,
            #[cfg(any(target_os = "linux", windows))]
            device: None,
            deadline: None,
            retry: None,
        }
    }

    fn update_keys(&mut self, next: u32) {
        // Release the former direction before pressing its opposite.
        // Heartbeats renew the lease without generating extra key presses.
        for (mut changed, down) in [(self.held & !next, false), (next & !self.held, true)] {
            while changed != 0 {
                let index = changed.trailing_zeros() as usize;
                if let Some(event) = mapped_event(KEYS[index].1, down) {
                    (self.enqueue)(event);
                }
                changed &= changed - 1;
            }
        }
        self.held = next;
    }

    pub fn release(&mut self) {
        self.update_keys(0);
        #[cfg(any(target_os = "linux", windows))]
        {
            self.device = None;
        }
        self.deadline = None;
    }

    pub fn receive(&mut self, data: &[u8], allowed: bool) {
        let now = Instant::now();
        let _report = match allowed.then(|| Snapshot::unpack(data)).flatten() {
            Some(Snapshot::Keys(mask)) => {
                #[cfg(any(target_os = "linux", windows))]
                {
                    self.device = None;
                }
                self.update_keys(mask);
                self.deadline = (mask != 0).then_some(now + LEASE);
                return;
            }
            Some(Snapshot::Native(report)) => {
                if self.held != 0 {
                    self.release();
                }
                report
            }
            None => {
                self.release();
                return;
            }
        };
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
                self.deadline = Some(now + LEASE);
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

impl<F: Fn(KeyEvent)> Drop for Receiver<F> {
    fn drop(&mut self) {
        // Also runs if the connection future is cancelled.
        self.release();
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

    #[test]
    fn mapping_only_accepts_known_positions_on_every_desktop() {
        for (i, (_, key)) in KEYS.iter().copied().enumerate() {
            let snapshot = Snapshot::Keys(1 << i);
            assert_eq!(Snapshot::unpack(&snapshot.pack()), Some(snapshot));
            assert!(rdev::win_scancode_from_key(key).is_some());
            assert!(rdev::macos_keycode_from_key(key).is_some());
            assert!(rdev::linux_keycode_from_key(key).is_some());
            let event = mapped_event(key, true).unwrap();
            assert!(event.down && !event.press);
            assert_eq!(event.mode.enum_value(), Ok(KeyboardMode::Map));
            assert_eq!(crate::keyboard::keycode_to_rdev_key(event.chr()), key);
        }
        assert_eq!(Snapshot::unpack(&[2; 4]), None);
        assert_eq!(Snapshot::unpack(&[2; 6]), None);
        assert_eq!(Snapshot::unpack(&[3, 1, 0, 0, 0]), None);
        assert_eq!(
            Snapshot::unpack(&Snapshot::Keys(1 << KEYS.len()).pack()),
            None
        );
        assert_eq!(Snapshot::unpack(&Snapshot::Keys(u32::MAX).pack()), None);
    }

    #[test]
    fn snapshots_preserve_holds_swap_directions_and_release_on_drop() {
        let (tx, rx) = std::sync::mpsc::channel();
        let mut receiver = Receiver::new(move |event| {
            tx.send((
                crate::keyboard::keycode_to_rdev_key(event.chr()),
                event.down,
            ))
            .unwrap();
        });
        let left = Snapshot::Keys(1 | (1 << 8)).pack();
        let right = Snapshot::Keys(1 | (1 << 9)).pack();
        receiver.receive(&left, true);
        receiver.receive(&left, true);
        receiver.receive(&right, true);
        assert_eq!(
            rx.try_iter().collect::<Vec<_>>(),
            [
                (Key::Space, true),
                (Key::KeyA, true),
                (Key::KeyA, false),
                (Key::KeyD, true),
            ]
        );
        drop(receiver);
        assert_eq!(
            rx.into_iter().collect::<Vec<_>>(),
            [(Key::Space, false), (Key::KeyD, false)]
        );
    }

    #[tokio::test]
    async fn permission_loss_invalid_data_mode_change_and_expiry_release_keys() {
        let (tx, rx) = std::sync::mpsc::channel();
        let mut receiver = Receiver::new(move |event| tx.send(event.down).unwrap());
        let held = Snapshot::Keys(1).pack();
        for (data, allowed) in [
            (held.clone(), false),
            (vec![], true),
            (Snapshot::Keys(0).pack(), true),
            (Snapshot::Keys(1 << 26).pack(), true),
            (Report::default().pack().to_vec(), true),
        ] {
            // Force the retry path without opening a system input device.
            receiver.retry = Some(Instant::now() + Duration::from_secs(5));
            receiver.receive(&held, true);
            receiver.receive(&data, allowed);
            assert_eq!(rx.try_iter().collect::<Vec<_>>(), [true, false]);
            assert!(receiver.deadline.is_none());
        }
        receiver.receive(&held, true);
        let before = receiver.deadline.unwrap();
        tokio::time::sleep(Duration::from_millis(2)).await;
        receiver.receive(&held, true);
        assert!(receiver.deadline.unwrap() > before);
        receiver.expiry().await;
        receiver.release();
        receiver.release();
        assert!(receiver.deadline.is_none());
        assert_eq!(rx.try_iter().collect::<Vec<_>>(), [true, false]);
    }
}
