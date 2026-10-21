//! The external interface (YAGCD 5.9, chapter 10): three channels of five registers at 0C006800h,
//! immediate and DMA transfers, and the devices behind them.
//!
//! Devices: channel 0 device 1 is the IPL chip, one device at four address ranges (YAGCD 10.1):
//! the mask ROM (we have no IPL, so it reads as zeros but for our substitute font), the RTC, the
//! 64-byte SRAM and the UART (whose writes are kept as a debug log). The memory card slots
//! (channel 0 and 1, device 0) hold the frontend's cards (`card`), shown by EXT; serial port 1
//! and channel 2's AD16 are empty. An absent device reads zeros. Transfers complete at once,
//! inside the write that starts them. Each choice is in CLEAN-ROOM.

/// The register block's physical base.
pub const EXI_BASE: u32 = 0x0C00_6800;
pub const EXI_SIZE: u32 = 0x40;

/// EXInCSR bits (YAGCD 5.9).
pub mod csr {
    pub const EXIINTMASK: u32 = 1 << 0;
    pub const EXIINT: u32 = 1 << 1;
    pub const TCINTMASK: u32 = 1 << 2;
    pub const TCINT: u32 = 1 << 3;
    pub const CLK: u32 = 7 << 4;
    pub const CS: u32 = 7 << 7;
    pub const EXTINTMASK: u32 = 1 << 10;
    pub const EXTINT: u32 = 1 << 11;
    pub const EXT: u32 = 1 << 12;
    pub const ROMDIS: u32 = 1 << 13;
    /// Interrupt status bits: a 1 written clears them.
    pub const STATUS: u32 = EXIINT | TCINT | EXTINT;
}

/// EXInCR bits.
const CR_TSTART: u32 = 1 << 0;
const CR_DMA: u32 = 1 << 1;

/// The IPL chip's address ranges, as the command word's address field (command >> 6).
const RTC_ADDRESS: u32 = 0x20000000 >> 6;
const SRAM_ADDRESS: u32 = 0x20000100 >> 6;
const UART_ADDRESS: u32 = 0x20010000 >> 6;
const ROM_SIZE: u32 = 0x20_0000;
pub const SRAM_SIZE: usize = 64;

/// Seconds from 2000-01-01 00:00 to 2026-10-16 00:00, the RTC's value at power-on: a fixed date
/// keeps runs deterministic (our choice; the frontend may set it from the host clock later).
pub const RTC_DEFAULT: u32 = 845_510_400;

#[derive(Clone, Debug, Default)]
struct Channel {
    csr: u32,
    mar: u32,
    len: u32,
    cr: u32,
    data: u32,
}

/// The IPL chip's transfer state: the command word arrives first, then data at its address.
#[derive(Clone, Debug, Default)]
struct IplChip {
    command: Option<u32>,
    pending: Vec<u8>,
    offset: u32,
}

#[derive(Clone, Debug)]
pub struct Exi {
    ch: [Channel; 3],
    ipl: IplChip,
    pub sram: [u8; SRAM_SIZE],
    /// The RTC's seconds at power-on; the counter advances with emulated time.
    pub rtc_base: u32,
    /// Everything written to the UART (OS debug output on development units; nowhere on retail).
    pub uart: Vec<u8>,
    /// The cards in slots A and B (the frontend's; not in save states).
    pub cards: [Option<crate::card::CardImage>; 2],
    /// Each slot's command in progress.
    pub card_bus: [crate::card::CardBus; 2],
    /// A probe's own ROM font image in place of ours (perf/fontsize.rs; the emulator never sets
    /// it, and it is not in save states).
    pub rom_font: Option<Vec<u8>>,
}

impl Default for Exi {
    fn default() -> Self {
        Self::new()
    }
}

impl Exi {
    pub fn new() -> Self {
        Exi {
            ch: Default::default(),
            ipl: IplChip::default(),
            sram: default_sram(),
            rtc_base: RTC_DEFAULT,
            uart: Vec::new(),
            cards: [None, None],
            card_bus: [crate::card::CardBus::new(), crate::card::CardBus::new()],
            rom_font: None,
        }
    }

    /// Channel `n`'s CSR as the CPU reads it (probes).
    pub fn csr(&self, n: usize) -> u32 {
        self.ch[n].csr
    }

    /// Put a card in slot 0 (A) or 1 (B), raising the slot's EXTINT (a title watches for it).
    pub fn insert_card(&mut self, slot: usize, card: crate::card::CardImage) {
        self.cards[slot] = Some(card);
        self.card_bus[slot] = crate::card::CardBus::new();
        self.ch[slot].csr |= csr::EXTINT;
    }

    /// Take the card out of a slot, raising its EXTINT.
    pub fn eject_card(&mut self, slot: usize) -> Option<crate::card::CardImage> {
        let card = self.cards[slot].take();
        if card.is_some() {
            self.ch[slot].csr |= csr::EXTINT;
        }
        card
    }

    /// The EXI line into the PI: any channel with an enabled interrupt raised.
    pub fn interrupt(&self) -> bool {
        self.ch.iter().any(|c| {
            (c.csr & csr::EXIINT != 0 && c.csr & csr::EXIINTMASK != 0)
                || (c.csr & csr::TCINT != 0 && c.csr & csr::TCINTMASK != 0)
                || (c.csr & csr::EXTINT != 0 && c.csr & csr::EXTINTMASK != 0)
        })
    }

    pub fn read32(&self, off: u32) -> u32 {
        let (n, reg) = ((off / 0x14) as usize, off % 0x14);
        if n > 2 {
            return 0;
        }
        let c = &self.ch[n];
        // EXT: a card is in the slot.
        let ext = if n < 2 && self.cards[n].is_some() { csr::EXT } else { 0 };
        match reg & !3 {
            0x00 => c.csr | ext,
            0x04 => c.mar,
            0x08 => c.len,
            0x0C => c.cr,
            _ => c.data,
        }
    }

    /// The RAM a register write would DMA to or from (a TSTART with DMA set), for gx::pending.
    pub fn dma_range(&self, off: u32, v: u32) -> Option<(u32, u32)> {
        let (n, reg) = ((off / 0x14) as usize, off % 0x14);
        (n <= 2 && reg & !3 == 0x0C && v & CR_TSTART != 0 && v & CR_DMA != 0).then(|| (self.ch[n].mar, self.ch[n].len))
    }

    /// A register write; `ram` is main memory for DMA, `seconds` the emulated time since power-on.
    pub fn write32(&mut self, off: u32, v: u32, ram: &mut [u8], seconds: u32) {
        let (n, reg) = ((off / 0x14) as usize, off % 0x14);
        if n > 2 {
            return;
        }
        match reg & !3 {
            0x00 => {
                let c = &mut self.ch[n];
                let before = c.csr & csr::CS;
                // Status bits clear on a 1; EXT is read only; ROMDIS sticks once set.
                let status = c.csr & csr::STATUS & !v;
                let romdis = (c.csr | v) & csr::ROMDIS & if n == 0 { !0 } else { 0 };
                let keep = csr::EXIINTMASK | csr::TCINTMASK | csr::CLK | csr::CS | csr::EXTINTMASK;
                c.csr = (v & keep) | status | romdis;
                let after = c.csr & csr::CS;
                // Deselecting the IPL chip ends its command.
                if n == 0 && before == 1 << 8 && after != before {
                    self.ipl = IplChip::default();
                }
                // Deselecting a card ends its command (an erase or write takes effect).
                if n < 2 && before == 1 << 7 && after != before {
                    if let Some(card) = &mut self.cards[n] {
                        if self.card_bus[n].end(card) {
                            self.ch[n].csr |= csr::EXIINT;
                        }
                    }
                }
            }
            0x04 => self.ch[n].mar = v & 0x03FF_FFE0,
            0x08 => self.ch[n].len = v & 0x03FF_FFE0,
            0x0C => {
                self.ch[n].cr = v & 0x3F;
                if v & CR_TSTART != 0 {
                    self.transfer(n, ram, seconds);
                }
            }
            _ => self.ch[n].data = v,
        }
    }

    /// Run the transfer EXInCR describes, at once, then clear TSTART and raise TCINT.
    fn transfer(&mut self, n: usize, ram: &mut [u8], seconds: u32) {
        let c = self.ch[n].clone();
        let device = match (c.csr & csr::CS) >> 7 {
            1 => Some(0),
            2 => Some(1),
            4 => Some(2),
            _ => None,
        };
        let rw = (c.cr >> 2) & 3;
        if c.cr & CR_DMA != 0 {
            let (mar, len) = (c.mar as usize, c.len as usize);
            if mar + len <= ram.len() {
                match rw {
                    0 => {
                        for i in 0..len {
                            ram[mar + i] = self.exchange(n, device, None, seconds);
                        }
                    }
                    1 => {
                        for i in 0..len {
                            self.exchange(n, device, Some(ram[mar + i]), seconds);
                        }
                    }
                    _ => {} // read-and-write is invalid for DMA (YAGCD 5.9)
                }
            }
        } else {
            let bytes = ((c.cr >> 4) & 3) as usize + 1;
            let mut out = 0u32;
            for i in 0..bytes {
                let shift = 24 - 8 * i as u32;
                let send = if rw == 1 || rw == 2 { Some((c.data >> shift) as u8) } else { None };
                let got = self.exchange(n, device, send, seconds);
                if rw != 1 {
                    out |= (got as u32) << shift;
                }
            }
            if rw != 1 {
                self.ch[n].data = out;
            }
        }
        let ch = &mut self.ch[n];
        ch.cr &= !CR_TSTART;
        ch.csr |= csr::TCINT;
    }

    /// One byte each way between the channel and its selected device.
    fn exchange(&mut self, n: usize, device: Option<u32>, send: Option<u8>, seconds: u32) -> u8 {
        match (n, device) {
            (0, Some(1)) => self.ipl_byte(send, seconds),
            (0 | 1, Some(0)) => match &mut self.cards[n] {
                Some(card) => self.card_bus[n].exchange(card, send),
                None => 0,
            },
            _ => 0,
        }
    }

    /// The IPL chip: four bytes of command (bit 31 = write, the address in bits 6-30), then data.
    fn ipl_byte(&mut self, send: Option<u8>, seconds: u32) -> u8 {
        let Some(cmd) = self.ipl.command else {
            if let Some(b) = send {
                self.ipl.pending.push(b);
                if self.ipl.pending.len() == 4 {
                    let p = &self.ipl.pending;
                    self.ipl.command = Some(u32::from_be_bytes([p[0], p[1], p[2], p[3]]));
                    self.ipl.pending.clear();
                    self.ipl.offset = 0;
                }
            }
            return 0;
        };
        let write = cmd & 0x8000_0000 != 0;
        let address = (cmd & 0x7FFF_FFFF) >> 6;
        let i = self.ipl.offset;
        self.ipl.offset += 1;
        if address < ROM_SIZE {
            // The mask ROM: no IPL is ever loaded (CLEAN-ROOM), so it reads as zeros, except
            // where the system font lies: our substitute font (`font`).
            return match &self.rom_font {
                Some(f) => {
                    let at = (address + i).checked_sub(crate::font::ANSI_ADDRESS);
                    at.and_then(|j| f.get(j as usize)).copied().unwrap_or(0)
                }
                None => crate::font::rom_byte(address + i),
            };
        }
        if address == RTC_ADDRESS {
            let rtc = self.rtc_base.wrapping_add(seconds).to_be_bytes();
            if write {
                if let Some(b) = send {
                    let mut now = self.rtc_base.wrapping_add(seconds).to_be_bytes();
                    now[(i & 3) as usize] = b;
                    self.rtc_base = u32::from_be_bytes(now).wrapping_sub(seconds);
                }
                return 0;
            }
            return rtc[(i & 3) as usize];
        }
        // The address counts bytes: the RTC's four at 800000h, SRAM's 64 from 800004h.
        if (SRAM_ADDRESS..SRAM_ADDRESS + SRAM_SIZE as u32).contains(&address) {
            let at = ((address - SRAM_ADDRESS + i) as usize) % SRAM_SIZE;
            if write {
                if let Some(b) = send {
                    self.sram[at] = b;
                }
                return 0;
            }
            return self.sram[at];
        }
        if address == UART_ADDRESS {
            if write {
                if let Some(b) = send {
                    self.uart.push(b);
                }
            }
            return 0;
        }
        0
    }
}

/// A power-on SRAM (YAGCD 10.5.1): every bias and offset zero, English, the flags YAGCD lists
/// (bits 3 and 5 set) with stereo, valid checksums. Our choice: CLEAN-ROOM.
pub fn default_sram() -> [u8; SRAM_SIZE] {
    let mut s = [0u8; SRAM_SIZE];
    s[0x13] = 0x2C;
    let (c1, c2) = sram_checksums(&s);
    s[0..2].copy_from_slice(&c1.to_be_bytes());
    s[2..4].copy_from_slice(&c2.to_be_bytes());
    s
}

/// YAGCD 10.5.3: over the half-words 6-9 (bytes 0Ch-13h), a sum and a sum of complements.
pub fn sram_checksums(s: &[u8; SRAM_SIZE]) -> (u16, u16) {
    let (mut c1, mut c2) = (0u16, 0u16);
    for i in 0..4 {
        let w = u16::from_be_bytes([s[0x0C + 2 * i], s[0x0D + 2 * i]]);
        c1 = c1.wrapping_add(w);
        c2 = c2.wrapping_add(w ^ 0xFFFF);
    }
    (c1, c2)
}

#[cfg(test)]
mod tests {
    use super::*;

    const CS1: u32 = 2 << 7;

    fn imm(exi: &mut Exi, ram: &mut [u8], len: u32, rw: u32, data: u32) -> u32 {
        exi.write32(0x10, data, ram, 10);
        exi.write32(0x0C, ((len - 1) << 4) | (rw << 2) | CR_TSTART, ram, 10);
        assert_eq!(exi.read32(0x0C) & CR_TSTART, 0, "TSTART clears");
        exi.read32(0x10)
    }

    #[test]
    fn rtc_reads_seconds_since_2000() {
        let mut exi = Exi::new();
        let mut ram = vec![0u8; 0x1000];
        exi.write32(0x00, CS1 | (3 << 4), &mut ram, 10);
        imm(&mut exi, &mut ram, 4, 1, 0x2000_0000);
        assert_eq!(imm(&mut exi, &mut ram, 4, 0, 0), RTC_DEFAULT + 10);
        assert_ne!(exi.read32(0x00) & csr::TCINT, 0);
        // TCINT clears on a 1, and the line follows the mask.
        exi.write32(0x00, CS1 | csr::TCINTMASK, &mut ram, 10);
        assert!(exi.interrupt());
        exi.write32(0x00, CS1 | csr::TCINTMASK | csr::TCINT, &mut ram, 10);
        assert!(!exi.interrupt());
    }

    #[test]
    fn sram_dma_read_and_imm_write() {
        let mut exi = Exi::new();
        let mut ram = vec![0u8; 0x1000];
        exi.write32(0x00, CS1, &mut ram, 0);
        imm(&mut exi, &mut ram, 4, 1, 0x2000_0100);
        exi.write32(0x04, 0x100, &mut ram, 0);
        exi.write32(0x08, 64, &mut ram, 0);
        exi.write32(0x0C, CR_DMA | CR_TSTART, &mut ram, 0);
        assert_eq!(&ram[0x100..0x140], &default_sram()[..]);
        let (c1, c2) = sram_checksums(&exi.sram);
        assert_eq!(u16::from_be_bytes([ram[0x100], ram[0x101]]), c1);
        assert_eq!(u16::from_be_bytes([ram[0x102], ram[0x103]]), c2);
        // Deselect, then write the language byte through a fresh command.
        exi.write32(0x00, 0, &mut ram, 0);
        exi.write32(0x00, CS1, &mut ram, 0);
        imm(&mut exi, &mut ram, 4, 1, 0xA000_0100);
        imm(&mut exi, &mut ram, 4, 1, 0x1122_3344);
        assert_eq!(&exi.sram[0..4], &[0x11, 0x22, 0x33, 0x44]);
    }

    /// The mask ROM reads as zeros but for the substitute font, byte after byte from the
    /// command's address (F-Zero GX's loader: 100h bytes a DMA from 1FCF00h on).
    #[test]
    fn the_rom_font_reads_by_dma() {
        let mut exi = Exi::new();
        let mut ram = vec![0u8; 0x1000];
        for (at, want) in [(crate::font::ANSI_ADDRESS, &b"Yay0"[..]), (0x10_0000, &[0u8; 4][..])] {
            exi.write32(0x00, 0, &mut ram, 0);
            exi.write32(0x00, CS1, &mut ram, 0);
            imm(&mut exi, &mut ram, 4, 1, at << 6);
            exi.write32(0x04, 0x200, &mut ram, 0);
            exi.write32(0x08, 0x100, &mut ram, 0);
            exi.write32(0x0C, CR_DMA | CR_TSTART, &mut ram, 0);
            assert_eq!(&ram[0x200..0x204], want);
        }
        let all: Vec<u8> = (0..0x100).map(|i| crate::font::rom_byte(crate::font::ANSI_ADDRESS + 0x100 + i)).collect();
        exi.write32(0x00, 0, &mut ram, 0);
        exi.write32(0x00, CS1, &mut ram, 0);
        imm(&mut exi, &mut ram, 4, 1, (crate::font::ANSI_ADDRESS + 0x100) << 6);
        exi.write32(0x04, 0x200, &mut ram, 0);
        exi.write32(0x08, 0x100, &mut ram, 0);
        exi.write32(0x0C, CR_DMA | CR_TSTART, &mut ram, 0);
        assert_eq!(&ram[0x200..0x300], &all[..]);
    }

    #[test]
    fn uart_writes_are_logged_and_absent_devices_read_zero() {
        let mut exi = Exi::new();
        let mut ram = vec![0u8; 0x100];
        exi.write32(0x00, CS1, &mut ram, 0);
        imm(&mut exi, &mut ram, 4, 1, 0xA001_0000);
        imm(&mut exi, &mut ram, 2, 1, 0x6869_0000);
        assert_eq!(exi.uart, b"hi");
        // Memory card A: no device, no EXT.
        exi.write32(0x00, 1 << 7, &mut ram, 0);
        imm(&mut exi, &mut ram, 2, 1, 0);
        assert_eq!(imm(&mut exi, &mut ram, 4, 0, 0xFFFF_FFFF), 0);
        assert_eq!(exi.read32(0x00) & csr::EXT, 0);
    }
}

crate::fields!(Channel { csr, mar, len, cr, data });
crate::fields!(IplChip { command, pending, offset });
// The cards' images are the frontend's, not state: a loaded state never rolls a card back.
crate::fields!(Exi { ch, ipl, sram, rtc_base, uart, card_bus });
