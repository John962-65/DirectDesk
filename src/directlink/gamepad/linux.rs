use super::Report;
use scrap::libc;
use std::{
    fs::{File, OpenOptions},
    io::{self, Write},
    mem,
    os::fd::AsRawFd,
};

// Linux uinput.h. Restrict events to the fixed gamepad layout. The remote
// never supplies event types, kernel key codes, ioctl numbers or device paths.
const DEVICE: &str = "/dev/uinput";
const UINPUT: u32 = b'U' as u32;
const BUTTONS: [(usize, u16); 10] = [
    (0, 0x130),
    (1, 0x131),
    (2, 0x134),
    (3, 0x133),
    (4, 0x13a),
    (6, 0x13b),
    (7, 0x13d),
    (8, 0x13e),
    (9, 0x136),
    (10, 0x137),
];
const AXES: [u16; 8] = [0, 1, 3, 4, 2, 5, 16, 17];

pub(super) fn available() -> bool {
    // FRB 1.x also parses native modules and predates C string literals.
    let path = std::ffi::CString::new(DEVICE).expect("fixed uinput path");
    // SAFETY: path is NUL-terminated and lives through this access check.
    unsafe { libc::access(path.as_ptr(), libc::W_OK) == 0 }
}

fn check(value: libc::c_int) -> io::Result<()> {
    if value < 0 {
        Err(io::Error::last_os_error())
    } else {
        Ok(())
    }
}

fn state(r: Report) -> [i32; 8] {
    let bit = |i: usize| i32::from(r.buttons >> i & 1);
    let [lx, ly, rx, ry] = r.sticks.map(i32::from);
    [
        lx,
        ly,
        rx,
        ry,
        r.triggers[0].into(),
        r.triggers[1].into(),
        bit(14) - bit(13),
        bit(12) - bit(11),
    ]
}

pub(super) struct Pad(File);

impl Pad {
    pub(super) fn new() -> io::Result<Self> {
        let file = OpenOptions::new().write(true).open(DEVICE)?;
        let fd = file.as_raw_fd();
        // SAFETY: ioctl argument types and structure sizes follow uinput.h.
        // All pointers remain valid until the synchronous ioctl returns.
        unsafe {
            for ty in [1, 3] {
                check(libc::ioctl(fd, libc::_IOW::<i32>(UINPUT, 100), ty))?;
            }
            for (_, code) in BUTTONS {
                check(libc::ioctl(
                    fd,
                    libc::_IOW::<i32>(UINPUT, 101),
                    i32::from(code),
                ))?;
            }
            for code in AXES {
                let mut axis: libc::uinput_abs_setup = mem::zeroed();
                axis.code = code;
                let (min, max) = match code {
                    2 | 5 => (0, 255),
                    16 | 17 => (-1, 1),
                    _ => (i16::MIN as i32, i16::MAX as i32),
                };
                axis.absinfo.minimum = min;
                axis.absinfo.maximum = max;
                check(libc::ioctl(
                    fd,
                    libc::_IOW::<libc::uinput_abs_setup>(UINPUT, 4),
                    &axis,
                ))?;
            }
            let mut setup: libc::uinput_setup = mem::zeroed();
            setup.id.bustype = 0x06; // BUS_VIRTUAL
            setup.id.version = 1;
            for (dst, &src) in setup.name.iter_mut().zip(b"DirectDesk Gamepad") {
                *dst = src as _;
            }
            check(libc::ioctl(
                fd,
                libc::_IOW::<libc::uinput_setup>(UINPUT, 3),
                &setup,
            ))?;
            check(libc::ioctl(fd, libc::_IO(UINPUT, 1)))?;
        }
        Ok(Self(file))
    }

    pub(super) fn emit(&mut self, report: Report) -> io::Result<()> {
        // The timestamp is zero and ignored by uinput. Encode to bytes
        // directly so no struct padding or process memory crosses the ABI.
        const SIZE: usize = mem::size_of::<libc::input_event>();
        let mut bytes = [0u8; SIZE * (BUTTONS.len() + AXES.len() + 1)];
        let mut events = bytes.chunks_exact_mut(SIZE);
        let mut write = |ty: u16, code: u16, value: i32| {
            let out = events.next().unwrap();
            out[SIZE - 8..SIZE - 6].copy_from_slice(&ty.to_ne_bytes());
            out[SIZE - 6..SIZE - 4].copy_from_slice(&code.to_ne_bytes());
            out[SIZE - 4..].copy_from_slice(&value.to_ne_bytes());
        };
        for (i, code) in BUTTONS {
            write(1, code, i32::from(report.buttons >> i & 1));
        }
        for (code, value) in AXES.into_iter().zip(state(report)) {
            write(3, code, value);
        }
        write(0, 0, 0); // SYN_REPORT
        self.0.write_all(&bytes)
    }
}

// Closing our own descriptor also removes the virtual device, including
// when a connection future is cancelled.
#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn snapshot_emits_only_gamepad_axes_and_releases_opposed_directions() {
        let sample = Report {
            buttons: (1 << 11) | (1 << 13) | (1 << 14),
            sticks: [-32768, 0, 32767, 99],
            triggers: [1, 245],
        };
        assert_eq!(state(sample), [-32768, 0, 32767, 99, 1, 245, 0, -1]);
        let mut pad = Pad(tempfile::tempfile().unwrap());
        pad.emit(sample).unwrap();
        assert_eq!(
            pad.0.metadata().unwrap().len(),
            (19 * mem::size_of::<libc::input_event>()) as u64
        );
        assert_eq!(state(Report::default()), [0; 8]);
    }
}
