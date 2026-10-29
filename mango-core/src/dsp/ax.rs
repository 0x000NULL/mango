//! The AX microcode family, HLE (Melee's 22f550c4a656ede8 and F-Zero GX's 78b0d72937588197: `Rev`).
//! The protocol and layouts come from black-box testing and from how the games' audio code drives
//! the DSP (CLEAN-ROOM "AX"), and the arithmetic is our own: the microcode is never read, so the sound
//! is right to the ear, not bit-exact.
//!
//! A command list is a run of big-endian 16-bit words, each command an id and its arguments
//! (32-bit addresses as two words, high first). One list is one frame: 160 samples at 32 kHz
//! (5 ms). The voices are mixed into nine buses (main, AUX A and AUX B, each left, right and
//! surround), the AUX buses go out to RAM for the CPU's effects and come back two frames later,
//! and the main bus is written as 16-bit stereo into the buffer the audio DMA plays.
//!
//! The parameter block (PB, 0xC0 bytes in RAM, one per voice, linked) is read each frame and the
//! fields the DSP owns are written back: the state, the volume and the mix volumes as they ramp,
//! the current address, the ADPCM state, the resampler's state and the last values sent to each
//! bus (the CPU ramps those out when a voice stops).

use super::adpcm;

/// Samples in a frame.
pub const FRAME: usize = 160;

/// The library revisions we know, by what their lists and parameter blocks need (CLEAN-ROOM "AX").
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Rev {
    /// Melee's: PB+0Ch's mixer flags are groups (bit 0 AUX A, bit 1 AUX B, bit 2 surround).
    Melee,
    /// F-Zero GX's: a flag a channel (main L/R/S 1/2/4, AUX A 10h/20h/80h, AUX B 200h/400h/1000h),
    /// command 12h each frame (four words), a
    /// parameter block of ECh bytes (the first C0h as Melee's; we follow +0 and write back C0h).
    FZero,
}

/// The buses, in the order the click-removal entries (command 00h) and PB+52h..62h use: main,
/// AUX A, AUX B, each left, right, surround.
const BUSES: usize = 9;

/// Parameter block offsets (bytes; CLEAN-ROOM).
mod pb {
    pub const NEXT: usize = 0x00;
    pub const MIXER_FLAGS: usize = 0x0C;
    pub const STATE: usize = 0x0E;
    /// Nine (volume, delta) pairs: main L, main R, AUX A L, AUX A R, AUX B L, AUX B R, then the
    /// three surround sends.
    pub const MIX: usize = 0x12;
    /// The last value each bus got from the voice, by bus group then channel (see `BUSES`).
    pub const LAST: usize = 0x52;
    pub const VOLUME: usize = 0x64;
    pub const VOLUME_DELTA: usize = 0x66;
    pub const LOOP: usize = 0x6E;
    pub const FORMAT: usize = 0x70;
    pub const LOOP_ADDR: usize = 0x72;
    pub const END_ADDR: usize = 0x76;
    pub const CUR_ADDR: usize = 0x7A;
    pub const COEFS: usize = 0x7E;
    pub const PRED_SCALE: usize = 0xA0;
    pub const HIST1: usize = 0xA2;
    pub const HIST2: usize = 0xA4;
    pub const RATIO: usize = 0xA6;
    /// Ours (the CPU only zeroes them): the resampler's fraction and its last four samples.
    pub const SRC_FRAC: usize = 0xAA;
    pub const SRC_HIST: usize = 0xAC;
    pub const LOOP_PRED_SCALE: usize = 0xB4;
    pub const LOOP_HIST1: usize = 0xB6;
    pub const LOOP_HIST2: usize = 0xB8;
    pub const SIZE: usize = 0xC0;
}

/// Sample formats (PB+70h): 0 ADPCM (addresses in nibbles), 0Ah 16-bit PCM and 19h 8-bit PCM
/// (inferred from the gain each gets; addresses taken in samples).
const FMT_ADPCM: u16 = 0x00;
const FMT_PCM16: u16 = 0x0A;
const FMT_PCM8: u16 = 0x19;

/// Running (PB+0Eh): the game starts a voice with 1 and takes 0 as finished.
const RUNNING: u16 = 1;

/// What one list did, for diagnostics.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct ListReport {
    pub voices: u32,
    pub unknown_command: Option<u16>,
    /// Where it was: its byte offset in the list.
    pub unknown_at: u32,
}

fn r16(ram: &[u8], a: usize) -> u16 {
    ram.get(a..a + 2).map_or(0, |b| u16::from_be_bytes([b[0], b[1]]))
}

fn r32(ram: &[u8], a: usize) -> u32 {
    (r16(ram, a) as u32) << 16 | r16(ram, a + 2) as u32
}

fn w16(ram: &mut [u8], a: usize, v: u16) {
    if let Some(b) = ram.get_mut(a..a + 2) {
        b.copy_from_slice(&v.to_be_bytes());
    }
}

fn w32(ram: &mut [u8], a: usize, v: u32) {
    w16(ram, a, (v >> 16) as u16);
    w16(ram, a + 2, v as u16);
}

/// A main-memory address as the DSP sees it (physical, 32-byte DMA granularity not enforced).
fn phys(a: u32) -> usize {
    (a & 0x01FF_FFFF) as usize
}

/// Run the command list at `list` against RAM and ARAM, writing what the DSP writes. Returns the
/// RAM ranges written, for the caller to mark.
pub fn run_list(list: u32, rev: Rev, ram: &mut [u8], aram: &[u8], written: &mut Vec<(u32, u32)>) -> ListReport {
    let mut buses = [[0i32; FRAME]; BUSES];
    let mut report = ListReport::default();
    let mut at = phys(list);
    let mut first_pb = 0u32;
    let addr = |ram: &[u8], at: &mut usize| {
        let a = r32(ram, *at);
        *at += 4;
        a
    };
    // A list is at most 300h bytes (observed: Melee's two lists are 300h apart), or its chunk's
    // length after a 0Dh.
    let mut end = at + 0x300;
    while at < end {
        let cmd = r16(ram, at);
        at += 2;
        match cmd {
            // Click removal: nine (32-bit value, 16-bit delta) entries, each added to its bus as a
            // ramp over the frame.
            0x00 => {
                let e = phys(addr(ram, &mut at));
                for (k, bus) in buses.iter_mut().enumerate() {
                    let v = r32(ram, e + 6 * k) as i32;
                    let d = r16(ram, e + 6 * k + 4) as i16 as i32;
                    for (i, s) in bus.iter_mut().enumerate() {
                        *s = s.wrapping_add(v.wrapping_add(d * i as i32));
                    }
                }
            }
            // The DSP's own mix buffer (stereo: 07h, surround modes: 11h): ours is internal.
            0x07 | 0x11 => {
                addr(ram, &mut at);
            }
            0x02 => first_pb = addr(ram, &mut at),
            0x03 => report.voices += mix_voices(first_pb, rev, ram, aram, &mut buses, written),
            // AUX A (04h) and AUX B (05h; 10h in mode 4): the send buffer the DSP fills and the
            // return buffer it adds back into main, each three channels of 160 32-bit samples.
            0x04 | 0x05 | 0x10 => {
                let send = phys(addr(ram, &mut at));
                let ret = phys(addr(ram, &mut at));
                let group = if cmd == 0x04 { 1 } else { 2 };
                for ch in 0..3 {
                    let bus = &buses[3 * group + ch];
                    for (i, &s) in bus.iter().enumerate() {
                        w32(ram, send + 0x280 * ch + 4 * i, s as u32);
                    }
                    for i in 0..FRAME {
                        buses[ch][i] = buses[ch][i].wrapping_add(r32(ram, ret + 0x280 * ch + 4 * i) as i32);
                    }
                }
                written.push((send as u32, 0x780));
            }
            // The output: main left and right, clamped, as 16-bit stereo into the DMA buffer.
            // In stereo the surround bus is folded into both sides at half level (our choice).
            0x0E => {
                addr(ram, &mut at);
                let out = phys(addr(ram, &mut at));
                for i in 0..FRAME {
                    let s = buses[2][i] >> 1;
                    let l = buses[0][i].saturating_add(s).clamp(i16::MIN as i32, i16::MAX as i32);
                    let r = buses[1][i].saturating_add(s).clamp(i16::MIN as i32, i16::MAX as i32);
                    w16(ram, out + 4 * i, l as u16);
                    w16(ram, out + 4 * i + 2, r as u16);
                }
                written.push((out as u32, 4 * FRAME as u32));
            }
            // Metroid Prime's submixes ("studios", CLEAN-ROOM
            // "AX"): 06h stores the main buses (three channels of 160 32-bit samples, 280h apart)
            // to RAM and, as the next studio mixes afresh (inference), clears the buses; 09h adds
            // such a buffer into main; 01h adds one at three volumes (v << 8 | v << 1 from a byte;
            // 8000h = 1.0 is our reading).
            0x06 => {
                let to = phys(addr(ram, &mut at));
                for ch in 0..3 {
                    for (i, &v) in buses[ch].iter().enumerate() {
                        w32(ram, to + 0x280 * ch + 4 * i, v as u32);
                    }
                }
                written.push((to as u32, 0x780));
                buses = [[0; FRAME]; BUSES];
            }
            0x09 | 0x01 => {
                let from = phys(addr(ram, &mut at));
                let vol: [i64; 3] = if cmd == 0x01 {
                    core::array::from_fn(|k| r16(ram, at + 2 * k) as i64)
                } else {
                    [0x8000; 3]
                };
                if cmd == 0x01 {
                    at += 6;
                }
                for ch in 0..3 {
                    for i in 0..FRAME {
                        let v = r32(ram, from + 0x280 * ch + 4 * i) as i32 as i64;
                        buses[ch][i] = buses[ch][i].wrapping_add(((v * vol[ch]) >> 15) as i32);
                    }
                }
            }
            // The list goes on in another chunk (Metroid Prime), of the length given.
            0x0D => {
                let next = phys(addr(ram, &mut at));
                let len = r16(ram, at) as usize;
                at = next;
                end = next + len.min(0x800);
            }
            // F-Zero GX's every frame: 8000h, 000Ah and a table's address (inference: a limiter's
            // curve). Not modelled: its words are skipped (our choice).
            0x12 if rev == Rev::FZero => at += 8,
            0x0F => break,
            other => {
                report.unknown_command = Some(other);
                report.unknown_at = (at - 2 - phys(list)) as u32;
                break;
            }
        }
    }
    report
}

/// Mix every running voice of the PB chain from `first` into the buses. Returns how many ran.
fn mix_voices(first: u32, rev: Rev, ram: &mut [u8], aram: &[u8], buses: &mut [[i32; FRAME]; BUSES], written: &mut Vec<(u32, u32)>) -> u32 {
    let mut ran = 0;
    let mut next = first;
    // At most 64 voices (observed); also stops a chain that loops on itself.
    for _ in 0..64 {
        if next == 0 {
            break;
        }
        let at = phys(next);
        let Some(bytes) = ram.get(at..at + pb::SIZE) else { break };
        let mut block = [0u8; pb::SIZE];
        block.copy_from_slice(bytes);
        next = r32(&block, pb::NEXT);
        if r16(&block, pb::STATE) != RUNNING {
            continue;
        }
        let mut v = Voice::read(&block);
        v.mix(rev, aram, buses);
        v.write(&mut block);
        ram[at..at + pb::SIZE].copy_from_slice(&block);
        written.push((at as u32, pb::SIZE as u32));
        ran += 1;
    }
    ran
}

/// A voice while it is mixed: its parameter block's fields, decoded.
struct Voice {
    running: bool,
    mixer_flags: u16,
    mix: [(i32, i32); BUSES],
    last: [i16; BUSES],
    volume: i32,
    volume_delta: i32,
    looped: bool,
    format: u16,
    loop_addr: u32,
    end_addr: u32,
    cur: u32,
    dec: adpcm::Decoder,
    pred_scale: u8,
    loop_pred_scale: u8,
    loop_hist: (i16, i16),
    ratio: u32,
    frac: u32,
    src: [i16; 4],
}

impl Voice {
    fn read(b: &[u8]) -> Voice {
        let h = |o| r16(b, o);
        let mut dec = adpcm::Decoder { hist1: h(pb::HIST1) as i16, hist2: h(pb::HIST2) as i16, ..Default::default() };
        for (k, c) in dec.coefs.iter_mut().enumerate() {
            *c = h(pb::COEFS + 2 * k) as i16;
        }
        Voice {
            running: true,
            mixer_flags: h(pb::MIXER_FLAGS),
            mix: core::array::from_fn(|k| (h(pb::MIX + 4 * k) as i32, h(pb::MIX + 4 * k + 2) as i16 as i32)),
            last: [0; BUSES],
            volume: h(pb::VOLUME) as i32,
            volume_delta: h(pb::VOLUME_DELTA) as i16 as i32,
            looped: h(pb::LOOP) != 0,
            format: h(pb::FORMAT),
            loop_addr: r32(b, pb::LOOP_ADDR),
            end_addr: r32(b, pb::END_ADDR),
            cur: r32(b, pb::CUR_ADDR),
            dec,
            pred_scale: h(pb::PRED_SCALE) as u8,
            loop_pred_scale: h(pb::LOOP_PRED_SCALE) as u8,
            loop_hist: (h(pb::LOOP_HIST1) as i16, h(pb::LOOP_HIST2) as i16),
            ratio: r32(b, pb::RATIO),
            frac: h(pb::SRC_FRAC) as u32,
            src: core::array::from_fn(|k| h(pb::SRC_HIST + 2 * k) as i16),
        }
    }

    fn write(&self, b: &mut [u8]) {
        w16(b, pb::STATE, self.running as u16);
        for (k, &(vol, _)) in self.mix.iter().enumerate() {
            w16(b, pb::MIX + 4 * k, vol as u16);
        }
        // PB+52h.. is by bus group then channel: halfword `group + 3 * channel`.
        for g in 0..3 {
            for c in 0..3 {
                w16(b, pb::LAST + 2 * (g + 3 * c), self.last[3 * g + c] as u16);
            }
        }
        w16(b, pb::VOLUME, self.volume as u16);
        w32(b, pb::CUR_ADDR, self.cur);
        w16(b, pb::PRED_SCALE, self.pred_scale as u16);
        w16(b, pb::HIST1, self.dec.hist1 as u16);
        w16(b, pb::HIST2, self.dec.hist2 as u16);
        w16(b, pb::SRC_FRAC, self.frac as u16);
        for (k, &s) in self.src.iter().enumerate() {
            w16(b, pb::SRC_HIST + 2 * k, s as u16);
        }
    }

    /// The next source sample, or None once a voice without a loop has played its end.
    fn next_sample(&mut self, aram: &[u8]) -> Option<i16> {
        if !self.running {
            return None;
        }
        let byte = |a: u32| aram.get(a as usize & (aram.len() - 1)).copied().unwrap_or(0);
        let s = match self.format {
            FMT_PCM16 => i16::from_be_bytes([byte(self.cur * 2), byte(self.cur * 2 + 1)]),
            FMT_PCM8 => (byte(self.cur) as i8 as i16) << 8,
            _ => {
                // ADPCM, addressed in nibbles: each 16-nibble frame starts with its header byte.
                if self.cur & 0xF < 2 {
                    let frame = self.cur & !0xF;
                    self.pred_scale = byte(frame / 2);
                    self.cur = frame + 2;
                }
                let b = byte(self.cur / 2);
                let n = if self.cur & 1 == 0 { b >> 4 } else { b & 0xF };
                self.dec.decode(self.pred_scale, n)
            }
        };
        if self.cur == self.end_addr {
            if self.looped {
                self.cur = self.loop_addr;
                if self.format == FMT_ADPCM {
                    self.pred_scale = self.loop_pred_scale;
                    (self.dec.hist1, self.dec.hist2) = self.loop_hist;
                }
            } else {
                self.running = false;
            }
        } else {
            self.cur = self.cur.wrapping_add(1);
        }
        Some(s)
    }

    /// One frame: resample to 32 kHz by the 16.16 ratio (a Catmull-Rom cubic over the last four
    /// source samples), apply the voice's volume and each bus's, ramping them per sample.
    fn mix(&mut self, rev: Rev, aram: &[u8], buses: &mut [[i32; FRAME]; BUSES]) {
        // PB pair k (main L, main R, A L, A R, B L, B R, S, A S, B S) -> our bus index.
        const BUS_OF_PAIR: [usize; BUSES] = [0, 1, 3, 4, 6, 7, 2, 5, 8];
        // The pairs the mixer flags enable. Melee's are groups (observed: bit 0 AUX A, bit 1 AUX
        // B, bit 2 surround; main left and right always); F-Zero GX's a bit a channel.
        const FZERO_BIT: [u16; BUSES] = [0x1, 0x2, 0x10, 0x20, 0x200, 0x400, 0x4, 0x80, 0x1000];
        let flags = self.mixer_flags;
        let on = |k: usize| match rev {
            Rev::Melee => match k {
                0 | 1 => true,
                2 | 3 => flags & 1 != 0,
                4 | 5 => flags & 2 != 0,
                _ => flags & 4 != 0,
            },
            Rev::FZero => flags & FZERO_BIT[k] != 0,
        };
        let ratio = self.ratio.min(0x4_0000);
        for i in 0..FRAME {
            while self.frac >= 0x1_0000 {
                self.frac -= 0x1_0000;
                let s = self.next_sample(aram).unwrap_or(0);
                self.src.rotate_left(1);
                self.src[3] = s;
            }
            let s = cubic(self.src, self.frac);
            self.frac += ratio;
            let s = (s * self.volume) >> 15;
            self.volume = (self.volume + self.volume_delta).clamp(0, 0xFFFF);
            for (k, (vol, delta)) in self.mix.iter_mut().enumerate() {
                let out = (s * *vol) >> 15;
                *vol = (*vol + *delta).clamp(0, 0xFFFF);
                let bus = BUS_OF_PAIR[k];
                if on(k) {
                    buses[bus][i] += out;
                    self.last[bus] = out.clamp(i16::MIN as i32, i16::MAX as i32) as i16;
                }
            }
        }
        // The resampler keeps its position in the source while it runs out (stopped voices go
        // quiet through the history, not at once).
    }
}

/// Catmull-Rom over four samples at `frac` (16-bit fraction) between the middle two.
fn cubic(h: [i16; 4], frac: u32) -> i32 {
    let t = frac as i64;
    let (p0, p1, p2, p3) = (h[0] as i64, h[1] as i64, h[2] as i64, h[3] as i64);
    // In 16.16: ((a t + b) t + c) t / 2 + p1, with a, b, c the cubic's coefficients.
    let a = -p0 + 3 * p1 - 3 * p2 + p3;
    let b = 2 * p0 - 5 * p1 + 4 * p2 - p3;
    let c = p2 - p0;
    let v = ((((a * t) >> 16) + b) * t >> 16) + c;
    (p1 + ((v * t) >> 17)) as i32
}

#[cfg(test)]
mod tests {
    use super::*;

    /// A list at 0, PBs from 1000h, output at 2000h, AUX at 3000h/4000h, ARAM samples given.
    fn machine() -> (Vec<u8>, Vec<u8>) {
        (vec![0u8; 0x8000], vec![0u8; 0x10000])
    }

    fn list(ram: &mut [u8], words: &[u16]) {
        for (i, &w) in words.iter().enumerate() {
            w16(ram, 2 * i, w);
        }
    }

    const OUT: u16 = 0x2000;

    fn out(ram: &[u8], i: usize) -> (i16, i16) {
        (r16(ram, OUT as usize + 4 * i) as i16, r16(ram, OUT as usize + 4 * i + 2) as i16)
    }

    /// A 16-bit PCM voice at 1:1 with full volume and main L at half, R at full.
    fn pcm_voice(ram: &mut [u8], at: usize, start: u32, end: u32, looped: bool) {
        w16(ram, at + pb::STATE, RUNNING);
        w16(ram, at + pb::VOLUME, 0x8000);
        w16(ram, at + pb::MIX, 0x4000);
        w16(ram, at + pb::MIX + 4, 0x8000);
        w16(ram, at + pb::FORMAT, FMT_PCM16);
        w16(ram, at + pb::LOOP, looped as u16);
        w32(ram, at + pb::LOOP_ADDR, start);
        w32(ram, at + pb::END_ADDR, end);
        w32(ram, at + pb::CUR_ADDR, start);
        w32(ram, at + pb::RATIO, 0x1_0000);
    }

    #[test]
    fn a_pcm_voice_reaches_the_output_through_the_resampler() {
        let (mut ram, mut aram) = machine();
        for i in 0..400u32 {
            aram[2 * i as usize..2 * i as usize + 2].copy_from_slice(&((i as i16) * 50).to_be_bytes());
        }
        pcm_voice(&mut ram, 0x1000, 0, 399, false);
        list(&mut ram, &[0x02, 0, 0x1000, 0x03, 0x0E, 0, 0x500, 0, OUT, 0x0F]);
        let mut written = Vec::new();
        let rep = run_list(0, Rev::Melee, &mut ram, &aram, &mut written);
        assert_eq!(rep, ListReport { voices: 1, unknown_command: None, unknown_at: 0 });
        // At 1:1 the output runs three source samples behind (the cubic sits between the middle
        // two of the last four) and a straight line stays straight: out i = source i - 3.
        for i in 4..FRAME {
            let want = (i as i32 - 3) * 50;
            assert_eq!(out(&ram, i), ((want / 2) as i16, want as i16), "sample {i}");
        }
        // The first output takes no sample (the fraction starts at 0), so a frame takes 159.
        assert_eq!(r32(&ram, 0x1000 + pb::CUR_ADDR), 159, "the current address written back");
        assert!(written.contains(&(0x2000, 0x280)) && written.contains(&(0x1000, 0xC0)));
    }

    /// The parameter block's write-back (its current address) over a cached line leaves the
    /// line's code as it was until icbi (`icache_tests`).
    #[test]
    fn the_pb_write_back_leaves_a_cached_line() {
        let aram = vec![0x11u8; 0x10000];
        crate::icache_tests::hle_stays_stale(
            "AX",
            0x1000 + pb::CUR_ADDR as u32,
            |bus| {
                pcm_voice(&mut bus.ram, 0x1000, 0, 399, false);
                list(&mut bus.ram, &[0x02, 0, 0x1000, 0x03, 0x0E, 0, 0x500, 0, OUT, 0x0F]);
            },
            |bus| {
                run_list(0, Rev::Melee, &mut bus.ram, &aram, &mut Vec::new());
            },
        );
    }

    #[test]
    fn a_voice_without_a_loop_stops_at_its_end_and_a_loop_wraps() {
        let (mut ram, mut aram) = machine();
        aram[..64].fill(0x11);
        pcm_voice(&mut ram, 0x1000, 0, 9, false);
        pcm_voice(&mut ram, 0x1100, 0, 9, true);
        w32(&mut ram, 0x1000 + pb::NEXT, 0x1100);
        list(&mut ram, &[0x02, 0, 0x1000, 0x03, 0x0F]);
        run_list(0, Rev::Melee, &mut ram, &aram, &mut Vec::new());
        assert_eq!(r16(&ram, 0x1000 + pb::STATE), 0, "stopped");
        assert_eq!(r16(&ram, 0x1100 + pb::STATE), 1, "still running");
        // 159 samples taken from a 10-sample loop.
        assert_eq!(r32(&ram, 0x1100 + pb::CUR_ADDR), 159 % 10);
    }

    #[test]
    fn adpcm_reads_frame_headers_and_nibbles() {
        let (mut ram, mut aram) = machine();
        // Two frames: header 0 (pair 0, exponent 0), nibbles 1, 2, 3, ...
        aram[0] = 0x00;
        aram[1..8].copy_from_slice(&[0x12, 0x34, 0x56, 0x70, 0x00, 0x00, 0x01]);
        aram[8] = 0x01; // exponent 1
        aram[9] = 0x77;
        let at = 0x1000;
        w16(&mut ram, at + pb::STATE, RUNNING);
        w16(&mut ram, at + pb::FORMAT, FMT_ADPCM);
        w32(&mut ram, at + pb::CUR_ADDR, 2);
        w32(&mut ram, at + pb::END_ADDR, 0x1F);
        let mut v = Voice::read(&ram[at..at + pb::SIZE]);
        let got: Vec<i16> = (0..16).map(|_| v.next_sample(&aram).unwrap()).collect();
        assert_eq!(got, [1, 2, 3, 4, 5, 6, 7, 0, 0, 0, 0, 0, 0, 1, 14, 14]);
        assert_eq!(v.cur, 0x14);
        assert_eq!(v.pred_scale, 1);
    }

    #[test]
    fn aux_send_and_return() {
        let (mut ram, mut aram) = machine();
        for i in 0..400 {
            aram[2 * i..2 * i + 2].copy_from_slice(&1000i16.to_be_bytes());
        }
        pcm_voice(&mut ram, 0x1000, 0, 399, false);
        w16(&mut ram, 0x1000 + pb::MIXER_FLAGS, 1);
        w16(&mut ram, 0x1000 + pb::MIX + 8, 0x8000); // AUX A L
        // The return buffer carries 7 on every right-channel sample.
        for i in 0..FRAME {
            w32(&mut ram, 0x4000 + 0x280 + 4 * i, 7);
        }
        list(&mut ram, &[0x02, 0, 0x1000, 0x03, 0x04, 0, 0x3000, 0, 0x4000, 0x0E, 0, 0x500, 0, OUT, 0x0F]);
        run_list(0, Rev::Melee, &mut ram, &aram, &mut Vec::new());
        assert_eq!(r32(&ram, 0x3000 + 4 * 100) as i32, 1000, "AUX A L sent");
        assert_eq!(r32(&ram, 0x3000 + 0x280 + 4 * 100), 0, "AUX A R silent");
        assert_eq!(out(&ram, 100), (500, 1007), "the return lands on main");
    }

    #[test]
    fn click_removal_ramps_a_bus() {
        let (mut ram, aram) = machine();
        // Entry 1 (main R): 1600, delta -10.
        w32(&mut ram, 0x5000 + 6, 1600);
        w16(&mut ram, 0x5000 + 10, (-10i16) as u16);
        list(&mut ram, &[0x00, 0, 0x5000, 0x0E, 0, 0x500, 0, OUT, 0x0F]);
        run_list(0, Rev::Melee, &mut ram, &aram, &mut Vec::new());
        assert_eq!(out(&ram, 0), (0, 1600));
        assert_eq!(out(&ram, 159), (0, 10));
    }

    /// F-Zero GX's revision: command 12h's words are skipped, and its flags enable a channel each
    /// (here 4001h: main left only; Melee's reading would also turn on AUX A).
    #[test]
    fn fzero_lists_skip_12h_and_gate_by_channel() {
        let (mut ram, mut aram) = machine();
        for i in 0..400 {
            aram[2 * i..2 * i + 2].copy_from_slice(&1000i16.to_be_bytes());
        }
        pcm_voice(&mut ram, 0x1000, 0, 399, false);
        w16(&mut ram, 0x1000 + pb::MIXER_FLAGS, 0x4001);
        w16(&mut ram, 0x1000 + pb::MIX + 8, 0x8000); // AUX A L, not enabled
        let words = [0x02, 0, 0x1000, 0x03, 0x12, 0x8000, 0x000A, 0x8012, 0x4800, 0x04, 0, 0x3000, 0, 0x4000, 0x0E, 0, 0x500, 0, OUT, 0x0F];
        list(&mut ram, &words);
        let report = run_list(0, Rev::FZero, &mut ram, &aram, &mut Vec::new());
        assert_eq!(report.unknown_command, None);
        assert_eq!(out(&ram, 100).1, 0, "main R off (flag 2 clear)");
        assert_ne!(out(&ram, 100).0, 0, "main L on");
        assert_eq!(r32(&ram, 0x3000 + 4 * 100), 0, "AUX A L off");
        list(&mut ram, &words);
        assert_eq!(run_list(0, Rev::Melee, &mut ram, &aram, &mut Vec::new()).unknown_command, Some(0x12), "Melee's knows no 12h");
    }

    /// Metroid Prime's studio commands: 06h stores main and clears it, 09h adds it back, 01h
    /// adds one at a volume, 0Dh continues the list elsewhere.
    #[test]
    fn studio_commands_store_add_and_chain() {
        let (mut ram, aram) = machine();
        // Click removal puts 1000 on main L; 06h stores it to 3000h and clears; 0Dh jumps to the
        // chunk at 6000h, where 09h adds 3000h back and 01h adds it again at half volume.
        w32(&mut ram, 0x5000, 1000);
        list(&mut ram, &[0x00, 0, 0x5000, 0x06, 0, 0x3000, 0x0D, 0, 0x6000, 0x20]);
        for (i, w) in [0x09u16, 0, 0x3000, 0x01, 0, 0x3000, 0x4000, 0x4000, 0x4000, 0x0E, 0, 0x500, 0, OUT, 0x0F].iter().enumerate() {
            w16(&mut ram, 0x6000 + 2 * i, *w);
        }
        let report = run_list(0, Rev::Melee, &mut ram, &aram, &mut Vec::new());
        assert_eq!(report.unknown_command, None);
        assert_eq!(r32(&ram, 0x3000) as i32, 1000, "main L stored");
        assert_eq!(out(&ram, 0).0, 1500, "added back, then again at half");
    }

    #[test]
    fn an_unknown_command_stops_the_list() {
        let (mut ram, aram) = machine();
        list(&mut ram, &[0x03, 0x7777, 0x0E]);
        let report = run_list(0, Rev::Melee, &mut ram, &aram, &mut Vec::new());
        assert_eq!((report.unknown_command, report.unknown_at), (Some(0x7777), 2));
    }

    #[test]
    fn the_cubic_passes_its_points_and_lines() {
        assert_eq!(cubic([0, 100, 200, 300], 0), 100);
        assert_eq!(cubic([0, 100, 200, 300], 0x8000), 150);
        assert_eq!(cubic([5, 5, 5, 5], 0xC000), 5);
    }
}
