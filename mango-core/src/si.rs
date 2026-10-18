//! The serial interface (YAGCD 5.8) and the Joy-bus devices behind it (YAGCD chapter 9).
//!
//! Four channels: each with a command output buffer and an 8-byte input buffer that polling fills,
//! plus a 128-byte communication buffer for COM transfers (a command out, a reply in). COM
//! transfers complete at once, inside the write that starts them; polling happens at the start of
//! each video field for every enabled channel (YAGCD: "polling begins at vsync"; one poll a field,
//! whatever SIPOLL's X/Y ask for). Our choices: CLEAN-ROOM.
//!
//! Devices: port 1 holds a standard controller (ID 0900h, YAGCD 9.1) whose state the frontend sets
//! (`pads`); until then it reads neutral. Ports 2-4 are empty: a transfer to them is a no-response
//! error.

pub const SI_BASE: u32 = 0x0C00_6400;
pub const SI_SIZE: u32 = 0x100;

/// SICOMCSR bits.
mod com {
    pub const TSTART: u32 = 1 << 0;
    pub const RDSTINTMSK: u32 = 1 << 27;
    pub const RDSTINT: u32 = 1 << 28;
    pub const COMERR: u32 = 1 << 29;
    pub const TCINTMSK: u32 = 1 << 30;
    pub const TCINT: u32 = 1 << 31;
}

/// SISR, per channel n the 6 bits at 24 - 8n: RDST 5, WRST 4, NOREP 3, COLL 2, OVRUN 1, UNRUN 0.
const RDST: u32 = 1 << 5;
const NOREP: u32 = 1 << 3;
const SISR_ERRORS: u32 = 0x0F;

fn sisr_shift(n: usize) -> u32 {
    24 - 8 * n as u32
}

/// A standard controller's state, as the poll reply carries it (YAGCD 9.2.2).
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Pad {
    /// Buttons: bits 0-12 of the first input word's upper half (Start 12, Y 11, X 10, B 9, A 8,
    /// L 6, R 5, Z 4, up 3, down 2, right 1, left 0).
    pub buttons: u16,
    pub stick: (u8, u8),
    pub c_stick: (u8, u8),
    pub triggers: (u8, u8),
}

impl Default for Pad {
    fn default() -> Self {
        Pad { buttons: 0, stick: (0x80, 0x80), c_stick: (0x80, 0x80), triggers: (0, 0) }
    }
}

#[derive(Clone, Debug)]
pub struct Si {
    outbuf: [u32; 4],
    inbuf: [(u32, u32); 4],
    poll: u32,
    comcsr: u32,
    sisr: u32,
    exilk: u32,
    buffer: [u8; 128],
    /// The controllers in ports 1-4 (`None`: empty).
    pub pads: [Option<Pad>; 4],
}

impl Default for Si {
    fn default() -> Self {
        Self::new()
    }
}

impl Si {
    pub fn new() -> Self {
        Si {
            outbuf: [0; 4],
            inbuf: [(0, 0); 4],
            poll: 0,
            comcsr: 0,
            sisr: 0,
            exilk: 0,
            buffer: [0; 128],
            pads: [Some(Pad::default()), None, None, None],
        }
    }

    pub fn interrupt(&self) -> bool {
        let c = self.comcsr;
        (c & com::TCINT != 0 && c & com::TCINTMSK != 0) || (c & com::RDSTINT != 0 && c & com::RDSTINTMSK != 0)
    }

    pub fn read32(&mut self, off: u32) -> u32 {
        match off & !3 {
            o if o < 0x30 => {
                let n = (o / 12) as usize;
                match o % 12 {
                    0 => self.outbuf[n],
                    4 => {
                        // Reading the high half takes the new data.
                        self.sisr &= !(RDST << sisr_shift(n));
                        self.update_rdstint();
                        self.inbuf[n].0
                    }
                    _ => self.inbuf[n].1,
                }
            }
            0x30 => self.poll,
            0x34 => self.comcsr,
            0x38 => self.sisr,
            0x3C => self.exilk,
            o if (0x80..0x100).contains(&o) => {
                let i = (o - 0x80) as usize;
                u32::from_be_bytes(self.buffer[i..i + 4].try_into().unwrap())
            }
            _ => 0,
        }
    }

    pub fn write32(&mut self, off: u32, v: u32) {
        match off & !3 {
            o if o < 0x30 => {
                if o % 12 == 0 {
                    self.outbuf[(o / 12) as usize] = v & 0x00FF_FFFF;
                }
            }
            0x30 => self.poll = v & 0x03FF_FFFF,
            0x34 => {
                // TCINT clears on a 1; RDSTINT follows the SISR; the rest is control.
                let tc = self.comcsr & com::TCINT & !v;
                let keep = !(com::TCINT | com::RDSTINT | com::COMERR | com::TSTART);
                self.comcsr = (v & keep) | tc | (self.comcsr & (com::RDSTINT | com::COMERR));
                if v & com::TSTART != 0 {
                    self.com_transfer();
                }
            }
            0x38 => {
                // Error bits clear on a 1; WR (bit 31) copies the output buffers, at once here.
                let clear = v & (0..4).fold(0, |m, n| m | SISR_ERRORS << sisr_shift(n));
                self.sisr &= !clear & !(1 << 31);
            }
            0x3C => self.exilk = v & 0x8000_0000,
            o if (0x80..0x100).contains(&o) => {
                let i = (o - 0x80) as usize;
                self.buffer[i..i + 4].copy_from_slice(&v.to_be_bytes());
            }
            _ => {}
        }
    }

    fn update_rdstint(&mut self) {
        let any = (0..4).any(|n| self.sisr & (RDST << sisr_shift(n)) != 0);
        if any { self.comcsr |= com::RDSTINT } else { self.comcsr &= !com::RDSTINT }
    }

    /// A COM transfer: OUTLNGTH bytes of the buffer to the channel's device, its reply of
    /// INLNGTH bytes back into the buffer (0 means 128 for both).
    fn com_transfer(&mut self) {
        let n = ((self.comcsr >> 1) & 3) as usize;
        let len = |field: u32| if field == 0 { 128 } else { field as usize };
        let out_len = len((self.comcsr >> 16) & 0x7F);
        let in_len = len((self.comcsr >> 8) & 0x7F);
        let command = self.buffer[..out_len].to_vec();
        match self.reply(n, &command) {
            Some(reply) => {
                let k = reply.len().min(in_len);
                self.buffer[..k].copy_from_slice(&reply[..k]);
                self.comcsr &= !com::COMERR;
            }
            None => {
                self.sisr |= NOREP << sisr_shift(n);
                self.comcsr |= com::COMERR;
            }
        }
        self.comcsr = (self.comcsr & !com::TSTART) | com::TCINT;
    }

    /// The device's reply to a command, `None` when the port is empty.
    fn reply(&self, n: usize, command: &[u8]) -> Option<Vec<u8>> {
        let pad = self.pads[n]?;
        Some(match command.first().copied().unwrap_or(0) {
            // ID and status (YAGCD 9.1): a standard controller, 0900h, status 0.
            0x00 | 0xFF => vec![0x09, 0x00, 0x00],
            // Origins and calibrate (YAGCD 9.2.1): the neutral state the poll reply is read
            // against: buttons, both sticks, both triggers, two zero bytes (our choice).
            0x41 | 0x42 => {
                let p = Pad::default();
                vec![0x00, 0x00, p.stick.0, p.stick.1, p.c_stick.0, p.c_stick.1, p.triggers.0, p.triggers.1, 0, 0]
            }
            // A poll command sent as a COM transfer: the 8-byte state.
            0x40 => {
                let (h, l) = poll_words(&pad);
                [h.to_be_bytes(), l.to_be_bytes()].concat()
            }
            _ => vec![0; 3],
        })
    }

    /// Whether the title runs port `n`'s rumble motor: bit 0 of its output command (YAGCD
    /// 9.2.3/9.2.4, 00400001h on, 00400000h off), with a controller there.
    pub fn rumble(&self, n: usize) -> bool {
        self.pads[n].is_some() && self.outbuf[n] & 1 != 0
    }

    /// One poll of every enabled channel (SIPOLL EN, bits 4-7: bit 7 is channel 0), at the start
    /// of a field.
    pub fn vblank(&mut self) {
        for n in 0..4 {
            if self.poll & (0x80 >> n) == 0 {
                continue;
            }
            match self.pads[n] {
                Some(pad) => {
                    self.inbuf[n] = poll_words(&pad);
                    self.sisr |= RDST << sisr_shift(n);
                }
                None => {
                    // ERRSTAT and ERRLATCH (YAGCD 5.8), and the no-response error.
                    self.inbuf[n].0 |= 0xC000_0000;
                    self.sisr |= NOREP << sisr_shift(n);
                }
            }
        }
        self.update_rdstint();
    }
}

/// The two input words of a poll (YAGCD 9.2.2).
fn poll_words(p: &Pad) -> (u32, u32) {
    let high = ((p.buttons as u32 & 0x1FFF) << 16) | (p.stick.0 as u32) << 8 | p.stick.1 as u32;
    let low = (p.c_stick.0 as u32) << 24 | (p.c_stick.1 as u32) << 16 | (p.triggers.0 as u32) << 8 | p.triggers.1 as u32;
    (high, low)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn id_command_and_empty_port() {
        let mut si = Si::new();
        si.write32(0x80, 0x0000_0000);
        // Channel 0, out 1, in 3, TCINT enabled, start.
        si.write32(0x34, com::TCINTMSK | (1 << 16) | (3 << 8) | com::TSTART);
        assert_eq!(si.read32(0x34) & (com::TSTART | com::TCINT), com::TCINT);
        assert!(si.interrupt());
        assert_eq!(si.read32(0x80) >> 8, 0x0009_0000);
        si.write32(0x34, com::TCINT);
        assert!(!si.interrupt());
        // Channel 1 is empty: no response.
        si.write32(0x34, (1 << 16) | (3 << 8) | (1 << 1) | com::TSTART);
        assert_ne!(si.read32(0x38) & (NOREP << 16), 0);
        assert_ne!(si.read32(0x34) & com::COMERR, 0);
        si.write32(0x38, NOREP << 16);
        assert_eq!(si.read32(0x38) & (NOREP << 16), 0);
    }

    #[test]
    fn the_motor_follows_the_output_command() {
        let mut si = Si::new();
        assert!(!si.rumble(0));
        si.write32(0x00, 0x0040_0001);
        assert!(si.rumble(0));
        si.write32(0x00, 0x0040_0000);
        assert!(!si.rumble(0));
        // No controller in port 2: no motor.
        si.write32(0x0C, 0x0040_0001);
        assert!(!si.rumble(1));
    }

    #[test]
    fn polling_fills_the_input_buffer() {
        let mut si = Si::new();
        si.pads[0] = Some(Pad { buttons: 1 << 12, ..Pad::default() });
        si.write32(0x00, 0x0040_0300);
        si.write32(0x30, 0xC0 << 0 | (7 << 16) | (1 << 8));
        si.write32(0x34, com::RDSTINTMSK);
        si.vblank();
        assert!(si.interrupt());
        assert_eq!(si.read32(0x04), 0x1000_8080);
        assert_eq!(si.read32(0x08), 0x8080_0000);
        assert!(!si.interrupt(), "reading the buffer clears RDST");
        // Channel 1 enabled but empty: an error latched.
        assert_ne!(si.read32(0x10) & 0xC000_0000, 0);
    }
}

crate::fields!(Pad { buttons, stick, c_stick, triggers });
crate::fields!(Si { outbuf, inbuf, poll, comcsr, sisr, exilk, buffer, pads });
