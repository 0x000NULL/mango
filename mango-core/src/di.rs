//! The DVD interface (YAGCD 5.7) and the drive behind it, reading the disc image.
//!
//! Commands (YAGCD 5.7.1): A8h read (DICMDBUF1 = byte offset >> 2, DICMDBUF2 = length; sub-command
//! 40h reads the disc ID), 12h inquiry, ABh seek, E0h request error, E1h-E4h the audio stream
//! commands (the stream, `stream`), E3h stop motor. Anything else is a
//! device error with "invalid command" (052000h). Our choices (CLEAN-ROOM): a command completes
//! after 50 us plus its length at 3 MB/s (deterministic, and a load takes about as long as on the
//! drive); the inquiry reply is all zeros. The cover (DICVR bit 0, 1 = open) is closed unless the
//! host opens it to change discs (`set_cover`); while it is open every read fails with "cover
//! opened" (status 01h) and the drive's audio stream reads nothing.

use crate::disc::Disc;

pub const DI_BASE: u32 = 0x0C00_6000;
pub const DI_SIZE: u32 = 0x40;

/// DISR bits.
pub mod sr {
    pub const BRK: u32 = 1 << 0;
    pub const DEINTMASK: u32 = 1 << 1;
    pub const DEINT: u32 = 1 << 2;
    pub const TCINTMASK: u32 = 1 << 3;
    pub const TCINT: u32 = 1 << 4;
    pub const BRKINTMASK: u32 = 1 << 5;
    pub const BRKINT: u32 = 1 << 6;
    pub const STATUS: u32 = DEINT | TCINT | BRKINT;
}

/// DICVR bits.
mod cvr {
    pub const OPEN: u32 = 1 << 0;
    pub const CVRINTMASK: u32 = 1 << 1;
    pub const CVRINT: u32 = 1 << 2;
}

const CR_TSTART: u32 = 1 << 0;

/// Error codes (YAGCD 5.7.3.5.1).
const ERR_INVALID_COMMAND: u32 = 0x05_2000;
const ERR_OUT_OF_RANGE: u32 = 0x05_2100;
/// "No disc" (03h) with "medium not present" (023A00h).
const ERR_NO_DISC: u32 = 0x0302_3A00;
/// "Cover opened" (01h) with "medium not present" (023A00h).
const ERR_COVER_OPEN: u32 = 0x0102_3A00;

/// CPU cycles of command overhead (50 us at 486 MHz) and per byte (3 MB/s).
const LATENCY_CYCLES: u64 = 486_000_000 / 20_000;
const BYTES_PER_SECOND: u64 = 3_000_000;

pub struct Di {
    pub disc: Option<Disc>,
    sr: u32,
    cvr: u32,
    cmd: [u32; 3],
    mar: u32,
    len: u32,
    cr: u32,
    imm: u32,
    error: u32,
    /// The running command and the cycle it completes at.
    pending: Option<u64>,
    /// Commands executed (diagnostics).
    pub commands: u64,
    /// The audio stream the drive plays (E1h-E4h).
    pub stream: crate::stream::Stream,
}

impl Di {
    pub fn new(disc: Option<Disc>) -> Self {
        Di { disc, sr: 0, cvr: 0, cmd: [0; 3], mar: 0, len: 0, cr: 0, imm: 0, error: 0, pending: None, commands: 0, stream: Default::default() }
    }

    pub fn interrupt(&self) -> bool {
        let s = self.sr;
        (s & sr::DEINT != 0 && s & sr::DEINTMASK != 0)
            || (s & sr::TCINT != 0 && s & sr::TCINTMASK != 0)
            || (s & sr::BRKINT != 0 && s & sr::BRKINTMASK != 0)
            || (self.cvr & cvr::CVRINT != 0 && self.cvr & cvr::CVRINTMASK != 0)
    }

    pub fn read32(&self, off: u32) -> u32 {
        match off & !3 {
            0x00 => self.sr,
            0x04 => self.cvr,
            0x08 => self.cmd[0],
            0x0C => self.cmd[1],
            0x10 => self.cmd[2],
            0x14 => self.mar,
            0x18 => self.len,
            0x1C => self.cr,
            0x20 => self.imm,
            _ => 0, // DICFG: our choice, 0
        }
    }

    pub fn write32(&mut self, off: u32, v: u32, now: u64) {
        match off & !3 {
            0x00 => {
                let status = self.sr & sr::STATUS & !v;
                let masks = sr::DEINTMASK | sr::TCINTMASK | sr::BRKINTMASK;
                self.sr = (v & masks) | status;
                if v & sr::BRK != 0 {
                    // A break ends the running command at once.
                    self.pending = None;
                    self.cr &= !CR_TSTART;
                    self.sr |= sr::BRKINT;
                }
            }
            0x04 => {
                let status = self.cvr & cvr::CVRINT & !v;
                self.cvr = (v & cvr::CVRINTMASK) | status | (self.cvr & cvr::OPEN);
            }
            0x08 => self.cmd[0] = v,
            0x0C => self.cmd[1] = v,
            0x10 => self.cmd[2] = v,
            0x14 => self.mar = v & 0x03FF_FFE0,
            0x18 => self.len = v & 0x03FF_FFE0,
            0x1C => {
                self.cr = v & 7;
                if v & CR_TSTART != 0 {
                    let bytes = if v & 2 != 0 { self.len as u64 } else { 4 };
                    self.pending = Some(now + LATENCY_CYCLES + bytes * 486_000_000 / BYTES_PER_SECOND);
                }
            }
            0x20 => self.imm = v,
            _ => {}
        }
    }

    /// Opens or closes the cover (a disc change, CORE-ABI v1.3's swap), raising CVRINT when it
    /// moves.
    pub fn set_cover(&mut self, open: bool) {
        if self.cover_open() != open {
            self.cvr = (self.cvr & !cvr::OPEN) | open as u32 | cvr::CVRINT;
        }
    }

    pub fn cover_open(&self) -> bool {
        self.cvr & cvr::OPEN != 0
    }

    /// The RAM a command completing at `now` may write (its DMA buffer), for gx::pending.
    pub fn dma_due(&self, now: u64) -> Option<(u32, u32)> {
        self.pending.filter(|&at| now >= at).map(|_| (self.mar, self.len.max(0x20)))
    }

    /// Whether the running command's time has come (the one check a step makes).
    #[inline(always)]
    /// The cycle the running command completes at (`Bus::next_event`).
    pub fn next_event(&self) -> u64 {
        self.pending.unwrap_or(u64::MAX)
    }

    pub fn due(&self, now: u64) -> bool {
        matches!(self.pending, Some(at) if now >= at)
    }

    /// Complete the running command once its time has come, giving the RAM it may have written
    /// (`dma_due`'s range).
    pub fn tick(&mut self, now: u64, ram: &mut [u8]) -> Option<(u32, u32)> {
        let range = self.dma_due(now)?;
        self.pending = None;
        self.execute(ram);
        Some(range)
    }

    fn execute(&mut self, ram: &mut [u8]) {
        self.commands += 1;
        let op = self.cmd[0] >> 24;
        let ok = match op {
            0xA8 => {
                let (off, len) = if self.cmd[0] & 0xC0 == 0x40 { (0, 0x20) } else { ((self.cmd[1] as u64) << 2, self.cmd[2]) };
                self.dma_from_disc(off, len.min(self.len), ram)
            }
            0x12 => {
                // Inquiry: 20h bytes of drive info (revision, device code, date): zeros.
                let n = self.len.min(0x20) as usize;
                let m = self.mar as usize;
                if m + n <= ram.len() {
                    ram[m..m + n].fill(0);
                }
                self.finish_dma(n as u32);
                true
            }
            0xAB | 0xE3 => true,
            0xE1 | 0xE2 | 0xE4 => {
                self.imm = self.stream.command(self.cmd);
                true
            }
            0xE0 => {
                self.imm = self.error;
                true
            }
            _ => {
                self.error = ERR_INVALID_COMMAND;
                false
            }
        };
        self.cr &= !CR_TSTART;
        if ok {
            if op != 0xE0 {
                self.error = 0;
            }
            self.sr |= sr::TCINT;
        } else {
            self.sr |= sr::DEINT;
        }
    }

    fn dma_from_disc(&mut self, off: u64, len: u32, ram: &mut [u8]) -> bool {
        if self.cover_open() {
            self.error = ERR_COVER_OPEN;
            return false;
        }
        let Some(disc) = self.disc.as_mut() else {
            self.error = ERR_NO_DISC;
            return false;
        };
        let m = self.mar as usize;
        let n = len as usize;
        if m + n > ram.len() || off + n as u64 > disc.size() {
            self.error = ERR_OUT_OF_RANGE;
            return false;
        }
        if disc.read(off, &mut ram[m..m + n]).is_err() {
            self.error = ERR_OUT_OF_RANGE;
            return false;
        }
        self.finish_dma(len);
        true
    }

    /// The registers after a DMA: DIMAR advanced, DILENGTH counted down (YAGCD 5.7: DILENGTH holds
    /// what was left).
    fn finish_dma(&mut self, n: u32) {
        self.mar = self.mar.wrapping_add(n);
        self.len = self.len.saturating_sub(n);
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::disc::MemSource;
    use crate::disc::build::{DiscSpec, build_gcm};

    fn drive() -> Di {
        let code = [0u8; 32];
        let dol = vec![0u8; 0x100];
        let spec = DiscSpec {
            id: *b"MNGE01",
            name: "di test",
            apploader_date: "2026/10/16",
            apploader_code: &code,
            apploader_entry: 0x8120_0000,
            dol: &dol,
            files: &[],
        };
        let disc = Disc::open(Box::new(MemSource(build_gcm(&spec)))).unwrap();
        Di::new(Some(disc))
    }

    fn run(di: &mut Di, ram: &mut [u8], cmd: [u32; 3], mar: u32, len: u32, cr: u32) -> u64 {
        di.write32(0x08, cmd[0], 0);
        di.write32(0x0C, cmd[1], 0);
        di.write32(0x10, cmd[2], 0);
        di.write32(0x14, mar, 0);
        di.write32(0x18, len, 0);
        di.write32(0x1C, cr | CR_TSTART, 1000);
        // Not done before its time; done after.
        di.tick(1000, ram);
        assert_eq!(di.read32(0x1C) & CR_TSTART, CR_TSTART);
        let at = di.pending.unwrap();
        di.tick(at, ram);
        assert_eq!(di.read32(0x1C) & CR_TSTART, 0);
        at - 1000
    }

    #[test]
    fn disc_id_read_and_interrupt() {
        let mut di = drive();
        let mut ram = vec![0u8; 0x1000];
        di.write32(0x00, sr::TCINTMASK, 0);
        let took = run(&mut di, &mut ram, [0xA800_0040, 0, 0x20], 0x100, 0x20, 2);
        assert_eq!(took, LATENCY_CYCLES + 32 * 486_000_000 / BYTES_PER_SECOND);
        assert_eq!(&ram[0x100..0x106], b"MNGE01");
        assert!(di.interrupt());
        assert_eq!((di.read32(0x14), di.read32(0x18)), (0x120, 0), "DIMAR advanced, DILENGTH spent");
        di.write32(0x00, sr::TCINTMASK | sr::TCINT, 0);
        assert!(!di.interrupt());
    }

    #[test]
    fn sector_read_and_errors() {
        let mut di = drive();
        let mut ram = vec![0u8; 0x1000];
        // The disc header's magic word at 1Ch, read as part of the first 40h bytes (offset >> 2).
        run(&mut di, &mut ram, [0xA800_0000, 0, 0x40], 0x200, 0x40, 2);
        assert_eq!(&ram[0x21C..0x220], &[0xC2, 0x33, 0x9F, 0x3D]);
        // Past the end: a device error, and E0h reports it.
        di.write32(0x00, sr::DEINTMASK, 0);
        run(&mut di, &mut ram, [0xA800_0000, 0x4000_0000, 0x20], 0x200, 0x20, 2);
        assert_ne!(di.read32(0x00) & sr::DEINT, 0);
        assert!(di.interrupt());
        run(&mut di, &mut ram, [0xE000_0000, 0, 0], 0, 0, 0);
        assert_eq!(di.read32(0x20), ERR_OUT_OF_RANGE);
        // An unknown command.
        run(&mut di, &mut ram, [0x7700_0000, 0, 0], 0, 0, 0);
        run(&mut di, &mut ram, [0xE000_0000, 0, 0], 0, 0, 0);
        assert_eq!(di.read32(0x20), ERR_INVALID_COMMAND);
    }

    #[test]
    fn the_cover_opens_and_closes() {
        let mut di = drive();
        let mut ram = vec![0u8; 0x1000];
        di.write32(0x04, cvr::CVRINTMASK, 0);
        di.set_cover(true);
        assert_eq!(di.read32(0x04) & (cvr::OPEN | cvr::CVRINT), cvr::OPEN | cvr::CVRINT);
        assert!(di.interrupt());
        di.write32(0x04, cvr::CVRINTMASK | cvr::CVRINT, 0);
        assert!(!di.interrupt() && di.cover_open(), "the acknowledge keeps the cover's state");
        run(&mut di, &mut ram, [0xA800_0040, 0, 0x20], 0x100, 0x20, 2);
        assert_ne!(di.read32(0x00) & sr::DEINT, 0, "no read with the cover open");
        run(&mut di, &mut ram, [0xE000_0000, 0, 0], 0, 0, 0);
        assert_eq!(di.read32(0x20), ERR_COVER_OPEN);
        di.set_cover(true);
        assert!(!di.interrupt(), "no change, no interrupt");
        di.set_cover(false);
        assert!(di.interrupt() && !di.cover_open());
        run(&mut di, &mut ram, [0xA800_0040, 0, 0x20], 0x100, 0x20, 2);
        assert_eq!(&ram[0x100..0x106], b"MNGE01");
    }
}

// The disc itself is not state: a state names its game, and loads only into a machine with it.
crate::fields!(Di { sr, cvr, cmd, mar, len, cr, imm, error, pending, commands, stream });
