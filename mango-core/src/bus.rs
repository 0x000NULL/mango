//! The physical address space (YAGCD 4.1): 24 MB of main RAM, the hardware registers at
//! 0C000000h, and the GX FIFO's write-gather address at 0C008000h. Everything is big-endian.
//!
//! The hardware register blocks this build does not model yet keep a plain register file, so a
//! value written reads back; `unmodelled_io` counts those accesses.

use crate::pi::Pi;
use crate::vi::Vi;

pub const RAM_SIZE: usize = 24 * 1024 * 1024;

/// The hardware registers (YAGCD 4.1, chapter 5), as physical addresses.
pub const IO_BASE: u32 = 0x0C00_0000;
pub const IO_SIZE: u32 = 0x1_0000;
pub const VI_BASE: u32 = 0x0C00_2000;
pub const PI_BASE: u32 = 0x0C00_3000;
pub const GX_FIFO: u32 = 0x0C00_8000;
/// The locked half of the data cache (Gekko manual 3.x, HID2[LCE]) as software addresses it: 16 KB
/// at E0000000h, the address titles map it to with a BAT (YAGCD 4.1, "L2 Cache").
pub const LOCKED_BASE: u32 = 0xE000_0000;
pub const LOCKED_SIZE: u32 = 0x4000;

pub struct Bus {
    pub ram: Vec<u8>,
    pub vi: Vi,
    pub pi: Pi,
    /// The locked cache's 16 KB.
    pub locked: Vec<u8>,
    /// The register file behind the blocks not yet modelled (offsets from IO_BASE).
    io: Vec<u8>,
    /// The CPU's cycle count at the current access (for registers that read the beam position).
    pub now: u64,
    pub unmodelled_io: u64,
    /// Bytes written to the GX FIFO (the command processor is M2).
    pub gx_fifo_bytes: u64,
}

impl Default for Bus {
    fn default() -> Self {
        Self::new()
    }
}

impl Bus {
    pub fn new() -> Self {
        Bus {
            ram: vec![0; RAM_SIZE],
            vi: Vi::new(),
            pi: Pi::new(),
            locked: vec![0; LOCKED_SIZE as usize],
            io: vec![0; IO_SIZE as usize],
            now: 0,
            unmodelled_io: 0,
            gx_fifo_bytes: 0,
        }
    }

    /// Whether `pa` is in main RAM (the only place code can run from).
    pub fn is_memory(&self, pa: u32) -> bool {
        (pa as usize) < RAM_SIZE
    }

    /// The PI's interrupt output to the CPU (YAGCD 5.4.1: masked causes).
    pub fn interrupt_line(&self) -> bool {
        self.pi.line(self.vi.interrupt())
    }

    // ---- RAM helpers for the loader and the harness (physical addresses, no side effects) ------

    pub fn ram_slice(&self, pa: u32, len: usize) -> &[u8] {
        let a = pa as usize;
        &self.ram[a..a + len]
    }

    pub fn ram_slice_mut(&mut self, pa: u32, len: usize) -> &mut [u8] {
        let a = pa as usize;
        &mut self.ram[a..a + len]
    }

    pub fn ram_read32(&self, pa: u32) -> u32 {
        let a = pa as usize;
        u32::from_be_bytes(self.ram[a..a + 4].try_into().unwrap())
    }

    pub fn ram_write32(&mut self, pa: u32, v: u32) {
        let a = pa as usize;
        self.ram[a..a + 4].copy_from_slice(&v.to_be_bytes());
    }

    fn locked_index(pa: u32) -> Option<usize> {
        pa.checked_sub(LOCKED_BASE).filter(|o| *o < LOCKED_SIZE).map(|o| o as usize)
    }

    /// dcbz_l: zero the 32-byte line at `pa` (in the locked cache when it lies there; any other
    /// address is zeroed in memory, an approximation: CLEAN-ROOM).
    pub fn locked_cache_zero(&mut self, pa: u32) {
        let pa = pa & !31;
        if let Some(i) = Self::locked_index(pa) {
            self.locked[i..i + 32].fill(0);
        } else if (pa as usize) + 32 <= RAM_SIZE {
            self.ram[pa as usize..pa as usize + 32].fill(0);
        }
    }

    /// One 32-byte line of a locked-cache DMA (Gekko manual 9.3.1): from memory at `mem` into the
    /// locked cache at `lc` (`load`), or back. `false` if `lc` misses the locked cache.
    pub fn locked_dma_line(&mut self, mem: u32, lc: u32, load: bool) -> bool {
        let Some(i) = Self::locked_index(lc & !31) else {
            return false;
        };
        for k in 0..32 {
            if load {
                self.locked[i + k] = self.read8(mem + k as u32);
            } else {
                let v = self.locked[i + k];
                self.write8(mem + k as u32, v);
            }
        }
        true
    }

    // ---- sized accesses -------------------------------------------------------------------------

    pub fn read8(&mut self, pa: u32) -> u8 {
        if (pa as usize) < RAM_SIZE {
            return self.ram[pa as usize];
        }
        if let Some(i) = Self::locked_index(pa) {
            return self.locked[i];
        }
        let h = self.read16(pa & !1);
        if pa & 1 == 0 { (h >> 8) as u8 } else { h as u8 }
    }

    pub fn read16(&mut self, pa: u32) -> u16 {
        let a = pa as usize;
        if a + 1 < RAM_SIZE {
            return u16::from_be_bytes([self.ram[a], self.ram[a + 1]]);
        }
        if (IO_BASE..IO_BASE + IO_SIZE).contains(&pa) {
            return self.io_read16(pa - IO_BASE);
        }
        if let Some(i) = Self::locked_index(pa) {
            return u16::from_be_bytes([self.locked[i], self.locked[(i + 1) % LOCKED_SIZE as usize]]);
        }
        0
    }

    pub fn read32(&mut self, pa: u32) -> u32 {
        let a = pa as usize;
        if a + 3 < RAM_SIZE {
            return u32::from_be_bytes(self.ram[a..a + 4].try_into().unwrap());
        }
        ((self.read16(pa) as u32) << 16) | self.read16(pa.wrapping_add(2)) as u32
    }

    pub fn read64(&mut self, pa: u32) -> u64 {
        ((self.read32(pa) as u64) << 32) | self.read32(pa.wrapping_add(4)) as u64
    }

    pub fn write8(&mut self, pa: u32, v: u8) {
        if (pa as usize) < RAM_SIZE {
            self.ram[pa as usize] = v;
        } else if let Some(i) = Self::locked_index(pa) {
            self.locked[i] = v;
        } else if pa & !3 == GX_FIFO {
            self.gx_fifo_bytes += 1;
        } else if (IO_BASE..IO_BASE + IO_SIZE).contains(&pa) {
            // Byte writes to a 16-bit register replace that byte.
            let h = self.io_read16((pa & !1) - IO_BASE);
            let h = if pa & 1 == 0 { (h & 0x00FF) | (v as u16) << 8 } else { (h & 0xFF00) | v as u16 };
            self.io_write16((pa & !1) - IO_BASE, h);
        }
    }

    pub fn write16(&mut self, pa: u32, v: u16) {
        let a = pa as usize;
        if a + 1 < RAM_SIZE {
            self.ram[a..a + 2].copy_from_slice(&v.to_be_bytes());
        } else if Self::locked_index(pa).is_some() {
            self.write8(pa, (v >> 8) as u8);
            self.write8(pa.wrapping_add(1), v as u8);
        } else if pa & !3 == GX_FIFO {
            self.gx_fifo_bytes += 2;
        } else if (IO_BASE..IO_BASE + IO_SIZE).contains(&pa) {
            self.io_write16(pa - IO_BASE, v);
        }
    }

    pub fn write32(&mut self, pa: u32, v: u32) {
        let a = pa as usize;
        if a + 3 < RAM_SIZE {
            self.ram[a..a + 4].copy_from_slice(&v.to_be_bytes());
        } else if pa & !3 == GX_FIFO {
            self.gx_fifo_bytes += 4;
        } else {
            self.write16(pa, (v >> 16) as u16);
            self.write16(pa.wrapping_add(2), v as u16);
        }
    }

    pub fn write64(&mut self, pa: u32, v: u64) {
        self.write32(pa, (v >> 32) as u32);
        self.write32(pa.wrapping_add(4), v as u32);
    }

    // ---- hardware registers -----------------------------------------------------------------------

    fn io_read16(&mut self, off: u32) -> u16 {
        let pa = IO_BASE + off;
        if (VI_BASE..VI_BASE + 0x100).contains(&pa) {
            return self.vi.read16(pa - VI_BASE, self.now);
        }
        if (PI_BASE..PI_BASE + 0x100).contains(&pa) {
            return self.pi.read16(pa - PI_BASE, self.vi.interrupt());
        }
        self.unmodelled_io += 1;
        let o = off as usize & !1;
        u16::from_be_bytes([self.io[o], self.io[o + 1]])
    }

    fn io_write16(&mut self, off: u32, v: u16) {
        let pa = IO_BASE + off;
        if (VI_BASE..VI_BASE + 0x100).contains(&pa) {
            return self.vi.write16(pa - VI_BASE, v);
        }
        if (PI_BASE..PI_BASE + 0x100).contains(&pa) {
            return self.pi.write16(pa - PI_BASE, v);
        }
        self.unmodelled_io += 1;
        let o = off as usize & !1;
        self.io[o..o + 2].copy_from_slice(&v.to_be_bytes());
    }
}
