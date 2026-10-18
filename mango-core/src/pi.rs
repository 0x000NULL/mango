//! The processor interface's interrupt registers (YAGCD 5.4): INTSR, the causes, and INTMR, the
//! mask. The causes are level signals from the devices; the PI only ANDs them with the mask. The
//! CPU FIFO registers (0Ch-1Ch) are plain storage until the command processor arrives (M2).

/// INTSR / INTMR bits (YAGCD 5.4).
pub mod int {
    pub const ERROR: u32 = 1 << 0;
    pub const RSW: u32 = 1 << 1;
    pub const DI: u32 = 1 << 2;
    pub const SI: u32 = 1 << 3;
    pub const EXI: u32 = 1 << 4;
    pub const AI: u32 = 1 << 5;
    pub const DSP: u32 = 1 << 6;
    pub const MEM: u32 = 1 << 7;
    pub const VI: u32 = 1 << 8;
    pub const PE_TOKEN: u32 = 1 << 9;
    pub const PE_FINISH: u32 = 1 << 10;
    pub const CP: u32 = 1 << 11;
    pub const DEBUG: u32 = 1 << 12;
    pub const HSP: u32 = 1 << 13;
}

#[derive(Clone, Debug)]
pub struct Pi {
    pub intmr: u32,
    regs: [u32; 64],
}

impl Default for Pi {
    fn default() -> Self {
        Self::new()
    }
}

impl Pi {
    pub fn new() -> Self {
        Pi { intmr: 0, regs: [0; 64] }
    }

    /// INTSR: the devices' lines (`int` bits), as the bus gathers them.
    pub fn causes(&self, sources: u32) -> u32 {
        sources
    }

    pub fn line(&self, sources: u32) -> bool {
        self.causes(sources) & self.intmr != 0
    }

    pub fn read16(&self, off: u32, sources: u32) -> u16 {
        let reg = match off & !3 {
            0x00 => self.causes(sources),
            0x04 => self.intmr,
            o => self.regs[(o >> 2) as usize],
        };
        if off & 2 == 0 { (reg >> 16) as u16 } else { reg as u16 }
    }

    /// The CPU FIFO (YAGCD 5.4: base 0Ch, end 10h, write pointer 14h), physical addresses.
    pub fn fifo(&self) -> (u32, u32, u32) {
        (self.regs[3] & 0x03FF_FFFF, self.regs[4] & 0x03FF_FFFF, self.regs[5] & 0x03FF_FFFF)
    }

    pub fn set_fifo_wp(&mut self, wp: u32) {
        self.regs[5] = wp;
    }

    pub fn write16(&mut self, off: u32, v: u16) {
        let slot = match off & !3 {
            0x00 => return, // INTSR is read-only: causes clear at their source
            0x04 => &mut self.intmr,
            o => &mut self.regs[(o >> 2) as usize],
        };
        *slot = if off & 2 == 0 { (*slot & 0xFFFF) | (v as u32) << 16 } else { (*slot & 0xFFFF_0000) | v as u32 };
    }
}

crate::fields!(Pi { intmr, regs });
