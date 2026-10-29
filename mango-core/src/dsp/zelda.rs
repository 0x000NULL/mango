//! The Zelda/JAudio microcode family, HLE (Wind Waker's, 1997ee43d0e09515). From how the game's
//! audio code drives the DSP only (CLEAN-ROOM "Zelda"); the microcode is never
//! read, and the arithmetic is our own.
//!
//! The CPU sends 81h once (the voice array and the effect blocks), 8Dh once, then 82h at the start
//! of each frame of 560 samples (its gain and two 16-bit output planes, which the CPU interleaves
//! into the audio DMA buffer itself), and for each of the frame's seven sub-frames of 80 samples
//! the four voice-group words 00h-03h (each a 16-bit mask of the group's active voices). The DSP
//! renders a sub-frame when group 3 arrives and asks for the next one (F355FF00h) once it has
//! played; `Dsp` paces that request in emulated time.

/// Samples in a sub-frame (560 / 7: observed, the 82h's sub-frame count and plane size).
pub const SUBFRAME: usize = 80;

#[derive(Clone, Debug, Default)]
pub struct Zelda {
    /// From 81h: the voice array, its count, and the effect blocks.
    pub voices: u32,
    pub voice_count: u32,
    pub effects: u32,
    /// The ADPCM predictor table, 16 pairs (81h's fourth word: byte-identical to the CPU's own
    /// stream decoder's table, observed).
    pub coefs: u32,
    /// The frame under way (82h): its planes, gain (4.12), sub-frames and the next to render.
    pub plane_a: u32,
    pub plane_b: u32,
    pub gain: u16,
    pub subframes: u32,
    pub next_sub: u32,
    /// The voice groups' active masks as the last 00h-03h gave them.
    pub masks: [u16; 4],
    /// A sub-frame was rendered by the last command: the DSP will ask for the next.
    rendered: bool,
}

impl Zelda {
    /// Act on one complete command (its words).
    pub fn command(&mut self, words: &[u32], ram: &mut [u8], aram: &[u8], written: &mut Vec<(u32, u32)>) {
        self.rendered = false;
        let w = |i: usize| words.get(i).copied().unwrap_or(0);
        match w(0) >> 24 {
            0x81 => {
                self.voice_count = w(0) & 0xFFFF;
                self.voices = w(1);
                self.coefs = w(3);
                self.effects = w(4);
            }
            0x82 => {
                self.subframes = (w(0) >> 16) & 0xFF;
                self.gain = w(0) as u16;
                self.plane_a = w(1);
                self.plane_b = w(2);
                self.next_sub = 0;
            }
            0x00 if w(0) >> 16 <= 3 => {
                let group = (w(0) >> 16) as usize;
                self.masks[group] = w(0) as u16;
                if group == 3 && self.next_sub < self.subframes {
                    self.render(ram, aram, written);
                    self.next_sub += 1;
                    self.rendered = true;
                }
            }
            _ => {}
        }
    }

    /// Pikmin's sub-frame: its CPU mails a plain 0 for each of the frame's sub-frames and sends no
    /// group words, so every active voice (+0) is mixed (CLEAN-ROOM
    /// "Pikmin"). Whether one was rendered (none past the frame's last).
    pub fn subframe(&mut self, ram: &mut [u8], aram: &[u8], written: &mut Vec<(u32, u32)>) -> bool {
        self.masks = [0xFFFF; 4];
        if self.next_sub >= self.subframes {
            return false;
        }
        self.render(ram, aram, written);
        self.next_sub += 1;
        true
    }

    /// Whether the DSP now asks for the next sub-frame.
    pub fn wants_request(&self) -> bool {
        self.rendered
    }

    /// One sub-frame: every active voice of the four groups mixed into the buses, then the two
    /// output buses written into the planes at the sub-frame's place in the frame.
    fn render(&mut self, ram: &mut [u8], aram: &[u8], written: &mut Vec<(u32, u32)>) {
        let mut left = [0i32; SUBFRAME];
        let mut right = [0i32; SUBFRAME];
        let table = (self.coefs & 0x01FF_FFFF) as usize;
        let coefs: [i16; 32] = core::array::from_fn(|i| r16(ram, table + 2 * i) as i16);
        for k in 0..self.voice_count.min(64) as usize {
            if self.masks[k / 16] & (0x8000 >> (k % 16)) == 0 {
                continue;
            }
            let at = (self.voices & 0x01FF_FFFF) as usize + k * vb::SIZE;
            if ram.get(at..at + vb::SIZE).is_none() || r16(ram, at + vb::ACTIVE) == 0 {
                continue;
            }
            mix_voice(at, ram, aram, &coefs, &mut left, &mut right);
            written.push((at as u32, vb::SIZE as u32));
        }
        // The planes (observed: the CPU puts the plane at +460h, the 82h's second, first in each
        // stereo pair): left into plane B, right into plane A; the 82h's gain is 4.12.
        let off = 2 * SUBFRAME * self.next_sub as usize;
        let gain = self.gain as i64;
        for (plane, bus) in [(self.plane_b, &left), (self.plane_a, &right)] {
            let at = (plane & 0x01FF_FFFF) as usize + off;
            if let Some(b) = ram.get_mut(at..at + 2 * SUBFRAME) {
                for (i, &v) in bus.iter().enumerate() {
                    let s = ((v as i64 * gain) >> 12).clamp(i16::MIN as i64, i16::MAX as i64) as i16;
                    b[2 * i..2 * i + 2].copy_from_slice(&s.to_be_bytes());
                }
                written.push((at as u32, 2 * SUBFRAME as u32));
            }
        }
    }
}

/// Voice block offsets (CLEAN-ROOM "Zelda").
mod vb {
    pub const ACTIVE: usize = 0x000;
    /// Set by the DSP when a voice runs out (the CPU then stops it).
    pub const ENDED: usize = 0x002;
    pub const PITCH: usize = 0x004;
    pub const SENDS: usize = 0x010;
    /// A stream's samples left before its ring's end, 16.16, counting down.
    pub const RING_LEFT: usize = 0x06C;
    /// A stream's samples left in all, counting down; FFFFFFFFh for a stream that loops.
    pub const TOTAL_LEFT: usize = 0x074;
    pub const FORMAT: usize = 0x100;
    pub const LOOP: usize = 0x102;
    pub const LOOP_HIST: usize = 0x104;
    pub const LOOP_START: usize = 0x110;
    pub const END: usize = 0x114;
    pub const ADDR: usize = 0x118;
    /// Ours, in the range the CPU clears at every key-on (B0h..CFh: the DSP's own state): the
    /// position in samples from ADDR, the resampler's fraction and its last four samples, the
    /// ADPCM history.
    pub const POS: usize = 0x0B0;
    pub const FRAC: usize = 0x0B4;
    pub const SRC: usize = 0x0B6;
    pub const HIST: usize = 0x0BE;
    pub const SIZE: usize = 0x180;
}

/// Sample formats (+100h, from the format tables, or 21h from the streaming module):
/// 09h 4-bit ADPCM in 9-byte frames of 16 samples, 08h 8-bit PCM, 10h 16-bit PCM, 21h a ring of
/// 16-bit PCM in main RAM that the CPU keeps filling (it decodes the stream itself). 05h, 2-bit
/// ADPCM in 5-byte frames of 16 samples (Pikmin's format table maps a game format to it, with 10h
/// samples a block like 09h's: observed), is not used by Wind Waker.
const FMT_ADPCM4: u16 = 0x09;
const FMT_ADPCM2: u16 = 0x05;
const FMT_PCM8: u16 = 0x08;
const FMT_PCM16: u16 = 0x10;
const FMT_STREAM: u16 = 0x21;

/// The buses that reach the output: the streaming module sends a stereo stream's left channel to
/// 0D00h and its right to 0D60h. The others (effect sends) are not mixed yet.
const BUS_LEFT: u16 = 0x0D00;
const BUS_RIGHT: u16 = 0x0D60;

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

/// A voice's sample source while it is mixed.
struct Source {
    format: u16,
    /// Main RAM for an address with the top bit (the CPU's mappings), ARAM otherwise (inference).
    in_ram: bool,
    addr: u32,
    pos: u32,
    end: u32,
    loop_start: u32,
    looped: bool,
    /// A stream's samples left in all (FFFFFFFFh: it loops).
    total_left: u32,
    hist: (i16, i16),
    loop_hist: (i16, i16),
    ended: bool,
}

impl Source {
    fn byte(&self, ram: &[u8], aram: &[u8], a: u32) -> u8 {
        let mem = if self.in_ram { ram } else { aram };
        mem.get(a as usize & (mem.len() - 1)).copied().unwrap_or(0)
    }

    /// The sample at `pos`, then on to the next (looping, wrapping or ending).
    fn next(&mut self, ram: &[u8], aram: &[u8], coefs: &[i16; 32]) -> i16 {
        if self.ended {
            return 0;
        }
        let s = match self.format {
            FMT_PCM16 | FMT_STREAM => {
                let a = self.addr.wrapping_add(2 * self.pos);
                i16::from_be_bytes([self.byte(ram, aram, a), self.byte(ram, aram, a + 1)])
            }
            FMT_PCM8 => (self.byte(ram, aram, self.addr.wrapping_add(self.pos)) as i8 as i16) << 8,
            FMT_ADPCM4 | FMT_ADPCM2 => {
                // A 9-byte frame: the header (high nibble the shift, low the coefficient pair:
                // observed, the CPU's own stream decoder) and 16 samples, high nibble first. A
                // 2-bit frame is 5 bytes, four samples a byte from the top; its sample stands in
                // for a nibble's top two bits (our choice: nothing on the CPU side says).
                let d = if self.format == FMT_ADPCM4 {
                    let b = self.byte(ram, aram, self.addr.wrapping_add(9 * (self.pos / 16) + 1 + (self.pos % 16) / 2));
                    let n = if self.pos % 2 == 0 { b >> 4 } else { b & 0xF };
                    ((n as i8) << 4 >> 4) as i64
                } else {
                    let b = self.byte(ram, aram, self.addr.wrapping_add(5 * (self.pos / 16) + 1 + (self.pos % 16) / 4));
                    let n = (b >> (6 - 2 * (self.pos % 4))) & 3;
                    ((((n as i8) << 6) >> 6) << 2) as i64
                };
                let size = if self.format == FMT_ADPCM4 { 9 } else { 5 };
                let header = self.byte(ram, aram, self.addr.wrapping_add(size * (self.pos / 16)));
                let (c1, c2) = (coefs[2 * (header & 0xF) as usize] as i64, coefs[2 * (header & 0xF) as usize + 1] as i64);
                let sum = (d << (header >> 4)) * 2048 + c1 * self.hist.0 as i64 + c2 * self.hist.1 as i64;
                let new = (sum >> 11).clamp(i16::MIN as i64, i16::MAX as i64) as i16;
                self.hist = (new, self.hist.0);
                new
            }
            _ => 0,
        };
        self.pos += 1;
        if self.total_left != u32::MAX {
            self.total_left = self.total_left.saturating_sub(1);
            if self.total_left == 0 {
                self.ended = true;
            }
        }
        if self.end != 0 && self.pos >= self.end {
            // The stream's ring always wraps to its start; other voices loop or end.
            if self.format == FMT_STREAM {
                self.pos = 0;
            } else if self.looped {
                self.pos = self.loop_start;
                self.hist = self.loop_hist;
            } else {
                self.ended = true;
            }
        }
        s
    }
}

/// One voice for one sub-frame: resampled by its 4.12 pitch against 32 kHz (Catmull-Rom, as AX's),
/// sent to each bus with its volume ramped from current to target over the sub-frame (volumes
/// 8000h = 1.0), and its state written back.
fn mix_voice(at: usize, ram: &mut [u8], aram: &[u8], coefs: &[i16; 32], left: &mut [i32; SUBFRAME], right: &mut [i32; SUBFRAME]) {
    let format = r16(ram, at + vb::FORMAT);
    let addr = r32(ram, at + vb::ADDR);
    let stream = format == FMT_STREAM;
    let mut src_state = Source {
        format,
        in_ram: addr & 0x8000_0000 != 0,
        addr: if addr & 0x8000_0000 != 0 { addr & 0x01FF_FFFF } else { addr },
        pos: r32(ram, at + vb::POS),
        end: if stream { r32(ram, at + vb::END) >> 16 } else { r32(ram, at + vb::END) },
        loop_start: if stream { 0 } else { r32(ram, at + vb::LOOP_START) },
        looped: r16(ram, at + vb::LOOP) != 0,
        total_left: if stream { r32(ram, at + vb::TOTAL_LEFT) } else { u32::MAX },
        hist: (r16(ram, at + vb::HIST) as i16, r16(ram, at + vb::HIST + 2) as i16),
        loop_hist: (r16(ram, at + vb::LOOP_HIST) as i16, r16(ram, at + vb::LOOP_HIST + 2) as i16),
        ended: false,
    };
    let step = (r16(ram, at + vb::PITCH) as u32) << 4;
    let mut frac = r16(ram, at + vb::FRAC) as u32;
    let mut src: [i16; 4] = core::array::from_fn(|i| r16(ram, at + vb::SRC + 2 * i) as i16);
    let mut out = [0i32; SUBFRAME];
    for o in out.iter_mut() {
        while frac >= 0x1_0000 {
            frac -= 0x1_0000;
            src.rotate_left(1);
            src[3] = src_state.next(ram, aram, coefs);
        }
        *o = cubic(src, frac);
        frac += step;
    }
    for k in 0..6 {
        let send = at + vb::SENDS + 8 * k;
        let bus = r16(ram, send);
        let target = r16(ram, send + 2) as i16 as i32;
        let current = r16(ram, send + 4) as i16 as i32;
        let dest = match bus {
            BUS_LEFT => &mut *left,
            BUS_RIGHT => &mut *right,
            _ => continue,
        };
        for (i, &s) in out.iter().enumerate() {
            let v = current + (target - current) * i as i32 / SUBFRAME as i32;
            dest[i] += (s * v) >> 15;
        }
        w16(ram, send + 4, target as u16);
    }
    w32(ram, at + vb::POS, src_state.pos);
    w16(ram, at + vb::FRAC, frac as u16);
    for (i, &s) in src.iter().enumerate() {
        w16(ram, at + vb::SRC + 2 * i, s as u16);
    }
    w16(ram, at + vb::HIST, src_state.hist.0 as u16);
    w16(ram, at + vb::HIST + 2, src_state.hist.1 as u16);
    if stream {
        w32(ram, at + vb::RING_LEFT, (src_state.end - src_state.pos.min(src_state.end)) << 16);
        w32(ram, at + vb::TOTAL_LEFT, src_state.total_left);
    }
    if src_state.ended {
        w16(ram, at + vb::ENDED, 1);
    }
}

/// Catmull-Rom over four samples at `frac` (16-bit fraction) between the middle two.
fn cubic(h: [i16; 4], frac: u32) -> i32 {
    let t = frac as i64;
    let (p0, p1, p2, p3) = (h[0] as i64, h[1] as i64, h[2] as i64, h[3] as i64);
    let a = -p0 + 3 * p1 - 3 * p2 + p3;
    let b = 2 * p0 - 5 * p1 + 4 * p2 - p3;
    let c = p2 - p0;
    let v = ((((a * t) >> 16) + b) * t >> 16) + c;
    (p1 + ((v * t) >> 17)) as i32
}

crate::fields!(Zelda { voices, voice_count, effects, coefs, plane_a, plane_b, gain, subframes, next_sub, masks, rendered });

#[cfg(test)]
mod tests {
    use super::*;

    /// 82h starts a frame; each group 3 renders the next sub-frame, seven in all, then nothing
    /// until the next 82h.
    #[test]
    fn a_frame_is_seven_subframes_each_on_group_3() {
        let mut z = Zelda::default();
        let mut ram = vec![0xAAu8; 0x2000];
        let mut written = Vec::new();
        z.command(&[0x8207_5FFB, 0x8000_0000, 0x8000_0460], &mut ram, &[], &mut written);
        assert!(!z.wants_request());
        for sub in 0..8 {
            for g in 0..3u32 {
                z.command(&[g << 16 | 0x8000], &mut ram, &[], &mut written);
                assert!(!z.wants_request(), "groups 0-2 render nothing");
            }
            z.command(&[0x0003_0000], &mut ram, &[], &mut written);
            assert_eq!(z.wants_request(), sub < 7, "sub-frame {sub}");
        }
        assert_eq!((z.gain, z.masks[0]), (0x5FFB, 0x8000));
        // Seven sub-frames of 80 samples fill both planes (560 samples each) and nothing past them.
        assert!(ram[..0x460].iter().all(|&b| b == 0) && ram[0x460..0x8C0].iter().all(|&b| b == 0));
        assert_eq!(ram[0x8C0], 0xAA);
        assert_eq!(written.len(), 14);
    }

    /// RAM: planes at 0 and 460h, the voice array at 1000h, the coefficient table at 8000h,
    /// samples at 10000h. One frame of one sub-frame at gain 1.0, voice 0 alone.
    fn one_subframe(ram: &mut [u8], aram: &[u8]) -> Zelda {
        let mut z = Zelda::default();
        let mut written = Vec::new();
        z.command(&[0x8100_0040, 0x8000_1000, 0, 0x8000_8000, 0], ram, aram, &mut written);
        z.command(&[0x8201_1000, 0x8000_0000, 0x8000_0460], ram, aram, &mut written);
        for g in 0..4u32 {
            z.command(&[g << 16 | if g == 0 { 0x8000 } else { 0 }], ram, aram, &mut written);
        }
        z
    }

    fn voice(ram: &mut [u8], format: u16, addr: u32, end: u32, pitch: u16) {
        let v = 0x1000;
        w16(ram, v + vb::ACTIVE, 1);
        w16(ram, v + vb::PITCH, pitch);
        w16(ram, v + vb::FORMAT, format);
        w32(ram, v + vb::ADDR, addr);
        w32(ram, v + vb::END, end);
        // Send 0 to the left bus at full volume.
        w16(ram, v + vb::SENDS, BUS_LEFT);
        w16(ram, v + vb::SENDS + 2, 0x7FFF);
        w16(ram, v + vb::SENDS + 4, 0x7FFF);
    }

    /// A stream (21h): 16-bit PCM from its ring in main RAM to the left plane (plane B, at 460h);
    /// the samples left before the ring's end count down, 16.16.
    #[test]
    fn a_stream_voice_plays_into_the_left_plane() {
        let mut ram = vec![0u8; 0x20000];
        for i in 0..256 {
            w16(&mut ram, 0x10000 + 2 * i, (i as i16 * 10) as u16);
        }
        voice(&mut ram, FMT_STREAM, 0x8001_0000, 0x0100 << 16, 0x1000);
        w32(&mut ram, 0x1000 + vb::TOTAL_LEFT, u32::MAX);
        one_subframe(&mut ram, &[0; 16]);
        for i in 4..SUBFRAME {
            let want = (((i as i32 - 3) * 10) * 0x7FFF) >> 15;
            assert_eq!(r16(&ram, 0x460 + 2 * i) as i16 as i32, want, "left sample {i}");
            assert_eq!(r16(&ram, 2 * i), 0, "right silent");
        }
        // 79 source samples taken (the first output takes none).
        assert_eq!(r32(&ram, 0x1000 + vb::POS), 79);
        assert_eq!(r32(&ram, 0x1000 + vb::RING_LEFT), (256 - 79) << 16);
        assert_eq!(r16(&ram, 0x1000 + vb::ENDED), 0);
    }

    /// The output plane written over a cached line leaves the line's code as it was until icbi
    /// (`icache_tests`).
    #[test]
    fn the_output_planes_leave_a_cached_line() {
        crate::icache_tests::hle_stays_stale(
            "Zelda",
            0x460 + 2 * 8,
            |bus| {
                for i in 0..256 {
                    w16(&mut bus.ram, 0x10000 + 2 * i, (i as i16 * 10) as u16);
                }
                voice(&mut bus.ram, FMT_STREAM, 0x8001_0000, 0x0100 << 16, 0x1000);
                w32(&mut bus.ram, 0x1000 + vb::TOTAL_LEFT, u32::MAX);
            },
            |bus| {
                one_subframe(&mut bus.ram, &[0; 16]);
            },
        );
    }

    /// A one-shot 16-bit PCM voice in ARAM ends at its end and says so at +2.
    #[test]
    fn a_one_shot_voice_ends() {
        let mut ram = vec![0u8; 0x20000];
        let aram = vec![0x11u8; 0x1000];
        voice(&mut ram, FMT_PCM16, 0x0000_0100, 10, 0x1000);
        one_subframe(&mut ram, &aram);
        assert_eq!(r16(&ram, 0x1000 + vb::ENDED), 1);
        assert_eq!(r32(&ram, 0x1000 + vb::POS), 10);
    }

    /// 4-bit ADPCM in 9-byte frames: the header's high nibble shifts, its low nibble picks the
    /// coefficient pair; with pair 1 = (1.0, 0) each sample adds to the last.
    #[test]
    fn adpcm4_frames_decode() {
        let mut coefs = [0i16; 32];
        coefs[2] = 0x800;
        let mut aram = vec![0u8; 0x100];
        aram[0] = 0x00; // shift 0, pair 0
        aram[1..9].copy_from_slice(&[0x12, 0x34, 0x56, 0x70, 0, 0, 0, 0x0F]);
        aram[9] = 0x11; // shift 1, pair 1
        aram[10] = 0x11;
        let mut s = Source {
            format: FMT_ADPCM4,
            in_ram: false,
            addr: 0,
            pos: 0,
            end: 32,
            loop_start: 0,
            looped: false,
            total_left: u32::MAX,
            hist: (0, 0),
            loop_hist: (0, 0),
            ended: false,
        };
        let got: Vec<i16> = (0..18).map(|_| s.next(&[], &aram, &coefs)).collect();
        assert_eq!(&got[..16], &[1, 2, 3, 4, 5, 6, 7, 0, 0, 0, 0, 0, 0, 0, 0, -1]);
        assert_eq!(&got[16..], &[1, 3], "2 x 1 added to the last each time");
    }

    /// 2-bit ADPCM in 5-byte frames: four samples a byte from the top, each counting as a nibble's
    /// top two bits (1 -> 4, -2 -> -8).
    #[test]
    fn adpcm2_frames_decode() {
        let coefs = [0i16; 32];
        let mut aram = vec![0u8; 0x100];
        aram[1] = 0b01_10_11_00;
        aram[5] = 0x10; // the next frame: shift 1
        aram[6] = 0b01_00_00_00;
        let mut s = Source {
            format: FMT_ADPCM2,
            in_ram: false,
            addr: 0,
            pos: 0,
            end: 32,
            loop_start: 0,
            looped: false,
            total_left: u32::MAX,
            hist: (0, 0),
            loop_hist: (0, 0),
            ended: false,
        };
        let got: Vec<i16> = (0..17).map(|_| s.next(&[], &aram, &coefs)).collect();
        assert_eq!(&got[..4], &[4, -8, -4, 0]);
        assert_eq!(got[16], 8);
    }

    /// Pikmin's sub-frames come one per plain 0 mail, every active voice mixed, seven a frame.
    #[test]
    fn pikmins_subframes_mix_every_active_voice() {
        let mut ram = vec![0u8; 0x20000];
        for i in 0..256 {
            w16(&mut ram, 0x10000 + 2 * i, 0x1000);
        }
        voice(&mut ram, FMT_PCM16, 0x8001_0000, 0x100, 0x1000);
        let mut z = Zelda::default();
        let mut written = Vec::new();
        z.command(&[0x8100_0040, 0x8000_1000, 0, 0x8000_8000, 0], &mut ram, &[], &mut written);
        z.command(&[0x8207_1000, 0x8000_0000, 0x8000_0460], &mut ram, &[], &mut written);
        for sub in 0..8 {
            assert_eq!(z.subframe(&mut ram, &[], &mut written), sub < 7, "sub-frame {sub}");
        }
        assert_ne!(r16(&ram, 0x460 + 2 * 10), 0, "voice 0 reached the left plane");
    }
}
