//! The machine's sound output: 48 kHz stereo 16-bit frames, in emulated time. The audio DMA's
//! samples come in at 32 or 48 kHz (AICR bit 6, YAGCD 5.10) and leave at 48 kHz.
//!
//! Our choice (CLEAN-ROOM): 32 to 48 kHz is an exact 2:3, so each output frame falls a third or
//! two thirds of the way between input samples, or on one. It is interpolated by a Catmull-Rom
//! cubic over the four nearest inputs, whose weights at those phases are exact ratios over 27, so
//! the arithmetic is integer, the same on every host, and passes DC exactly.

/// Output frames a second.
pub const RATE: u32 = 48_000;

/// Catmull-Rom weights (x27) for the inputs at -1, 0, 1, 2 around a phase of 0, 1/3 and 2/3.
const WEIGHTS: [[i32; 4]; 3] = [[0, 27, 0, 0], [-2, 21, 9, -1], [-1, 9, 21, -2]];

/// 32 kHz in, 48 kHz out: three outputs for every two inputs, two inputs late.
#[derive(Clone, Debug, Default)]
pub struct Upsampler {
    /// The last four inputs, oldest first.
    hist: [[i16; 2]; 4],
    /// Inputs taken (mod 2: where the next one falls in the 2:3 pattern).
    taken: u64,
}

impl Upsampler {
    /// Take one input frame and append the output frames it completes (one or two).
    pub fn push(&mut self, input: [i16; 2], out: &mut Vec<[i16; 2]>) {
        self.hist.rotate_left(1);
        self.hist[3] = input;
        self.taken += 1;
        // With inputs x[k-3..=k] in hist, the outputs centred on x[k-2] come out: output n sits
        // at input 2n/3, so input j (even) starts phase 0 and 2/3 follows it; input j+1 (odd)
        // starts phase 1/3.
        let centre = self.taken.wrapping_sub(3);
        if self.taken < 3 {
            return;
        }
        let phases: &[usize] = if centre % 2 == 0 { &[0, 2] } else { &[1] };
        for &p in phases {
            let w = WEIGHTS[p];
            let mut frame = [0i16; 2];
            for (c, s) in frame.iter_mut().enumerate() {
                let sum: i32 = (0..4).map(|i| w[i] * self.hist[i][c] as i32).sum();
                // Rounded to nearest over 27 (floor of sum/27 + 1/2), then clamped.
                *s = (sum * 2 + 27).div_euclid(54).clamp(i16::MIN as i32, i16::MAX as i32) as i16;
            }
            out.push(frame);
        }
    }

    pub fn reset(&mut self) {
        *self = Self::default();
    }
}

/// CPU cycles an output frame lasts (486 MHz / 48 kHz, exact).
pub const CYCLES_PER_FRAME: u64 = 486_000_000 / RATE as u64;

/// The output: frames made and not yet drained, and how many have been made since `restart`
/// counted in emulated time, so silence fills exactly to the moment.
#[derive(Clone, Debug, Default)]
pub struct Sink {
    pub frames: Vec<[i16; 2]>,
    made: u64,
    up: Upsampler,
    rate32: bool,
}

impl Sink {
    /// One audio DMA sample at 32 kHz (`rate32`) or 48 kHz.
    pub fn push(&mut self, s: [i16; 2], rate32: bool) {
        if rate32 != self.rate32 {
            self.up.reset();
            self.rate32 = rate32;
        }
        let before = self.frames.len();
        if rate32 {
            self.up.push(s, &mut self.frames);
        } else {
            self.frames.push(s);
        }
        self.made += (self.frames.len() - before) as u64;
    }

    /// Silence up to the cycle `now` (nothing plays).
    pub fn silence_to(&mut self, now: u64) {
        let due = now / CYCLES_PER_FRAME;
        if due > self.made {
            self.frames.resize(self.frames.len() + (due - self.made) as usize, [0; 2]);
            self.made = due;
        }
        self.up.reset();
    }

    /// Frames made since power-on (the index after the last of `frames`).
    pub fn made(&self) -> u64 {
        self.made
    }

    /// Start over at the cycle `now` (a state load): nothing made before it is owed.
    pub fn restart(&mut self, now: u64) {
        *self = Sink { made: now / CYCLES_PER_FRAME, ..Sink::default() };
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn run(input: impl IntoIterator<Item = i16>) -> Vec<i16> {
        let mut u = Upsampler::default();
        let mut out = Vec::new();
        for s in input {
            u.push([s, s.wrapping_neg()], &mut out);
        }
        // The right channel mirrors the left, except where one of them clamps.
        let clamped = |f: &[i16; 2]| f.iter().any(|&s| s == i16::MIN || s == i16::MAX);
        assert!(out.iter().all(|f| f[1] == f[0].wrapping_neg() || clamped(f)), "channels apart");
        out.iter().map(|f| f[0]).collect()
    }

    #[test]
    fn three_out_for_two_in() {
        assert_eq!(run([0; 2]).len(), 0);
        assert_eq!(run([0; 3]).len(), 2);
        assert_eq!(run([0; 4]).len(), 3);
        assert_eq!(run([0; 1002]).len(), 1500);
    }

    #[test]
    fn dc_passes_exactly() {
        for v in [1, -1, 12345, -32768, 32767] {
            assert!(run([v; 300]).iter().skip(4).all(|&s| s == v), "{v}");
        }
    }

    /// Inputs on the output grid come out unchanged, and a straight line stays straight.
    #[test]
    fn samples_on_the_grid_and_ramps() {
        let ramp: Vec<i16> = (0..100).map(|i| i * 300).collect();
        let out = run(ramp.iter().copied());
        // Output n is at input 2n/3 (the first output is centred on input 1's predecessor: 0).
        for (n, &s) in out.iter().enumerate().skip(3) {
            assert_eq!(s as i32, (2 * n as i32 * 300 + 1) / 3, "n = {n}");
        }
    }

    /// A 1 kHz sine at 32 kHz comes out a 1 kHz sine at 48 kHz, within 0.5% of full scale.
    #[test]
    fn a_sine_survives() {
        let amp = 20000.0;
        let input = (0..640).map(|k| (amp * (2.0 * std::f64::consts::PI * 1000.0 * k as f64 / 32000.0).sin()).round() as i16);
        let out = run(input);
        let worst = out
            .iter()
            .enumerate()
            .skip(3)
            .map(|(n, &s)| {
                // Output n is input 2n/3, one input behind the newest centre.
                let t = (n as f64 * 2.0 / 3.0) / 32000.0;
                (s as f64 - amp * (2.0 * std::f64::consts::PI * 1000.0 * t).sin()).abs()
            })
            .fold(0.0, f64::max);
        assert!(worst < 32768.0 * 0.005, "worst error {worst}");
    }
}
