//! Executable memory for compiled blocks (docs/M6-DESIGN.md, "macOS (MAP_JIT) and Android (W^X)").
//! One arena, bump-allocated, emptied whole when the block cache is flushed. No page is ever
//! writable and executable at once, except on Intel Macs (below).
//!
//! - **Flip** (Windows, Linux, Intel macOS without MAP_JIT): the arena is RX; `emit` makes the
//!   pages it writes RW, copies, and makes them RX again. The emulation thread is the only
//!   writer and the only runner, so a page is never run while it is writable.
//! - **Apple** (macOS): one `MAP_JIT` mapping; `pthread_jit_write_protect_np(0)` around the copy
//!   makes it writable for this thread only, then `sys_icache_invalidate`. The signed app needs
//!   the `com.apple.security.cs.allow-jit` entitlement (M7). On Intel Macs the toggle does nothing
//!   and the mapping is RWX, as the platform defines it.
//! - **Dual** (Android, and on Linux by `CodeArena::dual` so CI tests it): one `memfd`, mapped
//!   twice, an RW view to write and an RX view to run, at different addresses. No mapping is ever
//!   both, so policies that refuse `mprotect(PROT_EXEC)` on anonymous memory are satisfied.
//!
//! On ARM the instruction cache is made coherent with what was written before the code runs.

use std::io;

/// Where compiled code lives.
pub struct CodeArena {
    /// The view code runs from.
    run: *mut u8,
    /// The view code is written through (the same as `run` but for the dual mapping).
    write: *mut u8,
    size: usize,
    used: usize,
    kind: Kind,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Kind {
    Flip,
    Apple,
    Dual,
}

// SAFETY: the arena owns its mappings; the pointers are not shared outside it except as code
// addresses handed to the caller, who keeps the arena alive while running them.
unsafe impl Send for CodeArena {}

const PAGE: usize = 16 * 1024; // the largest page size of the targets (Apple arm64); a multiple of 4 KB
const ALIGN: usize = 64;

impl CodeArena {
    /// The platform's usual arena of `size` bytes (rounded up to pages).
    pub fn new(size: usize) -> io::Result<CodeArena> {
        let size = size.div_ceil(PAGE) * PAGE;
        if cfg!(target_vendor = "apple") {
            Self::apple(size)
        } else if cfg!(target_os = "android") {
            Self::dual(size)
        } else {
            Self::flip(size)
        }
    }

    pub fn kind(&self) -> Kind {
        self.kind
    }

    /// Bytes in use.
    pub fn used(&self) -> usize {
        self.used
    }

    /// Copies `code` in and returns where it runs, or None when the arena is full (the caller
    /// flushes its block cache and calls `reset`).
    pub fn emit(&mut self, code: &[u8]) -> io::Result<Option<*const u8>> {
        let start = self.used.div_ceil(ALIGN) * ALIGN;
        if start + code.len() > self.size {
            return Ok(None);
        }
        let (p0, p1) = (start / PAGE * PAGE, (start + code.len()).div_ceil(PAGE) * PAGE);
        // SAFETY: start..start+len lies inside the mapping; the write view is writable for the
        // duration of the copy (made so just before, per backend), and nothing runs meanwhile.
        unsafe {
            self.writable(p0, p1 - p0, true)?;
            std::ptr::copy_nonoverlapping(code.as_ptr(), self.write.add(start), code.len());
            self.writable(p0, p1 - p0, false)?;
            flush_icache(self.run.add(start), code.len());
        }
        self.used = start + code.len();
        Ok(Some(self.run.wrapping_add(start) as *const u8))
    }

    /// Forget everything emitted (every pointer `emit` returned is dead afterwards).
    pub fn reset(&mut self) {
        self.used = 0;
    }
}

#[cfg(windows)]
mod os {
    use super::*;
    use windows_sys::Win32::System::Diagnostics::Debug::FlushInstructionCache;
    use windows_sys::Win32::System::Memory::{
        MEM_COMMIT, MEM_RELEASE, MEM_RESERVE, PAGE_EXECUTE_READ, PAGE_PROTECTION_FLAGS, PAGE_READWRITE, VirtualAlloc, VirtualFree,
        VirtualProtect,
    };
    use windows_sys::Win32::System::Threading::GetCurrentProcess;

    impl CodeArena {
        pub fn flip(size: usize) -> io::Result<CodeArena> {
            // SAFETY: a fresh private mapping; checked for failure.
            let p = unsafe { VirtualAlloc(std::ptr::null(), size, MEM_RESERVE | MEM_COMMIT, PAGE_EXECUTE_READ) } as *mut u8;
            if p.is_null() {
                return Err(io::Error::last_os_error());
            }
            Ok(CodeArena { run: p, write: p, size, used: 0, kind: Kind::Flip })
        }

        pub fn apple(_size: usize) -> io::Result<CodeArena> {
            Err(io::Error::new(io::ErrorKind::Unsupported, "MAP_JIT is Apple's"))
        }

        pub fn dual(_size: usize) -> io::Result<CodeArena> {
            Err(io::Error::new(io::ErrorKind::Unsupported, "the dual mapping is for Android and Linux"))
        }

        pub(super) unsafe fn writable(&mut self, off: usize, len: usize, on: bool) -> io::Result<()> {
            let mut old: PAGE_PROTECTION_FLAGS = 0;
            let prot = if on { PAGE_READWRITE } else { PAGE_EXECUTE_READ };
            // SAFETY: off..off+len is inside our mapping.
            if unsafe { VirtualProtect(self.run.add(off) as _, len, prot, &mut old) } == 0 {
                return Err(io::Error::last_os_error());
            }
            if !on {
                // SAFETY: as above; required after writing code on Windows (a no-op on x86-64).
                unsafe { FlushInstructionCache(GetCurrentProcess(), self.run.add(off) as _, len) };
            }
            Ok(())
        }
    }

    impl Drop for CodeArena {
        fn drop(&mut self) {
            // SAFETY: our own mapping, released once.
            unsafe { VirtualFree(self.run as _, 0, MEM_RELEASE) };
        }
    }
}

#[cfg(unix)]
mod os {
    use super::*;

    fn check(p: *mut libc::c_void) -> io::Result<*mut u8> {
        if p == libc::MAP_FAILED { Err(io::Error::last_os_error()) } else { Ok(p as *mut u8) }
    }

    #[cfg(target_vendor = "apple")]
    unsafe extern "C" {
        fn sys_icache_invalidate(start: *mut libc::c_void, len: libc::size_t);
    }

    impl CodeArena {
        pub fn flip(size: usize) -> io::Result<CodeArena> {
            // SAFETY: a fresh private anonymous mapping; checked for failure.
            let p = check(unsafe {
                libc::mmap(std::ptr::null_mut(), size, libc::PROT_READ | libc::PROT_EXEC, libc::MAP_PRIVATE | libc::MAP_ANON, -1, 0)
            })?;
            Ok(CodeArena { run: p, write: p, size, used: 0, kind: Kind::Flip })
        }

        #[cfg(target_vendor = "apple")]
        pub fn apple(size: usize) -> io::Result<CodeArena> {
            // SAFETY: as in `flip`; MAP_JIT requires RWX at creation.
            let p = check(unsafe {
                libc::mmap(
                    std::ptr::null_mut(),
                    size,
                    libc::PROT_READ | libc::PROT_WRITE | libc::PROT_EXEC,
                    libc::MAP_PRIVATE | libc::MAP_ANON | libc::MAP_JIT,
                    -1,
                    0,
                )
            })?;
            Ok(CodeArena { run: p, write: p, size, used: 0, kind: Kind::Apple })
        }

        #[cfg(not(target_vendor = "apple"))]
        pub fn apple(_size: usize) -> io::Result<CodeArena> {
            Err(io::Error::new(io::ErrorKind::Unsupported, "MAP_JIT is Apple's"))
        }

        #[cfg(any(target_os = "linux", target_os = "android"))]
        pub fn dual(size: usize) -> io::Result<CodeArena> {
            // SAFETY: memfd_create with a static name; each call checked; the descriptor is
            // closed once both views exist (they keep the memory alive).
            unsafe {
                let fd = libc::syscall(libc::SYS_memfd_create, c"mango-jit".as_ptr(), 0) as libc::c_int;
                if fd < 0 {
                    return Err(io::Error::last_os_error());
                }
                let r = (|| {
                    if libc::ftruncate(fd, size as libc::off_t) != 0 {
                        return Err(io::Error::last_os_error());
                    }
                    let w = check(libc::mmap(std::ptr::null_mut(), size, libc::PROT_READ | libc::PROT_WRITE, libc::MAP_SHARED, fd, 0))?;
                    match check(libc::mmap(std::ptr::null_mut(), size, libc::PROT_READ | libc::PROT_EXEC, libc::MAP_SHARED, fd, 0)) {
                        Ok(x) => Ok(CodeArena { run: x, write: w, size, used: 0, kind: Kind::Dual }),
                        Err(e) => {
                            libc::munmap(w as _, size);
                            Err(e)
                        }
                    }
                })();
                libc::close(fd);
                r
            }
        }

        #[cfg(not(any(target_os = "linux", target_os = "android")))]
        pub fn dual(_size: usize) -> io::Result<CodeArena> {
            Err(io::Error::new(io::ErrorKind::Unsupported, "the dual mapping is for Android and Linux"))
        }

        pub(super) unsafe fn writable(&mut self, off: usize, len: usize, on: bool) -> io::Result<()> {
            match self.kind {
                Kind::Dual => Ok(()),
                Kind::Apple => {
                    #[cfg(target_vendor = "apple")]
                    // SAFETY: toggles this thread's view of MAP_JIT memory; no other thread
                    // writes or runs the arena.
                    unsafe {
                        libc::pthread_jit_write_protect_np(if on { 0 } else { 1 });
                        if !on {
                            sys_icache_invalidate(self.run.add(off) as _, len);
                        }
                    }
                    let _ = (off, len, on);
                    Ok(())
                }
                Kind::Flip => {
                    let prot = if on { libc::PROT_READ | libc::PROT_WRITE } else { libc::PROT_READ | libc::PROT_EXEC };
                    // SAFETY: off..off+len is inside our mapping, page aligned.
                    if unsafe { libc::mprotect(self.run.add(off) as _, len, prot) } != 0 {
                        return Err(io::Error::last_os_error());
                    }
                    Ok(())
                }
            }
        }
    }

    impl Drop for CodeArena {
        fn drop(&mut self) {
            // SAFETY: our own mappings, unmapped once.
            unsafe {
                libc::munmap(self.run as _, self.size);
                if self.write != self.run {
                    libc::munmap(self.write as _, self.size);
                }
            }
        }
    }
}

/// Make the instruction cache see what was just written at `p..p+len` (ARM: clean the data
/// cache to the point of unification, invalidate the instruction cache, then barriers; x86 keeps
/// them coherent itself).
#[allow(unused_variables)]
unsafe fn flush_icache(p: *const u8, len: usize) {
    #[cfg(all(target_arch = "aarch64", not(target_vendor = "apple"), not(windows)))]
    // SAFETY: cache maintenance by address on memory we own; CTR_EL0 is readable at EL0 on the
    // platforms we target (Linux and Android set SCTLR_EL1.UCT).
    unsafe {
        let ctr: u64;
        core::arch::asm!("mrs {}, ctr_el0", out(reg) ctr);
        let dline = 4usize << ((ctr >> 16) & 0xF);
        let iline = 4usize << (ctr & 0xF);
        let (start, end) = (p as usize, p as usize + len);
        let mut a = start & !(dline - 1);
        while a < end {
            core::arch::asm!("dc cvau, {}", in(reg) a);
            a += dline;
        }
        core::arch::asm!("dsb ish");
        let mut a = start & !(iline - 1);
        while a < end {
            core::arch::asm!("ic ivau, {}", in(reg) a);
            a += iline;
        }
        core::arch::asm!("dsb ish", "isb");
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    /// `return 42` / `return 7` in this machine's code.
    fn returns(v: u8) -> Vec<u8> {
        if cfg!(target_arch = "x86_64") {
            vec![0xB8, v, 0, 0, 0, 0xC3] // mov eax, v; ret
        } else if cfg!(target_arch = "aarch64") {
            let mov = 0x5280_0000u32 | ((v as u32) << 5); // mov w0, #v
            [mov, 0xD65F_03C0].iter().flat_map(|w| w.to_le_bytes()).collect() // ret
        } else {
            unimplemented!("no JIT on this architecture")
        }
    }

    fn exercise(mut a: CodeArena) {
        let f = a.emit(&returns(42)).unwrap().unwrap();
        // SAFETY: the bytes are a complete function of this signature, in executable memory.
        let f: extern "C" fn() -> u32 = unsafe { std::mem::transmute(f) };
        assert_eq!(f(), 42);
        // A second function on the same page: the first must still run after the page was
        // written again.
        let g = a.emit(&returns(7)).unwrap().unwrap();
        let g: extern "C" fn() -> u32 = unsafe { std::mem::transmute(g) };
        assert_eq!((f(), g()), (42, 7));
        // Full: None, then usable again after a reset.
        let big = vec![0u8; a.size + 1];
        assert!(a.emit(&big).unwrap().is_none());
        a.reset();
        let h = a.emit(&returns(9)).unwrap().unwrap();
        let h: extern "C" fn() -> u32 = unsafe { std::mem::transmute(h) };
        assert_eq!(h(), 9);
    }

    #[test]
    fn the_platforms_arena_runs_what_it_emits() {
        exercise(CodeArena::new(64 * 1024).unwrap());
    }

    #[cfg(target_os = "linux")]
    #[test]
    fn the_dual_mapping_runs_what_it_emits() {
        let a = CodeArena::dual(64 * 1024).unwrap();
        assert_ne!(a.run, a.write, "two views");
        exercise(a);
    }
}
