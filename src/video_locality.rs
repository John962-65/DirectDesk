//! Linux multi-socket hosts can spend more than a frame budget transferring
//! 4K pixel buffers across sockets. Use only CPUs already allowed to the
//! calling thread and restore its original affinity when the work ends.
use hbb_common::libc;
use std::{fs, marker::PhantomData, mem, rc::Rc, sync::OnceLock};

pub struct Locality {
    previous: libc::cpu_set_t,
    _this_thread: PhantomData<Rc<()>>,
}

fn cpu_list(text: &str) -> Option<Vec<usize>> {
    let mut cpus = Vec::new();
    for range in text.trim().split(',') {
        let (start, end) = range.split_once('-').unwrap_or((range, range));
        let start = start.parse::<usize>().ok()?;
        let end = end.parse::<usize>().ok()?;
        if start > end || end >= libc::CPU_SETSIZE as usize {
            return None;
        }
        cpus.extend(start..=end);
    }
    Some(cpus)
}

fn gpu_cpus() -> Option<Vec<usize>> {
    let mut cpus = None;
    for entry in fs::read_dir("/sys/bus/pci/devices").ok()?.flatten() {
        let path = entry.path();
        if !fs::read_to_string(path.join("class")).is_ok_and(|s| s.starts_with("0x03"))
            || !fs::read_to_string(path.join("vendor")).is_ok_and(|s| s.trim() == "0x10de")
        {
            continue;
        }
        let local = cpu_list(&fs::read_to_string(path.join("local_cpulist")).ok()?)?;
        if cpus.as_ref().is_some_and(|prev| *prev != local) {
            // The driver may select an adapter on another socket.
            return None;
        }
        cpus = Some(local);
    }
    cpus
}

pub fn near_nvidia() -> Option<Locality> {
    static CPUS: OnceLock<Option<Vec<usize>>> = OnceLock::new();
    let cpus = CPUS.get_or_init(gpu_cpus).as_ref()?;
    let size = mem::size_of::<libc::cpu_set_t>();
    // PID zero targets only this thread. cpu_list checks all indices.
    unsafe {
        let mut previous = mem::zeroed();
        if libc::sched_getaffinity(0, size, &mut previous) != 0 {
            return None;
        }
        let mut local = mem::zeroed();
        for &cpu in cpus {
            if libc::CPU_ISSET(cpu, &previous) {
                libc::CPU_SET(cpu, &mut local);
            }
        }
        if libc::CPU_COUNT(&local) < 4
            || libc::CPU_EQUAL(&local, &previous)
            || libc::sched_setaffinity(0, size, &local) != 0
        {
            return None;
        }
        Some(Locality {
            previous,
            _this_thread: PhantomData,
        })
    }
}

impl Drop for Locality {
    fn drop(&mut self) {
        unsafe {
            libc::sched_setaffinity(0, mem::size_of_val(&self.previous), &self.previous);
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn parses_cpu_ranges_and_rejects_malformed_affinity_masks() {
        assert_eq!(cpu_list("0-2,5,8-9\n"), Some(vec![0, 1, 2, 5, 8, 9]));
        for invalid in ["", "5-2", "4,", "0-9999999", "-1"] {
            assert!(cpu_list(invalid).is_none());
        }
    }
}
