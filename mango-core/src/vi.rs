//! The video interface (YAGCD 5.3): its registers, the beam position, the four display interrupts,
//! and the scan-out of the external framebuffer (XFB, YCbYCr: YAGCD 17.1) to RGBA.
//!
//! Timing: a line is two half-lines of HTR0's HLW x 2 pixels at 13.5 MHz (NTSC 0x1AD -> 858
//! pixel clocks = 30888 CPU cycles; PAL 0x1B0 -> 864 = 31104), 525 lines a frame for NTSC/MPAL
//! and 625 for PAL. The beam counter is frame-based and starts at 1 (YAGCD, DPV).

/// Register offsets (YAGCD 5.3), in bytes from CC002000h.
pub mod reg {
    pub const VTR: u32 = 0x00;
    pub const DCR: u32 = 0x02;
    pub const HTR0: u32 = 0x04;
    pub const TFBL: u32 = 0x1C;
    pub const BFBL: u32 = 0x24;
    pub const DPV: u32 = 0x2C;
    pub const DPH: u32 = 0x2E;
    pub const DI0: u32 = 0x30;
    pub const HSW: u32 = 0x48;
}

/// CPU cycles per pixel clock: 486 MHz / 13.5 MHz.
const CYCLES_PER_PIXEL_CLOCK: u64 = 36;

#[derive(Clone, Debug)]
pub struct Vi {
    /// The register file as 16-bit words (0x100 bytes).
    regs: [u16; 0x80],
}

impl Default for Vi {
    fn default() -> Self {
        Self::new()
    }
}

impl Vi {
    pub fn new() -> Self {
        let mut vi = Vi { regs: [0; 0x80] };
        // NTSC timing as the IPL would leave it (YAGCD 5.3's NTSC defaults), so the beam runs
        // before a game programs the VI.
        vi.set32(reg::HTR0, 0x4769_01AD);
        vi.regs[(reg::VTR / 2) as usize] = 0x0F06;
        vi
    }

    fn get32(&self, off: u32) -> u32 {
        let i = (off / 2) as usize;
        ((self.regs[i] as u32) << 16) | self.regs[i + 1] as u32
    }

    fn set32(&mut self, off: u32, v: u32) {
        let i = (off / 2) as usize;
        self.regs[i] = (v >> 16) as u16;
        self.regs[i + 1] = v as u16;
    }

    /// DCR's FMT field: 0 NTSC, 1 PAL, 2 MPAL, 3 debug.
    pub fn format(&self) -> u32 {
        (self.regs[(reg::DCR / 2) as usize] as u32 >> 8) & 3
    }

    pub fn lines_per_frame(&self) -> u64 {
        if self.format() == 1 { 625 } else { 525 }
    }

    pub fn cycles_per_line(&self) -> u64 {
        let hlw = (self.get32(reg::HTR0) & 0x1FF) as u64;
        let hlw = if hlw == 0 { 0x1AD } else { hlw };
        2 * hlw * CYCLES_PER_PIXEL_CLOCK
    }

    /// Lines in the field that starts at frame line `start` (0 or the second field's first line).
    pub fn field_lines(&self, second: bool) -> u64 {
        let lpf = self.lines_per_frame();
        if second { lpf / 2 } else { lpf - lpf / 2 }
    }

    /// The beam's frame line (0-based) at cycle `now`.
    pub fn frame_line(&self, now: u64) -> u64 {
        (now / self.cycles_per_line()) % self.lines_per_frame()
    }

    /// Called at the start of each line: raises the display interrupts whose VCT is this line
    /// (YAGCD: each DIn has an enable and a status bit; status is cleared by writing 0).
    pub fn start_line(&mut self, frame_line: u64) {
        let count = frame_line as u32 + 1;
        for n in 0..4 {
            let off = reg::DI0 + 4 * n;
            let v = self.get32(off);
            let enabled = v & 0x1000_0000 != 0;
            let vct = (v >> 16) & 0x3FF;
            if enabled && vct == count {
                self.set32(off, v | 0x8000_0000);
            }
        }
    }

    /// Any display interrupt active and enabled: the VI's line into the PI.
    pub fn interrupt(&self) -> bool {
        (0..4).any(|n| {
            let v = self.get32(reg::DI0 + 4 * n);
            v & 0x9000_0000 == 0x9000_0000
        })
    }

    pub fn read16(&self, off: u32, now: u64) -> u16 {
        match off {
            reg::DPV => (self.frame_line(now) + 1) as u16,
            reg::DPH => {
                let cpl = self.cycles_per_line();
                ((now % cpl) / CYCLES_PER_PIXEL_CLOCK + 1) as u16
            }
            _ => self.regs[(off / 2) as usize & 0x7F],
        }
    }

    pub fn write16(&mut self, off: u32, v: u16) {
        let i = (off / 2) as usize & 0x7F;
        if (reg::DI0..reg::DI0 + 16).contains(&off) && off & 2 == 0 {
            // The upper half holds INT (bit 31, cleared by writing 0) and ENB.
            let int = self.regs[i] & v & 0x8000;
            self.regs[i] = (v & 0x7FFF) | int;
            return;
        }
        if matches!(off, reg::DPV | reg::DPH) {
            return;
        }
        self.regs[i] = v;
    }

    /// What the VI scans out: the picture size, whether it shows anything, and where each line
    /// comes from (see `scan_out`).
    pub fn layout(&self) -> ScanLayout {
        let dcr = self.regs[(reg::DCR / 2) as usize];
        let hsw = self.regs[(reg::HSW / 2) as usize] as u32;
        let acv = (self.regs[(reg::VTR / 2) as usize] as u32 >> 4) & 0x3FF;
        let width = ((hsw >> 8) & 0x7F) * 16;
        let stride = (hsw & 0xFF) * 32;
        let interlaced = dcr & 0x4 == 0;
        let height = if interlaced { acv * 2 } else { acv };
        let (width, height) = if width == 0 || height == 0 { (640, 480) } else { (width, height) };
        ScanLayout {
            width,
            height,
            stride,
            interlaced,
            enabled: dcr & 1 != 0 && stride != 0,
            top: Self::fb_address(self.get32(reg::TFBL)),
            bottom: Self::fb_address(self.get32(reg::BFBL)),
        }
    }

    /// The XFB address in a TFBL/BFBL value (YAGCD: with bit 28 the field holds the address
    /// shifted right by 5). Without it YAGCD gives bits 9-23 (512-byte aligned), but Melee
    /// programs 004EEA80h and 00584A80h, so bits 5-23 count: our reading, CLEAN-ROOM.
    fn fb_address(v: u32) -> u32 {
        if v & 0x1000_0000 != 0 { (v & 0x00FF_FFFF) << 5 } else { v & 0x00FF_FFE0 }
    }

    /// The picture the VI shows, as RGBA: (width, height, pixels). HSW (0x48) is read as the
    /// picture width in 16-pixel units (bits 8-14) and the field's line stride in 32-byte units
    /// (bits 0-7), which is what YAGCD's default value 2850h (640 pixels, 2560 bytes: the two
    /// fields of a 640-wide frame interleaved) gives; an inference recorded in CLEAN-ROOM.
    pub fn scan_out(&self, ram: &[u8]) -> (u32, u32, Vec<u8>) {
        let l = self.layout();
        let (width, height) = (l.width, l.height);
        let mut out = vec![0u8; (width * height * 4) as usize];
        for p in out.chunks_exact_mut(4) {
            p[3] = 0xFF;
        }
        if !l.enabled {
            return (width, height, out);
        }
        for y in 0..height {
            let line = l.line_address(y) as usize;
            for x in (0..width).step_by(2) {
                let a = line + (x * 2) as usize;
                if a + 4 > ram.len() {
                    continue;
                }
                let (y1, cb, y2, cr) = (ram[a], ram[a + 1], ram[a + 2], ram[a + 3]);
                let o = ((y * width + x) * 4) as usize;
                out[o..o + 3].copy_from_slice(&ycbcr_to_rgb(y1, cb, cr));
                out[o + 4..o + 7].copy_from_slice(&ycbcr_to_rgb(y2, cb, cr));
            }
        }
        (width, height, out)
    }
}

/// The VI's picture: its size, whether it is on (DCR enable, a non-zero stride), the bytes between
/// a field's lines, and the two fields' XFB addresses.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct ScanLayout {
    pub width: u32,
    pub height: u32,
    pub stride: u32,
    pub interlaced: bool,
    pub enabled: bool,
    pub top: u32,
    pub bottom: u32,
}

impl ScanLayout {
    /// The XFB address of picture line `y`: interlaced, even lines from the top field and odd
    /// ones from the bottom.
    pub fn line_address(&self, y: u32) -> u32 {
        let (base, row) = if self.interlaced { (if y % 2 == 0 { self.top } else { self.bottom }, y / 2) } else { (self.top, y) };
        base + row * self.stride
    }
}

/// The inverse of YAGCD 17.1's RGB -> YCbCr matrix, in 16.16 fixed point (exact integer arithmetic
/// so goldens hash the same everywhere).
pub fn ycbcr_to_rgb(y: u8, cb: u8, cr: u8) -> [u8; 3] {
    let y = (y as i32) << 16;
    let cb = cb as i32 - 128;
    let cr = cr as i32 - 128;
    let r = y - 161 * cb + 89495 * cr;
    let g = y - 21860 * cb - 45863 * cr;
    let b = y + 113498 * cb - 400 * cr;
    let c = |v: i32| ((v + 0x8000) >> 16).clamp(0, 255) as u8;
    [c(r), c(g), c(b)]
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn xfb_address_is_32_byte_granular_without_the_page_offset_bit() {
        // Melee's values (observed): bits 5-23 count when bit 28 is clear.
        assert_eq!(Vi::fb_address(0x004E_EA80), 0x004E_EA80);
        assert_eq!(Vi::fb_address(0x0058_4A9F), 0x0058_4A80);
        // With bit 28 the field holds the address >> 5 (YAGCD).
        assert_eq!(Vi::fb_address(0x1000_0000 | (0x004E_EA80 >> 5)), 0x004E_EA80);
    }
}

crate::fields!(Vi { regs });
