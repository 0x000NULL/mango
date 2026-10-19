//! Memory cards (YAGCD 10.7), on EXI channels 0 (slot A) and 1 (slot B), device 0.
//!
//! A Memory Card 2043: 16 MB of flash, 8 KB sectors, written 128 bytes at a time. Each select
//! carries one command, its arguments and its data, byte by byte:
//! - `00 00`, then the EXI device ID (YAGCD 10.2: 00000080h for a 2043);
//! - `85 00`, then the card's two-byte ID; `83 00`, then the status byte; `89`: clear status;
//! - `52` and four address bytes and four dummy bytes, then data from that offset;
//! - `F1` and two sector address bytes: erase that 8 KB sector (to FFh);
//! - `F2` and four address bytes, then up to 128 bytes to write there;
//! - `F4 00 00`: erase the whole card;
//! - `81 xx` (not in YAGCD; determined by testing, CLEAN-ROOM): bit 0 of xx enables the
//!   card's interrupt, raised on the channel's EXI line when an erase or a write completes.
//!
//! Erases and writes take effect when the command ends (the card is deselected) and complete at
//! once, so the status always reads ready. The address bytes are YAGCD's: `(a >> 17) & 7Fh`,
//! `(a >> 9) & FFh`, `(a >> 7) & 3`, `a & 7Fh`. Values YAGCD leaves open are our choices
//! (CLEAN-ROOM): the card ID reads 0000h. Other commands are logged and ignored.
//!
//! The unlock (CLEAN-ROOM): a card starts locked, its status
//! without bit 40h. The library then sends four `52` commands (a challenge read, a read of the
//! reply, and the two halves of an answer a DSP task computes) and requires 40h after them. Only
//! the card judges the answer, so this card accepts any: once four `52` commands have ended
//! while it is locked, it is unlocked until it is removed.
//!
//! The reply read gives the library the card's ID: it descrambles the reply's first three words
//! with a keystream it derives from its challenge, and keeps them (SRAM's Flash ID, the header's
//! serial after a format). So the card answers its ID scrambled with the same keystream, which it
//! derives from the challenge it received (`unlock_stream`); every unlock then gives the library
//! the same ID, whatever its challenge. The ID is ours: zero for every card. The challenge read
//! itself answers zeros.
//!
//! The image belongs to the frontend (one file per slot, flushed when `dirty`), not to save
//! states: loading a state never rolls a card back. Its command state is in the state.

/// Bytes in a Memory Card 2043.
pub const CARD_SIZE: usize = 16 * 1024 * 1024;
const SECTOR: usize = 8 * 1024;
/// YAGCD 10.2's ID for a Memory Card 2043.
pub const CARD_2043_ID: u32 = 0x0000_0080;
/// The status byte: bit 0, ready; bit 6, unlocked.
const READY: u8 = 0x01;
const UNLOCKED: u8 = 0x40;
/// The `52` commands of the unlock exchange.
const UNLOCK_STEPS: u8 = 4;
/// The card's ID as the unlock gives it to the library (our choice: the same for every card).
const CARD_ID: [u32; 3] = [0; 3];

/// One step of the unlock's keystream generator to the right (the challenge phase): the
/// feedback is the complement of bits 0, 7, 15 and 23 XORed, and enters at bit 30, ORed with
/// what shifts down (which only differs from a plain shift while bit 31 is set).
fn step_right(s: u32) -> u32 {
    let fb = !(s ^ s >> 7 ^ s >> 15 ^ s >> 23) & 1;
    s >> 1 | fb << 30
}

/// One step to the left (the reply phase): the complement of bits 31, 24, 16 and 8 XORed,
/// entering at bit 1, ORed with what shifts up.
fn step_left(s: u32) -> u32 {
    let fb = !(s ^ s << 7 ^ s << 15 ^ s << 23) >> 31;
    s << 1 | fb << 1
}

/// The keystream for the reply's first three words, from the challenge read: its four address
/// bytes (bits 29-30, 21-28, 19-20 and 12-18 of the challenge; its bit 31 is not sent and is
/// taken as 0) and the bytes it read, as the card library derives it
/// (CLEAN-ROOM): 8n + 1 steps to the right from the challenge, the next feedback bit ORed into
/// bit 31, the bits reversed; each later word's key is 32 steps to the left from the last,
/// with the next feedback bit ORed into bit 0.
pub fn unlock_stream(addr: &[u8], read: usize) -> [u32; 3] {
    let challenge = (addr[0] as u32 & 3) << 29 | (addr[1] as u32) << 21 | (addr[2] as u32 & 3) << 19 | (addr[3] as u32 & 0x7F) << 12;
    let mut s = challenge;
    for _ in 0..8 * read + 1 {
        s = step_right(s);
    }
    s |= (step_right(s) >> 30 & 1) << 31;
    let mut key = [s.reverse_bits(), 0, 0];
    for w in 1..3 {
        let mut s = key[w - 1];
        for _ in 0..32 {
            s = step_left(s);
        }
        key[w] = s | (step_left(s) >> 1 & 1);
    }
    key
}

/// A card's image.
#[derive(Clone, Debug)]
pub struct CardImage {
    pub data: Vec<u8>,
    /// Written since the frontend last saved it.
    pub dirty: bool,
}

impl CardImage {
    /// A blank card, as flash comes erased: all FFh (the title formats it).
    pub fn blank() -> Self {
        CardImage { data: vec![0xFF; CARD_SIZE], dirty: false }
    }

    /// An image read back from a file; one of the wrong size is refused.
    pub fn from_bytes(data: Vec<u8>) -> Option<Self> {
        (data.len() == CARD_SIZE).then_some(CardImage { data, dirty: false })
    }
}

/// One command's progress on the card's side of the bus.
#[derive(Clone, Debug, Default)]
pub struct CardBus {
    /// The bytes sent this select (the command and its arguments, then write data).
    sent: Vec<u8>,
    /// Bytes exchanged this select.
    at: u32,
    status: u8,
    /// `52` commands ended while locked: the card is unlocked at UNLOCK_STEPS.
    unlock: u8,
    /// The reply's keystream, from the challenge read (`unlock_stream`).
    stream: [u32; 3],
    /// `81`'s enable: an erase or write that completes raises the EXI interrupt.
    irq: bool,
    /// Commands seen that the card ignores (a probe's log: first byte, count).
    pub unknown: Vec<(u8, u32)>,
    /// When set, every command as it ends: its first bytes sent and the bytes exchanged (probes).
    pub trace: Option<Vec<(Vec<u8>, u32)>>,
}

crate::fields!(CardBus { sent, at, status, unlock, stream, irq });

fn address(b: &[u8]) -> usize {
    ((b[0] as usize & 0x7F) << 17) | ((b[1] as usize) << 9) | ((b[2] as usize & 3) << 7) | (b[3] as usize & 0x7F)
}

impl CardBus {
    pub fn new() -> Self {
        CardBus { status: READY, ..Default::default() }
    }

    /// Whether the unlock exchange has completed.
    pub fn unlocked(&self) -> bool {
        self.unlock >= UNLOCK_STEPS
    }

    /// One byte each way during a select.
    pub fn exchange(&mut self, image: &mut CardImage, send: Option<u8>) -> u8 {
        let i = self.at as usize;
        self.at += 1;
        if let Some(b) = send {
            if self.sent.len() < 4096 {
                self.sent.push(b);
            }
        }
        let Some(&cmd) = self.sent.first() else { return 0xFF };
        match cmd {
            0x00 if i >= 2 => CARD_2043_ID.to_be_bytes()[(i - 2) % 4],
            0x85 if i >= 2 => 0x00,
            0x83 if i >= 2 => self.status | if self.unlocked() { UNLOCKED } else { 0 },
            // While locked the reads are the unlock exchange's: the reply read gives the ID.
            0x52 if i >= 9 && !self.unlocked() => match (self.unlock, (i - 9) / 4) {
                (1, w @ 0..3) => ((CARD_ID[w] ^ self.stream[w]) >> (24 - 8 * ((i - 9) % 4))) as u8,
                _ => 0,
            },
            0x52 if i >= 9 && self.sent.len() >= 5 => image.data[(address(&self.sent[1..5]) + i - 9) % CARD_SIZE],
            _ => 0xFF,
        }
    }

    /// The card is deselected: the command ends, and an erase or write takes effect. Returns
    /// whether the card raises its interrupt (an erase or write completed with `81` enabling it).
    pub fn end(&mut self, image: &mut CardImage) -> bool {
        let sent = std::mem::take(&mut self.sent);
        if let Some(t) = &mut self.trace {
            t.push((sent.iter().take(9).copied().collect(), self.at));
        }
        let exchanged = std::mem::take(&mut self.at) as usize;
        let Some(&cmd) = sent.first() else { return false };
        match cmd {
            0x81 if sent.len() >= 2 => self.irq = sent[1] & 1 != 0,
            0x52 if !self.unlocked() => {
                if self.unlock == 0 && sent.len() >= 5 {
                    self.stream = unlock_stream(&sent[1..5], exchanged.saturating_sub(9));
                }
                self.unlock += 1;
            }
            0x00 | 0x83 | 0x85 | 0x52 => {}
            0x89 => self.status = READY,
            0xF1 if sent.len() >= 3 => {
                let at = (((sent[1] as usize & 0x7F) << 17) | ((sent[2] as usize) << 9)) % CARD_SIZE & !(SECTOR - 1);
                image.data[at..at + SECTOR].fill(0xFF);
                image.dirty = true;
                return self.irq;
            }
            0xF2 if sent.len() >= 5 => {
                let base = address(&sent[1..5]);
                // A write stays within its 128-byte page.
                let page = base & !0x7F;
                for (k, &b) in sent[5..].iter().take(0x80).enumerate() {
                    image.data[(page + ((base + k) & 0x7F)) % CARD_SIZE] = b;
                }
                image.dirty = true;
                return self.irq;
            }
            0xF4 if sent.len() >= 3 => {
                image.data.fill(0xFF);
                image.dirty = true;
                return self.irq;
            }
            _ => match self.unknown.iter_mut().find(|(c, _)| *c == cmd) {
                Some((_, n)) => *n += 1,
                None => self.unknown.push((cmd, 1)),
            },
        }
        false
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn command(bus: &mut CardBus, card: &mut CardImage, out: &[u8], read: usize) -> Vec<u8> {
        for &b in out {
            bus.exchange(card, Some(b));
        }
        let got = (0..read).map(|_| bus.exchange(card, None)).collect();
        let _ = bus.end(card);
        got
    }

    /// The four `52` commands of the unlock exchange (as Melee's library sends them).
    fn unlock(bus: &mut CardBus, card: &mut CardImage) {
        command(bus, card, &[0x52, 0x03, 0xFF, 0x01, 0x49, 0, 0, 0, 0], 27);
        command(bus, card, &[0x52, 0, 0, 0, 0, 0, 0, 0, 0], 48);
        command(bus, card, &[0x52, 0x12, 0x34, 0, 0, 0, 0, 0, 0], 4);
        command(bus, card, &[0x52, 0x56, 0x78, 0, 0, 0, 0, 0, 0], 4);
        assert!(bus.unlocked());
    }

    #[test]
    fn a_card_identifies_writes_reads_and_erases() {
        let mut card = CardImage::blank();
        let mut bus = CardBus::new();
        assert_eq!(command(&mut bus, &mut card, &[0, 0], 4), CARD_2043_ID.to_be_bytes());
        assert_eq!(command(&mut bus, &mut card, &[0x83, 0], 1), [READY]);
        // block reads once unlocked, as every title does first
        unlock(&mut bus, &mut card);
        // Write 128 bytes at 2000h + 80h (sector 1, page 1), then read them back.
        let a = 0x2080usize;
        let addr = [((a >> 17) & 0x7F) as u8, ((a >> 9) & 0xFF) as u8, ((a >> 7) & 3) as u8, (a & 0x7F) as u8];
        let data: Vec<u8> = (0..128).map(|i| i as u8).collect();
        let mut out = vec![0xF2];
        out.extend_from_slice(&addr);
        out.extend_from_slice(&data);
        command(&mut bus, &mut card, &out, 0);
        assert!(card.dirty);
        let mut rd = vec![0x52];
        rd.extend_from_slice(&addr);
        rd.extend_from_slice(&[0; 4]);
        assert_eq!(command(&mut bus, &mut card, &rd, 128), data);
        // Erase sector 1: FFh again.
        command(&mut bus, &mut card, &[0xF1, ((a >> 17) & 0x7F) as u8, ((a >> 9) & 0xFF) as u8], 0);
        assert_eq!(command(&mut bus, &mut card, &rd, 4), [0xFF; 4]);
    }

    /// Melee's unlock as its library runs it (CLEAN-ROOM): status clear and read (locked), a
    /// challenge read, a read in the unlock form, the answer's two halves, then 40h. Clearing
    /// the status keeps it unlocked; a new card (removal) starts locked again.
    #[test]
    fn the_card_unlocks_after_the_exchange() {
        let mut card = CardImage::blank();
        let mut bus = CardBus::new();
        command(&mut bus, &mut card, &[0x89], 0);
        assert_eq!(command(&mut bus, &mut card, &[0x83, 0], 1), [READY]);
        command(&mut bus, &mut card, &[0x52, 0x03, 0xFF, 0x01, 0x49, 0, 0, 0, 0], 27);
        command(&mut bus, &mut card, &[0x52, 0, 0, 0, 0, 0, 0, 0, 0], 48);
        command(&mut bus, &mut card, &[0x52, 0x12, 0x34, 0, 0, 0, 0, 0, 0], 4);
        assert_eq!(command(&mut bus, &mut card, &[0x83, 0], 1), [READY], "not before the answer's second half");
        command(&mut bus, &mut card, &[0x52, 0x56, 0x78, 0, 0, 0, 0, 0, 0], 4);
        assert_eq!(command(&mut bus, &mut card, &[0x83, 0], 1), [READY | UNLOCKED]);
        command(&mut bus, &mut card, &[0x89], 0);
        assert_eq!(command(&mut bus, &mut card, &[0x83, 0], 1), [READY | UNLOCKED]);
        // Reads after the unlock are block reads, and the count stops.
        assert_eq!(command(&mut bus, &mut card, &[0x52, 0, 0, 0, 0, 0, 0, 0, 0], 4), [0xFF; 4]);
        assert_eq!(bus.unlock, UNLOCK_STEPS);
        assert_eq!(command(&mut CardBus::new(), &mut card, &[0x83, 0], 1), [READY]);
    }

    /// What the library makes of the reply read (CLEAN-ROOM): each of the
    /// first three words XORed with the keystream of its own challenge. Two unlocks with different
    /// challenges and lengths give it the same ID, the card's.
    #[test]
    fn every_challenge_gives_the_library_the_same_id() {
        let ids: Vec<[u32; 3]> = [([3u8, 0xFF, 1, 0x49], 27usize), ([3, 0xFF, 1, 0x12], 9), ([3, 0xFE, 2, 0x7F], 32)]
            .iter()
            .map(|(addr, read)| {
                let mut card = CardImage::blank();
                let mut bus = CardBus::new();
                let mut challenge = vec![0x52];
                challenge.extend_from_slice(addr);
                challenge.extend_from_slice(&[0; 4]);
                assert_eq!(command(&mut bus, &mut card, &challenge, *read), vec![0; *read], "the challenge read answers zeros");
                let reply = command(&mut bus, &mut card, &[0x52, 0, 0, 0, 0, 0, 0, 0, 0], 48);
                let key = unlock_stream(addr, *read);
                let mut id = [0u32; 3];
                for (w, k) in id.iter_mut().zip(key) {
                    *w = k;
                }
                for (w, id) in id.iter_mut().enumerate() {
                    *id ^= u32::from_be_bytes(reply[4 * w..4 * w + 4].try_into().unwrap());
                }
                id
            })
            .collect();
        assert!(ids.iter().all(|id| *id == CARD_ID), "{ids:x?}");
        // and the keystreams themselves differ, so the card did the work
        assert_ne!(unlock_stream(&[3, 0xFF, 1, 0x49], 27), unlock_stream(&[3, 0xFF, 1, 0x12], 9));
    }

    /// `81 01`: an erase or a write then raises the interrupt
    /// when it completes; reads and status commands never do, nor anything after `81 00`.
    #[test]
    fn erases_and_writes_interrupt_once_enabled() {
        let mut card = CardImage::blank();
        let mut bus = CardBus::new();
        let mut end = |bus: &mut CardBus, out: &[u8]| {
            for &b in out {
                bus.exchange(&mut card, Some(b));
            }
            bus.end(&mut card)
        };
        assert!(!end(&mut bus, &[0xF1, 0, 0]), "not before 81 01");
        assert!(!end(&mut bus, &[0x81, 0x01]));
        assert!(end(&mut bus, &[0xF1, 0, 0]));
        assert!(end(&mut bus, &[0xF2, 0, 0, 0, 0, 1, 2, 3]));
        assert!(end(&mut bus, &[0xF4, 0, 0]));
        assert!(!end(&mut bus, &[0x52, 0, 0, 0, 0, 0, 0, 0, 0]));
        assert!(!end(&mut bus, &[0x83, 0]));
        assert!(!end(&mut bus, &[0x81, 0x00]));
        assert!(!end(&mut bus, &[0xF1, 0, 0]));
    }
}
