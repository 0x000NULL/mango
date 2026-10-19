//! DVD audio streaming (M5 step 7; CLEAN-ROOM "DVD audio streaming"): the drive plays a stretch of
//! the disc as audio (DI E1h), which the AI mixes into the output at AFR's rate, scaled by AIVR,
//! while AICR's PSTAT plays it (YAGCD 5.7.1, 5.10).
//!
//! What no source of ours settles is the stream's sample format, so the decoder is a choice:
//! `Decoder::Unknown` (every disc) plays nothing: a stretch ends as it starts (logged once), so a
//! title polling E2h sees it stopped, as before streaming was modelled;
//! `Decoder::Pcm16` (our own tests) reads 16-bit stereo big-endian. Also ours, marked as
//! hypotheses: E1h's sub-command 00h plays at once and 01h queues the next stretch for when this
//! one ends; a length of 0 stops; E2h's status is 1 while a stretch plays; streaming starts
//! enabled, and E4h's sub-command (00h off, 01h on) sets it.

use crate::audio::{CYCLES_PER_FRAME, Upsampler};
use std::collections::VecDeque;

/// How the stream's bytes become samples.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub enum Decoder {
    /// The format is not modelled: nothing plays, nothing is read.
    #[default]
    Unknown,
    /// 16-bit stereo PCM, big-endian, left first (our own tests only).
    Pcm16,
}

/// The drive's stream: the stretch playing (byte offsets) and the one queued after it.
#[derive(Clone, Debug)]
pub struct Stream {
    pub enabled: bool,
    pub playing: bool,
    pos: u64,
    end: u64,
    next: Option<(u64, u64)>,
    pub decoder: Decoder,
    /// An unknown format was met (logged once; not state).
    logged: bool,
}

impl Default for Stream {
    fn default() -> Self {
        Stream { enabled: true, playing: false, pos: 0, end: 0, next: None, decoder: Decoder::Unknown, logged: false }
    }
}

impl Stream {
    /// An audio-stream command (E1h, E2h, E4h; YAGCD 5.7.1): what DIIMMBUF reads after it.
    pub fn command(&mut self, cmd: [u32; 3]) -> u32 {
        let sub = (cmd[0] >> 16) & 0xFF;
        match cmd[0] >> 24 {
            0xE1 => {
                let (start, len) = ((cmd[1] as u64) << 2, cmd[2] as u64);
                if sub == 0 {
                    self.next = None;
                    self.play(start, len);
                } else {
                    self.next = Some((start, len));
                }
                0
            }
            0xE2 => self.playing as u32,
            0xE4 => {
                self.enabled = sub != 0;
                0
            }
            _ => 0,
        }
    }

    fn play(&mut self, start: u64, len: u64) {
        (self.pos, self.end, self.playing) = (start, start + len, len > 0);
        if self.playing && self.decoder == Decoder::Unknown {
            if !self.logged {
                eprintln!("stream: DVD audio stream at {start:#x}: format not modelled, silent");
                self.logged = true;
            }
            self.playing = false;
        }
    }

    /// The next input frame, read from the disc (`read` fills a buffer from a byte offset, false
    /// past its end) and decoded; None while nothing plays (or the format is unknown).
    fn frame(&mut self, read: &mut dyn FnMut(u64, &mut [u8]) -> bool) -> Option<[i16; 2]> {
        if !self.playing || !self.enabled {
            return None;
        }
        match self.decoder {
            Decoder::Unknown => None,
            Decoder::Pcm16 => {
                let mut b = [0u8; 4];
                if !read(self.pos, &mut b) {
                    self.playing = false;
                    return None;
                }
                self.pos += 4;
                if self.pos >= self.end {
                    match self.next.take() {
                        Some((start, len)) => self.play(start, len),
                        None => self.playing = false,
                    }
                }
                Some([i16::from_be_bytes([b[0], b[1]]), i16::from_be_bytes([b[2], b[3]])])
            }
        }
    }
}

/// The stream's way to the output: its frames at 48 kHz (through the 2:3 upsampler for a 32 kHz
/// stream), each scaled by AIVR and kept by its output frame's index until the sink has made that
/// frame. Not state: a load starts it over at the load's cycle, as the sink.
#[derive(Clone, Debug, Default)]
pub struct StreamOut {
    up: Upsampler,
    ready: VecDeque<[i16; 2]>,
    /// The next output frame's index (the sink's count of frames since power-on).
    next: u64,
    pending: VecDeque<(u64, [i16; 2])>,
}

impl StreamOut {
    pub fn restart(&mut self, now: u64) {
        *self = StreamOut { next: now / CYCLES_PER_FRAME, ..Self::default() };
    }

    /// Make the stream's output frames up to the cycle `now`: while `playing` (AICR's PSTAT),
    /// from the drive's stream at `rate32` (AFR), with AIVR's volumes (`vr`: left in bits 0-7,
    /// right in 8-15; FFh is 1.0).
    pub fn pump(&mut self, now: u64, playing: bool, rate32: bool, vr: u32, stream: &mut Stream, read: &mut dyn FnMut(u64, &mut [u8]) -> bool) {
        let due = now / CYCLES_PER_FRAME;
        if !playing {
            self.next = due;
            return;
        }
        let vol = [(vr & 0xFF) as i32, ((vr >> 8) & 0xFF) as i32];
        while self.next < due {
            if self.ready.is_empty() {
                let Some(f) = stream.frame(read) else {
                    self.next = due;
                    break;
                };
                if rate32 {
                    let mut out = Vec::new();
                    self.up.push(f, &mut out);
                    self.ready.extend(out);
                    continue;
                }
                self.ready.push_back(f);
            }
            let f = self.ready.pop_front().unwrap();
            let s = [0, 1].map(|c| (f[c] as i32 * vol[c] / 0xFF) as i16);
            self.pending.push_back((self.next, s));
            self.next += 1;
        }
    }

    /// Add the frames the sink has made into its undrained `frames`, which end at frame `made`.
    pub fn mix(&mut self, frames: &mut [[i16; 2]], made: u64) {
        let first = made - frames.len() as u64;
        while let Some(&(g, s)) = self.pending.front() {
            if g >= made {
                break;
            }
            self.pending.pop_front();
            if g >= first {
                let f = &mut frames[(g - first) as usize];
                for c in 0..2 {
                    f[c] = f[c].saturating_add(s[c]);
                }
            }
        }
    }
}

// The decoder is the machine's configuration, not state.
crate::fields!(Stream { enabled, playing, pos, end, next });

#[cfg(test)]
mod tests {
    use super::*;

    /// A disc of 1000h bytes: our own stream from 800h, 16-bit stereo, left n, right -n.
    fn disc() -> impl FnMut(u64, &mut [u8]) -> bool {
        let mut d = vec![0u8; 0x1000];
        for n in 0..0x200usize {
            let at = 0x800 + 4 * n;
            d[at..at + 2].copy_from_slice(&(n as i16 * 10).to_be_bytes());
            d[at + 2..at + 4].copy_from_slice(&(-(n as i16) * 10).to_be_bytes());
        }
        move |off, buf| match d.get(off as usize..off as usize + buf.len()) {
            Some(b) => {
                buf.copy_from_slice(b);
                true
            }
            None => false,
        }
    }

    fn e1(sub: u32, at: u32, len: u32) -> [u32; 3] {
        [0xE100_0000 | sub << 16, at >> 2, len]
    }

    /// E1h plays a stretch, E2h reports it, E4h turns streaming off and on; a queued stretch
    /// (sub-command 01h) follows the one playing.
    #[test]
    fn the_stream_commands() {
        let mut s = Stream { decoder: Decoder::Pcm16, ..Stream::default() };
        let mut d = disc();
        assert_eq!(s.command([0xE200_0000, 0, 0]), 0);
        s.command(e1(0, 0x800, 8));
        s.command(e1(1, 0x900, 4));
        assert_eq!(s.command([0xE200_0000, 0, 0]), 1);
        assert_eq!(s.frame(&mut d), Some([0, 0]));
        assert_eq!(s.frame(&mut d), Some([10, -10]));
        assert_eq!(s.frame(&mut d), Some([640, -640]), "the queued stretch at 900h");
        assert_eq!(s.frame(&mut d), None);
        assert_eq!(s.command([0xE200_0000, 0, 0]), 0);
        s.command(e1(0, 0x800, 0x100));
        s.command([0xE400_0000, 0, 0]);
        assert_eq!(s.frame(&mut d), None, "disabled");
        s.command([0xE401_0000, 0, 0]);
        assert_eq!(s.frame(&mut d), Some([0, 0]));
    }

    /// An unknown format plays nothing: the stretch ends as it starts.
    #[test]
    fn an_unknown_format_is_silent() {
        let mut s = Stream::default();
        s.command(e1(0, 0x800, 0x100));
        assert_eq!(s.frame(&mut disc()), None);
        assert_eq!(s.command([0xE200_0000, 0, 0]), 0);
    }

    /// At 48 kHz one stream frame an output frame from PSTAT's start, scaled by AIVR, mixed into
    /// the sink's frames by their index; at 32 kHz two in for three out.
    #[test]
    fn the_stream_mixes_into_the_output_by_time() {
        let mut s = Stream { decoder: Decoder::Pcm16, ..Stream::default() };
        let mut d = disc();
        s.command(e1(0, 0x800, 0x800));
        let mut out = StreamOut::default();
        out.restart(0);
        out.pump(100 * CYCLES_PER_FRAME, true, false, 0x80FF, &mut s, &mut d);
        let mut frames = vec![[1000i16, 1000]; 100];
        out.mix(&mut frames, 100);
        assert_eq!(frames[0], [1000, 1000]);
        assert_eq!(frames[3], [1030, 1000 - (30i32 * 0x80 / 0xFF) as i16]);
        assert_eq!(frames[99], [1990, 1000 - (990i32 * 0x80 / 0xFF) as i16]);
        // A 32 kHz stream: 300 output frames take 200 inputs (and the upsampler's two of delay).
        let mut s = Stream { decoder: Decoder::Pcm16, ..Stream::default() };
        s.command(e1(0, 0x800, 0x800));
        out.restart(0);
        out.pump(300 * CYCLES_PER_FRAME, true, true, 0xFFFF, &mut s, &mut d);
        assert_eq!(s.pos, 0x800 + 4 * 202);
        // Stopped (PSTAT clear), nothing is made and the clock moves on.
        out.pump(400 * CYCLES_PER_FRAME, false, true, 0xFFFF, &mut s, &mut d);
        assert_eq!(s.pos, 0x800 + 4 * 202);
    }
}
