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
    pub fn command(&mut self, words: &[u32], ram: &mut [u8], _aram: &[u8], written: &mut Vec<(u32, u32)>) {
        self.rendered = false;
        let w = |i: usize| words.get(i).copied().unwrap_or(0);
        match w(0) >> 24 {
            0x81 => {
                self.voice_count = w(0) & 0xFFFF;
                self.voices = w(1);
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
                    self.render(ram, written);
                    self.next_sub += 1;
                    self.rendered = true;
                }
            }
            _ => {}
        }
    }

    /// Whether the DSP now asks for the next sub-frame.
    pub fn wants_request(&self) -> bool {
        self.rendered
    }

    /// One sub-frame into both planes at its place in the frame. Voices are not mixed yet: silence.
    fn render(&mut self, ram: &mut [u8], written: &mut Vec<(u32, u32)>) {
        let off = 2 * SUBFRAME as u32 * self.next_sub;
        for plane in [self.plane_a, self.plane_b] {
            let at = (plane & 0x01FF_FFFF) + off;
            if let Some(b) = ram.get_mut(at as usize..at as usize + 2 * SUBFRAME) {
                b.fill(0);
                written.push((at, 2 * SUBFRAME as u32));
            }
        }
    }
}

crate::fields!(Zelda { voices, voice_count, effects, plane_a, plane_b, gain, subframes, next_sub, masks, rendered });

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
}
