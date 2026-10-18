//! The 4-bit ADPCM the DSP decodes for its voices, as YAGCD 15.34.7 describes it for THP audio:
//! 8-byte frames of a header byte and 14 four-bit samples. The header's bits 4-6 pick a pair of
//! 5.11 prediction coefficients from the voice's table of eight pairs, and bits 0-3 are the
//! exponent:
//!
//! ```text
//! new = prev1 * c1 + prev2 * c2 + sample * 2^exponent
//! ```
//!
//! Our choices (CLEAN-ROOM): the arithmetic is integer, in 5.11 with the sum rounded to nearest
//! (half up) and clamped to 16 bits; within a byte the high nibble comes first. YAGCD gives the
//! formula in floating point and says neither.

/// Bytes in a frame, and samples in one.
pub const FRAME_BYTES: usize = 8;
pub const FRAME_SAMPLES: usize = 14;

/// A voice's decoder: its coefficient table (eight c1, c2 pairs, 5.11) and the two samples
/// before the next.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct Decoder {
    pub coefs: [i16; 16],
    pub hist1: i16,
    pub hist2: i16,
}

impl Decoder {
    /// Decode one 4-bit `sample` under the frame `header`.
    pub fn decode(&mut self, header: u8, sample: u8) -> i16 {
        let index = ((header >> 4) & 7) as usize;
        let exponent = (header & 0xF) as u32;
        let (c1, c2) = (self.coefs[2 * index] as i64, self.coefs[2 * index + 1] as i64);
        // The nibble as two's complement, -8..7.
        let d = ((sample as i8) << 4 >> 4) as i64;
        let sum = c1 * self.hist1 as i64 + c2 * self.hist2 as i64 + ((d << exponent) << 11);
        let new = ((sum + 1024) >> 11).clamp(i16::MIN as i64, i16::MAX as i64) as i16;
        self.hist2 = self.hist1;
        self.hist1 = new;
        new
    }

    /// Decode a whole frame.
    pub fn frame(&mut self, frame: &[u8; FRAME_BYTES]) -> [i16; FRAME_SAMPLES] {
        let mut out = [0; FRAME_SAMPLES];
        for (i, s) in out.iter_mut().enumerate() {
            *s = self.decode(frame[0], nibble(frame, i));
        }
        out
    }
}

/// The `i`th 4-bit sample of a frame (0..14), high nibble first.
pub fn nibble(frame: &[u8; FRAME_BYTES], i: usize) -> u8 {
    let b = frame[1 + i / 2];
    if i % 2 == 0 { b >> 4 } else { b & 0xF }
}

#[cfg(test)]
mod tests {
    use super::*;

    /// No prediction (pair 0 is zero), exponent 0: the samples come out as written.
    #[test]
    fn raw_nibbles_with_no_prediction() {
        let mut d = Decoder::default();
        let f = [0x00, 0x01, 0x27, 0x8F, 0xF0, 0x00, 0x00, 0x00];
        assert_eq!(d.frame(&f), [0, 1, 2, 7, -8, -1, -1, 0, 0, 0, 0, 0, 0, 0]);
        assert_eq!((d.hist1, d.hist2), (0, 0));
    }

    /// The exponent scales the sample: 3 * 2^4 = 48, -2 * 2^11 = -4096.
    #[test]
    fn the_exponent_scales() {
        let mut d = Decoder::default();
        assert_eq!(d.decode(0x04, 3), 48);
        assert_eq!(d.decode(0x0B, 0xE), -4096);
        // 7 * 2^15 overflows 16 bits and clamps; so does -8 * 2^15 the other way.
        assert_eq!(d.decode(0x0F, 7), i16::MAX);
        assert_eq!(d.decode(0x0F, 8), i16::MIN);
    }

    /// Pair 1 is c1 = 1.0, c2 = 0 (800h, 0): each sample adds to the last, a running sum.
    /// Pair 2 is c1 = 2.0, c2 = -1.0: a straight line keeps its slope with zero input.
    #[test]
    fn prediction_by_the_selected_pair() {
        let mut coefs = [0i16; 16];
        coefs[2] = 0x800;
        coefs[4] = 0x1000;
        coefs[5] = -0x800;
        let mut d = Decoder { coefs, ..Default::default() };
        assert_eq!(d.frame(&[0x10, 0x11, 0x11, 0x11, 0x11, 0x11, 0x11, 0x11]), core::array::from_fn(|i| i as i16 + 1));
        assert_eq!((d.hist1, d.hist2), (14, 13));
        assert_eq!(d.frame(&[0x20, 0, 0, 0, 0, 0, 0, 0]), core::array::from_fn(|i| i as i16 + 15));
    }

    /// The 5.11 product rounds to nearest: 0.5 x 3 = 1.5 -> 2, 0.5 x -3 = -1.5 -> -1 (half up).
    #[test]
    fn rounding_is_half_up() {
        let mut coefs = [0i16; 16];
        coefs[2] = 0x400;
        let mut d = Decoder { coefs, hist1: 3, hist2: 0 };
        assert_eq!(d.decode(0x10, 0), 2);
        let mut d = Decoder { coefs, hist1: -3, hist2: 0 };
        assert_eq!(d.decode(0x10, 0), -1);
    }

    /// Bit 7 of the header is ignored (YAGCD).
    #[test]
    fn header_bit_7_is_ignored() {
        let mut a = Decoder { coefs: [0x123; 16], hist1: 100, hist2: -50 };
        let mut b = a;
        assert_eq!(a.decode(0x93, 5), b.decode(0x13, 5));
    }
}
