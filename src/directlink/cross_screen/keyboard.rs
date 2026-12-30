//! Physical keys for an explicitly authorized LAN crossing. The recipient's
//! active layout and IME interpret the same key positions as a local keyboard.
use super::Input;
use rdev::Key;

// Never let an unknown platform key round-trip through rdev's raw passthrough.
// Restrict the wire to ordinary keyboard-page usages, excluding local Escape,
// power, media and vendor controls.
pub(super) fn key(usage: u8) -> Option<Key> {
    if !matches!(usage, 0x04..=0x28 | 0x2a..=0x65 | 0x67..=0x73 | 0x85 | 0x87..=0x8b | 0x90..=0x94 | 0xe0..=0xe7)
    {
        return None;
    }
    let key = rdev::usb_hid_key_from_code(usage.into());
    (!matches!(key, Key::Unknown(_))).then_some(key)
}

pub(super) fn input(physical: Key, down: bool) -> Option<Input> {
    match physical {
        Key::Escape => return down.then_some(Input::Escape),
        Key::Unknown(_) => return None,
        _ => (),
    }
    let usage = u8::try_from(rdev::usb_hid_keycode_from_key(physical)?).ok()?;
    key(usage)?;
    Some(Input::Key(usage, down))
}

#[cfg(target_os = "linux")]
pub(super) fn x11_code(usage: u8) -> Option<u8> {
    let code = rdev::linux_keycode_from_key(key(usage)?)?;
    u8::try_from(code).ok().filter(|n| *n >= 8)
}

// A crossing owns only its own downs. Repeated printable key presses are
// legitimate. Release the chord in reverse order, exactly once.
#[derive(Default)]
pub(super) struct Held(Vec<u8>);

impl Held {
    pub fn update(&mut self, usage: u8, down: bool) -> bool {
        if key(usage).is_none() {
            return false;
        }
        if let Some(index) = self.0.iter().position(|k| *k == usage) {
            if down {
                return !matches!(usage, 0x39 | 0x47 | 0x53 | 0xe0..=0xe7);
            }
            self.0.remove(index);
        } else if down {
            self.0.push(usage);
        } else {
            return false;
        }
        true
    }

    pub fn releases(&mut self) -> impl Iterator<Item = u8> {
        std::mem::take(&mut self.0).into_iter().rev()
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn ordinary_positions_round_trip_across_desktop_layouts() {
        // Linux X keycode, Windows scan, macOS virtual key, USB HID usage
        for (x, win, mac, hid) in [
            (38, 0x1e, 0, 0x04),
            (54, 0x2e, 8, 0x06),
            (55, 0x2f, 9, 0x19),
            (37, 0x1d, 59, 0xe0),
            (105, 0xe01d, 62, 0xe4),
            (50, 0x2a, 56, 0xe1),
            (62, 0x36, 60, 0xe5),
            (64, 0x38, 58, 0xe2),
            (108, 0xe038, 61, 0xe6),
            (36, 0x1c, 36, 0x28),
            (22, 0x0e, 51, 0x2a),
            (113, 0xe04b, 123, 0x50),
            (114, 0xe04d, 124, 0x4f),
        ] {
            let k = key(hid).unwrap();
            assert_eq!(rdev::linux_key_from_code(x), k);
            assert_eq!(rdev::win_key_from_scancode(win), k);
            assert_eq!(rdev::macos_key_from_code(mac), k);
            assert_eq!(rdev::win_scancode_from_key(k), Some(win));
            assert_eq!(rdev::linux_keycode_from_key(k), Some(x));
            assert_eq!(rdev::macos_keycode_from_key(k), Some(mac));
            assert_eq!(input(k, true), Some(Input::Key(hid, true)));
        }
    }

    #[test]
    fn escape_unknown_and_non_keyboard_codes_stay_local() {
        assert_eq!(input(Key::Escape, true), Some(Input::Escape));
        assert_eq!(input(Key::Escape, false), None);
        assert_eq!(input(Key::Unknown(4), true), None);
        for code in [0, 1, 2, 3, 0x29, 0x66, 0x80, 0xff] {
            assert!(key(code).is_none());
        }
    }

    #[test]
    fn chords_repeats_and_emergency_cleanup_are_balanced() {
        let mut held = Held::default();
        assert!(!held.update(4, false));
        assert!(!held.update(0x29, true));
        assert!(held.update(0xe0, true));
        assert!(!held.update(0xe0, true));
        assert!(held.update(0xe1, true));
        assert!(held.update(4, true));
        assert!(held.update(4, true));
        assert_eq!(held.releases().collect::<Vec<_>>(), [4, 0xe1, 0xe0]);
        assert!(held.releases().next().is_none());
        assert!(!held.update(0xe0, false));
    }
}
