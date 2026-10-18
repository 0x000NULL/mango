//! Keeps the whole process on one L3 cache (desktop, Windows and Linux). The emulation thread,
//! the RDP workers and the RSP's leads share cache lines (the workers' done counter, the RDP's
//! marks, the batches), and on a CPU with more than one L3 (two CCDs on Ryzen) the scheduler may
//! split them: GoldenEye's Dam ran at ~106 fps with ~1000 frame-queue misses unrestricted on a
//! Ryzen 9 9950X3D, and at 128-142 fps with none on either CCD alone (2026-10-15). So at startup,
//! before any thread exists, the process is limited to the largest L3's CPUs (on X3D parts the
//! V-Cache CCD). One L3, a CPU set that spans processor groups, or `MANGO_PIN=0`: nothing
//! changes. macOS is left to its scheduler (`performance_cores` in main.rs).

/// One L3: its size in bytes and its CPUs (a bit per logical processor of group 0).
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct L3 {
    pub bytes: u64,
    pub cpus: u64,
}

/// The L3 to keep the process on: the largest of two or more (the first of equals); None with
/// one L3 or none known.
pub fn pick(l3s: &[L3]) -> Option<L3> {
    if l3s.len() < 2 {
        return None;
    }
    let best = l3s.iter().copied().fold(None::<L3>, |b, c| match b {
        Some(b) if b.bytes >= c.bytes => Some(b),
        _ => Some(c),
    })?;
    (best.cpus != 0).then_some(best)
}

/// What `pin` did, for the startup line and `--version`.
pub fn describe(pinned: Option<L3>) -> String {
    match pinned {
        Some(l) => format!("CPUs kept on one L3: {} MB, mask {:#x}", l.bytes >> 20, l.cpus),
        None => "CPUs: the scheduler's choice".to_string(),
    }
}

/// Limits the process to the chosen L3 (see the module). Call first thing in `main`. Returns the
/// L3 it chose, if it did.
pub fn pin() -> Option<L3> {
    if std::env::var("MANGO_PIN").is_ok_and(|v| v == "0") {
        return None;
    }
    let l3 = pick(&os::l3s())?;
    os::restrict(l3.cpus).then_some(l3)
}

#[cfg(windows)]
mod os {
    use super::L3;
    use windows_sys::Win32::System::SystemInformation::{
        GetLogicalProcessorInformationEx, RelationCache, SYSTEM_LOGICAL_PROCESSOR_INFORMATION_EX,
    };
    use windows_sys::Win32::System::Threading::{GetActiveProcessorGroupCount, GetCurrentProcess, SetProcessAffinityMask};

    /// The L3s, from GetLogicalProcessorInformationEx (RelationCache). Empty when the machine has
    /// more than one processor group: a process affinity mask covers only one.
    pub fn l3s() -> Vec<L3> {
        // SAFETY: plain calls; the buffer is sized by the first call and read within `len`.
        unsafe {
            if GetActiveProcessorGroupCount() != 1 {
                return Vec::new();
            }
            let mut len = 0u32;
            GetLogicalProcessorInformationEx(RelationCache, std::ptr::null_mut(), &mut len);
            if len == 0 {
                return Vec::new();
            }
            let mut buf = vec![0u64; (len as usize).div_ceil(8)];
            let p = buf.as_mut_ptr() as *mut SYSTEM_LOGICAL_PROCESSOR_INFORMATION_EX;
            if GetLogicalProcessorInformationEx(RelationCache, p, &mut len) == 0 {
                return Vec::new();
            }
            let base = buf.as_ptr() as *const u8;
            let mut out = Vec::new();
            let mut off = 0usize;
            while off < len as usize {
                let e = &*(base.add(off) as *const SYSTEM_LOGICAL_PROCESSOR_INFORMATION_EX);
                if e.Size == 0 {
                    break;
                }
                let c = &e.Anonymous.Cache;
                if e.Relationship == RelationCache && c.Level == 3 && c.Anonymous.GroupMask.Group == 0 {
                    out.push(L3 { bytes: c.CacheSize as u64, cpus: c.Anonymous.GroupMask.Mask as u64 });
                }
                off += e.Size as usize;
            }
            out
        }
    }

    /// The process's affinity to `cpus` (every thread, including those it starts later).
    pub fn restrict(cpus: u64) -> bool {
        // SAFETY: the pseudo-handle of this process and a mask of existing processors.
        unsafe { SetProcessAffinityMask(GetCurrentProcess(), cpus as usize) != 0 }
    }
}

#[cfg(target_os = "linux")]
mod os {
    use super::L3;
    use std::fs;

    /// The L3s, from sysfs (`cpuN/cache/indexM` with level 3: size and shared_cpu_list), CPUs
    /// 0-63 only.
    pub fn l3s() -> Vec<L3> {
        let mut out: Vec<L3> = Vec::new();
        for cpu in 0..64 {
            for index in 0..8 {
                let dir = format!("/sys/devices/system/cpu/cpu{cpu}/cache/index{index}");
                let read = |f: &str| fs::read_to_string(format!("{dir}/{f}")).ok().map(|s| s.trim().to_string());
                if read("level").as_deref() != Some("3") {
                    continue;
                }
                let (Some(size), Some(list)) = (read("size"), read("shared_cpu_list")) else { continue };
                let bytes = parse_size(&size);
                let cpus = super::parse_cpu_list(&list);
                if bytes > 0 && cpus != 0 && !out.iter().any(|l| l.cpus == cpus) {
                    out.push(L3 { bytes, cpus });
                }
            }
        }
        out
    }

    /// "32768K", "96M" and the like.
    fn parse_size(s: &str) -> u64 {
        let (n, unit) = s.split_at(s.find(|c: char| !c.is_ascii_digit()).unwrap_or(s.len()));
        let n: u64 = n.parse().unwrap_or(0);
        match unit {
            "K" => n << 10,
            "M" => n << 20,
            "G" => n << 30,
            _ => n,
        }
    }

    /// sched_setaffinity on the process's first thread before it starts another: inherited.
    pub fn restrict(cpus: u64) -> bool {
        // SAFETY: a zeroed cpu_set_t filled through libc's macros, for this thread (pid 0).
        unsafe {
            let mut set: libc::cpu_set_t = std::mem::zeroed();
            for i in 0..64 {
                if cpus >> i & 1 != 0 {
                    libc::CPU_SET(i, &mut set);
                }
            }
            libc::sched_setaffinity(0, std::mem::size_of::<libc::cpu_set_t>(), &set) == 0
        }
    }
}

#[cfg(not(any(windows, target_os = "linux")))]
mod os {
    use super::L3;
    pub fn l3s() -> Vec<L3> {
        Vec::new()
    }
    pub fn restrict(_: u64) -> bool {
        false
    }
}

/// A Linux cpulist ("0-15", "0-7,16-23") as a mask of CPUs 0-63.
#[cfg_attr(not(target_os = "linux"), allow(dead_code))]
fn parse_cpu_list(s: &str) -> u64 {
    let mut m = 0u64;
    for part in s.split(',').map(str::trim).filter(|p| !p.is_empty()) {
        let (a, b) = match part.split_once('-') {
            Some((a, b)) => (a.parse::<u32>(), b.parse::<u32>()),
            None => (part.parse::<u32>(), part.parse::<u32>()),
        };
        let (Ok(a), Ok(b)) = (a, b) else { continue };
        for i in a..=b.min(63) {
            m |= 1 << i;
        }
    }
    m
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn picks_the_largest_of_two_l3s() {
        // a 9950X3D: the V-Cache CCD first, then the other
        let x3d = [L3 { bytes: 96 << 20, cpus: 0xFFFF }, L3 { bytes: 32 << 20, cpus: 0xFFFF_0000 }];
        assert_eq!(pick(&x3d), Some(x3d[0]));
        // the same with the V-Cache CCD second
        let x3d2 = [x3d[1], x3d[0]];
        assert_eq!(pick(&x3d2), Some(x3d[0]));
        // equal L3s (a plain 9950X): the first
        let even = [L3 { bytes: 32 << 20, cpus: 0xFFFF }, L3 { bytes: 32 << 20, cpus: 0xFFFF_0000 }];
        assert_eq!(pick(&even), Some(even[0]));
    }

    #[test]
    fn leaves_one_l3_alone() {
        assert_eq!(pick(&[L3 { bytes: 32 << 20, cpus: 0xFFFF }]), None);
        assert_eq!(pick(&[]), None);
    }

    #[test]
    fn reads_linux_cpu_lists() {
        assert_eq!(parse_cpu_list("0-15"), 0xFFFF);
        assert_eq!(parse_cpu_list("0-7,16-23"), 0x00FF_00FF);
        assert_eq!(parse_cpu_list("3"), 0x8);
        assert_eq!(parse_cpu_list(""), 0);
    }

    #[test]
    fn describes_the_choice() {
        assert_eq!(describe(Some(L3 { bytes: 96 << 20, cpus: 0xFFFF })), "CPUs kept on one L3: 96 MB, mask 0xffff");
        assert_eq!(describe(None), "CPUs: the scheduler's choice");
    }
}
